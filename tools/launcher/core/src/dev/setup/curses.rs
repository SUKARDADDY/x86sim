//! The narrow curses sonames a swift.org toolchain (built on RHEL / Ubuntu) links, aliased to the wide libraries on
//! systems that have only those (Arch), or that the loader cannot find (NixOS's appimage-run FHS: in /usr/lib64 but
//! not in ld.so.cache, #35). The Swift toolchain imports no wide-char symbols and no symbol versions, so the wide
//! libraries serve it. The aliases live in a private dir (never /usr/lib, which the package manager owns); env() puts
//! it on LD_LIBRARY_PATH, and they are linked into the toolchain's own RUNPATH dirs too, because Swift Build runs
//! swiftc and the linker with a scrubbed environment.
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// In the dev home, with the toolchain it serves: one under $HOME (~/.local/lib) was shared by every dev home, so a
/// test's setup rewrote the user's, and a fresh dev home's check passed on it and skipped the links (#494, #496)
pub fn compat_dir() -> PathBuf {
    super::super::dev_home().join("curses-narrow-compat")
}

const LIB_DIRS: &[&str] = &["/usr/lib", "/usr/lib64", "/usr/lib/x86_64-linux-gnu", "/lib64", "/lib", "/lib/x86_64-linux-gnu"];

fn find(name: &str) -> Option<PathBuf> {
    LIB_DIRS.iter().map(|d| Path::new(d).join(name)).find(|p| p.exists())
}

fn link(target: &Path, at: &Path) -> Result<()> {
    let _ = std::fs::remove_file(at);
    std::os::unix::fs::symlink(target, at)?;
    Ok(())
}

/// Makes the aliases, links them into the toolchain at `root` and checks that every binary and library there resolves
pub fn compat(root: &Path, say: &mut dyn FnMut(&str)) -> Result<()> {
    let dir = compat_dir();
    std::fs::create_dir_all(&dir)?;
    say(&format!("== curses compat aliases in {}", dir.display()));
    let cache = crate::dev::stdout(Command::new("ldconfig").arg("-p")).unwrap_or_default();
    let known = |n: &str| cache.lines().any(|l| l.split_whitespace().next() == Some(n));
    for stem in ["ncurses", "form", "panel", "menu", "tinfo"] {
        let narrow = format!("lib{stem}.so.6");
        let target = match find(&narrow) {
            // the host ships it: nothing to do when the loader finds it
            Some(_) if known(&narrow) => continue,
            Some(p) => p,
            None => match find(&format!("lib{stem}w.so.6")) {
                Some(p) => p,
                None => continue,
            },
        };
        link(&target, &dir.join(&narrow))?;
        say(&format!("  {narrow} -> {}", target.display()));
    }
    libxml2_alias(root, say)?;
    let aliases: Vec<_> = std::fs::read_dir(&dir)?.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().contains(".so"))).collect();
    for a in &aliases {
        link_into(root, a)?;
    }
    say(&format!("== curses compat: checking {}", root.display()));
    let ld_path = ld_path(&dir);
    let all = files(root);
    let mut missing = std::collections::BTreeSet::new();
    for f in &all {
        let Ok(o) = Command::new("ldd").arg("-r").arg(f).env("LD_LIBRARY_PATH", &ld_path).stderr(Stdio::null()).output() else { continue };
        for l in String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.contains("not found")) {
            missing.insert(l.split_whitespace().next().unwrap_or("").to_string());
        }
    }
    // not the host's to give: the toolchain's own libraries (lib/swift/host/compiler/lib_InternalSwiftScan.so names
    // libswiftCore.so on a RUNPATH that misses lib/swift/linux; only the compiler loads it, with libswiftCore loaded),
    // and lldb's libpython3.x (`x86sim dev setup lldb` gives it a private one)
    let shipped: std::collections::BTreeSet<_> = all.iter().filter_map(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
    missing.retain(|n| !shipped.contains(n));
    if let Some(py) = missing.iter().find(|n| n.starts_with("libpython3")).cloned() {
        missing.remove(&py);
        say(&format!("  lldb needs {py}: x86sim dev setup lldb"));
    }
    anyhow::ensure!(missing.is_empty(), "still unresolved (no wide twin on this host): {}; the system packages: {}", missing.into_iter().collect::<Vec<_>>().join(", "), crate::dev::status::packages_command());
    say("  all sonames resolve");
    Ok(())
}

