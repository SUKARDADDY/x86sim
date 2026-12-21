//! The PATH shims: Mac programs that build scripts run by name, answered on Linux. Each is an `x86sim tool` whose
//! wrapper setup puts in a shim dir (tools.rs):
//!   - shims/cocoapods (CocoaPods runs, xcbuild's script phases, Swift Build's): plutil, ditto, command, codesign
//!     (sweetpad's when Swift Build is installed);
//!   - shims/flutter (after those; also Flutter's builds): strip and install_name_tool (LLVM's, then the __LINKEDIT
//!     string pool padded as dyld wants), clang-darwin.d/clang (the toolchain's clang linking with the SDK's ld64.lld),
//!     dsymutil, ld, lipo, otool, codesign (nothing: xtool signs the finished app), xcodebuild (-version from the
//!     SDK; builds go to xcbuild).
use super::tools;
use crate::macho::{le32, le64, Fat, LoadCommand, LoadCommands, MH_MAGIC_64};
use anyhow::{bail, Context, Result};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// exec a program (127 when it can't run, as the shell's exec)
pub(crate) fn exec(prog: impl AsRef<std::ffi::OsStr>, args: &[impl AsRef<std::ffi::OsStr>]) -> Result<i32> {
    let e = Command::new(prog.as_ref()).args(args).exec();
    eprintln!("{}: {e}", prog.as_ref().to_string_lossy());
    Ok(127)
}

/// One line to $XCRUN_SHIM_LOG, when set
pub(crate) fn log(line: &str) {
    if let Some(f) = std::env::var_os("XCRUN_SHIM_LOG").filter(|v| !v.is_empty()) {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// The shim dirs a CocoaPods run and xcbuild's script phases put first on PATH: CocoaPods', then Flutter's
pub fn path_dirs() -> Vec<PathBuf> {
    ["cocoapods", "flutter"].into_iter().map(|d| shim_dir(d).unwrap_or_else(|_| tools::dirs(tools::Place::Shims(d)).remove(0))).collect()
}

/// A shim dir with its wrappers (and those of the dirs below it) written when missing
pub fn shim_dir(dir: &'static str) -> Result<PathBuf> {
    for t in tools::TOOLS {
        for p in t.places {
            if let tools::Place::Shims(d) = *p {
                if d == dir || d.strip_prefix(dir).is_some_and(|r| r.starts_with('/')) {
                    tools::write_wrapper(&tools::dirs(*p)[0], t.name)?;
                }
            }
        }
    }
    Ok(tools::dirs(tools::Place::Shims(dir)).remove(0))
}

/// LLVM's lipo: the Darwin SDK toolset's (every simulator build has the SDK), else llvm-lipo on PATH
pub fn llvm_lipo() -> Option<PathBuf> {
    Some(super::darwin_bundle().join("toolset/bin/lipo")).filter(|p| p.is_file()).or_else(|| on_path("llvm-lipo"))
}

/// A program on PATH
pub fn on_path(name: &str) -> Option<PathBuf> {
    on_path_where(name, |_| true)
}

/// The `swift` on PATH that is no x86Sim wrapper (any x86sim's `swift@macos`, first on the PATH of Swift Build's
/// script phases in its namespace, macos.rs)
pub fn real_swift() -> Option<PathBuf> {
    real("swift")
}

/// The `swiftc` on PATH that is no x86Sim wrapper (`swiftc@macos`, as `swift@macos`)
pub fn real_swiftc() -> Option<PathBuf> {
    real("swiftc")
}

fn real(name: &str) -> Option<PathBuf> {
    let tail = format!(" tool {name}@macos \"$@\"\n");
    on_path_where(name, |p| !(p.metadata().is_ok_and(|m| m.len() < 4096) && std::fs::read_to_string(p).is_ok_and(|s| s.starts_with("#!/bin/sh\nexec ") && s.ends_with(&tail))))
}

fn on_path_where(name: &str, keep: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join(name))
        .find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) && keep(p))
}

/// The Swift toolchain's bin dir (where `swift` on PATH really is)
pub fn toolchain() -> PathBuf {
    // the Swift `x86sim dev setup swift` installs, which env() puts on PATH, when this process's PATH has none (a
    // build started from a shell that never sourced `x86sim dev env`)
    let managed = super::dev_home().join("swift/usr/bin/swift");
    let swift = real_swift().or_else(|| managed.is_file().then_some(managed)).unwrap_or_else(|| "/usr/bin/swift".into());
    std::fs::canonicalize(&swift).unwrap_or(swift).parent().map(Path::to_path_buf).unwrap_or_default()
}

// ------------------------------------------------------------------------------------------------ CocoaPods'

/// codesign for CocoaPods' embed scripts (linux.rb makes them call it by name): sweetpad's when Swift Build is
/// installed, else nothing to do (Swift Build signs the app itself)
pub fn codesign(args: Vec<OsString>) -> Result<i32> {
    match super::setup::swiftbuild::sweetpad() {
        Some(sp) => {
            let real = std::fs::canonicalize(&sp).unwrap_or(sp);
            let e = Command::new(&real).arg0("codesign").args(args).exec();
            Err(e).with_context(|| real.display().to_string())
        }
        None => Ok(0),
    }
}

/// macOS has /usr/bin/command (the shell builtin as a program): Ruby's `command -v ccache` (React Native's Podfile
/// helpers) runs it without a shell
pub fn command(args: Vec<OsString>) -> Result<i32> {
    exec("/bin/sh", &[vec![OsString::from("-c"), "command \"$@\"".into(), "command".into()], args].concat())
}

/// ditto SRC... DST (CocoaPods' "Copy generated compatibility header"): a file copied, or a directory's contents merged
/// into DST, DST's parents made; -V and the resource-fork options are ignored
/// `tar` as a Mac's (bsdtar, libarchive's): the host's bsdtar when it has one, else GNU tar without its warnings about
/// the extended headers macOS writes (LIBARCHIVE.xattr.com.apple.provenance, ...), which bsdtar reads quietly. Scripts
/// read what tar prints together with its warnings: Expo's precompiled modules (`Open3.capture2e('tar', 'xOzf', ...)`
/// in pod install) parsed the warnings as part of an XCFramework's Info.plist. GNU tar takes the option from
/// TAR_OPTIONS: old-style options ("tzf") must come first on its command line
pub fn tar(args: Vec<OsString>) -> Result<i32> {
    let shims = super::tools::dirs(super::tools::Place::Shims("cocoapods"));
    let not_ours = |p: &Path| !shims.iter().any(|d| p.starts_with(d));
    if let Some(bsd) = on_path_where("bsdtar", not_ours) {
        return exec(bsd, &args);
    }
    let Some(gnu) = on_path_where("tar", not_ours) else {
        eprintln!("tar: no tar on PATH");
        return Ok(127);
    };
    let opts = std::env::var("TAR_OPTIONS").unwrap_or_default();
    let e = Command::new(&gnu).args(&args).env("TAR_OPTIONS", format!("{opts} --warning=no-unknown-keyword").trim_start()).exec();
    eprintln!("{}: {e}", gnu.display());
    Ok(127)
}

/// `clang` / `cc` for what CocoaPods runs (a pod's prepare_command, a Podfile hook): the host's compiler, but a
/// `-dynamiclib` with no target, which only Apple's clang takes (on a Mac it makes a macOS dylib), is built as one
/// for macOS with the Darwin SDK and its ld64.lld. Expo's ExpoModulesJSI stamps such a stub into its xcframework so
/// CocoaPods sees a dynamic framework (`echo "" | clang -x c - -dynamiclib -o ... -install_name ...`); the host's clang
/// linked an executable instead ("undefined reference to 'main'")
pub fn clang_pods(args: Vec<OsString>) -> Result<i32> {
    cc_pods("clang", args)
}

