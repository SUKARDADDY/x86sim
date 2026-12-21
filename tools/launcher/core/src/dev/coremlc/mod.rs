//! coremlc for Swift Build (`x86sim tool coremlc`; CoreML.xcspec runs it for every .mlmodel / .mlpackage of a target):
//!
//! - `compile MODEL OUTDIR/ [options]`: OUTDIR/<name>.mlmodelc. The compiled format is Core ML's internal one, so it
//!   is not re-implemented: Core ML's own compiler, the one in the simulator runtime's CoreML.framework (the same code
//!   Xcode's coremlc links statically; CoreML 3600.25.2 in iOS 27.2, 3600.25.1 in Xcode 27.2), compiles the model.
//!   host/coremlc is a small arm64 program calling +[MLCompiler compileModelAtURL:toURL:options:error:]; it runs
//!   through tests/arm64/run.sh (mldr -> arm64host -> libarm64jit, dyld_sim and the runtime's shared cache) in a
//!   Darling prefix of its own, without a booted device, one at a time, and the container is stopped afterwards.
//!   Every file it writes is byte for byte what Xcode 27.2's coremlc writes (coremldata.bin is itself not
//!   deterministic on a Mac: two runs give two layouts of its metadata; ours is one of them). metadata.json (Xcode's
//!   model viewer reads it, Core ML does not) is coremlc's own: written here with Apple's values and formatting, in a
//!   fixed key order (coremlc's is NSDictionary's hash layout). The partial Info.plist is Apple's.
//! - `generate MODEL OUTDIR [--dry-run yes] --language Swift|Objective-C [--swift-version V] [--public-access]
//!   [--globalmodule]`: the model's classes, text for text as Xcode 27.2's (swift.rs, objc.rs), from the model's
//!   specification (spec.rs). Unlike Apple's, generate does not validate the model: compile, which runs Core ML's
//!   validator, fails on a bad one in the same build.
//! - `version`: Xcode 27.2's coremlc version.
//!
//! Messages are Apple's ("coremlc: warning: ...", "coremlc: error: ..."), which CoreML.xcspec's output parser reads.
mod metadata;
mod names;
mod objc;
mod spec;
mod swift;
mod tables;

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

const USAGE: &str = "coremlc: error: usage: coremlc <command> <inputdocument> <outputpath> [options ...]\n";
/// `coremlc version` of Xcode 27.2
const VERSION: &str = "3600.25.1";
const PARTIAL_PLIST: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>LSBundleContainsCoreMLmlmodelc</key>\n\t<true/>\n</dict>\n</plist>\n";

#[derive(Default, Debug)]
struct Opts {
    command: String,
    input: PathBuf,
    output: PathBuf,
    deployment_target: Option<String>,
    platform: Option<String>,
    partial_plist: Option<PathBuf>,
    container: Option<String>,
    language: Option<String>,
    swift_version: Option<String>,
    public: bool,
    global: bool,
    dry_run: bool,
    encrypt: bool,
}

fn parse(argv: &[String]) -> std::result::Result<Opts, String> {
    let mut o = Opts::default();
    let mut pos = vec![];
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        let mut val = || {
            i += 1;
            argv.get(i).cloned()
        };
        match a {
            "--deployment-target" => o.deployment_target = val(),
            "--platform" => o.platform = val(),
            "--sdkroot" => drop(val()),
            "--output-partial-info-plist" => o.partial_plist = val().map(PathBuf::from),
            "--container" => o.container = val(),
            "--language" => o.language = val(),
            "--swift-version" => o.swift_version = val(),
            "--dry-run" => o.dry_run = val().is_some_and(|v| v == "yes"),
            "--encrypt" => {
                o.encrypt = true;
                drop(val());
            }
            "--public-access" => o.public = true,
            "--globalmodule" => o.global = true,
            _ if a.starts_with("--") => {}
            _ => pos.push(a.to_string()),
        }
        i += 1;
    }
    let mut p = pos.into_iter();
    o.command = p.next().unwrap_or_default();
    if o.command == "version" {
        return Ok(o);
    }
    match (p.next(), p.next()) {
        (Some(i), Some(out)) => {
            o.input = i.into();
            o.output = out.into();
        }
        _ => return Err(String::new()),
    }
    if !["compile", "generate"].contains(&o.command.as_str()) {
        return Err(format!("coremlc: error: unexpected command name {}\n", o.command));
    }
    Ok(o)
}

