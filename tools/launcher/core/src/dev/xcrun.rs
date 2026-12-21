//! xcrun on Linux: SDK paths and versions from the Darwin SDK bundle, Xcode's tools mapped to the toolchain's (clang
//! with an Apple target, LLVM's binutils, the SDK's ld64.lld), `simctl list` from x86Sim's devices, `xcresulttool`
//! Apple's own (x86sim xcresulttool). What it answers depends on whose PATH dir it is found in, as the fork's xcruns
//! did (the tests below list each one's answers):
//!
//! - `xcrun` (x86Sim's bin dir, the flutter and rust shim dirs): users, CI, Swift Build script phases, Flutter,
//!   xcbuild, CocoaPods and cargo. simctl lists the devices (fastlane scan picks its destination there), boot /
//!   shutdown answer done; $SDKROOT picks the SDK; --find / tools go to the flutter shims, then llvm-NAME, then NAME;
//!   clang gets the SDK's -target and -isysroot; codesign does nothing (xtool signs the app).
//! - `xcrun@carthage`: Carthage. xcodebuild is the stand-in, swift / dwarfdump / rm the system's, `simctl list` one
//!   simulator per simulator SDK (Carthage wants a UUID per platform); everything else as xcrun@dotnet.
//! - `xcrun@dotnet`: the .NET iOS SDK's MSBuild tasks. actool / ibtool (xml1 answers made from their text), clang with
//!   a -target from -arch and -m<os>-version-min and the SDK's ld64.lld, LLVM's binutils, codesign and derq (core
//!   dev::build::dotnet), `simctl list runtimes`; anything else is refused (exit 72).
//! - `xcrun@build`: x86Sim's own build (build/linux-bin/xcrun): the checkout's sdks/, build/linux-swiftc.sh and
//!   build/linux-metal.sh, clang without pointer authentication for arm64.
use super::{platform_dir, sdk_path, tools};
use anyhow::{Context, Result};
use indexmap::IndexMap;
use serde::Serialize;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use crate::dev::tools::strings;

/// What a call comes to
#[derive(Debug, PartialEq)]
enum Do {
    /// a line on stdout, then this status
    Out(String, i32),
    /// a line on stderr, then this status
    Err(String, i32),
    Status(i32),
    Exec(PathBuf, Vec<String>),
    /// run it; its text answer as an xml1 plist
    Xml1(PathBuf, Vec<String>),
    /// a tool of this process
    Tool(&'static str, Vec<String>),
    /// `simctl list` of x86Sim's devices (and boot / shutdown)
    Simctl(Vec<String>),
    /// Carthage's `simctl list`: one simulator per simulator SDK
    SdkSimulators,
}

/// What a call looks up
trait Look {
    /// a tool of the flutter shims (strip, install_name_tool, clang-darwin.d/clang, ...)
    fn shim(&self, name: &str) -> Option<PathBuf>;
    /// `command -v`
    fn which(&self, name: &str) -> Option<PathBuf>;
    /// an SDK's version (its SDKSettings.json or .plist)
    fn version(&self, settings: &Path) -> Option<String>;
    fn env(&self, k: &str) -> Option<String>;
    /// the Darwin SDK bundle (dev::darwin_bundle())
    fn bundle(&self) -> PathBuf;
}

struct Host;

impl Look for Host {
    fn shim(&self, name: &str) -> Option<PathBuf> {
        let (dir, file) = name.rsplit_once('/').map_or(("flutter".to_string(), name), |(d, f)| (format!("flutter/{d}"), f));
        tools::shim_path(&dir, file)
    }
    fn which(&self, name: &str) -> Option<PathBuf> {
        crate::fsx::which(name)
    }
    fn version(&self, f: &Path) -> Option<String> {
        if f.extension().is_some_and(|e| e == "json") {
            let v: serde_json::Value = serde_json::from_slice(&std::fs::read(f).ok()?).ok()?;
            return v["Version"].as_str().map(String::from);
        }
        plist::from_file::<_, plist::Dictionary>(f).ok()?.get("Version")?.as_string().map(String::from)
    }
    fn env(&self, k: &str) -> Option<String> {
        std::env::var(k).ok().filter(|v| !v.is_empty())
    }
    fn bundle(&self) -> PathBuf {
        super::darwin_bundle()
    }
}


/// xcrun's options as `--NAME`, a find last (`--find TOOL`): Apple's xcrun takes `-find`, `-show-sdk-path`, ... too, and
/// its find names the tool where the tool goes (React Native's ios-configure-glog.sh runs `xcrun -find -sdk iphoneos
/// cc`); the tool's own arguments stay as they are
fn long_options(args: Vec<String>) -> Vec<String> {
    const LONG: &[&str] = &["sdk", "toolchain", "run", "log", "verbose", "no-cache", "kill-cache", "version", "show-sdk-path", "show-sdk-version",
        "show-sdk-build-version", "show-sdk-platform-path", "show-sdk-platform-version", "show-toolchain-path"];
    let (mut out, mut find) = (vec![], false);
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let name = a.trim_start_matches('-').to_string();
        match name.as_str() {
            _ if !a.starts_with('-') => {
                if find {
                    out.push("--find".into());
                }
                out.push(a);
                break;
            }
            "find" | "f" => find = true,
            n if LONG.contains(&n) => {
                out.push(format!("--{n}"));
                if matches!(n, "sdk" | "toolchain") {
                    out.extend(it.next());
                }
            }
            _ => out.push(a),
        }
    }
    out.extend(it);
    out
}

fn log_call(var: &str, args: &[String]) {
    if let Some(f) = std::env::var_os(var).filter(|v| !v.is_empty()) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
            let _ = writeln!(f, "xcrun {}", args.join(" "));
        }
    }
}

const PLATFORMS: [(&str, &str, &str); 9] = [
    ("iphonesimulator", "iPhoneSimulator", "ios-simulator"),
    ("iphoneos", "iPhoneOS", "ios"),
    ("appletvsimulator", "AppleTVSimulator", "tvos-simulator"),
    ("appletvos", "AppleTVOS", "tvos"),
    ("watchsimulator", "WatchSimulator", "watchos-simulator"),
    ("watchos", "WatchOS", "watchos"),
    ("xrsimulator", "XRSimulator", "xros-simulator"),
    ("xros", "XROS", "xros"),
    ("macosx", "MacOSX", "macos"),
];

