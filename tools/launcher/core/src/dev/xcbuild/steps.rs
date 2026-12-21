//! The actions of the ninja file, one step file each (gen.rs writes them, `x86sim tool xcbuild step FILE` runs one)
use crate::dev::pypath as path;
use super::settings::modifier;
use anyhow::{bail, Context, Result};
use regex_lite::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Step {
    /// the target's directories
    Prepare {
        dirs: Vec<String>,
        stamp: String,
    },
    /// a shell script phase, the target's settings in its environment
    Script {
        script: String,
        script_path: String,
        shell: String,
        env: Option<String>,
        cwd: String,
        inputs: Vec<String>,
        outputs: Vec<String>,
        input_lists: Vec<String>,
        output_lists: Vec<String>,
        stamp: String,
        name: String,
    },
    /// (src, dst) copies; headers also the module map
    Copy {
        copies: Vec<(String, String)>,
        stamp: String,
        /// (source, the copy in the target's build dir, the installed one)
        #[serde(skip_serializing_if = "Option::is_none")]
        modulemap: Option<(String, String, String)>,
        /// (module, header): the Swift submodule Xcode appends to a Swift framework's installed module map
        #[serde(default, skip_serializing_if = "Option::is_none")]
        swift_submodule: Option<(String, String)>,
    },
    /// a target's Swift sources, one whole-module compile
    Swiftc {
        swiftc: String,
        flags: Vec<String>,
        files: Vec<String>,
        obj: String,
        module: String,
        header: String,
        parse_as_library: bool,
        install_header: bool,
        public_headers: String,
    },
    Archive {
        ar: String,
        objs: Vec<String>,
        out: String,
    },
    Link {
        clang: String,
        flags: Vec<String>,
        objs: Vec<String>,
        libs: Vec<String>,
        out: String,
        filelist: String,
    },
    /// (path, file type, localization) of each resource
    Resources {
        files: Vec<(String, String, String)>,
        dest: String,
        stamp: String,
        sdk: String,
        platform_dir: String,
        appicon: String,
        accent: String,
        min: String,
        family: String,
        partial: String,
        ibtool_tmp: String,
    },
    Infoplist {
        src: String,
        dst: String,
        settings: BTreeMap<String, String>,
        product_kind: String,
        sdk: String,
        platform: String,
        sdk_version: String,
        min_key: String,
        partial: String,
        pkginfo: String,
    },
}

#[derive(Deserialize)]
struct StepFile {
    target: String,
    #[serde(flatten)]
    step: Step,
}

pub fn touch(p: &str) -> Result<()> {
    std::fs::create_dir_all(path::dirname(p))?;
    let f = std::fs::OpenOptions::new().create(true).append(true).open(p).with_context(|| p.to_string())?;
    f.set_modified(std::time::SystemTime::now())?;
    Ok(())
}

fn mkdirs(p: &str) -> Result<()> {
    std::fs::create_dir_all(if p.is_empty() { "." } else { p }).with_context(|| p.to_string())
}

/// A file copied with its mode (made user-writable, as Xcode's copy does) and times (a link's target)
pub fn copy2(src: &Path, dst: &Path) -> Result<()> {
    crate::fsx::copy_tree(src, dst, crate::fsx::How { follow: true, writable: true, ..Default::default() }).map(drop)
}

/// A directory merged into DST: links kept as links, files copied with copy2, directories user-writable
pub fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    crate::fsx::copy_tree(src, dst, crate::fsx::How { writable: true, ..Default::default() }).map(drop)
}

/// The failure a step left next to its file, for the end of a failed build
pub fn failed_note(file: &Path) -> std::path::PathBuf {
    file.with_extension("failed")
}

/// One step file; a failure is also noted beside it (failed_note)
pub fn run(file: &Path) -> Result<i32> {
    let f: StepFile = serde_json::from_slice(&std::fs::read(file).with_context(|| file.display().to_string())?)?;
    let kind = serde_json::to_value(&f.step).ok().and_then(|v| v["kind"].as_str().map(String::from)).unwrap_or_default();
    let target = f.target.clone();
    let r = run_step(f);
    let why = match &r {
        Ok(0) => return r,
        Ok(rc) => format!("exit {rc}"),
        Err(e) => format!("{e:#}"),
    };
    let note = if why.starts_with("error: ") { why } else { format!("error: {kind} step of {target} failed: {why}") };
    let _ = std::fs::write(failed_note(file), note + "\n");
    r
}