/// A path as a file URL ("file:///a%20b/c.mlmodel")
fn file_url(p: &Path) -> String {
    let mut s = String::from("file://");
    for b in p.to_string_lossy().bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

fn absolute(p: &Path) -> PathBuf {
    super::pypath::abspath(&p.to_string_lossy()).into()
}

/// The model's name: its file name without .mlmodel / .mlpackage
fn stem(input: &Path) -> String {
    let n = input.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let n = n.trim_end_matches('/');
    n.rsplit_once('.').map(|(a, _)| a.to_string()).unwrap_or_else(|| n.to_string())
}

/// coremlc's warnings about --platform / --deployment-target
fn target_warnings(o: &Opts, m: Option<&spec::Model>) -> Vec<String> {
    let cmd = &o.command;
    match (&o.platform, &o.deployment_target) {
        (Some(p), Some(dt)) => {
            if let Some(req) = m.and_then(|m| names::required(m, p)) {
                if names::version_less(dt, req) {
                    return vec![format!("coremlc: warning: {cmd} command This model is not supported on specified deployment target of {p} {dt}. It requires {req} or greater")];
                }
            }
            vec![]
        }
        (None, None) => vec![],
        _ => vec![format!("coremlc: warning: {cmd} command both --platform AND --deployment-target must be provided")],
    }
}

fn generate(o: &Opts, m: &spec::Model) -> Result<i32> {
    let name = stem(&o.input);
    let class = names::ident(&name);
    let lang = o.language.as_deref().unwrap_or("Objective-C");
    let files: Vec<(PathBuf, String)> = match lang {
        "Swift" => {
            let v = o.swift_version.as_deref().unwrap_or("5");
            let swift6 = v.split('.').next().and_then(|x| x.parse::<u32>().ok()).is_some_and(|x| x >= 6);
            let opts = swift::Opts { swift6, public: o.public, global: o.global };
            vec![(o.output.join(format!("{name}.swift")), if o.dry_run { String::new() } else { swift::generate(m, &class, &name, &opts) })]
        }
        "Objective-C" => {
            let (h, mm) = if o.dry_run { Default::default() } else { objc::generate(m, &class) };
            vec![(o.output.join(format!("{class}.h")), h), (o.output.join(format!("{class}.m")), mm)]
        }
        l => {
            eprintln!("coremlc: error: unsupported language {l}");
            return Ok(1);
        }
    };
    for (p, text) in &files {
        if o.dry_run {
            println!("{}", p.display());
        } else if std::fs::write(p, text).is_err() {
            eprintln!("coremlc: error: unable to open output file: {}", p.display());
            return Ok(1);
        }
    }
    Ok(0)
}

/// How long one model's compile may take (DeTeXt's 15 MB model: about 2 s)
const LIMIT: std::time::Duration = std::time::Duration::from_secs(600);

/// What the guest compiler said
struct Compiled {
    files: Vec<String>,
    warnings: Vec<String>,
    error: Option<String>,
}

/// The iOS runtime whose CoreML compiles models: the newest installed iOS one (a release build over a seed's)
fn runtime() -> Result<PathBuf> {
    let root = crate::aot::repo_root();
    let mut hits: Vec<PathBuf> = std::fs::read_dir(root.join("runtimes"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("RuntimeRoot"))
        .filter(|p| p.join("System/Library/Frameworks/CoreML.framework").is_dir())
        .filter(|p| p.parent().and_then(|d| d.file_name()).is_some_and(|n| n.to_string_lossy().starts_with("ios-")))
        .collect();
    static REL: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| regex_lite::Regex::new(r"-\d+[A-Z]\d+-").unwrap());
    let ver = |p: &PathBuf| -> Vec<u64> {
        let n = p.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        n.split('-').nth(1).unwrap_or("").split('.').map(|x| x.parse().unwrap_or(0)).collect()
    };
    hits.sort_by_key(|p| (std::cmp::Reverse(ver(p)), !REL.is_match(&p.to_string_lossy()), p.clone()));
    hits.into_iter().next().context("compiling a Core ML model needs an iOS simulator runtime: x86sim runtime fetch")
}

/// Darling's view of a Linux path
fn sysroot(p: &Path) -> String {
    format!("/Volumes/SystemRoot{}", p.display())
}

fn guest_compile(input: &Path, outdir: &Path, o: &Opts) -> Result<Compiled> {
    use std::os::fd::AsRawFd;
    let root = crate::aot::repo_root();
    let guest = root.join("host/coremlc/arm64/coremlc");
    if !guest.is_file() {
        bail!("{} is missing", guest.display());
    }
    let rt = runtime()?;
    let scratch = crate::aot::scratch();
    // inside a user namespace (swbuild's, for /usr/bin/what) Darling's setuid launcher cannot work: Darling makes a
    // namespace of its own there (DARLING_ROOTLESS), in a prefix of its own
    let rootless = super::macos::in_user_namespace();
    let prefix = scratch.join(if rootless { "coremlc-prefix-rootless" } else { "coremlc-prefix" });
    std::fs::create_dir_all(&scratch)?;
    // one compiler at a time in the prefix: two `darling shell`s starting one container race
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(prefix.with_extension("lock"))?;
    while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            bail!("locking the coremlc prefix: {}", std::io::Error::last_os_error());
        }
    }
    let arg = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".into());
    let mut cmd = std::process::Command::new("nice");
    if rootless {
        cmd.env("DARLING_ROOTLESS", "1");
    }
    // output to files, not pipes: nothing the guest leaves running (Darling's server) can hold a caller's pipe (the
    // build's output) open. Its own process group, killed past the time limit
    let log = |n: &str| -> Result<(PathBuf, std::fs::File)> {
        let p = scratch.join(format!("coremlc-{}.{n}", std::process::id()));
        Ok((p.clone(), std::fs::File::create(&p)?))
    };
    let ((out_p, out_f), (err_p, err_f)) = (log("out")?, log("err")?);
    cmd.args(["-n", "10"])
        .arg(root.join("tests/arm64/run.sh"))
        .arg(&guest)
        .args([sysroot(input), sysroot(outdir), arg(&o.platform), arg(&o.deployment_target), arg(&o.container)])
        .current_dir(&root)
        .env("X86SIM_ROOT", &root)
        .env("A64_DPREFIX", &prefix)
        .env("A64_RUNTIME", &rt)
        .env("TIMEOUT", LIMIT.as_secs().to_string())
        .stdin(std::process::Stdio::null())
        .stdout(out_f)
        .stderr(err_f);
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("running Core ML's compiler")?;
    drop(cmd);
    let end = std::time::Instant::now() + LIMIT + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if std::time::Instant::now() > end {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let read = |p: &Path| {
        let s = std::fs::read(p).unwrap_or_default();
        let _ = std::fs::remove_file(p);
        s
    };
    let out = (read(&out_p), read(&err_p));
    // the container stays up after its last process: stop it (by its prefix: `darling shutdown`)
    let mut stop = std::process::Command::new(super::macos::darling());
    if rootless {
        stop.env("DARLING_ROOTLESS", "1");
    }
    let _ = stop.arg("shutdown").env("DPREFIX", &prefix).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    drop(lock);
    let text = String::from_utf8_lossy(&out.0);
    let mut c = Compiled { files: vec![], warnings: vec![], error: None };
    for l in text.lines() {
        if let Some(f) = l.strip_prefix("file ") {
            c.files.push(f.to_string());
        } else if let Some(w) = l.strip_prefix("warning ") {
            c.warnings.push(w.to_string());
        } else if let Some(e) = l.strip_prefix("error ") {
            c.error = Some(e.to_string());
        }
    }
    let Some(status) = status else {
        c.error = Some(format!("Core ML's compiler did not finish in {} s", LIMIT.as_secs()));
        return Ok(c);
    };
    if c.error.is_none() && !status.success() {
        let err = String::from_utf8_lossy(&out.1);
        let tail: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
        c.error = Some(format!("Core ML's compiler did not finish ({status}): {}", tail[tail.len().saturating_sub(5)..].join(" / ")));
    }
    Ok(c)
}

