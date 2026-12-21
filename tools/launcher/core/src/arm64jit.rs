//! `x86sim build arm64jit`: builds libarm64jit.so and a64hugecopy (linux/arm64jit) and host/arm64host (an x86_64
//! Mach-O), and installs them next to Darling's mldr (the directory of [`crate::key::translator`]), which runs
//! arm64-only Mach-Os through them. Files are replaced by rename: running processes keep the old ones.
//! Build dir: $ARM64JIT_BUILD, else <scratch>/arm64/build-arm64jit; $JOBS ninja jobs (default 6).
use crate::dev::sh;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::process::Command;

pub fn install() -> Result<()> {
    let root = crate::aot::repo_root();
    let b = std::env::var_os("ARM64JIT_BUILD").map_or_else(|| crate::aot::scratch().join("arm64/build-arm64jit"), PathBuf::from);
    std::fs::create_dir_all(&b).with_context(|| b.display().to_string())?;
    // ccache when installed (CI sets it up too): a build dir configured without it is reconfigured once to use it
    let ccache = crate::fsx::which("ccache");
    let cache = std::fs::read_to_string(b.join("CMakeCache.txt")).unwrap_or_default();
    let has_ccache = cache.lines().any(|l| l.starts_with("CMAKE_CXX_COMPILER_LAUNCHER:") && l.contains("ccache"));
    if !b.join("build.ninja").exists() || (ccache.is_some() && !has_ccache) {
        let mut c = Command::new("cmake");
        c.arg("-S").arg(root.join("linux/arm64jit")).arg("-B").arg(&b);
        c.args(["-G", "Ninja", "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_C_COMPILER=clang", "-DCMAKE_CXX_COMPILER=clang++"]);
        if let Some(cc) = &ccache {
            c.arg(format!("-DCMAKE_C_COMPILER_LAUNCHER={}", cc.display())).arg(format!("-DCMAKE_CXX_COMPILER_LAUNCHER={}", cc.display()));
        }
        let log = std::fs::File::create(b.join("cmake.log"))?;
        sh(c.stdout(log)).context("cmake (its output: cmake.log in the build dir)")?;
    }
    let jobs = std::env::var("JOBS").unwrap_or_else(|_| "6".into());
    sh(Command::new("nice").args(["ninja", "-C"]).arg(&b).arg(format!("-j{jobs}")).args(["arm64jit", "a64hugecopy"]))?;
    let darling = crate::config::get("X86SIM_DARLING_BUILD").map_or_else(|| root.join("external/darling/build"), PathBuf::from);
    sh(Command::new(root.join("host/arm64host/build.sh")).arg(&darling))?;
    let lib = crate::key::translator();
    let d = lib.parent().context("translator path")?;
    for f in [b.join("libarm64jit.so"), b.join("a64hugecopy"), root.join("host/arm64host/arm64host")] {
        let name = f.file_name().context("file name")?.to_string_lossy().into_owned();
        let tmp = d.join(format!(".{name}.new"));
        std::fs::copy(&f, &tmp).with_context(|| format!("{} -> {}", f.display(), tmp.display()))?;
        std::fs::rename(&tmp, d.join(&name)).with_context(|| format!("installing {name} in {}", d.display()))?;
    }
    println!("installed arm64host and libarm64jit.so in {}", d.display());
    Ok(())
}