pub fn cc_pods(name: &str, args: Vec<OsString>) -> Result<i32> {
    let a = strings(args.clone());
    let targeted = a.iter().any(|x| matches!(x.as_str(), "-target" | "--target" | "-arch" | "-isysroot") || x.starts_with("--target=") || x.starts_with("-target="));
    if a.iter().any(|x| x == "-dynamiclib") && !targeted {
        let sdk = super::sdk_path(&super::darwin_bundle(), "MacOSX");
        let mac: Vec<OsString> = vec![
            "-target".into(),
            format!("{}{}", super::macos::TRIPLE, super::macos::MACOS_MIN).into(),
            "-isysroot".into(),
            sdk.into(),
            format!("-fuse-ld={}", super::darwin_bundle().join("toolset/bin/ld64.lld").display()).into(),
            "-mlinker-version=1200".into(),
        ];
        return exec(toolchain().join("clang"), &[mac, args].concat());
    }
    let shims = super::tools::dirs(super::tools::Place::Shims("cocoapods"));
    let Some(real) = on_path_where(name, |p: &Path| !shims.iter().any(|d| p.starts_with(d))) else {
        eprintln!("{name}: no {name} on PATH");
        return Ok(127);
    };
    exec(real, &args)
}

pub fn ditto(args: Vec<OsString>) -> Result<i32> {
    const SKIP: &[&str] = &["-V", "-v", "--rsrc", "--norsrc", "--extattr", "--noextattr", "--qtn", "--noqtn", "--acl", "--noacl", "--keepParent", "-x", "-c", "-k"];
    let mut a: Vec<OsString> = args.into_iter().filter(|a| !a.to_str().is_some_and(|s| SKIP.contains(&s))).collect();
    if a.len() < 2 {
        eprintln!("usage: ditto SRC ... DST");
        return Ok(64);
    }
    let dst = PathBuf::from(a.pop().unwrap());
    let cp = |args: &[&std::ffi::OsStr]| super::exit_code(Command::new("cp").args(args));
    for src in a {
        let s = Path::new(&src);
        let rc = if s.is_dir() {
            std::fs::create_dir_all(&dst)?;
            cp(&["-a".as_ref(), s.join(".").as_os_str(), dst.join("").as_os_str()])?
        } else if dst.is_dir() {
            cp(&["-pL".as_ref(), &src, dst.join("").as_os_str()])?
        } else {
            std::fs::create_dir_all(dst.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?;
            cp(&["-pL".as_ref(), &src, dst.as_os_str()])?
        };
        if rc != 0 {
            return Ok(rc);
        }
    }
    Ok(0)
}

// ------------------------------------------------------------------------------------------------ plutil

const PLUTIL_USAGE: &str = "plutil (x86Sim): -lint, -p, -convert xml1|binary1|json [-o out|-e ext], -extract keypath fmt [-o out] [-raw], \
-replace / -insert keypath -type value (or -bool -integer -float -string -date -data -xml -json), -remove keypath, -create xml1|binary1. \
Key paths use dots; array members are numbers.";

use crate::mksimdevice::sorted;
use crate::dev::tools::strings;
use plist::Value as P;

/// A plist (XML or binary) or JSON file ("-": stdin)
fn load(path: &str) -> Result<P> {
    let data = if path == "-" {
        let mut v = vec![];
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut v)?;
        v
    } else {
        std::fs::read(path).with_context(|| path.to_string())?
    };
    if data.trim_ascii_start().first().is_some_and(|c| b"{[".contains(c)) {
        // (in the file's order; null has no plist form)
        if let Ok(v) = serde_json::from_slice::<P>(&data) {
            return Ok(v);
        }
    }
    plist::from_bytes(&data).with_context(|| format!("{path}: not a property list"))
}

/// a plist as JSON, dictionaries in their order
struct Json<'a>(&'a P);

impl serde::Serialize for Json<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error, SerializeMap, SerializeSeq};
        match self.0 {
            P::Dictionary(d) => {
                let mut m = s.serialize_map(Some(d.len()))?;
                d.iter().try_for_each(|(k, v)| m.serialize_entry(k, &Json(v)))?;
                m.end()
            }
            P::Array(a) => {
                let mut q = s.serialize_seq(Some(a.len()))?;
                a.iter().try_for_each(|v| q.serialize_element(&Json(v)))?;
                q.end()
            }
            P::Boolean(b) => s.serialize_bool(*b),
            P::Integer(i) => match i.as_signed() {
                Some(i) => s.serialize_i64(i),
                None => s.serialize_u64(i.as_unsigned().unwrap_or(0)),
            },
            P::Real(r) => s.serialize_f64(*r),
            P::String(t) => s.serialize_str(t),
            P::Date(d) => s.serialize_str(&d.to_xml_format()),
            _ => Err(S::Error::custom("invalid object in plist for destination format")),
        }
    }
}

/// str() of a scalar as Python printed it
fn scalar(v: &P) -> String {
    match v {
        P::String(s) => s.clone(),
        P::Boolean(b) => if *b { "True" } else { "False" }.into(),
        P::Integer(i) => i.to_string(),
        P::Real(r) if r.fract() == 0.0 && r.abs() < 1e16 => format!("{r:.1}"),
        P::Real(r) => r.to_string(),
        P::Date(d) => d.to_xml_format().replace('T', " ").trim_end_matches('Z').to_string(),
        // Python's bytes repr
        P::Data(d) => {
            let body: String = d
                .iter()
                .map(|&c| match c {
                    b'\\' => "\\\\".into(),
                    b'\'' => "\\'".into(),
                    b'\t' => "\\t".into(),
                    b'\n' => "\\n".into(),
                    b'\r' => "\\r".into(),
                    0x20..0x7f => (c as char).to_string(),
                    c => format!("\\x{c:02x}"),
                })
                .collect();
            format!("b'{body}'")
        }
        v => format!("{v:?}"),
    }
}

fn dump(v: &P, fmt: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    let mut out = vec![];
    match fmt {
        "json" => serde_json::to_writer(&mut out, &Json(v))?,
        // (keys sorted at every level: plistlib writes them so)
        "binary1" => plist::to_writer_binary(&mut out, &sorted(v.clone()))?,
        "xml1" => out = crate::mksimdevice::xml(v.clone())?,
        "raw" => match v {
            P::Boolean(b) => out.extend(if *b { "true" } else { "false" }.bytes()),
            P::Data(d) => out.extend(base64::engine::general_purpose::STANDARD.encode(d).bytes()),
            P::Dictionary(_) | P::Array(_) => bail!(crate::exit::Exit(1, "-raw needs a string, number, boolean, date or data value".into())),
            v => out.extend(scalar(v).bytes()),
        },
        f => bail!(crate::exit::Exit(1, format!("format {f} is not supported here"))),
    }
    Ok(out)
}

fn write(out: &str, data: &[u8]) -> Result<()> {
    if out == "-" {
        let mut o = std::io::stdout().lock();
        o.write_all(data)?;
        if !data.ends_with(b"\n") {
            o.write_all(b"\n")?;
        }
        Ok(())
    } else {
        std::fs::write(out, data).with_context(|| out.to_string())
    }
}

fn pretty(v: &P, ind: usize) -> String {
    let pad = "  ".repeat(ind);
    match v {
        P::Dictionary(d) => {
            let mut keys: Vec<&String> = d.keys().collect();
            keys.sort();
            let items: String = keys.iter().map(|k| format!("{pad}  \"{k}\" => {}\n", pretty(&d[k.as_str()], ind + 1))).collect();
            format!("{{\n{items}{pad}}}")
        }
        P::Array(a) => format!("[\n{}{pad}]", a.iter().enumerate().map(|(i, x)| format!("{pad}  {i} => {}\n", pretty(x, ind + 1))).collect::<String>()),
        P::Boolean(b) => b.to_string(),
        P::String(s) => format!("\"{s}\""),
        v => scalar(v),
    }
}

fn index(s: &str, len: usize) -> Option<usize> {
    let i: i64 = s.trim().parse().ok()?;
    let i = if i < 0 { len as i64 + i } else { i };
    (0..len as i64).contains(&i).then_some(i as usize)
}

