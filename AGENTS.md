# AGENTS.md

Rules for any AI agent working in this repository. Follow them unless the user overrides one for the current task.
Each rule has its reason; when a case isn't covered, act on the reason.

## 1. Build everything on Linux

- **Build every binary, library, test app and resource on Linux** with the Linux toolchain (`build/linux-env.sh`:
  clang, ld64.lld, swiftc, the SDKs in `sdks/`).
  Why: x86Sim is a Linux product; nothing in the product, the release or the setup may depend on a Mac.
- **Never copy files or build output from a Mac into the repo, the release or a user's setup.**
- **Use the Mac (`$X86SIM_MAC`) only for comparison:** run the same app, check or input on Apple's simulator to see
  what Apple does (`tests/apps/sdkcov/ref-mac.sh`) and validate x86Sim's result against it. It is not a build machine.
- **If something truly cannot be built on Linux:** say so in the change, explain why, and look for the Linux path
  before adding any Mac dependency.

### What is not built here, and why (full audit: `docs/LINUX-BUILD.md`)

Do not "fix" these by building or committing them; each is deliberate.

| Piece | Where it comes from | Notes |
|---|---|---|
| Runtimes, Metal toolchain | Downloaded on Linux from Apple, no Apple ID: `x86sim runtime fetch`, `x86sim dev setup metal` | Never copied from a Mac |
| XCTest frameworks, device SDK | The user's Xcode.xip (free Apple ID), unpacked on Linux: `x86sim dev setup sdk --xip` | Apple publishes no XCTest without it |
| Simulator device types (`cli/lib/devicetype*.json`) | Xcode.xip's XcodeSystemResources.pkg, read by core `devicetypes.rs` (`x86sim ctl xip devicetypes`) | Which ones a runtime takes comes from the runtime's profile |
| iPhone Duo 3D model (`V68.usdz`) | The user's Xcode.xip, by core `devicemodel.rs` (`account download-xcode` / `dev setup sdk --xip`) into `~/.local/share/x86sim/devicemodels` | Apple's; never committed or shipped. Without it the Duo shows flat |
| CoreSimulator's in-device parts (SimulatorHID, CoreSimulatorBridge, …) | The user's Xcode.xip, by core `applesim.rs` (`account download-xcode` / `dev setup sdk --xip`) into `~/.local/share/x86sim/applesim` | Apple's; never committed. x86Sim only talks to them (`host/indigohid`). Without them a phone falls back to x86Sim's own `host/simhid` (`X86SIM_HID=auto\|apple\|own\|0`, core `applesim::hid`) and `host/openurl/own.m` (`X86SIM_BRIDGE=auto\|apple\|own\|0`, `applesim::bridge`), chosen at each boot |
| FoundationModels relay (`X86SIM_FM_RELAY`, off by default) | A runtime service, not a build | Apple's on-device model runs only on a Mac with Apple Intelligence; the relay forwards guest requests there |
| `tests/apps/XCTestDemo/build.sh` | Runs `xcodebuild` on the Mac on purpose | Checks that Xcode-made bundles run in `x86sim test` (comparison). Linux-built tests are covered by `x86sim test --spm` |
| Fixtures only an Apple framework can write (sdkcov's `res/*.mov`, `res/sdkcovGK.sks`) | Guest programs built here and run on a phone: `tests/apps/sdkcov/res/sdkcovRes.sh` | |

## 2. Stop processes by PID only

- **Kill by PID, never by pattern.** Keep the PID of everything you start (`$!`, a pidfile, the `pid` a tool returns)
  and `kill <pid>`.
- **Never use `pkill -f` or `killall`.**
  Why: a pattern also matches your own shell's command line (which contains the pattern) and kills it, and it can
  hit the user's processes (another phone, a running build).
- **Stop a phone with its own stop** (`x86sim stop`, `x86sim aot --device <name> sim stop`, or the MCP tool
  `sim_stop phone=<name>`), never with a signal to Darling processes.

## 3. Keep work files out of /tmp

- **Put your work files in `~/scratch/<task>`** (one directory per task): downloads, logs, rigs, browser profiles,
  build output.
  Why: /tmp is RAM (tmpfs); what you leave there stays in memory or swap until reboot.
- **Point tools that use the temp dir at it too:** `export TMPDIR=~/scratch/<task>/tmp` before headless Chrome,
  cargo/skia builds, AppImage runs, test harnesses and the like.
  Why: each of these leaves 100+ MB per run in /tmp otherwise.
- **Use /tmp only with a real reason** (a socket path that must be short, something small that must be in RAM), and
  remove it as soon as you're done.
- **Clean up when the task ends,** including after a failed or abandoned run: delete your `~/scratch/<task>` and
  anything you made in /tmp. Delete only what you created; never clear other people's files in /tmp.

## 4. Hub web UI

- **Before any change to `tools/launcher/web` (the hub page), load and follow `.claude/skills/hub-ui/SKILL.md`.**
  It requires: accessible to people and AI agents (WCAG 2.2 AA, checked by `tests/hub-web/a11y.mjs`), Tailwind
  defaults, strict CSP, conventional Dioxus.

## 5. Credit the AI models used

- **End every commit an AI model helped write with a `Co-Authored-By:` trailer naming the model,** e.g.
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - One trailer per model that wrote code or made design decisions in the commit; git takes any number.
  - Name the model, not the tool: which harness, editor or agent framework ran it (public or private) doesn't
    matter and needn't be named.
  - Models that only searched, read files or collected output need none.
  - Whoever puts the commit together adds the trailers: an orchestrating agent for the models it ran, a person for
    work carried over by hand.
  - A commit no AI model touched has none.
- **Fill a pull request's "AI credit" section with the same `Co-Authored-By:` lines** as its commits, one per model,
  and nothing else (no account of who did what).
- **Don't hold or chase contributors' pull requests for it.** One without the credit is reviewed and merged as usual;
  reviewers note it to the maintainer, not in the pull request.

## 6. Start from Apple's simulator

- **x86Sim aims to behave the way Apple's simulator does.** For every issue and pull request, the first question is:
  what does Apple's simulator do here?
  - **If Apple's simulator does it,** the goal is to match it, and the fix is measured against it
    (`tests/apps/sdkcov/ref-mac.sh` runs the same check on a Mac).
  - **If Apple's simulator doesn't,** say what the change is for and who it helps: something only Linux needs, a tool
    for agents, a stand-in until the faithful path works. Record it in `docs/PARITY.md` as "better" or "differs", so
    the difference is a choice rather than an accident.
  Why: matching Apple keeps x86Sim predictable for the people who test their apps on it, and naming the purpose of
  each difference keeps the project from growing features nobody asked for.

## 7. Reuse before you build

- **Before adding a helper, type, knob or mechanism, search for the one that already does the job** (section 8 is the
  map), and reuse or extend it. Name what you searched for in the pull request ("Fit" in the template).
  Why: most rejected code re-implemented something the codebase already had (five process-identity helpers, two
  cgroup readers, two device lookups) or put it in the wrong layer.
- **Put code in the layer that owns the job,** not where the symptom shows. Examples: Metal translation and ordering
  belong in `external/metal2vulkan`'s runtime, not `linux/mtlvk`; per-phone services never take host-wide locks or
  write host-wide state.
- **Keep the code lean.** Leave the tree smaller than you found it where you can, without dropping a feature or
  Apple parity:
  - **Dependencies:** before adding one, or when one is used only for a small part, bring in just that part (its
    license credited in `NOTICE`) instead of the whole crate or library. If two dependencies do the same job, keep one.
  - **Never hand-roll crypto, signing or security-sensitive parsing:** those stay in a maintained, reviewed dependency.
  - **Remove dead code you find** (unused items, fields, scripts, probes, committed binaries nothing builds or names)
    instead of leaving it (in a pull request of its own when it is unrelated to yours); git history keeps it.
  - **Add a test only when it guards real behaviour:** Apple parity (goldens, `ref-mac.sh`), a regression, a contract
    (a JSON schema, a CLI's exit codes). Not getters, std, or what the compiler already checks.
  Why: every line, dependency and test is something the next person must read, build and keep working; whole crates
  pulled in for one function and code nobody calls cost build time and review time and hide the code that matters.
- **Keep one change per pull request.**
- **Fill in the pull request template** (`.github/pull_request_template.md`) completely: what and why, fit, tested,
  docs, AI credit.

## 8. Where things live (read before adding code)

Most new code duplicates something already here, or lands in the wrong layer. Before writing a helper, grep for its
job and check the tables below. If a helper is close but not quite right, extend it. Don't add a second one beside it.
Paths are relative to `tools/launcher/core/src` (written "core/") unless they start at the repo root.

### Layers and repos

| Layer | Where | What belongs there |
|---|---|---|
| Core crate `x86sim-core` | `tools/launcher/core/src` | All of x86Sim's host-side logic: boot, devices, limits, pool, AOT, simctl, ax, hub server, dev toolchain |
| The one binary `x86sim` | core/`bin/x86sim.rs` + `bin/{ctl,ax,mcp,x86sim}_parts/` | Argument parsing and dispatch only; the logic is in core modules. `cli/x86sim` is a symlink to it |
| MCP server | core/`bin/mcp_parts/mod.rs` (`tools()`, `call()`); `dev::mcp_tools()`, `share::mcp_tools()`; HTTP transport `share/mcphttp/` | A tool is a thin wrapper over a core function that a CLI command also uses |
| Hub, server side | core/`share/` (`server.rs`, `video.rs`, `ws.rs`), core/`share/hub/` (settings, AOT page, account) | Hub routes; they call core modules |
| Hub, web page | `tools/launcher/web` (Dioxus → wasm; API types in `web/hubapi`), built by `build/web.sh` into core/`share/dist` | UI only. Follow `.claude/skills/hub-ui` |
| Guest-side code | `host/<name>/` (simshim, simfb, indigohid, simhid, openurl, metalhostd+vkmtl, iosurfaced, simax, simnet, simaudio, simbridge, simhost, ...); what several share: `host/common/` (`machcompat.h`: Mach calls some SDKs don't declare; `hswire.h`: the host_support wire) | Mach-O that runs in the simulator or in Darling. Binaries are committed under `host/<name>/arm64*/` and are only ever made by `build/mac-build-arm64-shims.sh` (simhost: `mac-build-simhost.sh`, diag: `mac-build-diag.sh`). These scripts **run on Linux** despite their names (`build/mac-env.sh` → `linux-env.sh`). Never commit a hand-built binary |
| Native Linux pieces | `linux/arm64jit` (libarm64jit, a64hugecopy; core `arm64jit.rs`: `x86sim build arm64jit`), `linux/mtlvk` (Metal command server, `make mtlvk`) | JIT and GPU host processes |
| Submodules | `external/darling`, `external/dynarmic`, `external/metal2vulkan` (branch `x86sim` of each fork) | A fix to their code goes into the fork (docs/REPOS.md has the push order). Example: a Metal translation or command-ordering fix belongs in metal2vulkan's runtime, not as a workaround in `linux/mtlvk` |
| Configuration | `cli/lib/config.sh` (the one implementation) → core/`config.rs` (`config::get`, `load`, `apply`) | Every `X86SIM_*` setting. Rust never re-implements the defaults |
| Build scripts | `build/` (`linux-env.sh`, `linux-swiftc.sh`, `linux-metal.sh`, `linux-bin/`, `sdk/`, `release/`), `Makefile` | Everything builds on Linux (rule 1) |
| Tests | Rust unit tests in core (`cargo test -p x86sim-core` in tools/launcher); `tests/cli` (offline CLI checks), `tests/ax`, `tests/dev`, `tests/mcp`, `tests/pool` (e2e through MCP/CLI; their MCP client: `tests/mcpclient.py`), `tests/apps` (app regression), `tests/hub-web` (`run.mjs`, `a11y.mjs`), `tests/metal`, `tests/arm64`; the dev tools' Rust tests share `dev::testutil` (`fixtures`, `tmp`, `tree`) | Add a check next to the code it covers |

### Per-phone vs host-wide state

- **Per phone** (one `instance::Instance`, loaded with `instance::load(dir)`):
  - `var/device-a64*/` (`.dir`), which holds `sim.env` (written by `mksimdevice.rs`), `name`, `model`, `runtime`,
    `features.json`, `translator.conf` and `data/`.
  - `.state_dir`: `var/run-a64*`. The boot's scope unit is recorded here (`oom::record_scope` / `oom::unit`), and so
    are the mtlvk socket, pid and log files.
  - `.prefix`: `instance::own_prefix`, the phone's Darling prefix.
  - `.ring` and `.sock`: under `rundir::run_dir()`.
  - Its systemd scope `x86sim-N.scope`: `oom::cgroup_dir(unit)`.
- **Host-wide**:
  - The limits dir `limits::state_dir()` (`<run dir>/x86sim-limits`): the `lock`, the claims and `queue.json`
    (`queue::with`).
  - Pools in `pool::dir()` (`var/pool/*.json`).
  - The AOT/JIT cache of each runtime: `sim::jc_for(runtime)`.
  - The dev home `dev::dev_home()`.
  - `aot::scratch()` (`$X86SIM_SCRATCH`).
  - `x86sim.env` and `limits.env`.
- **Rule:** per-phone code never takes host-wide locks and never rewrites host-wide files. Per-phone code means jetsam,
  the boot's services, and anything under `services/`.
  - The `limits::Lock` and `queue.json` belong to `limits.rs`, `queue.rs` and their callers (boot gates, `queue::with`).
  - A phone reads only its own dir, state dir and scope.

### Shared helpers by job

| Job | Use | Not this |
|---|---|---|
| Process identity, /proc reads | `boot/proc.rs`: `Proc(pid)` with `.comm()`, `.argv()`, `.env()`, `.var()`, `.alive()`, `.zombie()`, `.ppid()`, `.stat()` (`Stat`: state, ppid, pgid, CPU ticks, start), `.cgroup()`, `.status()`; `proc::boot_time()`, `proc::hz()`; also `proc::is`, `proc::pidfile`. pid + start-time identity: `ProcId` (`of`, `alive`, `start_of` for the limits' i64 files, text form `pid:start`) | A new `/proc/<pid>/stat` parser, btime or `_SC_CLK_TCK` read, or a new pid+start struct |
| Spawn / kill by PID | `boot::proc::spawn_detached`, `proc::kill(pid, sig)`; `cancel::output(cmd)` (a cancellable `output()`); `devlife::run_within` / `output_within` (with a time limit); under dev/: `dev::sh` (must succeed), `dev::exit_code`, `dev::stream` (output to `say`), `dev::output` / `dev::stdout` (stdout when it succeeds) | `pkill`, pattern kills, another `run(cmd)` helper |
| A phone's cgroup / scope | `oom::unit(state_dir)` → `oom::cgroup_dir(unit)`; a process's phone scope: `oom::phone_scope(Proc::cgroup())`; the pids of a scope (recursive): `oom::cgroup_pids`; scope creation: `boot::container::scope`; freeze: `pause.rs` | A new `scope_pids` |
| Device lookup | `instance::find(key)` (folder, name in any case, or path), `instance::by_id(id)` (folder only), `instance::list()`; `sim::device_dirs(var)` / `sim::devices()`; `sim::is_device`; `instance::pick` (also suffix or UDID); `simdevice::find(arg, scan)` (simctl's `<device>`, incl. `booted`); `mksimdevice::udid(dev)` | Another `var/device-*` scan or name → dir map |
| A phone's launchd_sim | `devlife::launchd_pid(dir)` (verified against the home marker's pid, else a /proc scan); `devlife::running`; its command line's device folder: `devlife::launchd_dir` (`launchd_marker` the other way); a phone's process tree: `appstate::phone_pids` | Another `launchd_bootstrap.plist` cmdline scan |
| A device's settings | `instance::load_settings` / `save_settings` (BootSettings); `features.rs` (`features.json`; presets `apply_preset`); `jitconf.rs` (`translator.conf`); `simctl::Dev::sim_env(key)` | Reading `sim.env` by hand |
| Config and knobs | `config::get("X86SIM_…")`; inside the boot, its config's `var(k)` (the boot's knobs, `A64_*` and `X86SIM_*`, are listed in boot/mod.rs's module doc) | Parsing `x86sim.env` in Rust; a new env switch for something a command already does (e.g. `x86sim aot features preset lean`, `pool up --preset`) |
| Boot steps | `boot/mod.rs` (start/stop), `boot/prep.rs` (what is written before the container starts), `boot/jobs.rs` (launchd jobs per platform/profile), `boot/container.rs`, `boot/mtlvk.rs`, `bootwatch.rs` (stall guard); `instance::start_as` / `sim::start` from callers | Starting Darling directly |
| Jetsam | `services/jetsam.rs` (one per phone; `X86SIM_JETSAM=0` turns it off) | Host-wide logic in jetsam |
| Limits, queue | `limits.rs` (`limits()`, gates, `Lock`), `queue.rs` (`Who`, `with`, hold/release), docs/LIMITS.md | A second lock or claims file |
| Pool | `pool.rs` (`dir()`, `with_state`, `wait_home`, leases; private `wait_stopped` / `wait_gone`: extend these) | Polling pool JSON from elsewhere |
| AOT / prefetch | `aot.rs` (image, `Paths`, `Config`, `repo_root()`, `scratch()`, `bin()`), `appcache.rs` (app tier: `enqueue`, `pending`, `spawn_drainer`), `services/prefetch.rs`, `key.rs`, `discover.rs`, `placement.rs`; the hub's automatic runs wait on `share/hub/aot.rs` `busy_reason` (pool busy + appcache queue) | A second "wait until idle" check |
| simctl / app state | `simctl.rs` (`Dev`, `request`, `spawn`), `apps.rs` (install/launch, `bundle_id` of a bundle's Info.plist), `appstate.rs` (`x86sim app-state`), `devctl.rs` (ui, status bar, erase, clone), `simdevice.rs` (device-level), `openurl.rs` | Talking to host/openurl yourself |
| Dev toolchain paths | `dev::sdk_bundle()` (registered bundle), `dev::darwin_bundle()` (the one a build uses; `darwin_bundle_dir()`: it, or the error a build gives), `dev::platform_dir` / `sdks_dir` / `sdk_path(bundle, plat)` (a platform's dir, SDKs, `<P>.sdk` in it); Apple's platforms and their names (SDK, dir, clang OS, `-destination`, deployment target setting): `dev::platform` (`ALL`, `of_sdk`, `of_dir`, `of_destination`, `sim_dir`); `dev::dev_home()`, `dev::data_dir(name)`, `dev::work_dir()`, `dev::tempdir(parent, prefix)` (a dir removed when dropped), `dev::env()`, `dev::which`; `dev/shims.rs` (`toolchain()`, `real_swift[c]`, `shim_dir`, Mac-tool shims); `dev/tools.rs` (`TOOLS`, `write_wrapper[s]`, `shim_path`, `exe()`); `dev/xcrun.rs` | Hard-coded `swift-sdks/darwin.artifactbundle` or toolchain paths |
| An app's JavaScript | `dev/build/js.rs`: its lock file and package manager (`package_manager`), workspace membership, the Node and package manager it pins (`Js::of`, `node_pin`, `pm_pin`), `node_modules` (install), `node_module(dir, file)` (Node's walk-up lookup) | A `node_modules/...` path joined by hand |
| Globs | `dev/glob.rs`: `fnmatch(pat) -> Regex`, `path_matches(glob, parts)` (`**`) | A new matcher |
| Python's forms (what the ported tools wrote) | `dev/py.rs`: `repr_f64`, `fmt_g`, `repr_str`, `json` (`json.dumps`); `dev/pypath.rs`: `os.path` on strings (`join`, `normpath`, `relpath`, …) and `shlex` (`split`, `quote`); `dev/pyplist.rs` (plistlib) | Another float repr, json.dumps or string path joiner |
| Xcode's version | `dev::ship::stamp::xcode_version` (the SDK's version.plist, else XCODE_VERSION / XCODE_BUILD), `xcode_or_default`, `dt_xcode` (DTXcode) | Reading `*.xtoolsdk.version.plist` again |
| JSON / plist | `json::print`, `json::value` (outputs with a `schema` field); plist files: `mksimdevice::{read_dict, load_dict, write_xml, write_binary, xml, sorted}` (the plist crate's layout, keys sorted: device files, `plutil`); a dev tool's output as Python's plistlib lays it out: `dev::pyplist` (`V`, `V::from(&plist::Value)`, `xml`, `binary`, `write_xml`); the bplist00 encoding of a byte-exact writer (Foundation's, plistlib's): `dev::bplist`; WebInspector's wire: `rwi::bplist_*` | Ad-hoc `to_string_pretty` for a documented output; another `plist::Value::from_file(..).into_dictionary()` helper; a hand-written plist XML or bplist writer |
| Logging | `log::init(component)`, `log::component`, `log::to_file`, then `tracing` macros; `logs.rs` for a phone's live log tail | `eprintln!` debug output, a log macro of your own |
| Paths, temp files | `aot::repo_root()`, `aot::scratch()` (never /tmp), `rundir::run_dir()` (sockets, rings), `limits::state_dir()` | `env::temp_dir()`, `/tmp` |
| Files, time | `fsx.rs`: `copy_tree(src, dst, How)` (`cp -a`; `How`: follow links, Xcode's user-writable copy, names to skip), `mtime` / `mtime_secs`, `read` (text or "") / `text` (None when unreadable), `which` / `which_in` (`command -v`; `dev::which` on the dev tools' PATH), `is_exe`; `crate::now()` (Unix seconds, f64) / `now_s()` (u64), `crate::secs(SystemTime)`, `crate::hex` | Another directory copy, `fn now()`, `fn mtime`, `fn read(p) -> String` or PATH walk |
| Metal knobs | `X86SIM_METAL`, `X86SIM_METAL_RETARGET`, `_FBFETCH`, `_ERRLOG`, the device limits (`_LIMITS`, `_MAX_BUFFER_MB`, ...), `MTLVK_DEVICE` are keys in config.sh. libsimshim's switches reach the guest through sim.env (`mksimdevice.rs`, `SIMSHIM_METAL_KEYS`); other guest env is set in `mksimdevice.rs` (metalhostd job), the mtlvk helper in `boot/mtlvk.rs`, the binary path in `gpu::mtlvk_bin()`, the GPU choice in `gpu.rs`. docs/METAL.md "Gating", "GPU selection" | A new path for GPU env |

### Where the docs for a change go

| Change | Doc |
|---|---|
| A workaround or stand-in | docs/WORKAROUNDS.md row (What / Where / Coverage, with the faithful fix) |
| Behaviour vs Apple's Simulator | docs/PARITY.md |
| Metal / GPU | docs/METAL.md |
| Limits, queue, holders | docs/LIMITS.md |
| A user-facing command or option | docs/USAGE.md (agents: docs/AGENT-TOOLS.md; builds: BUILDING-APPS.md; tests: TESTING.md) |
| A `--json`, MCP or hub JSON output | docs/JSON.md + `docs/schema/<name>.json`. `X86SIM_BLESS=1 cargo test -p x86sim-core json::` rewrites them; the test fails otherwise |
| A new component or data flow | the matching docs/ARCHITECTURE.md section; protocols in docs/protocols/ |
| A config knob | key in `cli/lib/config.sh` (`_x86sim_keys` + default), a documented entry in `x86sim.env.example`, and the feature's doc. Nothing checks that these stay in sync |
| A build or submodule change | docs/LINUX-BUILD.md, docs/REPOS.md, docs/DEVELOPMENT.md |

### Before adding X, check Y

- **Process identity (pid + start) or a /proc read:** check `boot/proc.rs`.
- **"Which pids are in this phone's scope":** check `oom::cgroup_dir`, `oom::phone_scope` and `oom::cgroup_pids`.
- **"Find the device for this name/id/folder":** check `instance::find` / `by_id` / `pick`, `sim::device_dirs` and
  `simdevice::find`. Each one answers its question already.
- **A glob or wildcard:** check `dev/glob.rs` (`fnmatch`, `matches(name, pat)`, `path_matches`).
- **An SDK or toolchain path:** check `dev::darwin_bundle()` / `sdk_bundle()` and `dev/shims.rs::toolchain()`.
- **An env switch:** check whether a command or setting already does it (features presets, `limits`, `translator`,
  BootSettings, config.sh). If it is really new, make it a config.sh key and document it.
- **"Wait until the host is idle / the pool is free":** check `share/hub/aot.rs::busy_reason` and the waits
  in `pool.rs`.
- **Per-phone code that wants global state:** don't. Read the phone's own state. If something must coordinate across
  phones, it goes through `queue::with` / `limits`, called from the boot or the CLI, not from a phone service.
- **A fix in Darling, dynarmic or metal2vulkan behaviour:** make it in `external/<repo>` on its `x86sim` branch, not
  as a wrapper here. If you need a temporary workaround here, add a WORKAROUNDS.md row.
- **A guest binary:** build it with `build/mac-build-arm64-shims.sh <name>` on Linux and commit that output.
- **Running a command:** check `cancel::output` and `devlife::run_within` (and its `output_within_input`, `wait_within`) before
  writing another `run(cmd)` or a `try_wait` loop with a deadline.
- **A temp or work dir:** check `aot::scratch()`. For sockets, check `rundir::run_dir()`.
- **Reading a file as it grows (a log, a reply):** check `logs::complete_lines` (whole lines, a partial one kept) and
  `openurl::Answers` (a reply in the openurl log).

## 9. Reviewing pull requests

When you review a pull request (yours or anyone's), in this order:

1. **Apple's simulator first:** does Apple's simulator behave this way? If so, does the change match it? If not, is
   the purpose clear and worth it, and is it in `docs/PARITY.md` (section 6)?
2. **Fit:** for each new function, type, knob, module or binary, find what already does that job and its
   canonical home (section 8). Duplicates and wrong layers are findings; when salvaging, move or dedupe them.
3. **Lean (section 7):** a new dependency where a small part would do, two dependencies for one job, dead code left
   behind or added, and tests that guard nothing are findings.
4. **Security:** process kills by pattern or the wrong PID namespace, privilege, `unsafe`, parsing of untrusted input,
   paths, downloads without pins, binaries not built by the project's scripts.
5. **Test for real** with x86Sim's own tools, before and after (a phone, a build, `x86sim test`), not only CI.
6. **Docs:** workarounds in `docs/WORKAROUNDS.md`, knobs documented, the user-facing docs updated.
7. **Large or broad changes** (a new knob, module, service, committed binary or file format, a boot, jetsam or pool
   behaviour change, anything every phone or build runs) go to the maintainer before merging.
