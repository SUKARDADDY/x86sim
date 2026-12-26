#!/usr/bin/env python3
"""x86Sim: the committed guest binaries (Mach-O under host/ and tests/) match their sources
(tests/ci/guest-binaries.toml maps each to its sources and build command).

  tests/ci/guest_binaries.py [--base REV]

Always (the whole tree):
  - every committed Mach-O is in a group of guest-binaries.toml (or its fixtures)
  - each binary is built for the platform its directory is for (arm64 = iOS simulator, arm64-tvos = tvOS simulator, ...,
    arm64-iphoneos = iOS itself: a retail device's)
  - the source hashes committed beside xcrt, simswt and coremlc (*.src, which x86sim compares to decide whether to
    rebuild) are those of the sources
Against REV (the working tree compared with a pull request's base; default: the merge commit's first parent in a
pull_request run, nothing in another Actions run, else the merge base with origin/main):
  - a changed source rebuilds every binary of its group, on every platform
  - a binary changes only with a source of its group
  - a changed binary carries no builder's home directory (the build scripts build in a fixed directory)

A group's source can be a folder of a submodule ("external/idroid:guest/installer", for a binary built from a
submodule's source): it changed when the folder's tree in the new pin is not the one in the old (from the submodule's
objects, else from GitHub's API).

A deliberate exception (a comment-only source change that leaves the binary as it was, a rebuild of unchanged source
that fixes an older build) is a line in the pull request's description or a commit message of the change:
  Guest-binaries: <group> <why>
CI cannot rebuild the binaries itself: their SDKs (sdks/) come from each developer's Xcode.xip."""
import fnmatch, hashlib, json, os, re, struct, subprocess, sys, tomllib, urllib.request
from fitlib import ROOT, base_rev, error, git, tracked, warning

CONFIG = "tests/ci/guest-binaries.toml"
MAGIC = {b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe", b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca"}
CPU = {0x0100000C: "arm64", 0x01000007: "x86_64"}
PLATFORM = {1: "macOS", 2: "iOS", 3: "tvOS", 4: "watchOS", 7: "iOS simulator", 8: "tvOS simulator",
            9: "watchOS simulator", 11: "visionOS", 12: "visionOS simulator"}
VERSION_MIN = {0x24: 1, 0x25: 2, 0x2F: 3, 0x30: 4}  # LC_VERSION_MIN_* -> platform
HOME = re.compile(rb"/(?:home|Users)/[^/\0\s]+/[\x21-\x7e]+")
COMMON = "host/common/"   # headers several services share: a source of each group whose sources include one
INCLUDE = re.compile(rb'^[ \t]*#[ \t]*(?:include|import)[ \t]+"([^"/]+\.h)"', re.M)


def is_macho(path):
    with open(os.path.join(ROOT, path), "rb") as f:
        return f.read(4) in MAGIC


def macho(path):
    """(cpu, platform) of a thin 64-bit Mach-O, or None for another kind"""
    with open(os.path.join(ROOT, path), "rb") as f:
        data = f.read()
    if data[:4] != b"\xcf\xfa\xed\xfe":
        return None
    cpu, _, _, ncmds = struct.unpack_from("<iiii", data, 4)
    off, platform = 32, None
    for _ in range(ncmds):
        cmd, size = struct.unpack_from("<II", data, off)
        if cmd == 0x32:  # LC_BUILD_VERSION
            platform = struct.unpack_from("<I", data, off + 8)[0]
        elif cmd in VERSION_MIN:
            platform = VERSION_MIN[cmd]
        off += size
    return CPU.get(cpu & 0xFFFFFFFF, hex(cpu)), platform


def expected(path):
    """the (cpu, platform) a binary's place says it is for"""
    if path == "host/simhost/simhost":
        return "x86_64", 1
    if path.endswith(".mac"):
        return "arm64", 1
    for key, p in (("tvos", 8), ("watchos", 9), ("xros", 12), ("iphoneos", 2)):
        if re.search(r"(?:arm64-|-)%s\b" % key, path):
            return "arm64", p
    return "arm64", 7


def pattern(glob):
    """a glob of guest-binaries.toml as a regex: * and [..] in one component, {n} a name (the same each time)"""
    out, named = "", False
    for tok in re.findall(r"\{n\}|\*|\[[^]]*\]|[^*[{]+|.", glob):
        if tok == "{n}":
            out += "(?P=n)" if named else "(?P<n>[^/]+?)"
            named = True
        elif tok == "*":
            out += "[^/]*"
        elif tok.startswith("["):
            out += tok
        else:
            out += re.escape(tok)
    return re.compile(out + r"\Z")