/// The value at a dotted key path (array members by number)
fn walk<'a>(mut cur: &'a mut P, parts: &[&str]) -> Option<&'a mut P> {
    for p in parts {
        cur = match cur {
            P::Array(a) => {
                let i = index(p, a.len())?;
                &mut a[i]
            }
            P::Dictionary(d) => d.get_mut(p)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn typed(kind: &str, val: &str) -> Result<P> {
    use base64::Engine;
    Ok(match kind {
        "bool" => P::Boolean(matches!(val.to_lowercase().as_str(), "yes" | "true" | "1")),
        "integer" => P::Integer(val.trim().replace('_', "").parse::<i64>().with_context(|| format!("invalid integer {val:?}"))?.into()),
        "float" => P::Real(val.trim().parse().with_context(|| format!("invalid float {val:?}"))?),
        "string" => P::String(val.into()),
        "date" => P::Date(plist::Date::from_xml_format(val).or_else(|_| plist::Date::from_xml_format(&format!("{val}T00:00:00Z"))).map_err(|_| anyhow::anyhow!("invalid date {val:?}"))?),
        "data" => P::Data(base64::engine::general_purpose::STANDARD.decode(val.trim())?),
        "xml" => plist::from_bytes(val.as_bytes())?,
        "json" => serde_json::from_str(val)?,
        "dictionary" => P::Dictionary(Default::default()),
        "array" => P::Array(vec![]),
        k => bail!(crate::exit::Exit(1, format!("unknown type {k}"))),
    })
}

/// Takes `-o FILE` out of args
fn take_out(rest: &mut Vec<String>) -> Option<String> {
    let i = rest.iter().position(|a| a == "-o")?;
    let o = rest.get(i + 1).cloned();
    rest.drain(i..(i + 2).min(rest.len()));
    o
}

/// plutil, the subset build scripts use (Expo's autolinking, React Native's and CocoaPods' script phases)
pub fn plutil(argv: Vec<OsString>) -> Result<i32> {
    let a = strings(argv);
    let Some((cmd, args)) = a.split_first() else {
        eprintln!("{PLUTIL_USAGE}");
        return Ok(64);
    };
    let fail = |m: String| -> Result<i32> {
        eprintln!("{m}");
        Ok(1)
    };
    match cmd.as_str() {
        "-help" => println!("{PLUTIL_USAGE}"),
        "-lint" => {
            let mut rc = 0;
            for f in args.iter().filter(|x| !x.starts_with('-')) {
                match load(f) {
                    Ok(_) => println!("{f}: OK"),
                    Err(e) => {
                        println!("{f}: {}", e.root_cause());
                        rc = 1;
                    }
                }
            }
            return Ok(rc);
        }
        "-p" => {
            for f in args {
                println!("{}", pretty(&load(f)?, 0));
            }
        }
        "-create" => write(args.get(1).context("-create FORMAT FILE")?, &dump(&P::Dictionary(Default::default()), &args[0])?)?,
        "-convert" => {
            let fmt = args.first().context("-convert FORMAT FILE")?;
            let (mut out, mut ext, mut files) = (None, None, vec![]);
            let mut it = args[1..].iter();
            while let Some(x) = it.next() {
                match x.as_str() {
                    "-o" => out = it.next(),
                    "-e" => ext = it.next(),
                    "-r" | "-s" | "--" => {}
                    _ => files.push(x),
                }
            }
            for f in files {
                let dest = match (out, ext) {
                    (Some(o), _) => o.clone(),
                    (None, Some(e)) => format!("{}.{e}", super::pypath::splitext(f).0),
                    (None, None) => f.clone(),
                };
                write(&dest, &dump(&load(f)?, fmt)?)?;
            }
        }
        "-extract" => {
            let [kp, fmt, ..] = args else { return fail("plutil: -extract KEYPATH FORMAT FILE".into()) };
            let mut rest: Vec<String> = args[2..].to_vec();
            let raw = rest.iter().any(|x| x == "-raw");
            rest.retain(|x| x != "-raw" && x != "-expect");
            let out = take_out(&mut rest);
            let f = rest.last().context("no file")?;
            let mut root = load(f)?;
            let parts: Vec<&str> = if kp.is_empty() { vec![] } else { kp.split('.').collect() };
            let Some(v) = walk(&mut root, &parts) else {
                return fail(format!("{f}: Could not extract value, error: No value at that key path or invalid key path: {kp}"));
            };
            write(out.as_deref().unwrap_or("-"), &dump(v, if raw { "raw" } else { fmt })?)?;
        }
        "-replace" | "-insert" | "-remove" => {
            let kp = args.first().context("KEYPATH")?;
            let mut rest: Vec<String> = args[1..].to_vec();
            let out = take_out(&mut rest);
            let f = rest.last().context("no file")?.clone();
            let mut root = load(&f)?;
            let head: Vec<u8> = std::fs::read(&f).map(|d| d.into_iter().take(8).collect()).unwrap_or_default();
            let in_fmt = if head.starts_with(b"bplist") {
                "binary1"
            } else if head.trim_ascii_start().first().is_some_and(|c| b"{[".contains(c)) {
                "json"
            } else {
                "xml1"
            };
            let parts: Vec<&str> = if kp.is_empty() { vec![] } else { kp.split('.').collect() };
            let (last, up) = parts.split_last().context("an empty key path")?;
            let parent = walk(&mut root, up).with_context(|| format!("{f}: no value at {kp}"))?;
            if cmd == "-remove" {
                match parent {
                    P::Array(a) => {
                        let i = index(last, a.len()).context("index out of range")?;
                        a.remove(i);
                    }
                    P::Dictionary(d) => {
                        d.remove(last);
                    }
                    _ => bail!("{f}: {kp}: not in a dictionary or array"),
                }
            } else {
                let val = if rest[0] == "-type" {
                    typed(rest.get(1).context("-type TYPE")?, if rest.len() > 3 { &rest[2] } else { "" })?
                } else {
                    typed(rest[0].trim_start_matches('-'), if rest.len() > 2 { &rest[1] } else { "" })?
                };
                match parent {
                    P::Array(a) => match last.trim().parse::<usize>() {
                        _ if last.is_empty() => a.push(val),
                        Ok(i) if i >= a.len() => a.push(val),
                        Ok(i) if cmd == "-insert" => a.insert(i, val),
                        Ok(i) => a[i] = val,
                        Err(e) => bail!("{f}: {last}: {e}"),
                    },
                    P::Dictionary(d) => {
                        if cmd == "-insert" && d.contains_key(last) {
                            return fail(format!("{f}: Could not modify plist, error: Value already exists at key path {kp}"));
                        }
                        d.insert(last.to_string(), val);
                    }
                    _ => bail!("{f}: {kp}: not in a dictionary or array"),
                }
            }
            write(out.as_deref().unwrap_or(&f), &dump(&root, in_fmt)?)?;
        }
        c => {
            eprintln!("plutil: {c} is not supported here");
            return Ok(64);
        }
    }
    Ok(0)
}

// ------------------------------------------------------------------------------------------------ Flutter's / LLVM's

/// Flutter ad hoc signs frameworks mid-build; xtool signs the finished app
pub fn codesign_flutter(args: Vec<OsString>) -> Result<i32> {
    log(&format!("codesign {}", strings(args).join(" ")));
    Ok(0)
}

/// The toolchain's clang, linking with the SDK bundle's ld64.lld (the toolchain's lld refuses iOS; without
/// -mlinker-version clang assumes an old linker and leaves out -platform_version); the platform from -isysroot's SDK
/// when the arguments name no target, as Apple's clang
pub fn clang(args: Vec<OsString>) -> Result<i32> {
    clang_driver("clang", args)
}

/// clang++ beside it (`xcrun -find clang++`): C++ links get libc++, and CMake finds its Objective-C++ compiler there
pub fn clangxx(args: Vec<OsString>) -> Result<i32> {
    clang_driver("clang++", args)
}

fn clang_driver(name: &str, args: Vec<OsString>) -> Result<i32> {
    let ld = format!("-fuse-ld={}", super::darwin_bundle().join("toolset/bin/ld64.lld").display());
    let target = super::xcrun::sysroot_target(&strings(args.clone())).map_or(vec![], |t| t.map(OsString::from).to_vec());
    exec(toolchain().join(name), &[vec![OsString::from(ld), "-mlinker-version=1200".into()], target, args].concat())
}

pub fn dsymutil(args: Vec<OsString>) -> Result<i32> {
    exec(super::darwin_bundle().join("toolset/bin/dsymutil"), &args)
}

/// The second line of build/linux-bin/dsymutil (the wrapper of [`dsymutil_build`]), by which it skips itself
const DSYMUTIL_BUILD: &str = "# x86Sim: dsymutil for the Linux build";

/// `x86sim tool dsymutil@build` (build/linux-bin/dsymutil, x86Sim's own build): the dsymutil on PATH, else LLVM's
/// versioned one. Debian's and Ubuntu's llvm-<N> packages install it as dsymutil-<N> (the plain name comes with their
/// llvm package only); the one of clang's version is taken, else the newest.
pub fn dsymutil_build(args: Vec<OsString>) -> Result<i32> {
    let dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    let clang = Command::new("clang").arg("--version").output().ok().and_then(|o| {
        let t = String::from_utf8_lossy(&o.stdout).into_owned();
        t.split("clang version ").nth(1)?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    });
    match pick_dsymutil(&dirs, clang) {
        Some(p) => exec(p, &args),
        None => {
            eprintln!("dsymutil (linux): none on PATH (LLVM's llvm package, or llvm-<N>'s dsymutil-<N>)");
            Ok(127)
        }
    }
}

/// A dsymutil in DIRS that is not a build/linux-bin wrapper (any checkout's: comparing paths missed a PATH entry with
/// a trailing slash or two checkouts' linux-bin, which ran wrappers forever), else dsymutil-<clang's version>, else
/// the newest dsymutil-<N>
fn pick_dsymutil(dirs: &[PathBuf], clang: Option<u32>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let exe = |p: &Path| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let wrapper = |p: &Path| {
        use std::io::Read;
        let mut head = vec![];
        let _ = std::fs::File::open(p).and_then(|f| f.take(512).read_to_end(&mut head));
        head.split(|&c| c == b'\n').nth(1).is_some_and(|l| l.starts_with(DSYMUTIL_BUILD.as_bytes()))
    };
    if let Some(p) = dirs.iter().map(|d| d.join("dsymutil")).find(|p| exe(p) && !wrapper(p)) {
        return Some(p);
    }
    let mut best: Option<(u32, PathBuf)> = None;
    for d in dirs {
        let mut found: Vec<(u32, PathBuf)> = std::fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some((e.file_name().to_str()?.strip_prefix("dsymutil-")?.parse().ok()?, e.path())))
            .filter(|(_, p)| exe(p))
            .collect();
        found.sort_by(|a, b| a.1.cmp(&b.1));
        for (v, p) in found {
            if Some(v) == clang {
                return Some(p);
            }
            if best.as_ref().is_none_or(|b| v > b.0) {
                best = Some((v, p));
            }
        }
    }
    best.map(|b| b.1)
}

/// ld on the shims' PATH: ld64.lld, but a Linux host link (clang linking a SwiftPM manifest from a script phase) goes
/// to the system ld
pub fn ld(args: Vec<OsString>) -> Result<i32> {
    let a = strings(args.clone());
    if !host_link(&a) {
        return exec(super::darwin_bundle().join("toolset/bin/ld64.lld"), &args);
    }
    super::xcodebuild::helpers::host_ld(&a)
}

/// Not ld64's arguments, nor only its version query
pub fn host_link(a: &[String]) -> bool {
    !(a.is_empty() || a.iter().all(|x| matches!(x.as_str(), "-v" | "-version_details")) || super::xcodebuild::helpers::darwin_link(a))
}

/// sweetpad's LLVM ($SWEETPAD_LLVM, set by the xcodebuild stand-in): what its sdk-ld64.lld and sdk-dsymutil run. A
/// link (it has -platform_version, or -dylib / -execute / -bundle / -r) goes to ld64.lld with two changes: Xcode 27
/// links a Debug app extension's code as <Name>.debug.dylib with `-alias <entry> ___debug_main_executable_dylib_entry_point`,
/// the entry (_NSExtensionMain, _WKExtensionMain, ...) being a system dylib's symbol: Apple's ld64 aliases it, lld
/// refuses ("aliasing to symbols of kind 3"). Each such alias becomes a one-branch trampoline object of that name,
/// which the stub executable calls the same way; and a -dead_strip link lets duplicates from static libraries through
/// as Apple's ld does (link_dead_strip). Anything else is dsymutil, unchanged.
pub fn llvm_swiftbuild(args: Vec<OsString>) -> Result<i32> {
    let real = match std::env::var_os("X86SIM_SWEETPAD_LLVM").filter(|v| !v.is_empty()) {
        Some(r) => PathBuf::from(r),
        None => {
            let sp = super::setup::swiftbuild::sweetpad().context("Swift Build is not installed: x86sim dev setup swiftbuild")?;
            std::fs::canonicalize(&sp).unwrap_or(sp).parent().unwrap_or(Path::new(".")).join("libexec/sweetpad/llvm")
        }
    };
    let mut a = strings(args);
    if !a.iter().any(|x| matches!(x.as_str(), "-platform_version" | "-dylib" | "-execute" | "-bundle" | "-r")) {
        let e = Command::new(&real).arg0("dsymutil").args(&a).exec();
        return Err(e).with_context(|| real.display().to_string());
    }
    let val = |k: &str, n: usize| a.iter().position(|x| x == k).and_then(|i| a.get(i + 1 + n)).cloned();
    let arch = link_arch(&a);
    let triple = match (val("-platform_version", 0), val("-platform_version", 1)) {
        (Some(p), Some(min)) => {
            let (os, sim) = p.strip_suffix("-simulator").map_or((p.as_str(), ""), |o| (o, "-simulator"));
            let os = if os == "visionos" { "xros" } else { os };
            format!("{arch}-apple-{os}{min}{sim}")
        }
        _ => format!("{arch}-apple-ios17.0-simulator"),
    };
    let mut i = 0;
    let mut n = 0;
    while i + 2 < a.len() {
        if a[i] == "-alias" && a[i + 2] == "___debug_main_executable_dylib_entry_point" && a[i + 1] != "_main" {
            let (entry, name) = (a[i + 1].clone(), a[i + 2].clone());
            let jump = if arch.starts_with("x86_64") { "jmp" } else { "b" };
            // the same for every link of this target and entry: kept, made once (a rename: no half-written file)
            let dir = super::dev_home().join("cache/ld-entry");
            std::fs::create_dir_all(&dir)?;
            let obj = dir.join(format!("{triple}-{entry}.o"));
            if !obj.is_file() {
                let tmp = dir.join(format!(".{}-{n}", std::process::id()));
                std::fs::write(tmp.with_extension("s"), format!(".text\n.globl {name}\n.p2align 2\n{name}:\n  {jump} {entry}\n"))?;
                let st = Command::new(toolchain().join("clang")).args(["-target", &triple, "-c"]).arg(tmp.with_extension("s")).arg("-o").arg(tmp.with_extension("o")).status().context("clang")?;
                let _ = std::fs::remove_file(tmp.with_extension("s"));
                anyhow::ensure!(st.success(), "assembling the {entry} trampoline failed");
                std::fs::rename(tmp.with_extension("o"), &obj)?;
            }
            log(&format!("ld64.lld: -alias {entry} {name} -> {}", obj.display()));
            a.splice(i..i + 3, [obj.display().to_string()]);
            n += 1;
        } else {
            i += 1;
        }
    }
    if a.iter().any(|x| x == "-dead_strip") {
        return link_dead_strip(&real, a);
    }
    let e = Command::new(&real).arg0("ld64.lld").args(&a).exec();
    Err(e).with_context(|| real.display().to_string())
}

/// xcbuild's linker (`x86sim tool xcbuild` gives it to clang as -fuse-ld): the SDK bundle's ld64.lld, where a
/// -dead_strip link lets duplicates from static libraries through as Apple's ld does (link_dead_strip), as Swift
/// Build's links do. An Expo app with two prebuilt Rust libraries (each defines rust_eh_personality) links in Xcode
/// and stopped here on "duplicate symbol: rust_eh_personality"
pub fn ld64_xcbuild(args: Vec<OsString>) -> Result<i32> {
    let real = super::darwin_bundle().join("toolset/bin/ld64.lld");
    let a = strings(args);
    if a.iter().any(|x| x == "-dead_strip") {
        return link_dead_strip(&real, a);
    }
    exec(real, &a)
}

/// The symbols lld reports defined twice, each with its definers ("a.o", "/x/libz.a(m.o)") in load order
fn duplicates(stderr: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = vec![];
    let mut open = false;
    for line in stderr.lines() {
        if let Some((_, sym)) = line.split_once("error: duplicate symbol: ") {
            out.push((sym.into(), vec![]));
            open = true;
        } else if let (true, Some(last)) = (open, out.last_mut()) {
            // with debug info a definer is a source line, then the file on a line of its own
            if let Some(f) = line.strip_prefix(">>> defined in ") {
                last.1.push(f.into());
            } else if let (Some(f), Some(prev)) = (line.strip_prefix(">>>            "), last.1.last_mut()) {
                *prev = f.into();
            } else {
                open = false;
            }
        }
    }
    out
}

/// "/x/libz.a(m.o)" -> ("/x/libz.a", "m.o")
fn archive_member(definer: &str) -> Option<(&str, &str)> {
    let (lib, member) = definer.strip_suffix(')')?.split_once(".a(")?;
    Some((&definer[..lib.len() + 2], member))
}

/// What one lld run said: its exit status, its duplicate-symbol errors (held back, not printed), whether it had
/// errors of another kind (lld stopping at its error limit is not one)
struct Run {
    code: i32,
    held: String,
    other_errors: bool,
}

/// Sorts lld's stderr as it comes: a duplicate-symbol error (its line, its ">>>" definer lines, the blank line after)
/// and lld's "too many errors" are held, every other line printed at once
#[derive(Default)]
struct Sorter {
    held: String,
    in_dup: bool,
    other_errors: bool,
}

impl Sorter {
    /// a line (with its newline): Some(line) to print now, None when held
    fn line<'a>(&mut self, l: &'a str) -> Option<&'a str> {
        if l.contains("error: duplicate symbol: ") {
            self.in_dup = true;
        } else if self.in_dup && !(l.starts_with(">>>") || l.trim().is_empty()) {
            self.in_dup = false;
        }
        // lld stopping at its error limit: held with them (the link may still go through)
        if self.in_dup || l.contains("error: too many errors emitted") {
            self.held.push_str(l);
            return None;
        }
        if l.contains(": error: ") {
            self.other_errors = true;
        }
        Some(l)
    }
}