/// clang's `-target ARCH-apple-OS` for arguments with no target and an -isysroot in an Apple SDK, as Apple's clang reads
/// the platform from the SDK (`$(xcrun -find cc) -arch arm64 -isysroot .../iPhoneOS.sdk`, RN's ios-configure-glog.sh);
/// the deployment target stays clang's (-m*-version-min, else the SDK's)
pub(crate) fn sysroot_target(args: &[String]) -> Option<[String; 2]> {
    if args.iter().any(|x| matches!(x.as_str(), "-target" | "--target" | "-triple") || x.starts_with("--target=") || x.starts_with("-target=")) {
        return None;
    }
    let root = args.windows(2).filter(|w| w[0] == "-isysroot").map(|w| w[1].as_str()).next_back()?;
    let sdk = Path::new(root).file_name()?.to_str()?;
    let os = PLATFORMS.iter().find(|p| sdk.starts_with(p.1))?.2;
    let arch = args.windows(2).filter(|w| w[0] == "-arch").map(|w| w[1].as_str()).next_back().unwrap_or("arm64");
    Some(["-target".into(), format!("{arch}-apple-{os}")])
}

/// SDK name (or a name it starts with: iphonesimulator27.2) -> (platform dir, clang's OS)
fn platform_of(sdk: &str) -> Option<(&'static str, &'static str)> {
    PLATFORMS.iter().find(|p| sdk.starts_with(p.0)).map(|p| (p.1, p.2))
}

fn exec_do(d: Do) -> Result<i32> {
    match d {
        Do::Out(s, c) => {
            println!("{s}");
            Ok(c)
        }
        Do::Err(s, c) => {
            eprintln!("{s}");
            Ok(c)
        }
        Do::Status(c) => Ok(c),
        Do::Exec(p, a) => {
            let e = Command::new(&p).args(&a).exec();
            eprintln!("xcrun: {}: {e}", p.display());
            // (the shell's exec: 2 for a word it takes as an option, 127 for a program it can't run)
            Ok(if p.to_string_lossy().starts_with('-') { 2 } else { 127 })
        }
        Do::Xml1(p, a) => {
            let out = Command::new(&p).args(&a).stderr(std::process::Stdio::inherit()).output().with_context(|| p.display().to_string())?;
            use std::io::Write;
            std::io::stdout().write_all(&super::build::dotnet::xml1(&String::from_utf8_lossy(&out.stdout))?)?;
            Ok(out.status.code().unwrap_or(1))
        }
        Do::Tool(name, a) => {
            let t = tools::find(name).with_context(|| format!("no tool {name}"))?;
            (t.run)(a.into_iter().map(OsString::from).collect())
        }
        Do::Simctl(a) => simctl(&a),
        Do::SdkSimulators => sdk_simulators(),
    }
}

// ------------------------------------------------------------------------------------------------ the general xcrun

pub fn run(argv: Vec<OsString>) -> Result<i32> {
    let args = long_options(strings(argv));
    if args.first().is_some_and(|a| a == "xcresulttool") {
        // Apple's own xcresulttool, from the user's Xcode.xip, run in a booted device
        let e = Command::new(crate::aot::bin()).arg("xcresulttool").args(&args[1..]).exec();
        anyhow::bail!("{e}");
    }
    if args.first().is_none_or(|a| a != "simctl") {
        log_call("XCRUN_SHIM_LOG", &args);
    }
    exec_do(general(&args, &Host))
}

/// `libtool` in x86Sim's bin dir: Xcode's (as `xcrun libtool`), so a Makefile's or a CMake iOS toolchain's
/// `libtool -static -o OUT A.a B.o` merges archives as on a Mac instead of reaching GNU libtool
pub fn run_libtool(argv: Vec<OsString>) -> Result<i32> {
    let args: Vec<String> = std::iter::once("libtool".to_string()).chain(strings(argv)).collect();
    match general(&args, &Host) {
        Do::Exec(p, _) if p == Path::new("libtool") => anyhow::bail!("libtool: no llvm-libtool-darwin (the SDK toolset's llvm-lib, or LLVM's on PATH)"),
        d => exec_do(d),
    }
}