def with_common(srcs):
    """a group's sources and the host/common headers they include (the build script copies those beside them)"""
    out = list(srcs)
    for s in srcs:
        with open(os.path.join(ROOT, s), "rb") as f:
            for name in INCLUDE.findall(f.read()):
                h = COMMON + name.decode()
                if h not in out and os.path.isfile(os.path.join(ROOT, h)):
                    out.append(h)
    return out


def pins():
    """the submodules' paths (their pins: git's gitlinks)"""
    return [line.split("\t", 1)[1] for line in git("ls-files", "-s").splitlines() if line.startswith("160000 ")]


def folder_tree(module, commit, folder):
    """the git tree id of `folder` in submodule `module` at `commit`: from the submodule's objects where it has them,
    else from GitHub's API (a fresh CI checkout has no submodules); None when neither answers"""
    r = subprocess.run(["git", "-C", os.path.join(ROOT, module), "rev-parse", f"{commit}:{folder}"], capture_output=True,
                       text=True)
    if r.returncode == 0:
        return r.stdout.strip()
    url = git("config", "-f", ".gitmodules", f"submodule.{module}.url").strip()
    m = re.search(r"github\.com[:/]([^/]+)/(.+?)(?:\.git)?$", url)
    if not m:
        return None
    parent, _, name = folder.rpartition("/")
    req = urllib.request.Request(f"https://api.github.com/repos/{m[1]}/{m[2]}/contents/{parent}?ref={commit}",
                                 headers={"Accept": "application/vnd.github+json"})
    if os.environ.get("GITHUB_TOKEN"):
        req.add_header("Authorization", f"Bearer {os.environ['GITHUB_TOKEN']}")
    try:
        with urllib.request.urlopen(req, timeout=30) as f:
            return next((e["sha"] for e in json.load(f) if e["name"] == name and e["type"] == "dir"), None)
    except OSError:
        return None


def folder_changed(source, base):
    """whether a submodule folder source ("external/idroid:guest/installer") differs between the base's pin and the
    working tree's (an unknown tree counts as changed)"""
    module, folder = source.split(":", 1)
    old = git("ls-tree", base, module).split()
    new = git("ls-files", "-s", module).split()
    if not old or not new or old[2] == new[1]:
        return bool(old) != bool(new)
    a, b = folder_tree(module, old[2], folder), folder_tree(module, new[1], folder)
    return a is None or a != b


def groups(config, files, subs=()):
    """[(name, build, binaries, sources)] with the {n} groups expanded over the binaries they match; `subs`, the
    submodules a source can name"""
    out = []
    for g in config["group"]:
        bins = [pattern(b) for b in g["binaries"]]
        if "{n}" not in g["name"]:
            srcs = [pattern(s) for s in g["sources"]]
            out.append((g["name"], g["build"], [f for f in files if any(b.match(f) for b in bins)],
                        with_common([f for f in files if any(s.match(f) for s in srcs)]) +
                        [s for s in g["sources"] if s.split(":", 1)[0] in subs and ":" in s]))
            continue
        found = {m["n"] for f in files for b in bins if (m := b.match(f))}
        names = sorted(n for n in found if not any(fnmatch.fnmatchcase(n, x) for x in g.get("except", [])))
        for n in names:
            sub = lambda t: pattern(t.replace("{n}", n))
            b2, s2 = [sub(b) for b in g["binaries"]], [sub(s) for s in g["sources"]]
            out.append((g["name"].replace("{n}", n), g["build"].replace("{n}", n),
                        [f for f in files if any(b.match(f) for b in b2)],
                        with_common([f for f in files if any(s.match(f) for s in s2)])))
    return out


def tree_hash(d):
    """build/mac-build-arm64-shims.sh's hash of a directory's files: cat $(LC_ALL=C ls -p | grep -v /) | sha256sum"""
    h = hashlib.sha256()
    for name in sorted(os.listdir(d), key=os.fsencode):
        p = os.path.join(d, name)
        if os.path.isfile(p):
            with open(p, "rb") as f:
                h.update(f.read())
    return h.hexdigest()[:16]


def stamps():
    """(stamp file, the hash it must hold, source) for the binaries x86sim rebuilds when their sources change"""
    out = []
    for d, stamp in (("host/xcrt", "xcrt.src"), ("host/simswt", "libsimswt.src")):
        h = tree_hash(os.path.join(ROOT, d))
        out += [(os.path.join(d, a, stamp), h, d) for a in sorted(os.listdir(os.path.join(ROOT, d)))
                if a.startswith("arm64") and os.path.isfile(os.path.join(ROOT, d, a, stamp))]
    with open(os.path.join(ROOT, "host/coremlc/coremlc.m"), "rb") as f:
        out.append(("host/coremlc/arm64/coremlc.src", hashlib.sha256(f.read()).hexdigest()[:16], "host/coremlc/coremlc.m"))
    return out