/// lld with these arguments, its output as usual (stdout as it is, stderr line by line) but for duplicate-symbol errors
fn lld_run(real: &Path, a: &[String]) -> Result<Run> {
    use std::io::BufRead;
    let mut child = Command::new(real).arg0("ld64.lld").args(a).stderr(std::process::Stdio::piped()).spawn().with_context(|| real.display().to_string())?;
    let mut sort = Sorter::default();
    let mut err = std::io::BufReader::new(child.stderr.take().context("lld's stderr")?);
    let mut buf = vec![];
    let mut out = std::io::stderr().lock();
    while err.read_until(b'\n', &mut buf)? > 0 {
        if let Some(l) = sort.line(&String::from_utf8_lossy(&buf)) {
            let _ = out.write_all(l.as_bytes());
        }
        buf.clear();
    }
    let code = child.wait()?.code().unwrap_or(1);
    Ok(Run { code, held: sort.held, other_errors: sort.other_errors })
}

/// `-arch`'s value in a link's arguments (arm64 when it has none)
fn link_arch(a: &[String]) -> String {
    a.iter().position(|x| x == "-arch").and_then(|i| a.get(i + 1)).cloned().unwrap_or_else(|| "arm64".into())
}

/// A -dead_strip link as Apple's ld does it: a symbol defined twice where a definition comes from a static library
/// links, the first definition kept (two object files, or a link without -dead_strip, stay an error). lld refuses
/// them all. The link runs as given (its output as usual); only when it fails on duplicate symbols alone, lld runs once
/// more without -demangle for the raw names, each such definition is made weak in a copy of its library (the link's
/// slice of a universal one), a warning says so (x86Sim's own line: whether Apple's ld prints one too is not checked
/// against a Mac yet), and the link runs again: Element X's two Rust libraries (MatrixRTC, the WYSIWYG composer) both
/// define rust_eh_personality. Any other failure: lld's own messages, from its one run.
fn link_dead_strip(real: &Path, mut a: Vec<String>) -> Result<i32> {
    let arch = link_arch(&a);
    let work = super::dev_home().join(format!("cache/ld-weak/{}", std::process::id()));
    let mut copies: Vec<(String, PathBuf)> = vec![];
    let mut weakened: Vec<(String, String)> = vec![];
    let mut link = || -> Result<i32> {
        loop {
            let run = lld_run(real, &a)?;
            // the names as the link's own messages gave them (demangled with -demangle), with their definers
            let mut shown = duplicates(&run.held);
            let from_libraries = |d: &[(String, Vec<String>)]| d.iter().all(|(_, defs)| defs.iter().any(|f| archive_member(f).is_some()));
            if run.code == 0 || shown.is_empty() || run.other_errors || !from_libraries(&shown) {
                eprint!("{}", run.held);
                return Ok(run.code);
            }
            // only duplicates, each with a static library's definition: lld again for their raw names, every one (the
            // error limit off)
            let raw = Command::new(real)
                .arg0("ld64.lld")
                .args(a.iter().filter(|x| *x != "-demangle"))
                .arg("--error-limit=0")
                .stdout(std::process::Stdio::null())
                .output()
                .with_context(|| real.display().to_string())?;
            let err = String::from_utf8_lossy(&raw.stderr);
            let dups = duplicates(&err);
            let fixes: Option<Vec<(&str, &str, &str)>> = dups
                .iter()
                .map(|(sym, defs)| defs.iter().rev().find_map(|d| archive_member(d)).map(|(lib, m)| (lib, m, sym.as_str())))
                .filter(|f| f.is_none_or(|(lib, m, sym)| !weakened.contains(&(format!("{lib}({m})"), sym.to_string()))))
                .collect();
            let errors = err.lines().filter(|l| l.contains(": error: ")).count();
            let Some(fixes) = fixes.filter(|f| !f.is_empty() && f.len() == errors) else {
                eprint!("{}", run.held);
                return Ok(run.code);
            };
            std::fs::create_dir_all(&work)?;
            let tc = toolchain();
            let ok = |c: &mut Command| c.current_dir(&work).status().is_ok_and(|s| s.success());
            for ((lib, member, sym), (_, defs)) in fixes.into_iter().zip(&dups) {
                let name = shown.iter().position(|(_, d)| d == defs).map_or_else(|| sym.to_string(), |i| shown.remove(i).0);
                eprintln!("ld: warning: duplicate symbol '{name}' in:{}", defs.iter().map(|d| format!("\n    {d}")).collect::<String>());
                let copy = match copies.iter().find(|(l, c)| l == lib || c.as_os_str() == lib) {
                    Some((_, c)) => c.clone(),
                    None => {
                        let file = Path::new(lib).file_name().unwrap().to_string_lossy().into_owned();
                        let c = work.join(format!("{}-{file}", copies.len()));
                        // llvm-ar edits thin archives only
                        let b = std::fs::read(lib).with_context(|| lib.to_string())?;
                        let cpu = if arch.starts_with("x86_64") { 0x0100_0007 } else { 0x0100_000c };
                        let slice = Fat::parse(&b).map(|f| f.archs().find(|x| x.cputype == cpu).map(|x| &b[x.offset as usize..(x.offset + x.size) as usize]));
                        std::fs::write(&c, slice.unwrap_or(Some(&b)).with_context(|| format!("{lib} has no {arch}"))?)?;
                        for x in a.iter_mut() {
                            if x == lib || x.strip_prefix("-l").is_some_and(|l| format!("lib{l}.a") == file) {
                                *x = c.display().to_string();
                            }
                        }
                        copies.push((lib.into(), c.clone()));
                        c
                    }
                };
                anyhow::ensure!(
                    ok(Command::new(tc.join("llvm-ar")).arg("x").arg(&copy).arg(member))
                        && ok(Command::new(tc.join("llvm-objcopy")).arg(format!("--weaken-symbol={sym}")).arg(member))
                        && ok(Command::new(tc.join("llvm-ar")).arg("r").arg(&copy).arg(member)),
                    "weakening {sym} in {lib}({member}) failed"
                );
                let _ = std::fs::remove_file(work.join(member));
                weakened.push((format!("{lib}({member})"), sym.into()));
            }
        }
    };
    let code = link();
    let _ = std::fs::remove_dir_all(&work);
    code
}