fn general(args: &[String], l: &dyn Look) -> Do {
    if args.first().is_some_and(|a| a == "simctl") {
        return Do::Simctl(args[1..].to_vec());
    }
    let bundle = l.bundle();
    let path_of = |sdk: &str| sdk_path(&bundle, platform_of(sdk).map_or("iPhoneOS", |p| p.0));
    // inside a build (Xcode sets SDKROOT to the SDK's path or name) xcrun follows it
    let mut sdk = match l.env("SDKROOT") {
        Some(r) if r.starts_with('/') => {
            let b = Path::new(&r).file_name().map(|f| f.to_string_lossy().trim_end_matches(".sdk").to_lowercase()).unwrap_or_default();
            b.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.').to_string()
        }
        Some(r) => r,
        None => "iphoneos".into(),
    };
    let clang = || l.shim("clang-darwin.d/clang").unwrap_or_else(|| "clang".into());
    let clangxx = || l.shim("clang-darwin.d/clang++").unwrap_or_else(|| "clang++".into());
    // Xcode's libtool (`-static -o`, not GNU's): llvm-libtool-darwin, the SDK toolset's llvm-lib
    let libtool = || l.which(&bundle.join("toolset/bin/llvm-lib").to_string_lossy()).or_else(|| l.which("llvm-libtool-darwin"));
    // LLVM's lipo: the SDK toolset's, so a host without LLVM still runs CocoaPods' `lipo -remove`
    let lipo = || l.which(&bundle.join("toolset/bin/lipo").to_string_lossy()).or_else(|| l.which("llvm-lipo"));
    // xcrun reads all its options before it acts: `--show-sdk-path --sdk iphonesimulator` (Dart's objective_c hook)
    // names the simulator SDK as `--sdk iphonesimulator --show-sdk-path` does
    let (mut rest, mut action, mut find) = (vec![], None::<&str>, None::<String>);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--sdk" | "-sdk" => sdk = it.next().cloned().unwrap_or_default(),
            "--version" => return Do::Out("xcrun version 71.".into(), 0),
            "--show-sdk-path" | "--show-sdk-version" | "--show-sdk-platform-version" => action = Some(a.as_str()),
            "--find" | "-f" => find = Some(it.next().cloned().unwrap_or_default()),
            _ => rest.push(a.clone()),
        }
    }
    match action {
        Some("--show-sdk-path") => return Do::Out(path_of(&sdk).display().to_string(), 0),
        Some(_) => {
            return match l.version(&path_of(&sdk).join("SDKSettings.json")) {
                Some(v) => Do::Out(v, 0),
                None => Do::Err(format!("xcrun: no SDKSettings.json in {}", path_of(&sdk).display()), 1),
            }
        }
        None => {}
    }
    if let Some(n) = find {
        if matches!(n.as_str(), "clang" | "cc") {
            return Do::Out(clang().display().to_string(), 0);
        }
        if matches!(n.as_str(), "clang++" | "c++") {
            return Do::Out(clangxx().display().to_string(), 0);
        }
        let found = match n.as_str() {
            "libtool" => libtool(),
            "lipo" => lipo(),
            _ => None,
        };
        return match found.or_else(|| l.shim(&n)).or_else(|| l.which(&format!("llvm-{n}"))).or_else(|| l.which(&n)) {
            Some(p) => Do::Out(p.display().to_string(), 0),
            None => Do::Status(1),
        };
    }
    let Some((tool, rest)) = rest.split_first() else { return Do::Status(0) };
    match tool.as_str() {
        "clang" | "clang++" | "cc" | "c++" => {
            // Apple's clang targets the SDK xcrun picked; the Linux one targets Linux. Without -target / -isysroot in the
            // arguments (`xcrun --sdk macosx clang -dynamiclib ...` in CocoaPods hooks), the SDK's own
            let mut a = vec![];
            if !rest.iter().any(|x| matches!(x.as_str(), "-target" | "--target") || x.starts_with("--target=") || x.starts_with("-target=")) {
                let arch = rest.windows(2).filter(|w| w[0] == "-arch").map(|w| w[1].as_str()).next_back().unwrap_or("arm64");
                a.extend(["-target".to_string(), format!("{arch}-apple-{}", platform_of(&sdk).map_or("macos", |p| p.1))]);
            }
            if !rest.iter().any(|x| x == "-isysroot") {
                a.extend(["-isysroot".to_string(), path_of(&sdk).display().to_string()]);
            }
            a.extend(rest.iter().cloned());
            Do::Exec(if tool.ends_with("++") { clangxx() } else { clang() }, a)
        }
        "codesign" => Do::Status(0),
        "libtool" if libtool().is_some() => Do::Exec(libtool().unwrap_or_default(), rest.to_vec()),
        "lipo" if lipo().is_some() => Do::Exec(lipo().unwrap_or_default(), rest.to_vec()),
        t => match l.shim(t).or_else(|| l.which(&format!("llvm-{}", t.replace('_', "-")))) {
            Some(p) => Do::Exec(p, rest.to_vec()),
            None => Do::Exec(t.into(), rest.to_vec()),
        },
    }
}

// ------------------------------------------------------------------------------------------------ x86Sim's own build's

/// `xcrun` in build/linux-bin (build/linux-env.sh), for x86Sim's own guest binaries and test apps:
/// `xcrun [-sdk iphonesimulator|appletvsimulator|watchsimulator|xrsimulator|macosx] TOOL ARGS` with the checkout's
/// sdks/ ($SDK_IOS, $SDK_TVOS, $SDK_WATCHOS, $SDK_XROS, $SDK_MAC override them):
/// - clang: Linux clang + ld64.lld with -isysroot; without -target, one is made from -arch and the version-min flag
///   (defaults x86_64, iOS 17.0 / macOS 10.15); arm64 without pointer authentication (see A64_NOPAUTH in
///   build/linux-env.sh: upstream clang emits XPACI, which dynarmic does not implement)
/// - swiftc: build/linux-swiftc.sh -sdk SDK; metal, metallib: build/linux-metal.sh with $SDKROOT
/// - lipo, otool, nm, install_name_tool, strip, size, objdump: llvm-*
pub fn run_build(argv: Vec<OsString>) -> Result<i32> {
    exec_do(build(&long_options(strings(argv)), &crate::aot::repo_root(), &Host))
}

