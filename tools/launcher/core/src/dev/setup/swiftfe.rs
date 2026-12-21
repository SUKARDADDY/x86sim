//! x86Sim's swift-frontend: swift.org's at SWIFT_VERSION plus x86Sim's commits on branch x86sim of x86sim/swift, so that
//! it compiles as Apple's compiler does where the two differ. That repo's workflow builds it and publishes it as a
//! release; pins.toml [swift_frontend] pins the download. It runs with the toolchain's own libraries and resource dir:
//! dev_home()/swift-frontend is a view of the toolchain with only usr/bin/swift-frontend replaced, and env() points the
//! Swift driver at it (SWIFT_DRIVER_SWIFT_FRONTEND_EXEC: the swiftc, swift build, Swift Build and SwiftPM drivers all ask
//! it for the frontend) while the toolchain on PATH is the one the view was made for.
use super::{dev_home, pins, Say};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

fn pin() -> &'static pins::Pin {
    pins::get("swift_frontend")
}

/// The release x86Sim's frontend is built for (swift-6.4.4-RELEASE)
fn pinned_release() -> String {
    format!("swift-{}-RELEASE", pin().version)
}

/// The toolchain view
pub fn view() -> PathBuf {
    dev_home().join("swift-frontend")
}

/// The release a swift-frontend --version names (swift-6.4.4-RELEASE)
fn release_of(frontend: &Path) -> Option<String> {
    let s = crate::dev::output(frontend, &["--version"])?;
    let i = s.find("(swift-")?;
    Some(s[i + 1..].split(')').next()?.to_string())
}

/// The frontend env() hands the driver for the toolchain at `root`: the view's, when it was made for that toolchain
pub fn exec_for(root: &Path) -> Option<PathBuf> {
    exec_in(&view(), root)
}

fn exec_in(v: &Path, root: &Path) -> Option<PathBuf> {
    let lib = std::fs::read_link(v.join("usr/lib")).ok()?;
    let fe = v.join("usr/bin/swift-frontend");
    (lib == root.join("usr/lib") && fe.is_file()).then_some(fe)
}

/// install() as a part of a larger setup: a failure is said, not returned (the stock frontend stays in use)
pub fn setup(say: Say) {
    if let Err(e) = install(say) {
        say(&format!("WARNING: swift-frontend: {e:#}"));
    }
}

/// Makes the view for the Swift toolchain on PATH from the pinned download. Returns 0, or 1 with the reason said (no
/// x86Sim build for this release or machine: the stock frontend stays in use)
pub fn install(say: Say) -> Result<i32> {
    let root = super::sdk::toolchain_root()?;
    let stock = root.join("usr/bin/swift-frontend");
    let rel = release_of(&stock).with_context(|| format!("{} --version", stock.display()))?;
    let want = pinned_release();
    let why = match pin().sha256() {
        _ if rel != want => format!("x86Sim's is for {want}"),
        Err(_) => format!("none for {}", pins::arch()),
        Ok(_) => String::new(),
    };
    if !why.is_empty() {
        say(&format!(
            "swift-frontend: no x86Sim build for {rel} ({why}): the toolchain's own compiler stays in use (SwiftUI previews with @State in a local type do not compile)"
        ));
        let _ = std::fs::remove_dir_all(view());
        return Ok(1);
    }
    let sum = pin().sha256()?.to_string();
    let v = view();
    if exec_for(&root).is_some() && std::fs::read_to_string(v.join("SHA256")).is_ok_and(|s| s.trim() == sum) {
        say(&format!("swift-frontend: {} ({})", version_in(&v), v.display()));
        return Ok(0);
    }
    say(&format!("== swift-frontend: {want} for {}: download {}", root.display(), pin().url()));
    let tmp = dev_home().join(".swift-frontend.tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    std::fs::create_dir_all(tmp.join("usr/bin"))?;
    std::fs::create_dir_all(&pkg)?;
    let xz = tmp.join("swift-frontend.tar.xz");
    super::download(pin(), &xz, say)?;
    let st = Command::new("tar").arg("-xJf").arg(&xz).arg("-C").arg(&pkg).status().context("tar")?;
    anyhow::ensure!(st.success(), "unpacking {} failed", xz.display());
    // the frontend finds its libraries ($ORIGIN/../lib/swift/...), resource dir and plugins from its own path
    for e in std::fs::read_dir(root.join("usr"))?.flatten() {
        if e.file_name() != "bin" {
            std::os::unix::fs::symlink(e.path(), tmp.join("usr").join(e.file_name()))?;
        }
    }
    super::sdk::install(&pkg.join("swift-frontend"), &tmp.join("usr/bin/swift-frontend"), 0o755)?;
    std::fs::copy(pkg.join("VERSION"), tmp.join("VERSION"))?;
    std::fs::write(tmp.join("SHA256"), &sum)?;
    std::fs::remove_dir_all(&pkg)?;
    std::fs::remove_file(&xz)?;
    let got = release_of(&tmp.join("usr/bin/swift-frontend"));
    anyhow::ensure!(got.as_deref() == Some(rel.as_str()), "{} does not run with {} ({got:?})", pin().url(), root.display());
    let _ = std::fs::remove_dir_all(&v);
    std::fs::rename(&tmp, &v)?;
    say(&format!("swift-frontend: {} ({})", version_in(&v), v.display()));
    Ok(0)
}

fn version_in(v: &Path) -> String {
    std::fs::read_to_string(v.join("VERSION")).unwrap_or_default().trim().to_string()
}

/// The setup page's line for it
pub fn piece() -> super::super::Piece {
    use super::super::Piece;
    match super::sdk::toolchain_root().ok().and_then(|r| exec_for(&r)) {
        Some(_) => Piece::new("swift-frontend", "Swift compiler", "ok", format!("x86Sim's swift-frontend, {} ({})", version_in(&view()), view().display()), ""),
        None => Piece::new(
            "swift-frontend",
            "Swift compiler",
            "warn",
            format!("swift.org's (a #Preview with @State in a local type does not compile); x86Sim's for {} is not set up", pinned_release()),
            "x86sim dev setup swift-frontend",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the view's frontend is used only for the toolchain the view was made for
    /// the pin is for the Swift release dev setup installs
    #[test]
    fn pin_matches_swift_version() {
        assert_eq!(pin().version, crate::dev::SWIFT_VERSION.trim());
        assert!(pin().url().contains(&format!("swift-{}-x86sim", pin().version)), "{}", pin().url());
    }

    #[test]
    fn view_matches_its_toolchain() {
        let t = std::env::temp_dir().join(format!("swiftfe-test-{}", std::process::id()));
        let (a, b, v) = (t.join("a"), t.join("b"), t.join("view"));
        for d in [a.join("usr/lib"), b.join("usr/lib"), v.join("usr/bin")] {
            std::fs::create_dir_all(d).unwrap();
        }
        assert_eq!(exec_in(&v, &a), None);
        std::os::unix::fs::symlink(a.join("usr/lib"), v.join("usr/lib")).unwrap();
        assert_eq!(exec_in(&v, &a), None, "no frontend in the view yet");
        std::fs::write(v.join("usr/bin/swift-frontend"), b"").unwrap();
        assert_eq!(exec_in(&v, &a), Some(v.join("usr/bin/swift-frontend")));
        assert_eq!(exec_in(&v, &b), None, "another toolchain");
        std::fs::remove_dir_all(&t).unwrap();
    }
}