/// `metal` / `metallib` for Swift Build's Metal compile and link tasks (it runs them by name from the SDK's
/// Developer/usr/bin; xcrun from the platform's): Apple's own Metal toolchain under Darling (`x86sim dev setup metal`;
/// same output as a Mac's)
pub fn metal(args: Vec<OsString>) -> Result<i32> {
    super::setup::metal::run("metal", &args)
}

pub fn metallib(args: Vec<OsString>) -> Result<i32> {
    super::setup::metal::run("metallib", &args)
}

pub fn lipo(args: Vec<OsString>) -> Result<i32> {
    match llvm_lipo() {
        Some(p) => exec(p, &args),
        None => bail!("no Darwin SDK (x86sim dev setup sdk) and no llvm-lipo on PATH"),
    }
}

pub fn otool(args: Vec<OsString>) -> Result<i32> {
    exec("llvm-otool", &args)
}

/// strip via llvm-strip, then the layout dyld insists on (align()); an image that can't be repaired is left
/// unstripped: larger, but loadable
pub fn strip(args: Vec<OsString>) -> Result<i32> {
    strip_with(args, false)
}

/// strip; `objcopy`: without llvm-strip on the host, `llvm-objcopy -x` (the Swift toolchain ships it; the no-Xcode mode's)
pub(crate) fn strip_with(args: Vec<OsString>, objcopy: bool) -> Result<i32> {
    let a = strings(args.clone());
    // the image: the last argument that is no option and not -o's value; the output: -o's value, else the image
    let (mut input, mut output, mut prev) = (None, None, "");
    for x in &a {
        if prev == "-o" {
            output = Some(x.as_str());
        } else if !x.starts_with('-') {
            input = Some(x.as_str());
        }
        prev = x;
    }
    let input = input.context("no file")?;
    let output = output.unwrap_or(input);
    let keep = std::fs::read(input).with_context(|| input.to_string())?;
    let rc = if objcopy && on_path("llvm-strip").is_none() { super::exit_code(Command::new("llvm-objcopy").args(["-x", input, output]))? } else { super::exit_code(Command::new("llvm-strip").args(&args))? };
    if rc != 0 {
        return Ok(rc);
    }
    if !align(Path::new(output)).unwrap_or(false) {
        std::fs::write(output, keep)?;
        log(&format!("strip: left {output} unstripped (layout could not be repaired)"));
    }
    Ok(0)
}