fn build(args: &[String], root: &Path, l: &dyn Look) -> Do {
    let mut sdk = "macosx".to_string();
    let mut show = false;
    let mut it = args.iter();
    let tool = loop {
        match it.next().map(String::as_str) {
            Some("--sdk") => sdk = it.next().cloned().unwrap_or_default(),
            Some("--run" | "-r") => {}
            Some("--find") => return Do::Out(it.next().cloned().unwrap_or_default(), 0),
            Some("--show-sdk-path") => show = true,
            t => break t.unwrap_or_default().to_string(),
        }
    };
    let rest: Vec<String> = it.cloned().collect();
    const SDKS: [(&str, &str, &str, &str, &str); 5] = [
        ("iphonesimulator", "SDK_IOS", "iPhoneSimulator", "ios", "17.0"),
        ("appletvsimulator", "SDK_TVOS", "AppleTVSimulator", "tvos", "17.0"),
        ("watchsimulator", "SDK_WATCHOS", "WatchSimulator", "watchos", "10.0"),
        ("xrsimulator", "SDK_XROS", "XRSimulator", "xros", "1.0"),
        ("macosx", "SDK_MAC", "MacOSX", "macos", "10.15"),
    ];
    let Some(&(name, var, dir, os, ver)) = SDKS.iter().find(|s| sdk.starts_with(s.0)) else {
        return Do::Err(format!("xcrun (linux): unsupported sdk {sdk}"), 1);
    };
    let path = l.env(var).map_or_else(|| root.join(format!("sdks/{dir}.sdk")), PathBuf::from);
    if show {
        return Do::Out(path.display().to_string(), 0);
    }
    let script = |s: &str| {
        let p = root.join("build").join(s);
        l.which(&p.to_string_lossy()).ok_or_else(|| Do::Err(format!("xcrun (linux): build/{s} does not exist yet: SKIPPED this {tool} step"), 0))
    };
    match tool.as_str() {
        "clang" | "clang++" | "cc" | "c++" => {
            let mut a: Vec<String> = vec![];
            if !rest.iter().any(|x| x == "-target" || x.starts_with("--target=")) {
                // -arch and the version-min flag become the triple (clang on Linux needs an apple triple)
                let (mut arch, mut ver, mut kept) = ("x86_64".to_string(), ver.to_string(), vec![]);
                let mut r = rest.iter();
                while let Some(x) = r.next() {
                    match x.split_once('=') {
                        _ if x == "-arch" => arch = r.next().cloned().unwrap_or_default(),
                        Some((
                            "-mios-simulator-version-min" | "-mios-version-min" | "-mmacosx-version-min" | "-mmacos-version-min" | "-mtvos-simulator-version-min"
                            | "-mwatchos-simulator-version-min",
                            v,
                        )) => ver = v.to_string(),
                        _ => kept.push(x.clone()),
                    }
                }
                let env = if name == "macosx" { "" } else { "-simulator" };
                a.extend(["-target".into(), format!("{arch}-apple-{os}{ver}{env}")]);
                a.extend(kept);
            } else {
                a.extend(rest);
            }
            let arm64 = a.windows(2).any(|w| w[0] == "-target" && w[1].starts_with("arm64-")) || a.iter().any(|x| x.starts_with("--target=arm64-"));
            let mut args = vec!["-isysroot".to_string(), path.display().to_string(), "-fuse-ld=lld".into(), "-Wno-unused-command-line-argument".into(), "-Wno-error=incompatible-pointer-types".into()];
            if arm64 {
                args.extend(["-Xclang", "-target-feature", "-Xclang", "-pauth"].map(String::from));
            }
            args.extend(a);
            Do::Exec(if tool.ends_with("++") { "clang++" } else { "clang" }.into(), args)
        }
        "swiftc" => match script("linux-swiftc.sh") {
            Ok(s) => Do::Exec(s, [vec!["-sdk".into(), path.display().to_string()], rest].concat()),
            Err(d) => d,
        },
        "metal" | "metallib" => match script("linux-metal.sh") {
            Ok(s) => Do::Exec("env".into(), [vec![format!("SDKROOT={}", path.display()), s.display().to_string(), tool.clone()], rest].concat()),
            Err(d) => d,
        },
        "lipo" | "otool" | "nm" | "install_name_tool" | "strip" | "size" | "objdump" => Do::Exec(format!("llvm-{}", tool.replace('_', "-")).into(), rest),
        t => Do::Err(format!("xcrun (linux): no Linux equivalent for {t}"), 1),
    }
}

// ------------------------------------------------------------------------------------------------ Carthage's

pub fn run_carthage(argv: Vec<OsString>) -> Result<i32> {
    let args = long_options(strings(argv));
    log_call("XCRUN_LOG", &args);
    exec_do(carthage(&args, &Host)?)
}

fn carthage(args: &[String], l: &dyn Look) -> Result<Do> {
    // skip -sdk / -r / -v style options to find the tool
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-sdk" | "--sdk" => i += 2,
            "-r" | "--run" | "-l" | "--log" | "-n" | "--no-cache" | "-v" | "--verbose" => i += 1,
            "-f" | "--find" if args.get(i + 1).is_some_and(|n| n == "xcodebuild") => {
                return Ok(Do::Out(tools::shim_path_in(&tools::dirs(tools::Place::Bin)[0], "xcodebuild")?.display().to_string(), 0));
            }
            _ => break,
        }
    }
    let rest = args.get(i + 1..).unwrap_or_default().to_vec();
    Ok(match args.get(i).map(String::as_str).unwrap_or("") {
        "xcodebuild" => Do::Tool("xcodebuild", rest),
        t @ ("swift" | "swiftc" | "rm") => Do::Exec(t.into(), rest),
        "dwarfdump" => Do::Exec("llvm-dwarfdump".into(), rest),
        "simctl" if rest.first().is_some_and(|r| r == "list") => Do::SdkSimulators,
        "simctl" => Do::Err(format!("xcrun (linux): simctl {}: use x86sim", rest.join(" ")), 72),
        _ => dotnet(args, l),
    })
}