def notes(base):
    """Guest-binaries: lines of the change (commit messages since base, the pull request's description) -> groups"""
    text = ""
    try:
        text += git("log", "--format=%B", f"{base}..HEAD")
    except subprocess.CalledProcessError:
        pass
    ev = os.environ.get("GITHUB_EVENT_PATH")
    if ev and os.path.isfile(ev):
        with open(ev) as f:
            text += "\n" + ((json.load(f).get("pull_request") or {}).get("body") or "")
    return {g for line in re.findall(r"(?im)^\s*Guest-binaries:\s*(\S+)", text) for g in line.split(",")}


def main(argv):
    with open(os.path.join(ROOT, CONFIG), "rb") as f:
        config = tomllib.load(f)
    files = tracked()
    machos = [f for f in files if is_macho(f)]
    gs = groups(config, files, pins())
    fixtures = [pattern(p) for p in config.get("fixtures", [])]
    owner = {}
    bad = 0
    for name, build, bins, srcs in gs:
        for b in bins:
            owner.setdefault(b, []).append(name)
        if not bins:
            bad += 1
            error(CONFIG, None, f"group {name}: no committed binary matches its binaries (moved or renamed?)")
        if not srcs:
            bad += 1
            error(bins[0] if bins else CONFIG, None, f"no committed source for {', '.join(bins) or name} (group {name} of "
                                                   f"{CONFIG}): commit the source it is built from, and its line in "
                                                   f"the build script")
    for m in machos:
        if any(p.match(m) for p in fixtures):
            continue
        if m not in owner:
            bad += 1
            error(m, None, f"a committed Mach-O that {CONFIG} does not know: add a group naming its sources and the "
                           f"command that builds it (build/mac-build-arm64-shims.sh / mac-build-arm64-tests.sh)")
        elif len(owner[m]) > 1:
            bad += 1
            error(m, None, f"in more than one group of {CONFIG}: {', '.join(owner[m])}")
        got = macho(m)
        want = expected(m)
        if got and (got[0] != want[0] or got[1] != want[1]):
            bad += 1
            error(m, None, f"built for {got[0]} {PLATFORM.get(got[1], got[1])}, but its directory is for {want[0]} "
                           f"{PLATFORM[want[1]]} (dyld_sim loads only its own platform's Mach-Os): rebuild it with "
                           f"X86SIM_PLATFORM set for that directory")
    for stamp, h, src in stamps():
        with open(os.path.join(ROOT, stamp)) as f:
            have = f.read().strip()
        if have != h:
            bad += 1
            error(stamp, 1, f"records sources {have}, but {src} hashes to {h}: rebuild with "
                            f"build/mac-build-arm64-shims.sh {os.path.basename(src).split('.')[0]} for each X86SIM_PLATFORM")

    base = base_rev(argv)
    if base is None:
        if not os.environ.get("GITHUB_EVENT_NAME"):
            warning(None, "no base to compare with (no origin/main): only the whole-tree checks ran; pass --base REV")
    else:
        # the working tree, not HEAD: a local run sees the change before it is committed (CI's tree is HEAD)
        changed = set(git("diff", "--name-only", "--no-renames", base, "--").split())
        changed |= {s for g in gs for s in g[3] if ":" in s and folder_changed(s, base)}
        ok = notes(base)
        for name, build, bins, srcs in gs:
            cb, cs = [b for b in bins if b in changed], [s for s in srcs if s in changed]
            noted = name in ok or "all" in ok
            if cs and len(cb) < len(bins) and not noted:
                bad += 1
                stale = [b for b in bins if b not in changed]
                error(stale[0], None, f"{', '.join(cs)} changed, but not {', '.join(stale)}: rebuild with {build} and "
                                      f"commit every platform's binary. If the change cannot alter the binary (a "
                                      f"comment), say so in the pull request: 'Guest-binaries: {name} <why>'")
            if cb and not cs and srcs and not noted:
                bad += 1
                error(cb[0], None, f"{', '.join(cb)} changed without any of its sources ({', '.join(srcs)}): commit "
                                   f"the source it was built from, or if this rebuilds unchanged source (an older "
                                   f"build fixed), say so in the pull request: 'Guest-binaries: {name} <why>'")
            for b in cb:
                with open(os.path.join(ROOT, b), "rb") as f:
                    home = HOME.search(f.read())
                if home:
                    bad += 1
                    error(b, None, f"carries a builder's path ({home.group().decode(errors='replace')}): build it "
                                   f"with {build}, which builds in a fixed directory so the binary is the same on "
                                   f"every machine")
    if bad:
        print(f"guest binaries: {bad} problem(s). Each committed binary is what its sources build ({CONFIG}).")
        return 1
    print(f"guest binaries: {len(machos)} Mach-Os in {len(gs)} groups match their sources and platforms"
          + (f" (compared with {base})" if base else ""))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