/// install_name_tool via LLVM, then the layout dyld insists on (the image is the last argument, edited in place)
pub fn install_name_tool(args: Vec<OsString>) -> Result<i32> {
    let rc = super::exit_code(Command::new("llvm-install-name-tool").args(&args))?;
    if rc != 0 {
        return Ok(rc);
    }
    let f = PathBuf::from(args.last().context("no file")?);
    if !align(&f)? {
        eprintln!("macho-align: cannot re-align {}", f.display());
        return Ok(1);
    }
    Ok(0)
}

/// xcodebuild for Flutter, CocoaPods and xcbuild's script phases: -version from the SDK xtool built (Flutter and React
/// Native ask it); -create-xcframework as xcodebuild's (a Podfile's own script runs it); builds of a workspace, a project
/// or a Swift package go to xcbuild
pub fn xcodebuild_flutter(args: Vec<OsString>) -> Result<i32> {
    if args.iter().all(|a| a.is_empty()) || args.iter().any(|a| a == "-version") {
        xcode_version();
        return Ok(0);
    }
    if args.iter().any(|a| a == "-create-xcframework") {
        return super::xcodebuild::archive::create_xcframework(&args.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>());
    }
    super::xcbuild::run(args)
}

/// "Xcode V\nBuild version B" from the SDK xtool built (Flutter and React Native ask it)
pub(crate) fn xcode_version() {
    let (x, b) = super::ship::stamp::xcode_or_default();
    println!("Xcode {x}\nBuild version {b}");
}

// ------------------------------------------------------------------------------------------------ __LINKEDIT alignment

const LC_SEGMENT_64: u32 = 0x19;
const LC_SYMTAB: u32 = 0x2;
const LC_CODE_SIGNATURE: u32 = 0x1D;
const PAGE: u64 = 0x4000;

/// llvm-strip and llvm-install-name-tool put the string pool right after the indirect symbol table (4-byte entries):
/// with an odd count it starts on a 4-byte boundary, and dyld refuses images built against a recent SDK ("mis-aligned
/// LINKEDIT string pool"). Apple's tools pad it to 8; this does. A signed image that needs the padding loses its
/// signature (the padding invalidates it; xtool signs the finished app). Some(None): nothing to do; Some(fixed); None:
/// can't (not a 64-bit image, or the strings not last).
fn align_thin(img: &[u8]) -> Option<Option<Vec<u8>>> {
    if le32(img, 0)? != MH_MAGIC_64 {
        return None;
    }
    let (mut symtab, mut linkedit, mut signature) = (None, None, None);
    let mut cmds = LoadCommands::new(img)?;
    for LoadCommand { off, cmd, .. } in cmds.by_ref() {
        match cmd {
            LC_SYMTAB => symtab = Some(off),
            LC_SEGMENT_64 if img.get(off + 8..off + 24)?.split(|&c| c == 0).next() == Some(b"__LINKEDIT") => linkedit = Some(off),
            LC_CODE_SIGNATURE => signature = Some(off),
            _ => {}
        }
    }
    if cmds.left != 0 {
        return None;
    }
    let (Some(st), Some(le)) = (symtab, linkedit) else { return Some(None) };
    let (stroff, strsize) = (le32(img, st + 16)? as usize, le32(img, st + 20)?);
    let pad = (8 - stroff % 8) % 8;
    if pad == 0 || strsize == 0 {
        return Some(None);
    }
    if let Some(sig) = signature {
        let unsigned = unsign(img, sig, st, le)?;
        return Some(Some(align_thin(&unsigned)?.unwrap_or(unsigned)));
    }
    if stroff + strsize as usize != img.len() {
        return None;
    }
    let mut f = [&img[..stroff], &vec![0; pad], &img[stroff..]].concat();
    f[st + 16..st + 20].copy_from_slice(&((stroff + pad) as u32).to_le_bytes());
    let (vmsize, filesize) = (le64(&f, le + 32)?, le64(&f, le + 48)? + pad as u64);
    f[le + 48..le + 56].copy_from_slice(&filesize.to_le_bytes());
    f[le + 32..le + 40].copy_from_slice(&vmsize.max(filesize.div_ceil(PAGE) * PAGE).to_le_bytes());
    Some(Some(f))
}