/// One available simulator per simulator SDK (x86Sim runs the build on any of its phones of that platform)
fn sdk_simulators() -> Result<i32> {
    let names = [("iphonesimulator", "iOS", "iPhone"), ("appletvsimulator", "tvOS", "Apple TV"), ("watchsimulator", "watchOS", "Apple Watch"), ("xrsimulator", "xrOS", "Apple Vision Pro")];
    let mut devices = IndexMap::new();
    for s in super::xcodebuild::sdks() {
        if let Some((_, os, dev)) = names.iter().find(|n| n.0 == s.platform) {
            let key = runtime_id(os, &s.sdk_version);
            let udid = crate::mksimdevice::uuid5_url(format!("x86sim:{key}").as_bytes());
            devices.insert(key, vec![SdkSimulator { name: format!("x86Sim {dev}"), udid, is_available: true, state: "Shutdown" }]);
        }
    }
    #[derive(Serialize)]
    struct List {
        devices: IndexMap<String, Vec<SdkSimulator>>,
    }
    println!("{}", super::xcodebuild::py_json(&List { devices }, 2));
    Ok(0)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SdkSimulator {
    name: String,
    udid: String,
    is_available: bool,
    state: &'static str,
}

// ------------------------------------------------------------------------------------------------ .NET's

pub fn run_dotnet(argv: Vec<OsString>) -> Result<i32> {
    let args = long_options(strings(argv));
    log_call("XCRUN_LOG", &args);
    exec_do(dotnet(&args, &Host))
}

fn dotnet(args: &[String], l: &dyn Look) -> Do {
    let b = l.bundle();
    let plat = |sdk: &str| platform_of(sdk).map_or("MacOSX", |p| p.0);
    let version = |p: &str| match l.version(&sdk_path(&b, p).join("SDKSettings.plist")) {
        Some(v) => Do::Out(v, 0),
        None => Do::Err(format!("xcrun: no SDKSettings.plist in {}", sdk_path(&b, p).display()), 1),
    };
    let mut sdk = "iphoneos".to_string();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "-sdk" | "--sdk" => {
                sdk = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "-r" | "--run" | "-l" | "--log" | "-n" | "--no-cache" | "-v" | "--verbose" => i += 1,
            "-f" | "--find" => {
                return match l.which(args.get(i + 1).map_or("", String::as_str)) {
                    Some(p) => Do::Out(p.display().to_string(), 0),
                    None => Do::Status(1),
                }
            }
            "--show-sdk-path" => return Do::Out(sdk_path(&b, plat(&sdk)).display().to_string(), 0),
            "--show-sdk-platform-path" => return Do::Out(platform_dir(&b, plat(&sdk)).display().to_string(), 0),
            "--show-sdk-version" => return version(plat(&sdk)),
            _ => break,
        }
    }
    let Some((tool, rest)) = args.get(i..).unwrap_or_default().split_first() else { return Do::Err("usage: xcrun [-sdk SDK] tool [args]".into(), 64) };
    let dev = platform_dir(&b, "iPhoneOS").join("Developer/usr/bin");
    let toolset = b.join("toolset/bin");
    match tool.as_str() {
        "actool" | "ibtool" => {
            // Xcode's ibtool takes the SDK's path; ours knows the platform from --target-device
            let mut a = vec![];
            let mut it = rest.iter();
            while let Some(x) = it.next() {
                if tool == "ibtool" && x == "--sdk" {
                    it.next();
                } else {
                    a.push(x.clone());
                }
            }
            if a.iter().any(|x| x == "xml1") {
                Do::Xml1(dev.join(tool), a)
            } else {
                Do::Exec(dev.join(tool), a)
            }
        }
        "clang" | "clang++" | "cc" | "c++" => {
            // clang on Linux needs an Apple -target: made from -arch and the -m<os>-version-min flag the tasks pass
            let (mut arch, mut target, mut has_target, mut out) = (None, None::<(&str, String, &str)>, false, vec![]);
            let mut it = rest.iter();
            while let Some(x) = it.next() {
                let (k, v) = x.split_once('=').map_or((x.as_str(), None), |(k, v)| (k, Some(v.to_string())));
                let t = match (k, v) {
                    ("-arch", None) => {
                        arch = it.next().cloned();
                        continue;
                    }
                    ("-miphonesimulator-version-min" | "-mios-simulator-version-min", Some(v)) => ("ios", v, "-simulator"),
                    ("-miphoneos-version-min" | "-mios-version-min", Some(v)) => ("ios", v, ""),
                    ("-mappletvsimulator-version-min" | "-mtvos-simulator-version-min", Some(v)) => ("tvos", v, "-simulator"),
                    ("-mappletvos-version-min" | "-mtvos-version-min", Some(v)) => ("tvos", v, ""),
                    ("-mmacosx-version-min" | "-mmacos-version-min", Some(v)) => ("macos", v, ""),
                    _ => {
                        has_target |= x == "-target" || x.starts_with("--target=");
                        out.push(x.clone());
                        continue;
                    }
                };
                target = Some(t);
            }
            if let (false, Some((os, ver, env))) = (has_target, target) {
                out.splice(0..0, ["-target".to_string(), format!("{}-apple-{os}{ver}{env}", arch.as_deref().unwrap_or("arm64"))]);
            }
            let cc = if matches!(tool.as_str(), "clang++" | "c++") { "clang++" } else { "clang" };
            let mut a = vec!["-fuse-ld=lld".to_string(), format!("--ld-path={}", toolset.join("ld64.lld").display()), "-Wno-unused-command-line-argument".into()];
            a.extend(out);
            Do::Exec(cc.into(), a)
        }
        "lipo" => Do::Exec(l.which(&toolset.join("lipo").to_string_lossy()).unwrap_or_else(|| "llvm-lipo".into()), rest.to_vec()),
        "install_name_tool" | "strip" | "otool" | "nm" | "objdump" | "size" => Do::Exec(format!("llvm-{}", tool.replace('_', "-")).into(), rest.to_vec()),
        "libtool" => Do::Exec("llvm-libtool-darwin".into(), rest.to_vec()),
        "dsymutil" => Do::Exec(toolset.join("dsymutil"), rest.to_vec()),
        "ld" => Do::Exec(toolset.join("ld64.lld"), rest.to_vec()),
        "codesign" | "derq" => Do::Tool(if tool == "derq" { "derq" } else { "codesign" }, rest.to_vec()),
        "mdimport" => Do::Status(0),
        "simctl" if rest.first().is_some_and(|r| r == "list") => {
            // `simctl list runtimes -j --json-output=F`: the tasks look for a simulator runtime of the SDK's version
            let Do::Out(v, _) = version("iPhoneSimulator") else { return version("iPhoneSimulator") };
            let json = format!(
                r#"{{"runtimes":[{{"identifier":"com.apple.CoreSimulator.SimRuntime.iOS-{}","version":"{v}","platform":"iOS","name":"iOS {v}","isAvailable":true,"supportedArchitectures":["arm64"]}}]}}"#,
                v.replace('.', "-")
            );
            match rest.iter().find_map(|a| a.strip_prefix("--json-output=")) {
                Some(f) => match std::fs::write(f, json + "\n") {
                    Ok(()) => Do::Status(0),
                    Err(e) => Do::Err(format!("xcrun: {f}: {e}"), 1),
                },
                None => Do::Out(json, 0),
            }
        }
        "simctl" => Do::Err(format!("xcrun (linux): simctl {}: use x86sim (install, launch)", rest.join(" ")), 72),
        "momc" | "xcstringstool" => Do::Exec(dev.join(tool), rest.to_vec()),
        "metal" | "metallib" => Do::Exec(dev.join(tool), rest.to_vec()),
        t => Do::Err(format!("xcrun (linux): no {t}"), 72),
    }
}

// ------------------------------------------------------------------------------------------------ simctl

/// A device as Apple's simctl lists it (its keys, Xcode 27.2; not dataPathSize / logPathSize)
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SimDevice {
    /// the device's data folder; its parent holds device.plist (simdevice::sync_device_plist), as on a Mac
    data_path: String,
    log_path: String,
    udid: String,
    is_available: bool,
    device_type_identifier: String,
    state: &'static str,
    name: String,
}