fn compile(o: &Opts, m: &spec::Model) -> Result<i32> {
    if o.encrypt {
        eprintln!("coremlc: error: compiler error: encrypting a model needs Apple's key service, which x86Sim does not have");
        return Ok(1);
    }
    let input = absolute(&o.input);
    let outdir = absolute(&o.output);
    let name = stem(&o.input);
    let dest = outdir.join(format!("{name}.mlmodelc"));
    std::fs::create_dir_all(&outdir)?;
    if dest.exists() {
        std::fs::remove_dir_all(&dest).with_context(|| format!("removing {}", dest.display()))?;
    }
    let c = guest_compile(&input, &outdir, o)?;
    for w in &c.warnings {
        eprintln!("coremlc: warning: {} command {w}", o.command);
    }
    if let Some(e) = c.error {
        eprintln!("coremlc: error: compiler error: {e}");
        return Ok(1);
    }
    let guest_dest = sysroot(&dest);
    for f in &c.files {
        let rel = f.strip_prefix(&guest_dest).map(|r| r.trim_start_matches('/')).unwrap_or(f);
        println!("{}", o.output.join(format!("{name}.mlmodelc")).join(rel).display());
    }
    std::fs::write(dest.join("metadata.json"), metadata::json(m, &name))?;
    if let Some(p) = &o.partial_plist {
        std::fs::write(p, PARTIAL_PLIST).with_context(|| format!("writing {}", p.display()))?;
    }
    Ok(0)
}

pub fn main(argv: &[String]) -> Result<i32> {
    let o = match parse(argv) {
        Ok(o) => o,
        Err(e) => {
            eprint!("{e}{USAGE}\n");
            return Ok(1);
        }
    };
    if o.command == "version" {
        println!("{VERSION}");
        return Ok(0);
    }
    if !o.input.exists() {
        eprintln!("coremlc: error: Model does not exist at {}", file_url(&absolute(&o.input)));
        return Ok(1);
    }
    let m = match spec::load(&o.input) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("coremlc: error: unable to read document: {}\ndetail: {e:#}", o.input.display());
            return Ok(1);
        }
    };
    for w in target_warnings(&o, Some(&m)) {
        eprintln!("{w}");
    }
    match o.command.as_str() {
        "compile" => compile(&o, &m),
        _ => generate(&o, &m),
    }
}

pub fn run(args: Vec<std::ffi::OsString>) -> Result<i32> {
    main(&super::tools::strings(args))
}

#[cfg(test)]
mod tests;
