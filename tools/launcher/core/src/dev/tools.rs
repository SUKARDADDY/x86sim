//! `x86sim tool NAME ARGS`: the programs other programs run by name (Swift Build, sweetpad, xtool, CocoaPods,
//! Carthage and users' CI run xcodebuild, xcrun, ibtool, momc, coremlc, xcstringstool and the PATH shims). Setup writes a
//! wrapper for each where they are looked for (`exec "<x86sim>" tool NAME "$@"`, the one exception to "no links"):
//! on x86Sim's bin dir, in the Darwin SDK bundle, in a shim dir a caller puts on PATH.
//!
//! A tool is one line in [`TOOLS`]. The dispatch runs before x86sim's config and logging (`main`): xcrun runs
//! thousands of times in one build, so a tool sets up only what it needs itself. A name "FILE@VARIANT" is a tool whose
//! wrapper is named FILE: the same program name doing what one caller's PATH dir did (xcrun@carthage, codesign@lines).
use super::xcodebuild as xb;
use super::{dev_home, sdk_bundle};
use anyhow::{Context, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Where a tool's wrapper goes
#[derive(Debug, Clone, Copy)]
pub enum Place {
    /// x86Sim's bin dir for users and CI (dev_home()/bin: xcodebuild, xcrun, xcode-select, fastlane, Xcode's libtool)
    Bin,
    /// the SDK bundle's Developer/usr/bin (Xcode's; `xcode-select -p` points there)
    SdkDeveloper,
    /// every platform's Developer/usr/bin in the SDK bundle (Swift Build and xtool look for ibtool, momc, ... there)
    SdkPlatforms,
    /// a shim dir a caller puts first on PATH: dev_home()/shims/NAME (xcbuild, CocoaPods, Carthage, ...)
    Shims(&'static str),
    /// a fixed dir its own setup step writes the wrapper into (the `pod` wrapper in the CocoaPods home)
    Dir(fn() -> PathBuf),
}

/// A program run by name
pub struct Tool {
    /// what `x86sim tool` takes; its wrapper's file name is the part before any "@"
    pub name: &'static str,
    pub places: &'static [Place],
    /// the tool's main: its arguments (after the name); returns the exit status
    pub run: fn(Vec<OsString>) -> Result<i32>,
}

/// Every tool. Add one line per tool; its module owns the rest.
pub const TOOLS: &[Tool] = &[
    Tool { name: "pod", places: &[Place::Dir(super::setup::pods::bin_dir)], run: super::setup::pods::run },
    Tool { name: "xcbuild", places: &[], run: super::xcbuild::run },
    Tool { name: "intentbuilderc", places: &[Place::Shims("apple-tool-lines")], run: super::intentbuilder::run },
    Tool { name: "plutil", places: &[Place::Shims("cocoapods")], run: super::shims::plutil },
    Tool { name: "ditto", places: &[Place::Shims("cocoapods")], run: super::shims::ditto },
    Tool { name: "tar", places: &[Place::Shims("cocoapods")], run: super::shims::tar },
    Tool { name: "clang@cocoapods", places: &[Place::Shims("cocoapods")], run: super::shims::clang_pods },
    Tool { name: "cc@cocoapods", places: &[Place::Shims("cocoapods")], run: |a| super::shims::cc_pods("cc", a) },
    Tool { name: "PlistBuddy", places: &[Place::Shims("cocoapods")], run: super::plistbuddy::run },
    Tool { name: "command", places: &[Place::Shims("cocoapods")], run: super::shims::command },
    Tool { name: "codesign@cocoapods", places: &[Place::Shims("cocoapods")], run: super::shims::codesign },
    Tool { name: "codesign@flutter", places: &[Place::Shims("flutter"), Place::Dir(super::nosdk::shims_dir)], run: super::shims::codesign_flutter },
    Tool { name: "xcodebuild@flutter", places: &[Place::Shims("flutter")], run: super::shims::xcodebuild_flutter },
    Tool { name: "strip", places: &[Place::Shims("flutter")], run: super::shims::strip },
    Tool { name: "install_name_tool", places: &[Place::Shims("flutter")], run: super::shims::install_name_tool },
    Tool { name: "clang", places: &[Place::Shims("flutter/clang-darwin.d")], run: super::shims::clang },
    Tool { name: "clang++", places: &[Place::Shims("flutter/clang-darwin.d")], run: super::shims::clangxx },
    Tool { name: "dsymutil", places: &[Place::Shims("flutter")], run: super::shims::dsymutil },
    Tool { name: "ld", places: &[Place::Shims("flutter")], run: super::shims::ld },
    Tool { name: "lipo", places: &[Place::Shims("flutter"), Place::Shims("carthage")], run: super::shims::lipo },
    Tool { name: "otool", places: &[Place::Shims("flutter")], run: super::shims::otool },
    // the no-Xcode mode: its build commands (wrappers under the sysroot's home, nosdk::write_wrappers) and its shims
    Tool { name: "nosdk", places: &[], run: super::nosdk::run },
    Tool { name: "clang-darwin", places: &[Place::Dir(super::nosdk::shims_dir)], run: super::nosdk::shims::clang_darwin },
    Tool { name: "xcrun@nosdk", places: &[Place::Dir(super::nosdk::shims_dir)], run: super::nosdk::shims::xcrun },
    Tool { name: "xcodebuild@nosdk", places: &[Place::Dir(super::nosdk::shims_dir)], run: super::nosdk::shims::xcodebuild },
    Tool { name: "lipo@nosdk", places: &[Place::Dir(super::nosdk::shims_dir)], run: super::nosdk::shims::lipo },
    Tool { name: "otool@nosdk", places: &[Place::Dir(super::nosdk::shims_dir)], run: super::nosdk::shims::otool },
    Tool { name: "install_name_tool@nosdk", places: &[Place::Dir(super::nosdk::shims_dir)], run: super::nosdk::shims::install_name_tool },
    Tool { name: "strip@nosdk", places: &[Place::Dir(super::nosdk::shims_dir)], run: super::nosdk::shims::strip },
    Tool { name: "dsymutil@nosdk", places: &[Place::Dir(super::nosdk::shims_dir)], run: super::nosdk::shims::dsymutil },
    Tool { name: "ld@nosdk", places: &[Place::Dir(super::nosdk::shims_dir)], run: super::nosdk::shims::ld },
    // cargo's linker and cc-rs's compiler for the two iOS targets (build/rust.rs)
    Tool { name: "aarch64-apple-ios-sim-cc", places: &[Place::Shims("rust")], run: super::build::rust::cc_sim },
    Tool { name: "aarch64-apple-ios-cc", places: &[Place::Shims("rust")], run: super::build::rust::cc_device },
    // the Mac tools the .NET iOS workload's tasks run (build/dotnet.rs)
    Tool { name: "codesign", places: &[Place::Shims("dotnet")], run: super::build::dotnet::codesign },
    Tool { name: "derq", places: &[Place::Shims("dotnet")], run: super::build::dotnet::derq },
    Tool { name: "xcodebuild", places: &[Place::Bin, Place::SdkDeveloper], run: xb::run },
    Tool { name: "xcode-select", places: &[Place::Bin, Place::SdkDeveloper], run: xb::helpers::xcode_select_main },
    Tool { name: "fastlane", places: &[Place::Bin], run: xb::helpers::fastlane_main },
    Tool { name: "libtool@xcode", places: &[Place::Bin], run: super::xcrun::run_libtool },
    Tool { name: "xcrun", places: &[Place::Bin, Place::Shims("flutter"), Place::Shims("rust")], run: super::xcrun::run },
    Tool { name: "xcrun@carthage", places: &[Place::Shims("carthage")], run: super::xcrun::run_carthage },
    Tool { name: "xcrun@dotnet", places: &[Place::Shims("dotnet")], run: super::xcrun::run_dotnet },
    Tool { name: "xcrun@build", places: &[], run: super::xcrun::run_build },
    Tool { name: "dsymutil@build", places: &[], run: super::shims::dsymutil_build },
    // Swift Build's namespace (macos.rs), their wrappers in a dir of that build's only, bound into the namespace:
    // `swift` in script phases (first on their PATH: Swift Build's universal platform), where `swift run` builds the
    // tool for macOS and runs it under Darling, and `swiftc -sdk <MacOSX SDK>` builds for macOS; binfmt_misc's interpreter for macOS executables (macho); its
    // /usr/bin/grep, with `\d` as BSD grep reads it (PlistBuddy, above, is its /usr/libexec/PlistBuddy too)
    Tool { name: "swift@macos", places: &[], run: super::macos::swift },
    Tool { name: "swiftc@macos", places: &[], run: super::macos::swiftc },
    Tool { name: "binfmt", places: &[], run: super::macos::binfmt },
    Tool { name: "macho", places: &[], run: super::macos::macho },
    Tool { name: "grep@mac", places: &[], run: super::macos::grep },
    Tool { name: "swbuild-events", places: &[Place::Shims("swiftbuild")], run: xb::helpers::swbuild_events_main },
    Tool { name: "manifest-swiftc", places: &[Place::Shims("swiftbuild")], run: xb::manifest::main },
    Tool { name: "xcode-provisioning", places: &[Place::Shims("swiftbuild")], run: xb::helpers::provisioning_main },
    Tool { name: "ld@swiftbuild", places: &[Place::Shims("swiftbuild-bin")], run: xb::helpers::ld_main },
    Tool { name: "codesign@lines", places: &[Place::Shims("apple-tool-lines")], run: xb::helpers::codesign_lines },
    Tool { name: "strip@lines", places: &[Place::Shims("apple-tool-lines")], run: xb::helpers::strip_lines },
    Tool { name: "appintentsmetadataprocessor", places: &[Place::Shims("apple-tool-lines")], run: xb::helpers::metadata_main },
    Tool { name: "appintentsnltrainingprocessor", places: &[Place::Shims("apple-tool-lines")], run: xb::helpers::nltraining_main },
    Tool { name: "appshortcutstringsprocessor", places: &[Place::Shims("apple-tool-lines")], run: xb::helpers::strings_main },
    // Swift Build's ASSETCATALOG_EXEC (swbuild-events sets it): asset symbols as Xcode writes them, the rest sweetpad's
    Tool { name: "actool", places: &[Place::Shims("apple-tool-lines")], run: super::actool::run },
    // embedAndSignAppleFrameworkForXcode of KMP's Xcode script phase (build/kmp.rs; run from Gradle)
    Tool { name: "kmp-xcode", places: &[Place::Shims("kmp")], run: super::build::kmp::xcode_main },
    // the Xcode-project kinds' tools (build/): Carthage and Tuist as the build runs them, NativeScript's CLI for iOS,
    // Unity's libtool (its wrapper written into the exported project)
    Tool { name: "carthage", places: &[], run: super::build::gen::carthage_main },
    Tool { name: "tuist", places: &[], run: super::build::tuist::main },
    Tool { name: "ns", places: &[Place::Shims("nativescript")], run: super::build::shells::ns_main },
    Tool { name: "llvm@swiftbuild", places: &[Place::Shims("swiftbuild")], run: super::shims::llvm_swiftbuild },
    // xcbuild's linker (clang's -fuse-ld): duplicates from static libraries in a -dead_strip link, as Apple's ld takes them
    Tool { name: "ld64.lld@xcbuild", places: &[Place::Shims("xcbuild")], run: super::shims::ld64_xcbuild },
    Tool { name: "libtool", places: &[], run: super::build::shells::libtool },
    Tool { name: "ibtool", places: &[Place::SdkPlatforms], run: super::ib::run },
    Tool { name: "momc", places: &[Place::SdkPlatforms], run: super::momc::run },
    Tool { name: "mapc", places: &[Place::SdkPlatforms], run: super::mapc::run },
    Tool { name: "metal", places: &[Place::SdkDeveloper, Place::SdkPlatforms], run: super::shims::metal },
    Tool { name: "metallib", places: &[Place::SdkDeveloper, Place::SdkPlatforms], run: super::shims::metallib },
    Tool { name: "coremlc", places: &[Place::SdkPlatforms], run: super::coremlc::run },
    // /usr/bin/what for swbuild (bound there by swbuild-events: Swift Build reads coremlc's version with it)
    Tool { name: "what", places: &[], run: super::what::run },
    Tool { name: "xcstringstool", places: &[Place::SdkPlatforms], run: super::xcstrings::run },
    // Swift Build's "Generate AppExtension plist" for ExtensionKit extensions (Xcode's Developer/usr/bin/exutil)
    Tool { name: "exutil", places: &[Place::SdkDeveloper], run: super::exutil::run },
];

/// sweetpad's `tool` run on `argv` (input ours refuses, `note` said why), when Swift Build is installed: its exit status
pub fn sweetpad(tool: &str, argv: &[String], note: &str) -> Option<i32> {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    // Swift Build runs build tasks with its own environment (no swiftbuild dir of its own): setup leaves a `sweetpad` link
    // next to the SDK's tool wrappers
    let mut cands: Vec<PathBuf> = dirs(Place::SdkPlatforms).into_iter().map(|d| d.join("sweetpad")).collect();
    cands.push(super::setup::swiftbuild::swiftbuild_dir().join("current/sweetpad"));
    let exec = |p: &PathBuf| std::fs::metadata(p).is_ok_and(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0);
    let sp = cands.into_iter().find(exec)?;
    eprintln!("{note}");
    // sweetpad is one binary for its tools: it acts as the one argv[0] names
    let real = std::fs::canonicalize(&sp).unwrap_or(sp);
    let st = std::process::Command::new(real).arg0(tool).args(argv).status().ok()?;
    Some(st.code().unwrap_or_else(|| 256 - st.signal().unwrap_or(0)) & 0xff)
}

/// A tool's arguments as text
pub fn strings(argv: Vec<OsString>) -> Vec<String> {
    argv.into_iter().map(|a| a.to_string_lossy().into_owned()).collect()
}

pub fn find(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

/// A tool's wrapper in `dir`, written when missing or stale: its path
pub fn shim_path_in(dir: &Path, name: &str) -> Result<PathBuf> {
    write_wrapper(dir, name)?;
    Ok(dir.join(file_name(name)))
}

/// The file name a tool's wrapper has (its name before any "@")
pub fn file_name(name: &str) -> &str {
    name.split('@').next().unwrap_or(name)
}

/// The wrapper of the tool named NAME in the shim dir DIR (`shim_path("flutter", "strip")`; a NAME with a "/" is in a
/// dir below: "clang-darwin.d/clang"), written when missing; None when no tool goes there
pub fn shim_path(dir: &str, name: &str) -> Option<PathBuf> {
    let (sub, file) = match name.rsplit_once('/') {
        Some((s, f)) => (format!("{dir}/{s}"), f),
        None => (dir.to_string(), name),
    };
    let t = TOOLS.iter().find(|t| file_name(t.name) == file && t.places.iter().any(|p| matches!(p, Place::Shims(d) if *d == sub)))?;
    let d = wrapper_home(dev_home()).join("shims").join(&sub);
    write_wrapper(&d, t.name).ok()?;
    Some(d.join(file))
}

/// The first dir of a place with every wrapper that goes there written: what a caller puts on PATH
pub fn ready(p: Place) -> Result<PathBuf> {
    let d = dirs(p).into_iter().next().context("no such dir")?;
    let same = |q: &Place| std::mem::discriminant(q) == std::mem::discriminant(&p) && !matches!((q, p), (Place::Shims(a), Place::Shims(b)) if *a != b);
    for t in TOOLS.iter().filter(|t| t.places.iter().any(same)) {
        write_wrapper(&d, t.name)?;
    }
    Ok(d)
}

/// `x86sim tool NAME ARGS` (from main, before anything else)
pub fn main(mut args: Vec<OsString>) -> ExitCode {
    // SAFETY: before any thread; `xcrun ... | head` ends quietly
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    if args.is_empty() {
        eprintln!("usage: x86sim tool NAME [ARGS]: {}", TOOLS.iter().map(|t| t.name).collect::<Vec<_>>().join(", "));
        return ExitCode::from(2);
    }
    let name = args.remove(0);
    // `x86sim tool --wrappers DIR`: the bin dir's wrappers (xcodebuild, xcrun, ...) for this x86sim written into DIR (a
    // test's own PATH dir)
    if name == "--wrappers" {
        let Some(dir) = args.first().map(PathBuf::from) else {
            eprintln!("usage: x86sim tool --wrappers DIR");
            return ExitCode::from(2);
        };
        let r = TOOLS.iter().filter(|t| t.places.iter().any(|p| matches!(p, Place::Bin))).try_for_each(|t| write_wrapper(&dir, t.name).map(drop));
        return ExitCode::from(crate::exit::report(r.map(|_| 0)) as u8);
    }
    let Some(t) = name.to_str().and_then(find) else {
        eprintln!("x86sim tool: no tool {}", name.to_string_lossy());
        return ExitCode::from(2);
    };
    // ps / pgrep see the tool's name
    if let Ok(n) = std::ffi::CString::new(file_name(t.name)) {
        // SAFETY: plain libc call with a NUL-terminated name
        unsafe { libc::prctl(libc::PR_SET_NAME, n.as_ptr()) };
    }
    // an error prints as "NAME: why" (an exit::Exit keeps its status)
    ExitCode::from(crate::exit::report((t.run)(args).map_err(|e| e.context(file_name(t.name)))).clamp(0, 255) as u8)
}

/// The directories a place stands for (SdkPlatforms: the platforms the SDK bundle has)
pub fn dirs(p: Place) -> Vec<PathBuf> {
    match p {
        Place::Bin => vec![wrapper_home(dev_home()).join("bin")],
        Place::SdkDeveloper => vec![sdk_bundle().join("Developer/usr/bin")],
        Place::SdkPlatforms => {
            let b = sdk_bundle().join("Developer/Platforms");
            super::platform::ALL.iter().map(|p| b.join(format!("{}.platform", p.dir))).filter(|d| d.is_dir()).map(|d| d.join("Developer/usr/bin")).collect()
        }
        Place::Shims(n) => vec![wrapper_home(dev_home()).join("shims").join(n)],
        Place::Dir(f) => vec![f()],
    }
}

/// The x86sim the wrappers run: the install's stable path (X86SIM_ROOT's build, which an AppImage keeps across
/// versions), else this binary
pub fn exe() -> PathBuf {
    let p = crate::aot::repo_root().join("tools/launcher/target/release/x86sim");
    if p.is_file() {
        p
    } else {
        crate::aot::bin()
    }
}

/// Whether this x86sim keeps the user's wrappers (#456): an installed one, or the one they run already (or none that
/// still exists). Another checkout's (a worktree's) leaves them alone and uses its own.
pub fn owns_wrappers() -> bool {
    let w = std::fs::read_to_string(dev_home().join("bin/xcrun")).unwrap_or_default();
    crate::setup::appimage().is_some() || w.split('"').nth(1).is_none_or(|t| Path::new(t) == exe() || !Path::new(t).exists())
}

/// Where wrappers shared by every x86sim go (`shared`), or this checkout's var/dev-wrappers when it does not own them
pub fn wrapper_home(shared: PathBuf) -> PathBuf {
    if owns_wrappers() {
        shared
    } else {
        crate::aot::repo_root().join("var/dev-wrappers")
    }
}

pub fn wrapper(name: &str) -> String {
    format!("#!/bin/sh\nexec \"{}\" tool {name} \"$@\"\n", exe().display())
}

/// Writes one wrapper (only when its text changed); returns whether it did
pub fn write_wrapper(dir: &Path, name: &str) -> Result<bool> {
    write_file(dir, file_name(name), &wrapper(name))
}

/// Writes an executable DIR/FILE with TEXT (only when its text changed); returns whether it did
pub fn write_file(dir: &Path, file: &str, text: &str) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(file);
    if std::fs::read_to_string(&p).is_ok_and(|s| s == text) {
        return Ok(false);
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = dir.join(format!(".{file}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    // a link or another file there (an older install's) is replaced
    std::fs::rename(&tmp, &p).with_context(|| format!("writing {}", p.display()))?;
    Ok(true)
}

/// Every wrapper an install has, as (required, dir, file, text): the bin and shim dirs (not required: written when
/// used), the SDK bundle's places when it has a Developer dir, a fixed dir once its setup made it (`pod`, the no-Xcode
/// shims), the no-Xcode mode's commands and the Developer dir `xcode-select -p` made
fn targets() -> Vec<(bool, PathBuf, String, String)> {
    // (the shared places only for the x86sim that owns them)
    let own = owns_wrappers();
    let sdk = own && sdk_bundle().join("Developer").is_dir();
    let mut v = vec![];
    for t in TOOLS {
        for &pl in t.places {
            let keep = match pl {
                Place::SdkDeveloper | Place::SdkPlatforms => sdk,
                Place::Dir(f) => own && f().is_dir(),
                Place::Bin | Place::Shims(_) => true,
            };
            let req = !matches!(pl, Place::Bin | Place::Shims(_));
            v.extend(dirs(pl).into_iter().filter(|_| keep).map(|d| (req, d, file_name(t.name).to_string(), wrapper(t.name))));
        }
    }
    if own && super::nosdk::home().is_dir() {
        v.extend(super::nosdk::WRAPPERS.iter().map(|(f, cmd)| {
            let p = super::nosdk::home().join(f);
            (true, p.parent().unwrap().to_path_buf(), p.file_name().unwrap().to_string_lossy().into_owned(), wrapper(&format!("nosdk {cmd}")))
        }));
    }
    let dev = xb::helpers::developer_dir().join("usr/bin");
    if own && dev.is_dir() {
        v.extend(["xcodebuild", "xcode-select"].map(|t| (true, dev.clone(), t.to_string(), wrapper(t))));
    }
    v
}

/// Writes every wrapper an install has (an older install's files and links there replaced: the upgrade from
/// omarchy-apple-dev's, a moved x86Sim); returns how many changed
pub fn write_wrappers() -> Result<usize> {
    targets().iter().try_fold(0, |n, (_, d, f, text)| Ok(n + write_file(d, f, text)? as usize))
}

/// The installed wrappers that are not this x86sim's (`x86sim dev setup repair` rewrites them)
pub fn stale() -> Vec<PathBuf> {
    targets()
        .into_iter()
        .map(|(req, d, f, text)| (req, d.join(f), text))
        .filter(|(req, p, text)| match std::fs::symlink_metadata(p) {
            Ok(m) => m.is_symlink() || std::fs::read_to_string(p).ok().as_ref() != Some(text),
            Err(_) => *req,
        })
        .map(|(_, p, _)| p)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapper_is_one_exec() {
        let w = wrapper("xcrun");
        assert!(w.starts_with("#!/bin/sh\nexec \"/"));
        assert!(w.ends_with("\" tool xcrun \"$@\"\n"));
        assert_eq!(w.lines().count(), 2);
    }

    #[test]
    fn names_are_unique() {
        let mut v: Vec<_> = TOOLS.iter().map(|t| t.name).collect();
        v.sort();
        v.dedup();
        assert_eq!(v.len(), TOOLS.len());
    }

    #[test]
    fn write_once() {
        let d = std::env::temp_dir().join(format!("x86sim-tools-{}", std::process::id()));
        assert!(write_wrapper(&d, "momc").unwrap());
        assert!(!write_wrapper(&d, "momc").unwrap());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(d.join("momc")).unwrap().permissions().mode() & 0o777, 0o755);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