/// A listed device: its simctl_rows row, UDID (the folder when it has none), state, data and log folders
struct Listed {
    row: [String; 5],
    udid: String,
    state: crate::simdevice::State,
    data: String,
    logs: String,
}

/// Each row's device, its state now; its device.plist brought up to date
fn listed(rows: Vec<[String; 5]>) -> Vec<Listed> {
    let scan = crate::simdevice::Scan::now();
    rows.into_iter()
        .map(|row| {
            let inst = crate::instance::by_id(&row[1]);
            let state = inst.as_ref().map_or(crate::simdevice::State::Shutdown, |i| scan.state(&i.dir));
            if let Some(i) = &inst {
                let _ = crate::simdevice::sync_device_plist(i, state);
            }
            let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).display().to_string();
            Listed {
                udid: inst.as_ref().map(|i| i.udid.clone()).filter(|u| !u.is_empty()).unwrap_or_else(|| row[1].clone()),
                data: inst.as_ref().map(|i| abs(&i.dir.join("data"))).unwrap_or_default(),
                logs: inst.as_ref().map(|i| abs(&i.log_dir)).unwrap_or_default(),
                state,
                row,
            }
        })
        .collect()
}

#[derive(Serialize)]
struct SimRuntime {
    name: String,
    version: String,
    #[serde(rename = "isAvailable")]
    is_available: bool,
    identifier: String,
}

#[derive(Serialize, Default)]
struct SimList {
    #[serde(skip_serializing_if = "Option::is_none")]
    devices: Option<IndexMap<String, Vec<SimDevice>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtimes: Option<Vec<SimRuntime>>,
}

fn runtime_id(os: &str, ver: &str) -> String {
    format!("com.apple.CoreSimulator.SimRuntime.{os}-{}", ver.replace('.', "-"))
}

fn simctl_rows(devices: Vec<[String; 6]>) -> Vec<[String; 5]> {
    // (name, folder, model, os, version): every `x86sim device list` row with a known runtime and screen
    devices
        .into_iter()
        .filter(|[_, _, screen, _, ver, name]| !name.trim().is_empty() && ver != "?" && screen.split_once('x').is_some_and(|(w, h)| !w.is_empty() && !h.is_empty()))
        .map(|[d, model, _, plat, ver, name]| [name, d, model, plat, ver])
        .collect()
}