fn sh_is_bash() -> bool {
    std::fs::canonicalize("/bin/sh").is_ok_and(|p| p.file_name().is_some_and(|n| n == "bash"))
}

/// A phase's script with the `/bin/sh` it calls by path run by bash, where /bin/sh is another shell (dash: Debian,
/// Ubuntu). Phases call scripts so (Sentry's React Native ones: `/bin/sh `node --print ...`/sentry-xcode.sh`), and
/// those are often bash, as macOS's /bin/sh is: dash stops at "Syntax error: redirection unexpected"
fn sh_as_bash(script: &str, bash: &str) -> String {
    static SH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)(^|[;&|(`]|\$\(|\bexec)([ \t]*)/bin/sh([ \t])").unwrap());
    SH.replace_all(script, |c: &regex_lite::Captures| format!("{}{}{}{}", &c[1], &c[2], bash, &c[3])).into_owned()
}

fn run_step(f: StepFile) -> Result<i32> {
    match f.step {
        Step::Prepare { dirs, stamp } => {
            dirs.iter().try_for_each(|d| mkdirs(d))?;
            touch(&stamp)?;
        }
        Step::Script { script, script_path, shell, env, cwd, inputs, outputs, input_lists, output_lists, stamp, name } => {
            mkdirs(path::dirname(&script_path))?;
            // /bin/sh is bash on macOS; scripts written there use bash features
            let bash = super::super::shims::on_path("bash").map_or("/bin/bash".into(), |p| p.to_string_lossy().into_owned());
            let script = if sh_is_bash() { script } else { sh_as_bash(&script, &bash) };
            std::fs::write(&script_path, script)?;
            let mut lines = vec![];
            let mut list = |what: &str, xs: &[String]| {
                for (i, x) in xs.iter().enumerate() {
                    lines.push(format!("export SCRIPT_{what}_{i}={}", path::quote(x)));
                }
                lines.push(format!("export SCRIPT_{what}_COUNT={}", xs.len()));
            };
            list("INPUT_FILE", &inputs);
            list("OUTPUT_FILE", &outputs);
            list("INPUT_FILE_LIST", &input_lists);
            list("OUTPUT_FILE_LIST", &output_lists);
            for o in &outputs {
                mkdirs(path::dirname(o))?;
            }
            let shell = if matches!(shell.as_str(), "/bin/sh" | "sh" | "/bin/bash") { bash } else { shell };
            let cmd = format!(". {}\n{}\nexec {} {}\n", path::quote(&env.unwrap_or_default()), lines.join("\n"), path::quote(&shell), path::quote(&script_path));
            let rc = crate::dev::exit_code(Command::new("bash").args(["-c", &cmd]).current_dir(&cwd))?;
            if rc != 0 {
                bail!(crate::exit::Exit(rc, format!("error: script phase '{name}' of {} failed (exit {rc})", f.target)));
            }
            touch(&stamp)?;
        }
        Step::Copy { copies, stamp, modulemap, swift_submodule } => {
            for (src, dst) in &copies {
                let s = Path::new(src);
                if !s.exists() {
                    eprintln!("xcbuild: warning: {src} does not exist (copy to {dst})");
                    continue;
                }
                mkdirs(path::dirname(dst))?;
                if s.is_dir() {
                    copy_tree(s, Path::new(dst))?;
                } else {
                    copy2(s, Path::new(dst))?;
                }
            }
            if let Some((src, tmp, dst)) = modulemap.filter(|(s, _, d)| !s.is_empty() && !d.is_empty()) {
                let mut text = std::fs::read_to_string(&src).with_context(|| src.clone())?;
                if let Some((module, header)) = swift_submodule {
                    text += &format!("\nmodule {module}.Swift {{\n  header \"{header}\"\n}}\n");
                }
                for p in [&tmp, &dst] {
                    mkdirs(path::dirname(p))?;
                    let _ = std::fs::remove_file(p); // an earlier build's read-only copy
                    std::fs::write(p, &text)?;
                }
            }
            touch(&stamp)?;
        }
        Step::Swiftc { swiftc, flags, files, obj, module, header, parse_as_library, install_header, public_headers } => {
            for p in [&obj, &module, &header] {
                mkdirs(path::dirname(p))?;
            }
            let mut args = flags;
            if parse_as_library {
                args.push("-parse-as-library".into());
            }
            args.extend(["-wmo", "-c", "-o", &obj, "-emit-module", "-emit-module-path", &module, "-emit-objc-header", "-emit-objc-header-path", &header].map(String::from));
            args.extend(files);
            let rsp = format!("{obj}.rsp");
            std::fs::write(&rsp, args.iter().map(|a| path::quote(a)).collect::<Vec<_>>().join("\n"))?;
            let rc = crate::dev::exit_code(Command::new(&swiftc).arg(format!("@{rsp}")))?;
            if rc != 0 {
                return Ok(rc);
            }
            if install_header && !public_headers.is_empty() {
                mkdirs(&public_headers)?;
                copy2(Path::new(&header), &Path::new(&public_headers).join(path::basename(&header)))?;
            }
        }
        Step::Archive { ar, objs, out } => {
            if ar.is_empty() || ar == "ar" {
                bail!("no llvm-ar for {out}: the Swift toolchain has none and none is on PATH (`x86sim dev setup swift` installs a Swift that has it)");
            }
            mkdirs(path::dirname(&out))?;
            let _ = std::fs::remove_file(&out);
            let rsp = format!("{out}.rsp");
            std::fs::write(&rsp, objs.iter().map(|o| path::quote(o)).collect::<Vec<_>>().join("\n"))?;
            return crate::dev::exit_code(Command::new(&ar).args(["crs", "--format=darwin", &out, &format!("@{rsp}")]));
        }
        Step::Link { clang, flags, objs, libs, out, filelist } => {
            mkdirs(path::dirname(&out))?;
            std::fs::write(&filelist, objs.join("\n") + "\n")?;
            let mut args = flags;
            args.extend(["-Xlinker", "-filelist", "-Xlinker", &filelist].map(String::from));
            for p in libs {
                let base = path::basename(&p);
                if p.ends_with(".framework") {
                    args.extend(["-framework".into(), path::splitext(base).0.to_string()]);
                } else if base.starts_with("lib") && [".a", ".dylib", ".tbd"].iter().any(|e| p.ends_with(e)) {
                    args.push(format!("-l{}", path::splitext(&base[3..]).0));
                } else if !p.ends_with(".xcframework") {
                    args.push(p);
                }
            }
            args.extend(["-o".into(), out]);
            return crate::dev::exit_code(Command::new(&clang).args(args));
        }
        Step::Resources { files, dest, stamp, sdk, platform_dir, appicon, accent, min, family, partial, ibtool_tmp } => {
            resources(&files, &dest, &sdk, &platform_dir, &appicon, &accent, &min, &family, &partial, &ibtool_tmp)?;
            touch(&stamp)?;
        }
        Step::Infoplist { src, dst, settings, product_kind, sdk, platform, sdk_version, min_key, partial, pkginfo } => {
            let mut info = plist::Dictionary::new();
            if !src.is_empty() && Path::new(&src).exists() {
                let data = std::fs::read(&src)?;
                info = match plist::from_bytes::<plist::Value>(&data) {
                    Ok(plist::Value::Dictionary(d)) => d,
                    // a JSON plist (the plutil shim reads JSON); others left empty
                    _ if data.trim_ascii_start().starts_with(b"{") => serde_json::from_slice(&data).with_context(|| src.clone())?,
                    _ => plist::Dictionary::new(),
                };
                info = expand_plist(plist::Value::Dictionary(info), &settings).into_dictionary().unwrap_or_default();
            }
            let st = |k: &str| settings.get(k).map_or("", String::as_str);
            let dflt = |info: &mut plist::Dictionary, k: &str, v: plist::Value| {
                if !info.contains_key(k) {
                    info.insert(k.to_string(), v);
                }
            };
            if st("GENERATE_INFOPLIST_FILE").eq_ignore_ascii_case("yes") {
                for (k, v) in &settings {
                    if let Some(key) = k.strip_prefix("INFOPLIST_KEY_").filter(|_| !v.is_empty()) {
                        let v = match v.to_uppercase().as_str() {
                            "YES" => true.into(),
                            "NO" => false.into(),
                            _ => v.clone().into(),
                        };
                        dflt(&mut info, key, v);
                    }
                }
                dflt(&mut info, "CFBundleIdentifier", st("PRODUCT_BUNDLE_IDENTIFIER").into());
                dflt(&mut info, "CFBundleExecutable", st("EXECUTABLE_NAME").into());
                dflt(&mut info, "CFBundleName", st("PRODUCT_NAME").into());
                dflt(&mut info, "CFBundleShortVersionString", settings.get("MARKETING_VERSION").map_or("1.0", String::as_str).into());
                dflt(&mut info, "CFBundleVersion", settings.get("CURRENT_PROJECT_VERSION").map_or("1", String::as_str).into());
                dflt(&mut info, "CFBundleInfoDictionaryVersion", "6.0".into());
                dflt(&mut info, "CFBundleDevelopmentRegion", Some(st("DEVELOPMENT_LANGUAGE")).filter(|l| !l.is_empty()).unwrap_or("en").into());
            }
            let kind = product_kind.as_str();
            if info.get("CFBundlePackageType").is_some_and(|v| !truthy(v)) {
                info.remove("CFBundlePackageType");
            }
            let pt = match kind {
                "app" => "APPL",
                "appex" => "XPC!",
                "framework" => "FMWK",
                _ => "BNDL",
            };
            dflt(&mut info, "CFBundlePackageType", pt.into());
            if matches!(kind, "app" | "appex" | "framework") {
                info.insert("CFBundleSupportedPlatforms".into(), plist::Value::Array(vec![platform.into()]));
                info.insert("DTPlatformName".into(), sdk.clone().into());
                info.insert("DTPlatformVersion".into(), sdk_version.clone().into());
                info.insert("DTSDKName".into(), format!("{sdk}{sdk_version}").into());
                for (k, v) in [("DTPlatformBuild", ""), ("DTSDKBuild", ""), ("DTXcode", "2700"), ("DTCompiler", "com.apple.compilers.llvm.clang.1_0")] {
                    dflt(&mut info, k, v.into());
                }
                if !st(&min_key).is_empty() {
                    info.insert("MinimumOSVersion".into(), st(&min_key).into());
                }
                let fam: Vec<plist::Value> = st("TARGETED_DEVICE_FAMILY")
                    .trim()
                    .split([' ', ','])
                    .filter(|x| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit()))
                    .filter_map(|x| x.parse::<i64>().ok())
                    .map(Into::into)
                    .collect();
                if !fam.is_empty() && matches!(kind, "app" | "appex") {
                    info.insert("UIDeviceFamily".into(), plist::Value::Array(fam));
                }
            }
            if matches!(kind, "app" | "appex") {
                if let Ok(p) = plist::from_file::<_, plist::Dictionary>(&partial) {
                    info.extend(p);
                }
            }
            mkdirs(path::dirname(&dst))?;
            crate::mksimdevice::write_binary(Path::new(&dst), info)?;
            if !pkginfo.is_empty() {
                std::fs::write(&pkginfo, "APPL????")?;
            }
        }
    }
    Ok(0)
}

/// Python truthiness of a plist value (an empty string, container or zero is false)
fn truthy(v: &plist::Value) -> bool {
    match v {
        plist::Value::String(s) => !s.is_empty(),
        plist::Value::Array(a) => !a.is_empty(),
        plist::Value::Dictionary(d) => !d.is_empty(),
        plist::Value::Boolean(b) => *b,
        plist::Value::Integer(i) => i.as_signed() != Some(0),
        plist::Value::Real(r) => *r != 0.0,
        _ => true,
    }
}

static PLIST_VAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\(([^)]*)\)|\$\{([^}]*)\}").unwrap());

/// $(VAR) / ${VAR} (with modifiers) in an Info.plist's strings, from the target's settings
fn expand_plist(v: plist::Value, st: &BTreeMap<String, String>) -> plist::Value {
    use plist::Value as V;
    match v {
        V::String(s) => V::String(
            PLIST_VAR
                .replace_all(&s, |c: &regex_lite::Captures| {
                    let expr = c.get(1).or(c.get(2)).map_or("", |m| m.as_str());
                    let mut parts = expr.split(':');
                    let mut val = st.get(parts.next().unwrap_or("")).cloned().unwrap_or_default();
                    for m in parts {
                        if let Some(x) = modifier(m, &val) {
                            val = x;
                        }
                    }
                    val
                })
                .into_owned(),
        ),
        V::Array(a) => V::Array(a.into_iter().map(|x| expand_plist(x, st)).collect()),
        V::Dictionary(d) => V::Dictionary(d.into_iter().map(|(k, x)| (k, expand_plist(x, st))).collect()),
        v => v,
    }
}

/// Run a tool, its output kept: (ok, the last part of what it said)
fn quiet(c: &mut Command, tail: usize) -> (bool, String) {
    match c.output() {
        Ok(o) => {
            let text = if o.stderr.is_empty() { o.stdout } else { o.stderr };
            let t = String::from_utf8_lossy(&text).trim().to_string();
            let cut = t.char_indices().rev().nth(tail.saturating_sub(1)).map_or(0, |(i, _)| i);
            (o.status.success(), t[cut..].to_string())
        }
        Err(e) => (false, format!("{}: {e}", c.get_program().to_string_lossy())),
    }
}

#[allow(clippy::too_many_arguments)]
fn resources(files: &[(String, String, String)], dst: &str, sdk: &str, platform_dir: &str, appicon: &str, accent: &str, min: &str, family: &str, partial: &str, ibtool_tmp: &str) -> Result<()> {
    mkdirs(dst)?;
    let bindir = Path::new(platform_dir).join("Developer/usr/bin");
    let min = if min.is_empty() { "15.0" } else { min };
    let mut catalogs = vec![];
    for (p, _, lproj) in files {
        let src = Path::new(p);
        if !src.exists() {
            eprintln!("xcbuild: warning: resource {p} does not exist");
            continue;
        }
        let name = path::basename(p);
        let out_dir = if lproj.is_empty() { dst.to_string() } else { path::join(dst, &format!("{lproj}.lproj")) };
        mkdirs(&out_dir)?;
        let (stem, ext) = path::splitext(name);
        match ext {
            ".xcassets" => catalogs.push(p.clone()),
            ".storyboard" | ".xib" => {
                let ib = bindir.join("ibtool");
                let common = ["--target-device", "iphone", "--target-device", "ipad", "--minimum-deployment-target", min];
                let (ok, why) = if ext == ".storyboard" {
                    // compile into a scratch directory, then link into the bundle (Xcode's two steps)
                    let tmp = path::join(ibtool_tmp, if lproj.is_empty() { "root" } else { lproj });
                    mkdirs(&tmp)?;
                    match quiet(Command::new(&ib).args(common).arg(p).args(["--compilation-directory", &tmp]), 300) {
                        (true, _) => {
                            quiet(Command::new(&ib).args(["--target-device", "iphone", "--target-device", "ipad", "--link", &out_dir, &path::join(&tmp, &format!("{stem}.storyboardc"))]), 300)
                        }
                        r => r,
                    }
                } else {
                    quiet(Command::new(&ib).args(common).args(["--compile", &path::join(&out_dir, &format!("{stem}.nib")), p]), 300)
                };
                if !ok {
                    eprintln!("xcbuild: warning: ibtool could not compile {name}; it is left out ({why})");
                }
            }
            ".xcdatamodeld" | ".xcdatamodel" => {
                let out = path::join(&out_dir, &format!("{stem}{}", if ext == ".xcdatamodeld" { ".momd" } else { ".mom" }));
                let _ = Command::new(bindir.join("momc")).args([p, &out]).status();
            }
            _ if src.is_dir() => copy_tree(src, &Path::new(&out_dir).join(name))?,
            _ => copy2(src, &Path::new(&out_dir).join(name))?,
        }
    }
    if catalogs.is_empty() {
        return Ok(());
    }
    let mut cmd: Vec<String> =
        ["--compile", dst, "--platform", sdk, "--minimum-deployment-target", min, "--output-partial-info-plist", partial, "--output-format", "human-readable-text"].map(String::from).into();
    if !appicon.is_empty() {
        cmd.extend(["--app-icon".into(), appicon.into()]);
    }
    if !accent.is_empty() {
        cmd.extend(["--accent-color".into(), accent.into()]);
    }
    for fam in Some(family).filter(|f| !f.is_empty()).unwrap_or("1").replace(',', " ").split_whitespace() {
        let dev = match fam {
            "2" => "ipad",
            "3" => "tv",
            "4" => "watch",
            "7" => "vision",
            _ => "iphone",
        };
        cmd.extend(["--target-device".into(), dev.into()]);
    }
    let actool = bindir.join("actool");
    let (mut ok, mut why) = quiet(Command::new(&actool).args(&cmd).args(&catalogs), 200);
    if !ok && !appicon.is_empty() {
        // Xcode warns about an app icon set with empty slots (React Native's template) and goes on
        eprintln!("xcbuild: warning: actool refused the app icon {appicon} ({why}); building the catalogs without it");
        let i = cmd.iter().position(|a| a == "--app-icon").unwrap_or(0);
        cmd.drain(i..i + 2);
        (ok, why) = quiet(Command::new(&actool).args(&cmd).args(&catalogs), usize::MAX);
    }
    if !ok {
        eprintln!("{why}");
        bail!(crate::exit::Exit(1, format!("error: actool failed for {}", catalogs.join(", "))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn phases_call_sh_as_bash() {
        let b = "/usr/bin/bash";
        // Sentry's React Native phases (expo prebuild), and the like
        assert_eq!(super::sh_as_bash("/bin/sh `\"$NODE_BINARY\" --print \"x\"` arg\n", b), "/usr/bin/bash `\"$NODE_BINARY\" --print \"x\"` arg\n");
        assert_eq!(super::sh_as_bash("set -e\n  /bin/sh -c \"a\" && /bin/sh b.sh; x=$(/bin/sh c.sh)\nexec /bin/sh d.sh\n", b), "set -e\n  /usr/bin/bash -c \"a\" && /usr/bin/bash b.sh; x=$(/usr/bin/bash c.sh)\nexec /usr/bin/bash d.sh\n");
        // not a command: the shebang, an argument, a path in text, another shell
        let same = "#!/bin/sh\necho /bin/sh is here\nSHELL=/bin/sh x\n/bin/shellcheck a\nls /bin/sh\n";
        assert_eq!(super::sh_as_bash(same, b), same);
    }

    #[test]
    fn copy2_read_only() {
        use std::os::unix::fs::PermissionsExt;
        let t = std::env::temp_dir().join(format!("x86sim-copy2-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        let (src, dst) = (t.join("a.h"), t.join("b.h"));
        std::fs::write(&src, "one").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o444)).unwrap();
        super::copy2(&src, &dst).unwrap();
        // again over the read-only copy: the new text, the source's mtime
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&src, "two").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o444)).unwrap();
        super::copy2(&src, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "two");
        assert_eq!(std::fs::metadata(&dst).unwrap().modified().unwrap(), std::fs::metadata(&src).unwrap().modified().unwrap());
        std::fs::remove_dir_all(&t).unwrap();
    }

    /// read-only resources (0555 files and directories, a link) copied twice: user-writable copies, no EACCES
    #[test]
    fn copy_tree_read_only_twice() {
        use std::os::unix::fs::PermissionsExt;
        let t = std::env::temp_dir().join(format!("x86sim-copytree-{}", std::process::id()));
        let src = t.join("src/Model.bundle");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("m.tflite"), "m").unwrap();
        std::fs::write(src.join("sub/x.bin"), "x").unwrap();
        std::os::unix::fs::symlink("m.tflite", src.join("link")).unwrap();
        let ro = |p: &std::path::Path| std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o555)).unwrap();
        for p in ["m.tflite", "sub/x.bin", "sub", ""] {
            ro(&src.join(p));
        }
        let dst = t.join("out/Model.bundle");
        for _ in 0..2 {
            super::copy_tree(&src, &dst).unwrap();
        }
        for (p, mode) in [("", 0o755), ("sub", 0o755), ("m.tflite", 0o755), ("sub/x.bin", 0o755)] {
            assert_eq!(std::fs::metadata(dst.join(p)).unwrap().permissions().mode() & 0o777, mode, "{p}");
        }
        assert_eq!(std::fs::read_link(dst.join("link")).unwrap(), std::path::Path::new("m.tflite"));
        for p in ["sub", ""] {
            std::fs::set_permissions(src.join(p), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::remove_dir_all(&t).unwrap();
    }
}