/// `img` without its code signature: LC_CODE_SIGNATURE dropped from the load commands and its blob cut off, __LINKEDIT
/// ending with the strings. None unless the signature is the last load command and its blob the end of the file with
/// only zero padding between the strings and it (the layout ld64 and llvm-install-name-tool write).
fn unsign(img: &[u8], sig: usize, st: usize, le: usize) -> Option<Vec<u8>> {
    let (ncmds, sizeofcmds) = (le32(img, 16)?, le32(img, 20)? as usize);
    let size = le32(img, sig + 4)? as usize;
    let (dataoff, datasize) = (le32(img, sig + 8)? as usize, le32(img, sig + 12)? as usize);
    let strend = le32(img, st + 16)? as usize + le32(img, st + 20)? as usize;
    // the strings end after the load commands (a stroff pointing into them would have the cut below index past the end)
    if sig + size != 32 + sizeofcmds || sig < st.max(le) || strend < sig + size || dataoff + datasize != img.len() || strend > dataoff {
        return None;
    }
    if img.get(strend..dataoff)?.iter().any(|&c| c != 0) {
        return None;
    }
    let mut f = img[..strend].to_vec();
    f[sig..sig + size].fill(0);
    f[16..20].copy_from_slice(&(ncmds - 1).to_le_bytes());
    f[20..24].copy_from_slice(&((sizeofcmds - size) as u32).to_le_bytes());
    let filesize = (strend as u64).checked_sub(le64(&f, le + 40)?)?;
    f[le + 48..le + 56].copy_from_slice(&filesize.to_le_bytes());
    Some(f)
}