/// LD_LIBRARY_PATH with DIR first
fn ld_path(dir: &Path) -> String {
    match std::env::var("LD_LIBRARY_PATH") {
        Ok(o) if !o.is_empty() => format!("{}:{o}", dir.display()),
        _ => dir.display().to_string(),
    }
}

/// ALIAS (in compat_dir()) into the toolchain's RUNPATH dirs, as what it points to (a stand-in built here: itself)
fn link_into(root: &Path, alias: &Path) -> Result<()> {
    let target = std::fs::read_link(alias).unwrap_or_else(|_| alias.to_path_buf());
    for sub in ["usr/lib", "usr/lib/swift/linux"] {
        let d = root.join(sub);
        if d.is_dir() {
            link(&target, &d.join(alias.file_name().unwrap()))?;
        }
    }
    Ok(())
}

/// libxml2.so.2 for a host whose libxml2 is 2.14 or newer (Arch: libxml2.so.16 only). The toolchain's FoundationXML,
/// ld.lld and others ask for libxml2.so.2's symbol versions (LIBXML2_2.4.30, ...), which 2.14 dropped: aliased to
/// libxml2.so.16 as is, every process that loads it printed "libxml2.so.2: no version information available" (dozens
/// per `swift build`). So the alias is a stand-in built with the toolchain's clang: soname libxml2.so.2, the versions
/// the toolchain asks for (no symbols of its own), and libxml2.so.16 as its dependency, where the loader then finds
/// every symbol (an unversioned library serves a versioned lookup). The plain link stays when it can't be built. Nothing to do
/// when the host has libxml2.so.2 (Arch's libxml2-legacy).
pub fn libxml2_alias(root: &Path, say: &mut dyn FnMut(&str)) -> Result<()> {
    let (Some(real), None) = (find("libxml2.so.16"), find("libxml2.so.2")) else { return Ok(()) };
    let at = compat_dir().join("libxml2.so.2");
    let mut versions = std::collections::BTreeSet::new();
    for f in files(root) {
        versions.extend(needed_versions(&f, "libxml2.so.2"));
    }
    std::fs::create_dir_all(compat_dir())?;
    // ld.lld needs libxml2.so.2 itself: on a first setup the plain link serves it while it links the stand-in
    if !at.exists() {
        link(&real, &at)?;
        link_into(root, &at)?;
    }
    let tmp = compat_dir().join(".libxml2.so.2.tmp");
    let map = compat_dir().join(".libxml2.map");
    std::fs::write(&map, versions.iter().map(|v| format!("{v} {{ }};\n")).collect::<String>())?;
    let built = Command::new(root.join("usr/bin/clang"))
        .args(["-shared", "-nostdlib", "-fuse-ld=lld", "-x", "c", "/dev/null", "-x", "none", "-o"])
        .arg(&tmp)
        .args(["-Wl,-soname,libxml2.so.2", "-Wl,--no-as-needed"])
        .arg(format!("-Wl,--version-script={}", map.display()))
        .arg(&real)
        // (the curses aliases: on a first setup they are not in the toolchain's RUNPATH dirs yet)
        .env("LD_LIBRARY_PATH", ld_path(&compat_dir()))
        .stdin(Stdio::null())
        .output();
    let _ = std::fs::remove_file(&map);
    match built {
        Ok(o) if o.status.success() && !versions.is_empty() => {
            std::fs::rename(&tmp, &at)?;
            say(&format!("  libxml2.so.2: a stand-in with {} versions over {}", versions.len(), real.display()));
        }
        r => {
            let _ = std::fs::remove_file(&tmp);
            let why = match r {
                Ok(o) => String::from_utf8_lossy(&o.stderr).lines().filter(|l| !l.contains("no version information")).last().unwrap_or("no versions to define").to_string(),
                Err(e) => e.to_string(),
            };
            say(&format!("  libxml2.so.2 -> {} kept (no stand-in: {why}; Swift's tools will warn \"no version information available\")", real.display()));
        }
    }
    link_into(root, &at)
}

/// Whether the libxml2.so.2 alias is the plain link an older x86Sim made (Swift's tools warn on every start)
pub fn libxml2_alias_stale() -> bool {
    std::fs::symlink_metadata(compat_dir().join("libxml2.so.2")).is_ok_and(|m| m.file_type().is_symlink())
}