/// `xcrun simctl list [devices|runtimes] [-j]`: x86Sim's devices as simulators, each named as the device, with its
/// UDID, state (Booted, Booting, Shutdown), data and log folders and Apple's device type identifier; boot / shutdown /
/// bootstatus answer done (xcodebuild boots a destination for a run)
fn simctl(args: &[String]) -> Result<i32> {
    let j = args.iter().any(|a| a == "-j" || a == "--json");
    let args: Vec<&str> = args.iter().map(String::as_str).filter(|a| !matches!(*a, "-j" | "--json")).collect();
    if args.first() != Some(&"list") {
        if matches!(args.first(), Some(&("boot" | "shutdown" | "bootstatus"))) {
            return Ok(0);
        }
        eprintln!("xcrun simctl {}: not on Linux (use x86sim for the phones)", args.join(" "));
        return Ok(1);
    }
    let what = args.get(1).copied().unwrap_or("");
    let ps = simctl_rows(crate::devices::list());
    let mut runtimes: Vec<(String, String)> = ps.iter().map(|p| (p[3].clone(), p[4].clone())).collect();
    let ds = if matches!(what, "" | "devices") { listed(ps) } else { vec![] };
    runtimes.sort();
    runtimes.dedup();
    if j {
        let mut out = SimList::default();
        if matches!(what, "" | "devices") {
            out.devices = Some(
                runtimes
                    .iter()
                    .map(|(o, v)| {
                        let devs = ds
                            .iter()
                            .filter(|d| (&d.row[3], &d.row[4]) == (o, v))
                            .map(|d| SimDevice {
                                data_path: d.data.clone(),
                                log_path: d.logs.clone(),
                                udid: d.udid.clone(),
                                is_available: true,
                                device_type_identifier: crate::simdevice::device_type_id(&d.row[2]),
                                state: d.state.name(),
                                name: d.row[0].clone(),
                            })
                            .collect();
                        (runtime_id(o, v), devs)
                    })
                    .collect(),
            );
        }
        if matches!(what, "" | "runtimes") {
            out.runtimes = Some(runtimes.iter().map(|(o, v)| SimRuntime { name: format!("{o} {v}"), version: v.clone(), is_available: true, identifier: runtime_id(o, v) }).collect());
        }
        println!("{}", super::xcodebuild::py_json(&out, 2));
        return Ok(0);
    }
    if matches!(what, "" | "devices") {
        println!("== Devices ==");
        for (o, v) in &runtimes {
            println!("-- {o} {v} --");
            for d in ds.iter().filter(|d| (&d.row[3], &d.row[4]) == (o, v)) {
                println!("    {} ({}) ({})", d.row[0], d.udid, d.state.name());
            }
        }
    }
    if matches!(what, "" | "runtimes") {
        println!("== Runtimes ==");
        for (o, v) in &runtimes {
            println!("{o} {v} - {}", runtime_id(o, v));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a host with the Darwin SDK bundle at /b (iPhoneSimulator 27.2), llvm-strip / llvm-dwarfdump on PATH, the
    /// flutter shims' strip and clang
    struct Fake;

    impl Look for Fake {
        fn shim(&self, n: &str) -> Option<PathBuf> {
            matches!(n, "strip" | "clang-darwin.d/clang" | "clang-darwin.d/clang++").then(|| PathBuf::from(format!("/fl/{n}")))
        }
        fn which(&self, n: &str) -> Option<PathBuf> {
            if n == "/b/toolset/bin/llvm-lib" || n == "/b/toolset/bin/lipo" || n == "/r/build/linux-swiftc.sh" {
                return Some(n.into());
            }
            matches!(n, "llvm-strip" | "llvm-ar" | "llvm-install-name-tool" | "ar" | "libtool").then(|| PathBuf::from(format!("/usr/bin/{n}")))
        }
        fn version(&self, f: &Path) -> Option<String> {
            f.starts_with("/b/Developer/Platforms/iPhoneSimulator.platform").then(|| "27.2".into())
        }
        fn env(&self, _: &str) -> Option<String> {
            None
        }
        fn bundle(&self) -> PathBuf {
            "/b".into()
        }
    }

    fn v(x: &str) -> Vec<String> {
        x.split_whitespace().map(String::from).collect()
    }

    fn out(s: &str) -> Do {
        Do::Out(s.into(), 0)
    }

    fn exec(p: &str, a: &str) -> Do {
        Do::Exec(p.into(), v(a))
    }

    const SIM: &str = "/b/Developer/Platforms/iPhoneSimulator.platform/Developer/SDKs/iPhoneSimulator.sdk";

    #[test]
    fn sysroot_targets() {
        let t = |x: &str| super::sysroot_target(&v(x)).map(|a| a.join(" "));
        assert_eq!(t("-arch arm64 -isysroot /b/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk c.c").as_deref(), Some("-target arm64-apple-ios"));
        assert_eq!(t("-arch x86_64 -isysroot /s/iPhoneSimulator27.0.sdk c.c").as_deref(), Some("-target x86_64-apple-ios-simulator"));
        assert_eq!(t("-target arm64-apple-ios -isysroot /s/iPhoneOS.sdk c.c"), None);
        assert_eq!(t("-isysroot /usr c.c"), None);
    }

    #[test]
    fn single_dash_options() {
        let l = |x: &str| super::long_options(v(x)).join(" ");
        assert_eq!(l("-find -sdk iphoneos cc"), "--sdk iphoneos --find cc");
        assert_eq!(l("--find xcodebuild"), "--find xcodebuild");
        assert_eq!(l("-f clang"), "--find clang");
        assert_eq!(l("-sdk iphonesimulator -show-sdk-path"), "--sdk iphonesimulator --show-sdk-path");
        assert_eq!(l("-sdk iphoneos clang -version"), "--sdk iphoneos clang -version");
        assert_eq!(l("clang -find x"), "clang -find x");
    }

    /// the general xcrun (the fork's linux-bin/xcrun over flutter/shims/xcrun; rust/bin/xcrun was a link to it)
    #[test]
    fn general_rows() {
        let g = |a: &str| general(&v(a), &Fake);
        assert_eq!(g("simctl list -j"), Do::Simctl(v("list -j")));
        assert_eq!(g("--version"), out("xcrun version 71."));
        assert_eq!(g("--sdk iphonesimulator --show-sdk-path"), out(SIM));
        // every option is read before xcrun acts (Dart's objective_c build hook passes --sdk last)
        assert_eq!(g("--show-sdk-path --sdk iphonesimulator"), out(SIM));
        assert_eq!(g("--show-sdk-version -sdk iphonesimulator27.2"), out("27.2"));
        assert_eq!(g("--show-sdk-path"), out("/b/Developer/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk")); // (iphoneos)
        assert_eq!(g("-sdk iphonesimulator27.2 --show-sdk-version"), out("27.2"));
        assert_eq!(g("-f clang++"), out("/fl/clang-darwin.d/clang++"));
        assert_eq!(g("-f cc"), out("/fl/clang-darwin.d/clang"));
        assert_eq!(g("-f strip"), out("/fl/strip"));
        assert_eq!(g("-f ar"), out("/usr/bin/llvm-ar"));
        assert_eq!(g("-f bogus"), Do::Status(1));
        // Xcode's libtool, not GNU libtool on PATH (CMake's iOS toolchain files archive with `libtool -static`)
        assert_eq!(g("-sdk iphonesimulator -f libtool"), out("/b/toolset/bin/llvm-lib"));
        assert_eq!(g("libtool -static -o a.a b.o"), exec("/b/toolset/bin/llvm-lib", "-static -o a.a b.o"));
        // the SDK toolset's lipo, not llvm-lipo on PATH (a host without LLVM)
        assert_eq!(g("-f lipo"), out("/b/toolset/bin/lipo"));
        assert_eq!(g("lipo -remove x86_64 -output a a"), exec("/b/toolset/bin/lipo", "-remove x86_64 -output a a"));
        assert_eq!(g(""), Do::Status(0));
        assert_eq!(g("--sdk iphonesimulator clang -arch x86_64 a.c"), exec("/fl/clang-darwin.d/clang", &format!("-target x86_64-apple-ios-simulator -isysroot {SIM} -arch x86_64 a.c")));
        assert_eq!(g("clang -target t -isysroot /s a.c"), exec("/fl/clang-darwin.d/clang", "-target t -isysroot /s a.c"));
        assert_eq!(g("clang++ -target t -isysroot /s a.cc"), exec("/fl/clang-darwin.d/clang++", "-target t -isysroot /s a.cc"));
        assert_eq!(g("--sdk macosx cc a.c"), exec("/fl/clang-darwin.d/clang", "-target arm64-apple-macos -isysroot /b/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk a.c"));
        assert_eq!(g("codesign -s - x"), Do::Status(0));
        assert_eq!(g("strip -x a"), exec("/fl/strip", "-x a"));
        assert_eq!(g("install_name_tool -id x a"), exec("/usr/bin/llvm-install-name-tool", "-id x a"));
        assert_eq!(g("swift build -c release"), exec("swift", "build -c release"));
        // (its options anywhere on the line, after the tool too, as the fork's shell loop took them)
        assert_eq!(g("swift --version"), out("xcrun version 71."));
    }

    /// x86Sim's own build's (the shell build/linux-bin/xcrun it replaces), a checkout at /r
    #[test]
    fn build_rows() {
        let b = |a: &str| build(&long_options(v(a)), Path::new("/r"), &Fake);
        const FLAGS: &str = "-isysroot /r/sdks/iPhoneSimulator.sdk -fuse-ld=lld -Wno-unused-command-line-argument -Wno-error=incompatible-pointer-types";
        assert_eq!(b("-sdk iphonesimulator --show-sdk-path"), out("/r/sdks/iPhoneSimulator.sdk"));
        assert_eq!(b("--show-sdk-path"), out("/r/sdks/MacOSX.sdk"));
        assert_eq!(b("-f clang"), out("clang"));
        assert_eq!(b("-sdk iphonesimulator -r clang -arch arm64 -mios-simulator-version-min=18.0 -c a.c"),
            exec("clang", &format!("{FLAGS} -Xclang -target-feature -Xclang -pauth -target arm64-apple-ios18.0-simulator -c a.c")));
        assert_eq!(b("-sdk iphonesimulator clang++ a.cc"), exec("clang++", &format!("{FLAGS} -target x86_64-apple-ios17.0-simulator a.cc")));
        assert_eq!(b("-sdk iphonesimulator cc --target=arm64-apple-ios17.0-simulator a.c"),
            exec("clang", &format!("{FLAGS} -Xclang -target-feature -Xclang -pauth --target=arm64-apple-ios17.0-simulator a.c")));
        assert_eq!(b("--sdk macosx clang -arch arm64 a.c"), exec("clang", "-isysroot /r/sdks/MacOSX.sdk -fuse-ld=lld -Wno-unused-command-line-argument -Wno-error=incompatible-pointer-types -Xclang -target-feature -Xclang -pauth -target arm64-apple-macos10.15 a.c"));
        assert_eq!(b("-sdk iphonesimulator swiftc a.swift"), exec("/r/build/linux-swiftc.sh", "-sdk /r/sdks/iPhoneSimulator.sdk a.swift"));
        assert_eq!(b("-sdk iphonesimulator metal k.metal"), Do::Err("xcrun (linux): build/linux-metal.sh does not exist yet: SKIPPED this metal step".into(), 0));
        assert_eq!(b("install_name_tool -id x a"), exec("llvm-install-name-tool", "-id x a"));
        assert_eq!(b("actool x"), Do::Err("xcrun (linux): no Linux equivalent for actool".into(), 1));
        assert_eq!(b("-sdk iphoneos clang"), Do::Err("xcrun (linux): unsupported sdk iphoneos".into(), 1));
    }

    /// Carthage's (the fork's carthage/bin/xcrun)
    #[test]
    fn carthage_rows() {
        let c = |a: &str| carthage(&v(a), &Fake).unwrap();
        assert_eq!(c("-sdk iphonesimulator xcodebuild -version"), Do::Tool("xcodebuild", v("-version")));
        assert_eq!(c("swiftc -v"), exec("swiftc", "-v"));
        assert_eq!(c("dwarfdump --uuid a"), exec("llvm-dwarfdump", "--uuid a"));
        assert_eq!(c("simctl list devices --json"), Do::SdkSimulators);
        assert!(matches!(c("simctl boot x"), Do::Err(_, 72)));
        // (anything else: .NET's)
        assert_eq!(c("-sdk iphonesimulator --show-sdk-path"), out(SIM));
        assert_eq!(c("lipo -info a"), exec("/b/toolset/bin/lipo", "-info a"));
        assert!(matches!(c("bogus"), Do::Err(_, 72)));
    }

    /// .NET's (the fork's dotnet/bin/xcrun)
    #[test]
    fn dotnet_rows() {
        let d = |a: &str| dotnet(&v(a), &Fake);
        assert_eq!(d("--show-sdk-path"), out("/b/Developer/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk"));
        assert_eq!(d("-sdk bogus --show-sdk-platform-path"), out("/b/Developer/Platforms/MacOSX.platform"));
        assert_eq!(d("-f ar"), out("/usr/bin/ar"));
        assert_eq!(d(""), Do::Err("usage: xcrun [-sdk SDK] tool [args]".into(), 64));
        let ld = "-fuse-ld=lld --ld-path=/b/toolset/bin/ld64.lld -Wno-unused-command-line-argument";
        assert_eq!(d("clang -arch x86_64 -mios-simulator-version-min=15.0 -c a.c"), exec("clang", &format!("{ld} -target x86_64-apple-ios15.0-simulator -c a.c")));
        assert_eq!(d("clang++ -target t -mios-version-min=15.0 a.c"), exec("clang++", &format!("{ld} -target t a.c")));
        assert_eq!(d("clang a.c"), exec("clang", &format!("{ld} a.c")));
        assert_eq!(d("strip a"), exec("llvm-strip", "a"));
        assert_eq!(d("libtool -static a"), exec("llvm-libtool-darwin", "-static a"));
        assert_eq!(d("ld -v"), exec("/b/toolset/bin/ld64.lld", "-v"));
        assert_eq!(d("ibtool --sdk /s --output-format xml1 a.xib"), Do::Xml1("/b/Developer/Platforms/iPhoneOS.platform/Developer/usr/bin/ibtool".into(), v("--output-format xml1 a.xib")));
        assert_eq!(d("actool --sdk /s a"), exec("/b/Developer/Platforms/iPhoneOS.platform/Developer/usr/bin/actool", "--sdk /s a"));
        assert_eq!(d("derq query -i a -o b"), Do::Tool("derq", v("query -i a -o b")));
        assert_eq!(d("codesign -s - a"), Do::Tool("codesign", v("-s - a")));
        assert_eq!(d("mdimport a"), Do::Status(0));
        assert!(matches!(d("simctl list runtimes -j"), Do::Out(j, 0) if j.contains(r#""identifier":"com.apple.CoreSimulator.SimRuntime.iOS-27-2","version":"27.2""#)));
        assert!(matches!(d("swift --version"), Do::Err(_, 72)));
    }

    #[test]
    fn simctl_lists_multi_word_names() {
        let rows = simctl_rows(vec![
            ["device-a64-ph1", "iPhone 17", "1179x2556", "iOS", "27.2", "phone1"].map(String::from),
            ["device-a64-ph2", "iPhone 17 Pro", "1179x2556", "iOS", "27.2", "iPhone 17 Pro"].map(String::from),
            ["device-a64-bad", "iPhone 17", "1179x2556", "iOS", "?", "no runtime"].map(String::from),
        ]);
        assert_eq!(
            rows,
            vec![
                ["phone1", "device-a64-ph1", "iPhone 17", "iOS", "27.2"].map(String::from),
                ["iPhone 17 Pro", "device-a64-ph2", "iPhone 17 Pro", "iOS", "27.2"].map(String::from),
            ]
        );
    }
}