/// align_thin over a thin or fat file, in place; false when an image can't be fixed (the file is left alone)
pub fn align(path: &Path) -> Result<bool> {
    let data = std::fs::read(path).with_context(|| path.display().to_string())?;
    let Some(fat) = Fat::parse(&data) else {
        return Ok(match align_thin(&data) {
            None => false,
            Some(None) => true,
            Some(Some(f)) => {
                std::fs::write(path, f)?;
                true
            }
        });
    };
    let (wide, esize) = (fat.wide, fat.entry);
    let mut out = data.get(..8 + fat.count.unwrap_or(0) * esize).context("short fat header")?.to_vec();
    let mut changed = false;
    // the header is all there: every entry reads
    for (i, a) in fat.archs().enumerate() {
        let e = 8 + i * esize;
        let (offset, size, al) = (a.offset as usize, a.size as usize, a.align);
        let img = data.get(offset..offset + size).context("fat slice")?;
        let fixed = match align_thin(img) {
            None => return Ok(false),
            Some(f) => f,
        };
        changed |= fixed.is_some();
        let start = out.len().div_ceil(1 << al) * (1 << al);
        out.resize(start, 0);
        let len = fixed.as_ref().map_or(img.len(), Vec::len);
        out.extend(fixed.as_deref().unwrap_or(img));
        let put = |out: &mut Vec<u8>, o: usize, v: u64| {
            if wide {
                out[o..o + 8].copy_from_slice(&v.to_be_bytes())
            } else {
                out[o..o + 4].copy_from_slice(&(v as u32).to_be_bytes())
            }
        };
        put(&mut out, e + 8, start as u64);
        put(&mut out, e + if wide { 16 } else { 12 }, len as u64);
    }
    if changed {
        std::fs::write(path, out)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ld_host_or_darwin() {
        let v = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        // clang's link of a SwiftPM manifest for the Linux host
        assert!(host_link(&v("-pie --hash-style=gnu --build-id --eh-frame-hdr -m elf_x86_64 -dynamic-linker /lib64/ld-linux-x86-64.so.2 -o m /usr/lib64/crt1.o m.o --as-needed -lgcc_s --no-as-needed -lc")));
        assert!(!host_link(&v("-demangle -dynamic -arch arm64 -platform_version ios-simulator 17.0 27.0 -syslibroot /S -o a a.o")));
        assert!(!host_link(&v("-v")));
        assert!(!host_link(&[]));
        let rsp = std::env::temp_dir().join(format!("x86sim-ld-{}.rsp", std::process::id()));
        std::fs::write(&rsp, "\"-arch\"\narm64\n-dylib\n").unwrap();
        assert!(!host_link(&[format!("@{}", rsp.display())]));
        std::fs::remove_file(&rsp).unwrap();
    }

    #[test]
    fn lld_duplicates() {
        let err = "ld64.lld: warning: auto-linked framework not found for -framework UIUtilities\n\
ld64.lld: error: duplicate symbol: _rust_eh_personality\n\
>>> defined in /d/libmatrix_rtc_ffi.a(matrix_rtc_ffi.cgu.0.rcgu.o)\n\
>>> defined in map.rs:106 (/rustc/x/library/core/src/iter/adapters/map.rs:106)\n\
>>>            /d/libuniffi_wysiwyg_composer.a(uniffi.cgu.0.rcgu.o)\n\
\n\
ld64.lld: error: duplicate symbol: _dup\n\
>>> defined in a.o\n\
>>> defined in ./libb.a(b.o)\n";
        let d = duplicates(err);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].0, "_rust_eh_personality");
        assert_eq!(d[0].1, ["/d/libmatrix_rtc_ffi.a(matrix_rtc_ffi.cgu.0.rcgu.o)", "/d/libuniffi_wysiwyg_composer.a(uniffi.cgu.0.rcgu.o)"]);
        assert_eq!(d[1].1, ["a.o", "./libb.a(b.o)"]);
        assert_eq!(archive_member(&d[1].1[1]), Some(("./libb.a", "b.o")));
        assert_eq!(archive_member("a.o"), None);
    }

    #[test]
    fn lld_stderr_sorted() {
        let mut s = Sorter::default();
        let lines = [
            "ld64.lld: warning: foo(int) is weird\n",
            "ld64.lld: error: duplicate symbol: dup()\n",
            ">>> defined in a.o\n",
            ">>> defined in ./libb.a(b.o)\n",
            "\n",
            "ld64.lld: error: too many errors emitted, stopping now (use --error-limit=0 to see all errors)\n",
        ];
        let shown: Vec<_> = lines.iter().filter_map(|l| s.line(l)).collect();
        assert_eq!(shown, [lines[0]]);
        assert_eq!(s.held, lines[1..].concat());
        assert!(!s.other_errors);
        assert_eq!(duplicates(&s.held), [("dup()".to_string(), vec!["a.o".to_string(), "./libb.a(b.o)".to_string()])]);
        // another error after a duplicate: printed, and the link not one to retry
        assert_eq!(s.line("ld64.lld: error: undefined symbol: _x\n"), Some("ld64.lld: error: undefined symbol: _x\n"));
        assert!(s.other_errors);
    }

    const SIGNATURE: [u8; 16] = [0xFA, 0xDE, 0x0C, 0xC0, 0, 0, 0, 16, 0, 0, 0, 0, 0xAB, 0xAB, 0xAB, 0xAB];

    /// a 64-bit image: header, __LINKEDIT, LC_SYMTAB [, LC_CODE_SIGNATURE], symbols, `indirect` 4-byte entries,
    /// strings [, zero padding to 16 and the signature blob, as ld64 lays out a signed image]
    fn image(indirect: usize, signed: bool) -> Vec<u8> {
        let strings = b"\0_sym\0\0";
        let header = 32 + 72 + 24 + if signed { 16 } else { 0 };
        let symoff = header + (8 - header % 8) % 8;
        let stroff = symoff + 16 + 4 * indirect;
        let strend = stroff + strings.len();
        let dataoff = strend.div_ceil(16) * 16;
        let mut b = vec![0u8; if signed { dataoff + SIGNATURE.len() } else { strend }];
        let put32 = |b: &mut Vec<u8>, o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |b: &mut Vec<u8>, o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        put32(&mut b, 0, MH_MAGIC_64);
        put32(&mut b, 16, if signed { 3 } else { 2 });
        put32(&mut b, 20, (header - 32) as u32);
        put32(&mut b, 32, LC_SEGMENT_64);
        put32(&mut b, 36, 72);
        b[40..50].copy_from_slice(b"__LINKEDIT");
        put64(&mut b, 64, PAGE);
        put64(&mut b, 72, symoff as u64);
        let len = b.len();
        put64(&mut b, 80, (len - symoff) as u64);
        put32(&mut b, 104, LC_SYMTAB);
        put32(&mut b, 108, 24);
        put32(&mut b, 112, symoff as u32);
        put32(&mut b, 116, 1);
        put32(&mut b, 120, stroff as u32);
        put32(&mut b, 124, strings.len() as u32);
        if signed {
            put32(&mut b, 128, LC_CODE_SIGNATURE);
            put32(&mut b, 132, 16);
            put32(&mut b, 136, dataoff as u32);
            put32(&mut b, 140, SIGNATURE.len() as u32);
            b[dataoff..].copy_from_slice(&SIGNATURE);
        }
        b[stroff..strend].copy_from_slice(strings);
        b
    }

    #[test]
    fn linkedit_padding() {
        let odd = image(1, false);
        assert_eq!(le32(&odd, 120).unwrap() % 8, 4);
        let fixed = align_thin(&odd).unwrap().unwrap();
        let stroff = le32(&fixed, 120).unwrap() as usize;
        assert_eq!((stroff % 8, stroff), (0, le32(&odd, 120).unwrap() as usize + 4));
        assert_eq!(fixed.len(), odd.len() + 4);
        assert_eq!(le64(&fixed, 72).unwrap() + le64(&fixed, 80).unwrap(), fixed.len() as u64);
        assert_eq!((&fixed[stroff..], le64(&fixed, 64).unwrap()), (&b"\0_sym\0\0"[..], PAGE));
        assert!(align_thin(&fixed).unwrap().is_none(), "a second pass changes nothing");
        assert!(align_thin(&image(2, false)).unwrap().is_none());
        assert!(align_thin(&image(2, true)).unwrap().is_none(), "a signed aligned image keeps its signature");

        let dir = std::env::temp_dir().join(format!("x86sim-align-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fat = dir.join("fat");
        let mut blob = vec![0u8; 0x4000];
        blob[..8].copy_from_slice(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 1]);
        let fields = [0x0100000C, 0, 0x4000, odd.len() as u32, 14];
        blob[8..28].copy_from_slice(&fields.map(u32::to_be_bytes).concat());
        blob.extend(&odd);
        std::fs::write(&fat, &blob).unwrap();
        assert!(align(&fat).unwrap());
        let out = std::fs::read(&fat).unwrap();
        let (off, size) = (u32::from_be_bytes(out[16..20].try_into().unwrap()) as usize, u32::from_be_bytes(out[20..24].try_into().unwrap()) as usize);
        assert_eq!((size, off + size), (odd.len() + 4, out.len()));
        assert_eq!(le32(&out[off..], 120).unwrap() % 8, 0);
        let junk = dir.join("junk");
        std::fs::write(&junk, b"not a mach-o image").unwrap();
        assert!(!align(&junk).unwrap());
        assert_eq!(std::fs::read(&junk).unwrap(), b"not a mach-o image");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// llvm-install-name-tool keeps a signed dylib's signature (pub's objective_c framework ships one); padding the
    /// strings invalidates it, so the signature goes and the image is padded rather than left misaligned
    #[test]
    fn linkedit_padding_signed() {
        let signed = image(1, true);
        assert_eq!(le32(&signed, 120).unwrap() % 8, 4, "fixture should start misaligned");
        let fixed = align_thin(&signed).unwrap().unwrap();
        let unsigned = align_thin(&image(1, false)).unwrap().unwrap();
        assert_eq!(le32(&fixed, 16).unwrap(), 2, "LC_CODE_SIGNATURE dropped from ncmds");
        assert_eq!(le32(&fixed, 20).unwrap(), 72 + 24, "and from sizeofcmds");
        assert_eq!(&fixed[128..144], &[0u8; 16], "its load command zeroed");
        assert!(LoadCommands::new(&fixed).unwrap().all(|c| c.cmd != LC_CODE_SIGNATURE));
        assert!(!fixed.windows(4).any(|w| w == &SIGNATURE[..4]), "the blob is cut off");
        let stroff = le32(&fixed, 120).unwrap() as usize;
        assert_eq!(stroff % 8, 0);
        assert_eq!(&fixed[stroff..], b"\0_sym\0\0", "the strings end the file");
        assert_eq!(le64(&fixed, 72).unwrap() + le64(&fixed, 80).unwrap(), fixed.len() as u64, "__LINKEDIT ends with them");
        assert_eq!(fixed[stroff..], unsigned[le32(&unsigned, 120).unwrap() as usize..]);
        assert!(align_thin(&fixed).unwrap().is_none(), "a second pass changes nothing");

        let mut trailing = signed.clone();
        trailing.extend([0u8; 8]);
        assert!(align_thin(&trailing).is_none(), "a blob that is not the end of the file is refused");
        let mut gap = signed.clone();
        let strend = le32(&gap, 120).unwrap() as usize + 7;
        gap[strend] = 1;
        assert!(align_thin(&gap).is_none(), "non-padding between the strings and the blob is refused");
        // strings that end inside LC_CODE_SIGNATURE (an empty blob at the end, zeros after them): refused, no panic
        let mut inside = signed.clone();
        inside[140..].fill(0);
        inside[120..124].copy_from_slice(&132u32.to_le_bytes());
        inside[124..128].copy_from_slice(&8u32.to_le_bytes());
        let len = inside.len() as u32;
        inside[136..140].copy_from_slice(&len.to_le_bytes());
        assert!(align_thin(&inside).is_none(), "strings ending inside the load commands are refused");
    }

    #[test]
    fn plutil_values() {
        let v: P = serde_json::from_str(r#"{"b": [1, true, "x"], "a": {"c": 1.5}}"#).unwrap();
        assert_eq!(String::from_utf8(dump(&v, "json").unwrap()).unwrap(), r#"{"b":[1,true,"x"],"a":{"c":1.5}}"#);
        assert_eq!(pretty(&v, 0), "{\n  \"a\" => {\n    \"c\" => 1.5\n  }\n  \"b\" => [\n    0 => 1\n    1 => true\n    2 => \"x\"\n  ]\n}");
        let mut v = v;
        assert_eq!(walk(&mut v, &["b", "2"]).map(|x| scalar(x)), Some("x".into()));
        assert_eq!(walk(&mut v, &["b", "-1"]).map(|x| scalar(x)), Some("x".into()));
        assert!(walk(&mut v, &["b", "3"]).is_none());
        assert_eq!(dump(&P::Real(2.0), "raw").unwrap(), b"2.0");
        assert!(dump(&v, "raw").is_err());
    }

    /// build/linux-bin/dsymutil's choice: a real dsymutil on PATH, never a wrapper of its own; else clang's version
    /// of dsymutil-<N>, else the newest
    #[test]
    fn dsymutil_build_picks() {
        use std::os::unix::fs::PermissionsExt;
        let d = crate::aot::scratch().join(format!("dsymutil-pick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let put = |f: &str, body: &str| {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        put("wrap/dsymutil", &format!("#!/bin/sh\n{DSYMUTIL_BUILD} (build/linux-env.sh)\nexec x\n"));
        put("a/dsymutil-19", "");
        let v21 = put("a/dsymutil-21", "");
        let v20 = put("b/dsymutil-20", "");
        put("b/dsymutil-x", "");
        let dirs = |n: &[&str]| n.iter().map(|x| d.join(x)).collect::<Vec<_>>();
        assert_eq!(pick_dsymutil(&dirs(&["wrap", "a", "b"]), Some(20)), Some(v20));
        assert_eq!(pick_dsymutil(&dirs(&["wrap", "a", "b"]), Some(18)), Some(v21.clone()));
        assert_eq!(pick_dsymutil(&dirs(&["wrap", "a", "b"]), None), Some(v21));
        let real = put("c/dsymutil", "real");
        assert_eq!(pick_dsymutil(&dirs(&["wrap", "c", "a"]), Some(21)), Some(real));
        assert_eq!(pick_dsymutil(&dirs(&["wrap"]), Some(21)), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