/// The symbol versions the ELF file F needs from the library named SONAME (its .gnu.version_r); none when F is no
/// 64-bit little-endian ELF. Reads only the headers and the two sections.
pub fn needed_versions(f: &Path, soname: &str) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(f) else { return vec![] };
    let mut read = |off: u64, len: usize| -> Option<Vec<u8>> {
        let mut b = vec![0u8; len];
        file.seek(SeekFrom::Start(off)).ok()?;
        file.read_exact(&mut b).ok()?;
        Some(b)
    };
    let u16_ = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let u32_ = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
    let u64_ = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let Some(eh) = read(0, 64) else { return vec![] };
    if eh[..4] != *b"\x7fELF" || eh[4] != 2 || eh[5] != 1 {
        return vec![];
    }
    let (shoff, shentsize, shnum) = (u64_(&eh, 0x28), u16_(&eh, 0x3a), u16_(&eh, 0x3c));
    if shentsize < 64 || shnum == 0 || shnum > 4096 {
        return vec![];
    }
    let Some(sh) = read(shoff, shentsize * shnum) else { return vec![] };
    let sect = |i: usize| (u32_(&sh, i * shentsize + 4), u64_(&sh, i * shentsize + 0x18), u64_(&sh, i * shentsize + 0x20) as usize, u32_(&sh, i * shentsize + 0x28));
    // SHT_GNU_verneed
    let Some((_, off, size, link)) = (0..shnum).map(sect).find(|s| s.0 == 0x6fff_fffe) else { return vec![] };
    let (_, stroff, strsize, _) = if link < shnum { sect(link) } else { return vec![] };
    if size > 1 << 20 || strsize > 64 << 20 {
        return vec![];
    }
    let (Some(vn), Some(st)) = (read(off, size), read(stroff, strsize)) else { return vec![] };
    let name = |o: usize| st.get(o..).and_then(|s| s.split(|&c| c == 0).next()).map(|s| String::from_utf8_lossy(s).into_owned()).unwrap_or_default();
    let mut out = vec![];
    let mut at = 0usize;
    // Elf64_Verneed {vn_version u16, vn_cnt u16, vn_file u32, vn_aux u32, vn_next u32}, Elf64_Vernaux {vna_hash u32,
    // vna_flags u16, vna_other u16, vna_name u32, vna_next u32}
    for _ in 0..1024 {
        if at + 16 > vn.len() {
            break;
        }
        let (cnt, file, aux, next) = (u16_(&vn, at + 2), u32_(&vn, at + 4), u32_(&vn, at + 8), u32_(&vn, at + 12));
        if name(file) == soname {
            let mut a = at + aux;
            for _ in 0..cnt {
                if a + 16 > vn.len() {
                    break;
                }
                out.push(name(u32_(&vn, a + 8)));
                match u32_(&vn, a + 12) {
                    0 => break,
                    n => a += n,
                }
            }
        }
        match next {
            0 => break,
            n => at += n,
        }
    }
    out
}

/// The toolchain's executables (in a bin/ dir) and shared libraries
fn files(root: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let mut v = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let (p, Ok(t)) = (e.path(), e.file_type()) else { continue };
            if t.is_dir() {
                stack.push(p);
            } else if t.is_file() {
                let name = e.file_name().to_string_lossy().into_owned();
                let exe = d.file_name().is_some_and(|n| n == "bin") && e.metadata().is_ok_and(|m| m.permissions().mode() & 0o100 != 0);
                if exe || name.contains(".so") {
                    v.push(p);
                }
            }
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::needed_versions;
    use std::path::Path;

    #[test]
    fn needed_versions_reads_verneed() {
        // this test binary needs glibc's versions from libc.so.6, and nothing from a library it doesn't load
        let me = std::env::current_exe().unwrap();
        let v = needed_versions(&me, "libc.so.6");
        assert!(v.iter().any(|x| x.starts_with("GLIBC_2.")), "{v:?}");
        assert!(needed_versions(&me, "libxml2.so.2").is_empty());
        // not ELF, or no file
        assert!(needed_versions(Path::new(file!()), "libc.so.6").is_empty());
        assert!(needed_versions(Path::new("/nonexistent"), "libc.so.6").is_empty());
    }
}
