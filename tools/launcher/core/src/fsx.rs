//! Small file helpers every module shares: a tree copied, a file's mtime, a text file read, a program on PATH
use anyhow::{Context, Result};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How [`copy_tree`] copies
#[derive(Default, Clone, Copy)]
pub struct How<'a> {
    /// a symbolic link is copied as what it points at (default: as a link)
    pub follow: bool,
    /// Xcode's copy: files made user-writable, folders user-rwx and not given their source's times
    pub writable: bool,
    /// names left out, at any depth
    pub skip: &'a [&'a str],
    /// files hard-linked to their source where the filesystem allows (one inode: no copy, nothing changed on it),
    /// copied otherwise
    pub hard_link: bool,
}

/// `src` (a file, link or folder) copied to `dst` as `cp -a` does: modes and times kept, a folder merged into one
/// already there, a file or link there replaced, `dst`'s parent made. The number of files copied (not links or folders).
pub fn copy_tree(src: &Path, dst: &Path, how: How) -> Result<u64> {
    if let Some(p) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(p).with_context(|| p.display().to_string())?;
    }
    copy_in(src, dst, how)
}

fn copy_in(src: &Path, dst: &Path, how: How) -> Result<u64> {
    let at = || format!("copying {} to {}", src.display(), dst.display());
    let mut m = std::fs::symlink_metadata(src).with_context(at)?;
    if m.is_symlink() {
        if !how.follow {
            let _ = std::fs::remove_file(dst);
            std::os::unix::fs::symlink(std::fs::read_link(src).with_context(at)?, dst).with_context(at)?;
            return Ok(0);
        }
        m = std::fs::metadata(src).with_context(at)?;
    }
    let mut n = 0;
    if m.is_dir() {
        std::fs::create_dir_all(dst).with_context(at)?;
        for e in std::fs::read_dir(src).with_context(at)? {
            let e = e.with_context(at)?;
            if !how.skip.iter().any(|s| e.file_name() == *s) {
                n += copy_in(&e.path(), &dst.join(e.file_name()), how)?;
            }
        }
    } else if m.is_file() {
        // (a read-only copy, CocoaPods' 0444 sources, is replaced)
        let _ = std::fs::remove_file(dst);
        if how.hard_link && std::fs::hard_link(src, dst).is_ok() {
            return Ok(1);
        }
        std::fs::copy(src, dst).with_context(at)?;
        n = 1;
    } else {
        anyhow::bail!("{}: not a file, folder or link", src.display());
    }
    if !(how.writable && m.is_dir()) {
        let times = std::fs::FileTimes::new().set_accessed(m.accessed()?).set_modified(m.modified()?);
        std::fs::File::open(dst).and_then(|f| f.set_times(times)).with_context(at)?;
    }
    let w = match (how.writable, m.is_dir()) {
        (false, _) => 0,
        (true, true) => 0o700,
        (true, false) => 0o200,
    };
    std::fs::set_permissions(dst, std::fs::Permissions::from_mode(m.permissions().mode() | w)).with_context(at)?;
    Ok(n)
}

/// When the file was last changed, None when it is missing
pub fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// [`mtime`] in seconds since the Unix epoch
pub fn mtime_secs(p: &Path) -> Option<f64> {
    mtime(p).map(crate::secs)
}

/// A file as text (bad UTF-8 replaced), None when it can't be read
pub fn text(p: impl AsRef<Path>) -> Option<String> {
    std::fs::read(p).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// [`text`], "" when the file can't be read
pub fn read(p: impl AsRef<Path>) -> String {
    text(p).unwrap_or_default()
}

/// Reads a small virtual or status file (procfs, cgroupfs) with a 4 KiB initial buffer so zero-`st_size`
/// files do not trigger `std::fs::read`'s 32 -> 64 -> 128 -> ... doubling read loop.
pub(crate) fn read_small(p: impl AsRef<Path>) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(p).ok()?;
    let mut buf = Vec::with_capacity(4096);
    f.read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// [`read_small`] decoded as UTF-8, None when unreadable or invalid UTF-8
pub(crate) fn read_small_text(p: impl AsRef<Path>) -> Option<String> {
    String::from_utf8(read_small(p)?).ok()
}

/// An executable file (or a link to one)
pub fn is_exe(p: &Path) -> bool {
    p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The program `name` in the folders of `path` (a PATH value), as `command -v` finds it. A name with a slash is taken
/// as it is.
pub fn which_in(path: &std::ffi::OsStr, name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return is_exe(Path::new(name)).then(|| PathBuf::from(name));
    }
    std::env::split_paths(path).map(|d| d.join(name)).find(|p| is_exe(p))
}

/// [`which_in`] this process's PATH (`dev::which`: the dev tools' PATH)
pub fn which(name: &str) -> Option<PathBuf> {
    which_in(&std::env::var_os("PATH").unwrap_or_default(), name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_tree_keeps_links_modes_and_times_and_merges() {
        let t = crate::dev::tempdir(&crate::aot::scratch(), "fsx-test").unwrap();
        let (src, dst) = (t.0.join("src"), t.0.join("out/dst"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/f"), "x").unwrap();
        std::fs::set_permissions(src.join("sub/f"), std::fs::Permissions::from_mode(0o444)).unwrap();
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::open(src.join("sub/f")).unwrap().set_modified(old).unwrap();
        std::os::unix::fs::symlink("sub/f", src.join("l")).unwrap();
        std::fs::create_dir_all(dst.join("sub")).unwrap();
        std::fs::write(dst.join("keep"), "").unwrap();
        // twice: the read-only copy is replaced
        for _ in 0..2 {
            assert_eq!(copy_tree(&src, &dst, How::default()).unwrap(), 1);
        }
        assert_eq!(std::fs::read_link(dst.join("l")).unwrap(), Path::new("sub/f"));
        assert_eq!(std::fs::metadata(dst.join("sub/f")).unwrap().permissions().mode() & 0o777, 0o444);
        assert_eq!(mtime(&dst.join("sub/f")), Some(old));
        assert!(dst.join("keep").exists());
        let w = t.0.join("w");
        assert_eq!(copy_tree(&src, &w, How { follow: true, writable: true, skip: &["sub"], ..Default::default() }).unwrap(), 1);
        assert!(!w.join("sub").exists() && !w.join("l").is_symlink());
        assert_eq!(std::fs::metadata(w.join("l")).unwrap().permissions().mode() & 0o777, 0o644);
        // hard links: the source's own inode, its mode untouched
        use std::os::unix::fs::MetadataExt;
        let h = t.0.join("h");
        assert_eq!(copy_tree(&src, &h, How { hard_link: true, ..Default::default() }).unwrap(), 1);
        let (a, b) = (std::fs::metadata(src.join("sub/f")).unwrap(), std::fs::metadata(h.join("sub/f")).unwrap());
        assert_eq!((a.ino(), a.mode()), (b.ino(), b.mode()));
    }

    #[test]
    fn read_small_reads_virtual_and_regular_files() {
        let stat = read_small_text("/proc/self/stat").unwrap();
        assert!(stat.starts_with(&format!("{} ", std::process::id())));
        let t = crate::dev::tempdir(&crate::aot::scratch(), "fsx-read-small").unwrap();
        let big = "a".repeat(8192);
        std::fs::write(t.0.join("big"), &big).unwrap();
        assert_eq!(read_small_text(t.0.join("big")).as_deref(), Some(big.as_str()));
        assert_eq!(read_small(t.0.join("missing")), None);
    }
}
