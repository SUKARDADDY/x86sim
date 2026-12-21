//! Swift Build through sweetpad's Linux CLI: its environment, the build settings the command line adds, the ndjson
//! build stream (Xcode's lines held back for the log, diagnostics kept), the retries the stand-in makes, `settings
//! show`, `scheme list`.
use super::args::Args;
use super::{die, helpers, say, Ctx};
use anyhow::{Context, Result};
use indexmap::IndexMap;
use regex_lite::Regex;
use serde_json::{json, Value as J};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

/// The Darwin SDK bundle (dev::darwin_bundle(): $SWEETPAD_DARWIN_SDK / $DARWIN_SDK_BUNDLE, else SwiftPM's); exit 65
/// without it, as xcodebuild's build failures
pub fn sdk_bundle() -> Result<PathBuf> {
    crate::dev::darwin_bundle_dir().or_else(|why| die(&why, 65))
}

pub fn sweetpad() -> Result<PathBuf> {
    match crate::dev::setup::swiftbuild::sweetpad().or_else(|| crate::dev::which("sweetpad")) {
        Some(p) => Ok(p),
        None => die("Swift Build is not installed: x86sim dev setup swiftbuild (or XCODEBUILD_ENGINE=xcbuild)", 65),
    }
}

/// sweetpad's environment: the SDK bundle, non-interactive, the stand-in's ld and the CocoaPods shims first on PATH,
/// TMPDIR off /tmp
pub fn build_env() -> Result<Vec<(String, String)>> {
    let b = sdk_bundle()?.display().to_string();
    let mut env = vec![("SWEETPAD_DARWIN_SDK".to_string(), b.clone()), ("DARWIN_SDK_BUNDLE".into(), b), ("SWEETPAD_NONINTERACTIVE".into(), "1".into())];
    // ld (clang links that name no linker: Darwin ones to ld64.lld), then what Podfile scripts ask of a Mac
    let extra = [helpers::ld_dir()?, helpers::cocoapods_shims()?];
    let path = std::env::var_os("PATH").unwrap_or_default();
    env.push(("PATH".into(), build_path(&extra, &path, &crate::dev::shims::toolchain())?.to_string_lossy().into_owned()));
    // package manifests evaluated as Xcode evaluates them, on macOS (manifest.rs); a user's own manifest compiler
    // stays the one it runs
    let manifest = helpers::shim("swiftbuild", "manifest-swiftc")?;
    if let Some(own) = ["SWIFT_EXEC_MANIFEST", "SWIFT_EXEC"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty() && Path::new(v) != manifest)) {
        env.push(("X86SIM_SWIFT_EXEC_MANIFEST".into(), own));
    }
    env.push(("SWIFT_EXEC_MANIFEST".into(), manifest.display().to_string()));
    // SourceKit for Linux builds of SwiftLint (and other SourceKitten tools) a script phase builds and runs: it is
    // the host Swift toolchain's lib/libsourcekitdInProc.so, which they find only through this variable or /usr/lib
    if std::env::var_os("LINUX_SOURCEKIT_LIB_PATH").is_none() {
        if let Some(lib) = crate::dev::macos::sourcekit_lib() {
            env.push(("LINUX_SOURCEKIT_LIB_PATH".into(), lib.display().to_string()));
        }
    }
    // KMP's script phase: embedAndSignAppleFrameworkForXcode, which Gradle registers only on a Mac
    env.extend(crate::dev::build::kmp::xcode_env()?);
    if std::env::var("TMPDIR").map_or(true, |t| t.is_empty()) {
        // Swift Build stages files in TMPDIR; /tmp is often RAM
        let t = crate::dev::xdg("XDG_CACHE_HOME", ".cache").join("omarchy-apple-dev/tmp");
        std::fs::create_dir_all(&t)?;
        env.push(("TMPDIR".into(), t.display().to_string()));
    }
    Ok(env)
}

/// sweetpad's PATH: EXTRA first, then the caller's, then the Swift toolchain's bin dir (the SWIFT_EXEC passthrough
/// names) when it is not there yet. Swift Build on Linux takes its developer directory from the `swift` on PATH (its
/// toolchain); with none it stops at "Could not determine path to developer directory because no extensions provided
/// a fallback value". `x86sim dev build` gives dev::env()'s PATH, which has it; an xcodebuild from a shell that never
/// sourced `x86sim dev env` (an editor, a script) has not. Last, so a swift the caller has on PATH stays the one used.
fn build_path(extra: &[PathBuf], path: &std::ffi::OsStr, toolchain: &Path) -> Result<std::ffi::OsString> {
    let mut dirs: Vec<PathBuf> = extra.to_vec();
    for p in std::env::split_paths(path).chain([toolchain.to_path_buf()]) {
        if !p.as_os_str().is_empty() && !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    Ok(std::env::join_paths(dirs)?)
}

pub fn tmpdir(env: &[(String, String)]) -> PathBuf {
    env.iter().find(|(k, _)| k == "TMPDIR").map(|(_, v)| v.into()).or_else(|| std::env::var_os("TMPDIR").map(PathBuf::from)).unwrap_or_else(|| "/tmp".into())
}

const SANITIZERS: [(&str, &str, &str, &str); 3] = [
    ("-enableAddressSanitizer", "ENABLE_ADDRESS_SANITIZER", "asan", "AddressSanitizer"),
    ("-enableThreadSanitizer", "ENABLE_THREAD_SANITIZER", "tsan", "ThreadSanitizer"),
    ("-enableUndefinedBehaviorSanitizer", "ENABLE_UNDEFINED_BEHAVIOR_SANITIZER", "ubsan", "UndefinedBehaviorSanitizer"),
];

/// A clang for Swift Build's sanitizer builds: the toolchain's, with a resource directory that also has the Darwin
/// SDK's clang runtimes (Swift Build looks for a sanitizer's library next to the clang it runs, which on Linux has
/// none). (clang, the runtimes' dir)
fn sanitizer_clang() -> Result<Option<(PathBuf, PathBuf)>> {
    let real = Some(PathBuf::from("/usr/lib/swift/usr/bin/clang")).filter(|p| p.is_file()).or_else(|| crate::dev::which("clang"));
    let darwin = sdk_bundle()?.join("Developer/Toolchains/XcodeDefault.xctoolchain/usr/lib/swift/clang/lib/darwin");
    let Some(real) = real.filter(|_| darwin.is_dir()) else { return Ok(None) };
    let out = |a: &str| Command::new(&real).arg(a).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let res = PathBuf::from(out("-print-resource-dir"));
    static VER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"clang version (\d+(?:\.\d+)*)").unwrap());
    let ver = VER.captures(&out("--version")).map(|m| m[1].to_string());
    let root = crate::dev::data_dir("swiftbuild/sanitizer-clang");
    let resname = res.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let rd = root.join("usr/lib/clang").join(&resname);
    std::fs::create_dir_all(rd.join("lib"))?;
    std::fs::create_dir_all(root.join("usr/bin"))?;
    let link = |src: &Path, dst: &Path| {
        if dst.symlink_metadata().is_err() {
            let _ = std::os::unix::fs::symlink(src, dst);
        }
    };
    // the toolchain's own (headers, Linux runtimes) and the SDK's Darwin runtimes
    for e in std::fs::read_dir(&res).into_iter().flatten().flatten().filter(|e| e.file_name() != "lib") {
        link(&e.path(), &rd.join(e.file_name()));
    }
    for e in std::fs::read_dir(res.join("lib")).into_iter().flatten().flatten() {
        link(&e.path(), &rd.join("lib").join(e.file_name()));
    }
    link(&darwin, &rd.join("lib/darwin"));
    if let Some(v) = ver.filter(|v| *v != resname) {
        link(Path::new(&resname), &root.join("usr/lib/clang").join(v)); // (its full version)
    }
    use std::os::unix::fs::PermissionsExt;
    for t in ["clang", "clang++"] {
        let w = root.join("usr/bin").join(t);
        std::fs::write(&w, format!("#!/bin/sh\nexec \"{}\" -resource-dir \"{}\" \"$@\"\n", real.with_file_name(t).display(), rd.display()))?;
        std::fs::set_permissions(&w, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(Some((root.join("usr/bin/clang"), rd.join("lib/darwin"))))
}

/// Xcode's sanitizer options as build settings. UndefinedBehaviorSanitizer runs as on a Mac (its runtime from the
/// Darwin SDK, linked and copied into the products); Address- and ThreadSanitizer start but their shadow memory does
/// not map under x86Sim's translator yet: refused here
fn sanitizer_settings(a: &Args, out: &[String]) -> Result<Vec<String>> {
    let mut on: Vec<&(&str, &str, &str, &str)> = SANITIZERS.iter().filter(|s| a.opt(s.0).is_some_and(|v| v.to_uppercase() == "YES")).collect();
    for s in &SANITIZERS {
        if out.iter().any(|x| *x == format!("{}=YES", s.1)) && !on.contains(&s) {
            on.push(s);
        }
    }
    if on.is_empty() {
        return Ok(vec![]);
    }
    let bad: Vec<&str> = on.iter().filter(|s| s.2 != "ubsan").map(|s| s.3).collect();
    if !bad.is_empty() {
        return die(&format!("{}: its runtime starts but its shadow memory does not map under x86Sim's translator yet (-enableUndefinedBehaviorSanitizer YES works)", bad.join(" and ")), 65);
    }
    let Some((cc, darwin)) = sanitizer_clang()? else {
        return die("UndefinedBehaviorSanitizer needs the Darwin SDK's clang runtimes (lib/darwin in its toolchain): x86sim dev setup sdk --xip Xcode.xip", 65);
    };
    let rt = match a.sdk() {
        "appletvsimulator" => "tvossim",
        "watchsimulator" => "watchossim",
        "xrsimulator" => "xrossim",
        _ => "iossim",
    };
    Ok(vec![
        "ENABLE_UNDEFINED_BEHAVIOR_SANITIZER=YES".into(),
        format!("CC={}", cc.display()),
        format!("OTHER_LDFLAGS=$(inherited) -Wl,{}", darwin.join(format!("libclang_rt.ubsan_{rt}_dynamic.dylib")).display()),
    ])
}

const HOST_FOUNDATION: &str = "X86SimHostFoundation";

/// A module that imports Foundation without re-exporting it, imported implicitly into host targets: Foundation is
/// loaded, so its extension members are visible as on a Mac, while its names are not imported. It declares stdin,
/// stdout and stderr as Darwin's overlay does, read-only: they shadow Glibc's mutable globals (a module's declarations
/// shadow those of the modules it imports), which Swift 6 refuses to read ("reference to var 'stderr' is not
/// concurrency-safe": Provenance's PackageBuildInfo plugin tool), emitted into their clients. Built by the host swiftc once per compiler version
/// and source into dev_home/cache/host-foundation; None without a swiftc
fn host_foundation() -> Result<Option<PathBuf>> {
    // (emitted into each client: the module is a .swiftmodule alone, with no object for a getter symbol to come from;
    // a Debug build's call to one failed to link: IssueReporting's printError in Swiftfin's StatefulMacros macro)
    const SOURCE: &str = "import Foundation\n#if canImport(Glibc)\nimport Glibc\n@_alwaysEmitIntoClient public var stdin: UnsafeMutablePointer<FILE> { Glibc.stdin! }\n@_alwaysEmitIntoClient public var stdout: UnsafeMutablePointer<FILE> { Glibc.stdout! }\n@_alwaysEmitIntoClient public var stderr: UnsafeMutablePointer<FILE> { Glibc.stderr! }\n#endif\n";
    let Some(swiftc) = crate::dev::which("swiftc") else { return Ok(None) };
    let v = Command::new(&swiftc).arg("--version").stdin(Stdio::null()).output().context("swiftc --version")?;
    let id: String = <sha2::Sha256 as sha2::Digest>::digest([v.stdout, v.stderr, SOURCE.as_bytes().to_vec()].concat())[..8].iter().map(|b| format!("{b:02x}")).collect();
    let dir = crate::dev::dev_home().join("cache/host-foundation").join(id);
    if !dir.join(format!("{HOST_FOUNDATION}.swiftmodule")).is_file() {
        let tmp = dir.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::create_dir_all(&tmp)?;
        std::fs::write(tmp.join("m.swift"), SOURCE)?;
        let st = Command::new(&swiftc).current_dir(&tmp).args(["-parse-as-library", "-emit-module", "-module-name", HOST_FOUNDATION, "m.swift", "-emit-module-path"]).arg(format!("{HOST_FOUNDATION}.swiftmodule")).status().context("swiftc")?;
        anyhow::ensure!(st.success(), "building {HOST_FOUNDATION} with {} failed", swiftc.display());
        std::fs::remove_file(tmp.join("m.swift"))?;
        // (a rename: another build never sees half a module)
        if std::fs::rename(&tmp, &dir).is_err() {
            std::fs::remove_dir_all(&tmp)?;
        }
    }
    Ok(Some(dir))
}

/// Clang.xcspec's typed allocator settings (YES / NO: -f[no-]typed-memory-operations, -f[no-]typed-cxx-new-delete)
/// are Apple clang's alone: the open-source clang rejects those flags, and without them allocates as with NO. Both
/// are the compiler's default unless the command line sets them
fn typed_allocator_default(out: &mut Vec<String>) {
    for s in ["CLANG_ENABLE_C_TYPED_ALLOCATOR_SUPPORT", "CLANG_ENABLE_CPLUSPLUS_TYPED_ALLOCATOR_SUPPORT"] {
        if !out.iter().any(|o| o.split(['=', '[']).next() == Some(s)) {
            out.push(format!("{s}=compiler-default"));
        }
    }
}

/// The build settings and options the command line gives Swift Build
pub fn passthrough(x: &Ctx) -> Result<Vec<String>> {
    let a = &x.a;
    let mut out = a.settings.clone();
    let key = |s: &str| s.split('=').next().unwrap_or("").split('[').next().unwrap_or("").to_string();
    // code coverage, as Xcode builds for it: instrumented Swift / C code
    if x.coverage_on() && !out.iter().any(|s| s.starts_with("CLANG_COVERAGE_MAPPING=")) {
        out.push("CLANG_COVERAGE_MAPPING=YES".into());
    }
    let san = sanitizer_settings(a, &out)?;
    out.extend(san);
    // the compiler by its path: Swift Build looks `swiftc` up in the same dirs its script phases get first on PATH,
    // where the namespace's `swiftc` (macos.rs swiftc@macos) is; the toolchain's own, as Swift Build finds it otherwise
    if !out.iter().any(|o| key(o) == "SWIFT_EXEC") {
        out.push(format!("SWIFT_EXEC={}", crate::dev::shims::toolchain().join("swiftc").display()));
    }
    // x86Sim phones are arm64: a generic simulator build would also make an x86_64 slice nobody runs
    if a.sdk().ends_with("simulator") && !out.iter().any(|s| s.starts_with("ARCHS=") || s.starts_with("ARCHS[")) {
        out.push("ARCHS=arm64".into());
    }
    typed_allocator_default(&mut out);
    // code Swift Build compiles for this Linux host (macros, build tool plugins): on a Mac it is built for macOS, where
    // the swift-syntax modules load Foundation, and packages lean on its extension members (StatefulMacro's
    // `replacingOccurrences` with no `import Foundation`). The same here (host_foundation), for host targets only,
    // picked by PLATFORM_NAME (linux) through a setting only the host platform defines (sweetpad drops conditional
    // `KEY[arch=...]` overrides)
    // SwiftUI's macros from the SDK bundle's OpenAppleMacrosServer (@State on a backticked property), ahead of
    // sweetpad's: the first plugin named wins
    if !out.iter().any(|s| key(s) == "OTHER_SWIFT_FLAGS") {
        let oam = sdk_bundle()?.join("OpenAppleMacrosServer");
        let plugin = match crate::fsx::which(&oam.to_string_lossy()) {
            Some(_) => format!("-load-plugin-executable {}#SwiftUIMacros ", oam.display()),
            None => String::new(),
        };
        out.push(format!("OTHER_SWIFT_FLAGS={plugin}$(inherited) $(X86SIM_HOST_SWIFT_FLAGS_$(PLATFORM_NAME))"));
        if let Some(m) = host_foundation()? {
            out.push(format!("X86SIM_HOST_SWIFT_FLAGS_linux=-I {} -Xfrontend -import-module -Xfrontend {HOST_FOUNDATION}", m.display()));
        }
    }
    // Xcode's previews engine (XOJIT): a Debug app's code in <Name>.debug.dylib loaded by a stub executable, as Xcode
    // 27 builds it (sweetpad asks for the older dynamic-replacement previews); off for optimized builds and archives
    if !out.iter().any(|s| matches!(key(s).as_str(), "ENABLE_PREVIEWS" | "ENABLE_XOJIT_PREVIEWS")) {
        out.extend(["ENABLE_XOJIT_PREVIEWS=YES".into(), "ENABLE_PREVIEWS=NO".into()]);
    }
    match (a.opt("-xcconfig"), std::env::var("XCODE_XCCONFIG_FILE").ok().filter(|v| !v.is_empty())) {
        (Some(c), _) => out.extend(["-xcconfig".into(), c.into()]),
        // (as xcodebuild reads it: Carthage users set it)
        (None, Some(c)) => out.extend(["-xcconfig".into(), c]),
        _ => {}
    }
    if let Some(d) = a.opt("-derivedDataPath") {
        out.extend(["-derivedDataPath".into(), d.into()]);
    } else if let Some((_, p)) = a.container()?.filter(|(k, p)| *k == super::args::Kind::Project && crate::dev::xcproj::holds(Path::new(p))) {
        // a project.xcproj's builds in the project's own DerivedData folder, as Xcode's (not the generated copy's)
        out.extend(["-derivedDataPath".into(), crate::dev::project::container_derived_data(Path::new(&p)).display().to_string()]);
    }
    if let (Some(p), true) = (a.opt("-testPlan"), a.has_action(&["test", "build-for-testing"])) {
        // Swift Build writes that plan's .xctestrun (not the scheme's default plan's)
        out.extend(["-testPlan".into(), p.into()]);
    }
    Ok(out)
}

/// One sweetpad build's results
#[derive(Default)]
pub struct Run {
    pub ok: bool,
    pub data: J,
    pub diags: String,
}

/// `sweetpad -o ndjson CMD`: Swift Build's lines shown as they come (or held for the log), diagnostics kept
pub fn run(x: &mut Ctx, cmd: &[&str], extra: &[String], stream: bool) -> Result<Run> {
    let a = x.a.clone();
    let mut full: Vec<String> = vec!["-o".into(), "ndjson".into()];
    full.extend(cmd.iter().map(|c| c.to_string()));
    if let Some((k, p)) = a.readable_container()? {
        full.extend([k.opt().into(), p]);
    }
    for (o, f) in [("-scheme", "--scheme"), ("-configuration", "--configuration")] {
        if let Some(v) = a.opt(o) {
            full.extend([f.into(), v.into()]);
        }
    }
    if cmd[0] != "settings" || !a.destinations.is_empty() || a.opt("-sdk").is_some() {
        full.extend(["--destination".into(), a.destination().into()]);
    }
    full.extend(["--non-interactive".into(), "--".into()]);
    full.extend(passthrough(x)?);
    full.extend(extra.iter().cloned());
    let sp = sweetpad()?;
    if a.flag("-verbose") {
        say(&format!("run: {} {}", sp.display(), full.iter().map(|f| super::args::invocation_arg(f)).collect::<Vec<_>>().join(" ")));
    }
    let mut env = build_env()?;
    // Swift Build's build events (x86sim tool swbuild-events between sweetpad and swbuild): Xcode's build log and
    // console (XCODEBUILD_SWBUILD_EVENTS: kept there, for a look)
    let keep = std::env::var("XCODEBUILD_SWBUILD_EVENTS").ok().filter(|v| !v.is_empty());
    let events = keep.clone().map(PathBuf::from).unwrap_or_else(|| tmpdir(&env).join(format!("xcodebuild-{}-swbuild-events.jsonl", std::process::id())));
    let _ = std::fs::remove_file(&events);
    let wrapper = helpers::swbuild_events()?;
    if let Some(real) = std::env::var("SWEETPAD_SWBUILD").ok().filter(|v| !v.is_empty() && Path::new(v) != wrapper) {
        env.push(("X86SIM_SWBUILD_REAL".into(), real));
    }
    env.push(("SWEETPAD_SWBUILD".into(), wrapper.display().to_string()));
    // sweetpad's LLVM through x86Sim's (shims::llvm_swiftbuild: Debug app extensions' entry aliases); a user's own
    // SWEETPAD_LLVM stays the one it runs
    if let Some(llvm) = crate::dev::tools::shim_path("swiftbuild", "llvm") {
        if let Some(own) = std::env::var("SWEETPAD_LLVM").ok().filter(|v| !v.is_empty() && Path::new(v) != llvm) {
            env.push(("X86SIM_SWEETPAD_LLVM".into(), own));
        }
        env.push(("SWEETPAD_LLVM".into(), llvm.display().to_string()));
    }
    env.push(("X86SIM_SWBUILD_EVENTS".into(), events.display().to_string()));
    // Xcode 27.2 builds with continueBuildingAfterErrors off, as sweetpad does: the first failed task cancels what has
    // not started yet. Xcode's "Continue building after errors" (-IDEBuildingContinueBuildingAfterErrors=YES) turns it on
    if a.continue_after_errors() {
        env.push(("X86SIM_SWBUILD_CONTINUE_AFTER_ERRORS".into(), "1".into()));
    }
    if keep.is_none() {
        x.temp_events.push(events.clone());
    }
    // Swift Build keeps many files open at once: with the usual soft limit of 1024 a large project fails with "Too
    // many open files"
    crate::boot::proc::raise_nofile(65536);
    let (r, w) = std::io::pipe()?;
    // the namespace's wrappers: this build's own, removed with the events
    let ns_dir = tmpdir(&env).join(format!("xcodebuild-{}-namespace", std::process::id()));
    x.temp_events.push(ns_dir.clone());
    let mut cmd = match helpers::namespace(&ns_dir) {
        Some((bwrap, ns)) => {
            let mut c = Command::new(bwrap);
            c.args(ns).arg(&sp);
            c
        }
        None => Command::new(&sp),
    };
    let mut child = cmd.args(&full).envs(env).stdout(w.try_clone()?).stderr(w).spawn().with_context(|| sp.display().to_string())?;
    // the Command keeps the pipe's write ends: without this the read below never ends
    drop(cmd);
    x.last = super::LastBuild { started: Some(crate::now()), events: Some(events), ..Default::default() };
    let (mut result, mut diags): (Option<J>, Vec<String>) = (None, vec![]);
    let mut glue = false;
    // Xcode's layout of the build description step: a blank line after "CreateBuildDescription", and the first task
    // straight after "Build description path:"
    let mut show = |x: &mut Ctx, line: &str| {
        if glue && line.is_empty() {
            glue = false;
            return;
        }
        glue = line.starts_with("Build description path: ");
        let lines: &[&str] = if line == "CreateBuildDescription" { &[line, ""] } else { &[line] };
        for l in lines {
            match &mut x.held {
                Some(h) => h.push(l.to_string()),
                None => super::out(l),
            }
        }
    };
    let quiet = a.quiet();
    for line in BufReader::new(r).split(b'\n') {
        let line = String::from_utf8_lossy(&line?).into_owned();
        let Ok(ev) = serde_json::from_str::<J>(&line).map_err(|_| ()).and_then(|v| if v.is_object() { Ok(v) } else { Err(()) }) else {
            if stream {
                show(x, &line);
            }
            continue;
        };
        match ev["event"].as_str().unwrap_or("") {
            "output" if stream && !quiet => {
                let t = ["line", "text", "data"].iter().find_map(|k| ev[*k].as_str().filter(|s| !s.is_empty())).unwrap_or("");
                show(x, t);
            }
            "scheme_action_output" if stream => show(x, &format!("{}: {}", ev["title"].as_str().unwrap_or("scheme action"), ev["message"].as_str().unwrap_or(""))),
            "task" if stream && !quiet => show(x, format!("{} {}", ev["kind"].as_str().unwrap_or("task"), ev["name"].as_str().unwrap_or("")).trim_end()),
            "diagnostic" => {
                let mut msg = format!("{}: {}", ev["severity"].as_str().unwrap_or("note"), ev["message"].as_str().unwrap_or(""));
                match &ev["location"] {
                    J::Object(l) if l.get("path").and_then(J::as_str).is_some_and(|p| !p.is_empty()) => {
                        let n = |k: &str| l.get(k).map(|v| if v.is_null() { "None".to_string() } else { v.to_string() }).unwrap_or("0".into());
                        msg = format!("{}:{}:{}: {msg}", l["path"].as_str().unwrap(), n("line"), n("column"));
                    }
                    J::String(l) if !l.is_empty() => msg = format!("{l}: {msg}"), // (sweetpad: "path:line:column")
                    _ => {}
                }
                let mut d = ev;
                d["time"] = json!(crate::now()); // (when: the issue's Timestamp)
                x.last.diagnostics.push(d);
                if stream {
                    show(x, &msg);
                }
                diags.push(msg);
            }
            "result" => result = Some(ev),
            _ => {}
        }
    }
    let status = child.wait()?;
    x.last.ended = Some(crate::now());
    let res = result.unwrap_or(J::Null);
    let ok = res["ok"].as_bool().unwrap_or(false) && status.success();
    if !res.is_null() && !ok {
        let err = &res["error"];
        for d in err["diagnostics"].as_array().into_iter().flatten() {
            let m = format!("{}: {}", d["severity"].as_str().unwrap_or("error"), d["message"].as_str().unwrap_or(""));
            if !diags.contains(&m) {
                diags.push(m);
            }
        }
        if let Some(m) = err["message"].as_str().filter(|m| !m.is_empty()) {
            diags.push(format!("error: {m}"));
            // an error before Swift Build had a word (package resolution: "couldn't resolve the package
            // dependencies: ...") comes only as the result's message: the build log and console show it like
            // sweetpad's own diagnostics, as xcodebuild prints a package resolution failure
            if !x.last.diagnostics.iter().any(|d| d["message"].as_str().is_some_and(|dm| m.contains(dm))) {
                x.last.diagnostics.push(json!({"severity": "error", "message": m}));
            }
        }
    }
    let data = res.get("data").filter(|d| d.is_object()).cloned().unwrap_or(json!({}));
    Ok(Run { ok, data, diags: diags.join("\n") })
}

/// KEY=MIN for a deployment-target error, when no target of the project sets KEY above MIN
fn deployment_retry(x: &Ctx, diags: &str) -> Option<Vec<String>> {
    static ERR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"deployment target '([A-Z_]+)' is set to ([\d.]+), but the range of supported deployment target versions is ([\d.]+) to").unwrap());
    let fixes: std::collections::BTreeMap<String, String> = ERR.captures_iter(diags).map(|m| (m[1].to_string(), m[3].to_string())).collect();
    if fixes.is_empty() {
        return None;
    }
    let ver = |s: &str| s.split('.').filter(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_digit())).map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let res: Vec<(&String, &String, Regex)> = fixes.iter().map(|(k, mn)| (k, mn, Regex::new(&format!(r#"{}"?\s*[=:]\s*"?([\d.]+)"#, regex_lite::escape(k))).unwrap())).collect();
    for f in x.a.project_files() {
        let Ok(b) = std::fs::read(&f) else { continue };
        let text = String::from_utf8_lossy(&b);
        for (k, mn, re) in &res {
            for v in re.captures_iter(&text) {
                if ver(&v[1]) > ver(mn) {
                    say(&format!("a target sets {k} = {}, others are below the SDK's {mn}: raise those in the project", &v[1]));
                    return None;
                }
            }
        }
    }
    Some(fixes.iter().map(|(k, v)| format!("{k}={v}")).collect())
}

/// A build with the stand-in's retries: deployment targets the SDK no longer supports (not for test actions, as
/// Xcode; XCODEBUILD_STRICT), App Intents x86Sim's processors refuse, package Clang modules' module maps
/// for transitive importers. (ok, sweetpad's result data)
pub fn build_with_retries(x: &mut Ctx, cmd: &[&str], before: Option<&dyn Fn()>) -> Result<(bool, J)> {
    let mut extra: Vec<String> = vec![];
    // (the headers an earlier build of this derived data found, from the start)
    let case_dir = x.a.opt("-derivedDataPath").map(|d| Path::new(d).join("Build/Intermediates.noindex")).unwrap_or_else(|| tmpdir(&[])).join("x86sim-header-case");
    let (case_overlay, case_forward) = (case_dir.join("overlay.yaml"), case_dir.join("include"));
    let case_flag = format!("OTHER_CFLAGS=$(inherited) -ivfsoverlay {} -idirafter {}", case_overlay.display(), case_forward.display());
    let mut case_headers = read_header_case_overlay(&case_overlay);
    if case_overlay.is_file() {
        extra.push(case_flag.clone());
    }
    // (each retry adds what the one before lacked; headers in another case come one failed compile at a time)
    for _ in 0..10 {
        if let Some(b) = before {
            b();
        }
        let r = run(x, cmd, &extra, true)?;
        x.last_diags = r.diags.clone();
        if r.ok {
            return Ok((true, r.data));
        }
        let mut more = vec![];
        // (a test action is Apple's: tests are a project's check, and Xcode fails the build there)
        let tests = x.a.has_action(&["test", "build-for-testing", "test-without-building"]);
        let strict = std::env::var("XCODEBUILD_STRICT").unwrap_or_else(|_| if tests { "1" } else { "0" }.into());
        let dt = if strict != "1" { deployment_retry(x, &r.diags) } else { None };
        if let Some(dt) = dt.filter(|d| !d.iter().all(|s| extra.contains(s))) {
            say(&format!("raising deployment targets the SDK no longer supports (Xcode stops here; XCODEBUILD_STRICT=1 does too): {}", dt.join(" ")));
            more.extend(dt);
        }
        // (Swift Build then plans neither ExtractAppIntentsMetadata nor AppIntentsSSUTraining)
        let app_intents = ["appintentsmetadataprocessor: ", "appintentsnltrainingprocessor: "].iter().any(|t| r.diags.contains(t));
        if app_intents && !extra.iter().any(|e| e == "LM_SKIP_METADATA_EXTRACTION=YES") {
            say("x86Sim's App Intents processors refused this project's App Intents (above); building without their metadata (LM_SKIP_METADATA_EXTRACTION=YES): the app runs, its App Shortcuts are not registered");
            more.push("LM_SKIP_METADATA_EXTRACTION=YES".into());
        }
        // a Clang module a Swift package builds, needed by importers of the package's Swift modules further down the
        // graph: Xcode finds its generated module map there, Swift Build only for direct dependents
        static MISSING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"missing required module '([A-Za-z0-9_]+)'").unwrap());
        let mods: std::collections::BTreeSet<String> = MISSING.captures_iter(&r.diags).map(|m| m[1].to_string()).collect();
        let have = extra.iter().find(|e| e.starts_with("OTHER_SWIFT_FLAGS=")).cloned().unwrap_or_default();
        let maps: Vec<String> = mods.iter().map(|m| format!("-Xcc -fmodule-map-file=$(OBJROOT)/GeneratedModuleMaps-$(PLATFORM_NAME)/{m}.modulemap")).filter(|m| !have.contains(m.as_str())).collect();
        if !maps.is_empty() {
            say(&format!("passing the module maps of package Clang modules to their transitive importers: {}", mods.iter().cloned().collect::<Vec<_>>().join(", ")));
            extra.retain(|e| *e != have);
            // (on top of the command line's own OTHER_SWIFT_FLAGS: the later override replaces it)
            let base = match have.is_empty() {
                true => passthrough(x)?.into_iter().find(|e| e.starts_with("OTHER_SWIFT_FLAGS=")).unwrap_or_else(|| "OTHER_SWIFT_FLAGS=$(inherited)".into()),
                false => have,
            };
            more.push(format!("{base} {}", maps.join(" ")));
        }
        // a header included in another case than its file's name (Xcode's disk ignores case: Provenance's ProSystem
        // core includes "ioapi.h", its file is Ioapi.h; Bliss includes "Memory.h", on a Mac the SDK's memory.h), for
        // C-family compiles: a VFS overlay in the derived data names each project file as it is included, beside the
        // file that includes it or in a folder above (an include path); an SDK header gets a forwarding header in a
        // folder searched after the system's (-idirafter), as a Mac finds it there last. (An overlay of the SDK's own
        // folder makes clang find its module maps twice: "module '_AvailabilityInternal' is defined in both ...")
        let mut found_new = false;
        let output = task_not_found(x.last.events.as_deref());
        let sdk_include: Vec<PathBuf> = super::archive::sdks()
            .into_iter()
            .filter(|s| s.platform == x.a.sdk())
            .map(|s| Path::new(&s.sdk_path).join("usr/include"))
            .collect();
        let mut named = vec![];
        for m in HEADER_NOT_FOUND.captures_iter(&output).chain(HEADER_NOT_FOUND.captures_iter(&r.diags)) {
            for (as_included, real) in header_case_matches(Path::new(&m[1]), &m[2], &sdk_include) {
                match sdk_include.iter().find_map(|d| as_included.strip_prefix(d).ok()) {
                    Some(rel) => {
                        let fwd = case_forward.join(rel);
                        if !fwd.is_file() {
                            std::fs::create_dir_all(fwd.parent().unwrap_or(&case_forward))?;
                            std::fs::write(&fwd, format!("#include \"{}\"\n", real.display()))?;
                            found_new = true;
                        }
                    }
                    None => found_new |= case_headers.insert(as_included.clone(), real).is_none(),
                }
                named.push(as_included.display().to_string());
            }
        }
        if found_new {
            std::fs::create_dir_all(&case_forward)?;
            std::fs::write(&case_overlay, header_case_overlay(&case_headers))?;
            say(&format!("headers included in another case than their files' (Linux file names are case-sensitive): {}", named.join(", ")));
            if !extra.contains(&case_flag) {
                more.push(case_flag.clone());
            }
        }
        let again = found_new;
        // a package build-tool plugin's tool that is a macOS-only binary artifact (Provenance's cores use SwiftGen's
        // swiftgen.artifactbundle): SwiftPM on Linux takes no variant for the host. The resolved artifacts get the
        // Linux triple on their macOS variant, so the tool runs under Darling as in script phases (crate::dev::macos)
        let artifacts = x.a.opt("-derivedDataPath").map(|d| Path::new(d).join("SourcePackages/artifacts"));
        let tools = r.diags.contains("is not supported on the target platform")
            && artifacts.is_some_and(|d| crate::dev::macos::linux_variants(&d).unwrap_or(false));
        if tools {
            say("running the macOS-only tools of package plugins under Darling (their artifacts take the Linux host)");
        } else if more.is_empty() && !again {
            return Ok((false, r.data));
        }
        extra.extend(more);
    }
    Ok((false, json!({})))
}

/// A compile's "'NAME' file not found" (a diagnostic line: the including file's path, line, column)
static HEADER_NOT_FOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^(/[^:\n]+):[^:\n]*:[^:\n]*: (?:fatal )?error: '([^'\n]+)' file not found").unwrap());

/// The compilers' "'NAME' file not found" lines in a build's Swift Build events (task output: Swift Build makes no
/// diagnostic of its own of them)
fn task_not_found(events: Option<&Path>) -> String {
    let Some(text) = events.and_then(|p| std::fs::read_to_string(p).ok()) else { return String::new() };
    fn strings<'a>(v: &'a J, out: &mut Vec<&'a str>) {
        match v {
            J::String(s) => out.push(s),
            J::Array(a) => a.iter().for_each(|v| strings(v, out)),
            J::Object(o) => o.values().for_each(|v| strings(v, out)),
            _ => {}
        }
    }
    let mut lines = vec![];
    for ev in text.lines().filter(|l| l.contains("file not found")).filter_map(|l| serde_json::from_str::<J>(l).ok()) {
        let mut ss = vec![];
        strings(&ev, &mut ss);
        lines.extend(ss.iter().flat_map(|s| s.lines()).filter(|l| l.ends_with("' file not found")).map(String::from));
    }
    lines.join("\n")
}

/// Where NAME (a relative include, "lib/Ioapi.h") names a file in another case: in the folder of the file INCLUDING it
/// and each folder above (a quoted include looks beside the file, an include path is often a folder above), and in
/// SYSTEM's folders; each (the path as included, the file)
fn header_case_matches(including: &Path, name: &str, system: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    if name.starts_with('/') || name.split('/').any(|c| c == ".." || c.is_empty()) {
        return vec![];
    }
    let dirs = including.ancestors().skip(1).take(8).chain(system.iter().map(PathBuf::as_path));
    dirs.filter_map(|d| Some((d.join(name), case_resolve(d, name)?))).collect()
}

/// BASE/REL found ignoring case, when it is not there as written
fn case_resolve(base: &Path, rel: &str) -> Option<PathBuf> {
    if base.join(rel).exists() {
        return None;
    }
    let mut at = base.to_path_buf();
    for c in rel.split('/') {
        let exact = at.join(c);
        at = if exact.exists() {
            exact
        } else {
            let hit = std::fs::read_dir(&at).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(c))?;
            hit.path()
        };
    }
    at.is_file().then_some(at)
}

/// An overlay header_case_overlay wrote: its files whose targets are still there
fn read_header_case_overlay(p: &Path) -> std::collections::BTreeMap<PathBuf, PathBuf> {
    let Some(o) = std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<J>(&b).ok()) else { return Default::default() };
    let mut m = std::collections::BTreeMap::new();
    for root in o["roots"].as_array().into_iter().flatten() {
        let dir = Path::new(root["name"].as_str().unwrap_or(""));
        for f in root["contents"].as_array().into_iter().flatten() {
            if let (Some(n), Some(real)) = (f["name"].as_str(), f["external-contents"].as_str().map(PathBuf::from).filter(|r| r.is_file())) {
                m.insert(dir.join(n), real);
            }
        }
    }
    m
}

/// A clang VFS overlay naming each file (as included -> the file)
fn header_case_overlay(files: &std::collections::BTreeMap<PathBuf, PathBuf>) -> String {
    let mut dirs: std::collections::BTreeMap<&Path, Vec<J>> = Default::default();
    for (named, real) in files {
        let (Some(dir), Some(name)) = (named.parent(), named.file_name()) else { continue };
        dirs.entry(dir).or_default().push(json!({"type": "file", "name": name.to_string_lossy(), "external-contents": real.display().to_string()}));
    }
    let roots: Vec<J> = dirs.into_iter().map(|(d, c)| json!({"type": "directory", "name": d.display().to_string(), "contents": c})).collect();
    json!({"version": 0, "case-sensitive": "false", "roots": roots}).to_string()
}

/// `sweetpad settings show` (JSON): the targets' resolved settings, or sweetpad's output when it gave none
fn settings_show(x: &Ctx, target: Option<&str>) -> Result<std::result::Result<Vec<J>, String>> {
    let a = &x.a;
    let mut full: Vec<String> = vec!["-o".into(), "json".into(), "settings".into(), "show".into()];
    if let Some((k, p)) = a.readable_container()? {
        full.extend([k.opt().into(), p]);
    }
    if let Some(t) = target {
        full.extend(["--target".into(), t.into()]);
    }
    for (o, f) in [("-scheme", "--scheme"), ("-configuration", "--configuration")] {
        if let Some(v) = a.opt(o) {
            full.extend([f.into(), v.into()]);
        }
    }
    full.extend(["--destination".into(), a.destination().into(), "--".into()]);
    full.extend(passthrough(x)?);
    let o = Command::new(sweetpad()?).args(&full).envs(build_env()?).stdin(Stdio::null()).output()?;
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    match serde_json::from_str::<J>(&text).ok().and_then(|j| j["data"]["targets"].as_array().cloned()) {
        Some(t) => Ok(Ok(t)),
        None => Ok(Err(text + &String::from_utf8_lossy(&o.stderr))),
    }
}

fn target_name(t: &J) -> String {
    ["target", "name"].iter().find_map(|k| t[*k].as_str().filter(|s| !s.is_empty())).or(t["settings"]["TARGET_NAME"].as_str()).unwrap_or("").to_string()
}

/// Resolved build settings: {target name: settings} for the scheme, or for one target
pub fn settings(x: &Ctx, target: Option<&str>) -> IndexMap<String, IndexMap<String, J>> {
    let Ok(Ok(ts)) = settings_show(x, target) else { return IndexMap::new() };
    ts.iter().map(|t| (target_name(t), serde_json::from_value(t["settings"].clone()).unwrap_or_default())).collect()
}

/// -showBuildSettings [-json]
pub fn show_build_settings(x: &Ctx) -> Result<i32> {
    let a = &x.a;
    let targets = match settings_show(x, None)? {
        Ok(t) => t,
        Err(text) => {
            if text.contains("no target matched scheme") && a.flag("-skipUnavailableActions") {
                return Ok(0); // a scheme that builds nothing (test-only): xcodebuild prints no settings for it
            }
            eprint!("{text}");
            return Ok(65);
        }
    };
    let action = a.actions.first().map(String::as_str).unwrap_or("build");
    let mut out = vec![];
    for t in &targets {
        let mut st: IndexMap<String, J> = serde_json::from_value(t["settings"].clone()).unwrap_or_default();
        // a generic build has no run destination: report the arm64 slice the build makes
        if matches!(st.get("ARCHS").and_then(J::as_str), Some("x86_64" | "")) {
            for k in ["ARCHS", "CURRENT_ARCH", "NATIVE_ARCH"] {
                st.insert(k.into(), "arm64".into());
            }
        }
        st.insert("ACTION".into(), action.into());
        // the SDK's default (SDKSettings DefaultProperties): sweetpad's settings dump leaves it empty
        if st.get("PLATFORM_NAME").and_then(J::as_str).is_some_and(|p| p.ends_with("simulator"))
            && st.get("LLVM_TARGET_TRIPLE_SUFFIX").is_none_or(|v| v.as_str().is_some_and(str::is_empty) || v.is_null())
        {
            st.insert("LLVM_TARGET_TRIPLE_SUFFIX".into(), "-simulator".into());
        }
        out.push((target_name(t), st));
    }
    if a.flag("-json") {
        #[derive(serde::Serialize)]
        struct Row<'a> {
            action: &'a str,
            target: &'a str,
            #[serde(rename = "buildSettings")]
            build_settings: &'a IndexMap<String, J>,
        }
        let rows: Vec<Row> = out.iter().map(|(t, st)| Row { action, target: t, build_settings: st }).collect();
        super::out(&crate::dev::py::json(&rows, Some(2)));
    } else {
        for (t, st) in &out {
            super::out(&format!("Build settings for action {action} and target {t}:"));
            let mut keys: Vec<&String> = st.keys().collect();
            keys.sort();
            for k in keys {
                super::out(&format!("    {k} = {}", super::py_str(&st[k])));
            }
            super::out("");
        }
    }
    Ok(0)
}

/// -list [-json]: the schemes (sweetpad scheme list), and a project's targets and configurations (its pbxproj)
pub fn list_project(x: &Ctx) -> Result<i32> {
    let a = &x.a;
    let Some((kind, path)) = a.container()? else { return die("the directory does not contain an Xcode project or workspace", 66) };
    let read = a.readable_container()?.map(|c| c.1).unwrap_or_else(|| path.clone());
    let o = Command::new(sweetpad()?).args(["-o", "json", "scheme", "list", kind.opt(), &read]).envs(build_env()?).stdin(Stdio::null()).output()?;
    let text = String::from_utf8_lossy(&o.stdout);
    let schemes: Vec<String> = match serde_json::from_str::<J>(&text) {
        Ok(j) => j["data"]["schemes"].as_array().into_iter().flatten().map(|s| s.get("name").and_then(J::as_str).map(String::from).unwrap_or_else(|| super::py_str(s))).collect(),
        Err(_) => text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect(),
    };
    let name = super::args::stem(&path);
    let (mut targets, mut configs) = (vec![], vec![]);
    if kind == super::args::Kind::Project {
        let p = crate::dev::pbxproj::read(&Path::new(&read).join("project.pbxproj"))?;
        let root = p.root().ok_or_else(|| anyhow::anyhow!("{path}: no rootObject"))?;
        let ids: Vec<&str> = root.get("targets").and_then(plist::Value::as_array).into_iter().flatten().filter_map(plist::Value::as_string).collect();
        targets = ids.iter().map(|id| p.object(id).and_then(|t| crate::dev::pbxproj::str(t, "name")).unwrap_or(id).to_string()).collect();
        configs = p
            .get(root, "buildConfigurationList")
            .map(|l| p.refs(l, "buildConfigurations").iter().map(|(_, c)| crate::dev::pbxproj::str(c, "name").unwrap_or("").to_string()).collect())
            .unwrap_or_default();
    }
    if a.flag("-json") {
        // (keys in xcodebuild's order: name, schemes, targets, configurations)
        let mut body: IndexMap<&str, J> = IndexMap::from([("name", J::from(name)), ("schemes", json!(schemes))]);
        if kind == super::args::Kind::Project {
            body.extend([("targets", json!(targets)), ("configurations", json!(configs))]);
        }
        let top: IndexMap<&str, IndexMap<&str, J>> = IndexMap::from([(kind.word(), body)]);
        super::out(&crate::dev::py::json(&top, Some(2)));
        return Ok(0);
    }
    if kind == super::args::Kind::Project {
        super::out(&format!("Information about project \"{name}\":\n    Targets:"));
        targets.iter().for_each(|t| super::out(&format!("        {t}")));
        super::out("\n    Build Configurations:");
        configs.iter().for_each(|c| super::out(&format!("        {c}")));
        super::out(&format!("\n    If no build configuration is specified and -scheme is not passed then \"{}\" is used.\n", configs.last().map_or("Release", String::as_str)));
        super::out("    Schemes:");
    } else {
        super::out(&format!("Information about workspace \"{name}\":\n    Schemes:"));
    }
    schemes.iter().for_each(|s| super::out(&format!("        {s}")));
    Ok(0)
}

#[cfg(test)]
mod typed_allocator_tests {
    #[test]
    fn typed_allocator_is_the_compiler_default_unless_given() {
        let mut out = vec!["CLANG_ENABLE_C_TYPED_ALLOCATOR_SUPPORT=YES".to_string()];
        super::typed_allocator_default(&mut out);
        assert_eq!(out, ["CLANG_ENABLE_C_TYPED_ALLOCATOR_SUPPORT=YES", "CLANG_ENABLE_CPLUSPLUS_TYPED_ALLOCATOR_SUPPORT=compiler-default"]);
    }
}

#[cfg(test)]
mod build_path_tests {
    use std::path::PathBuf;

    #[test]
    fn swift_toolchain_is_on_swift_builds_path() {
        let extra = [PathBuf::from("/ld"), PathBuf::from("/pods")];
        let tc = PathBuf::from("/tc/usr/bin");
        let path = |p: &str| super::build_path(&extra, p.as_ref(), &tc).unwrap().into_string().unwrap();
        // a shell without swift: the toolchain comes last
        assert_eq!(path("/usr/bin:/bin"), "/ld:/pods:/usr/bin:/bin:/tc/usr/bin");
        // already on PATH: it stays where the caller has it; nothing twice, no empty entries
        assert_eq!(path("/pods:/tc/usr/bin::/usr/bin"), "/ld:/pods:/tc/usr/bin:/usr/bin");
    }
}

#[cfg(test)]
mod header_case_tests {
    use std::path::{Path, PathBuf};

    #[test]
    fn headers_included_in_another_case() {
        let t = std::env::temp_dir().join(format!("x86sim-header-case-{}", std::process::id()));
        std::fs::create_dir_all(t.join("core/lib")).unwrap();
        std::fs::create_dir_all(t.join("Include/Zip")).unwrap();
        std::fs::write(t.join("core/lib/Ioapi.h"), "").unwrap();
        std::fs::write(t.join("core/lib/Zip.h"), "").unwrap();
        std::fs::write(t.join("Include/Zip/Unzip.h"), "").unwrap();
        let diags = format!("{0}/core/lib/Zip.h:58:10: error: 'ioapi.h' file not found\n{0}/core/lib/Zip.h:59:10: error: 'zip/unzip.h' file not found\nerror: 'x.h' file not found", t.display());
        let found: Vec<(PathBuf, PathBuf)> = super::HEADER_NOT_FOUND.captures_iter(&diags).flat_map(|m| super::header_case_matches(Path::new(&m[1]), &m[2], &[])).collect();
        // beside the including file; zip/unzip.h nowhere (Include/Zip is no folder "zip" above the file)
        assert_eq!(found, vec![(t.join("core/lib/ioapi.h"), t.join("core/lib/Ioapi.h"))]);
        // a folder above with zip/ in another case
        std::fs::create_dir_all(t.join("core/Zip")).unwrap();
        std::fs::write(t.join("core/Zip/UNZIP.h"), "").unwrap();
        let m = super::header_case_matches(&t.join("core/lib/Zip.h"), "zip/unzip.h", &[]);
        assert_eq!(m, vec![(t.join("core/zip/unzip.h"), t.join("core/Zip/UNZIP.h"))]);
        // a file there as written, or a path out of the folder: nothing
        assert!(super::header_case_matches(&t.join("core/lib/Zip.h"), "Zip.h", &[]).is_empty());
        assert!(super::header_case_matches(&t.join("core/lib/Zip.h"), "../lib/ioapi.h", &[]).is_empty());
        // an SDK header ("Memory.h" is the SDK's memory.h on a Mac)
        std::fs::create_dir_all(t.join("sdk/usr/include")).unwrap();
        std::fs::write(t.join("sdk/usr/include/memory.h"), "").unwrap();
        let m = super::header_case_matches(&t.join("core/lib/Zip.h"), "Memory.h", &[t.join("sdk/usr/include")]);
        assert_eq!(m, vec![(t.join("sdk/usr/include/Memory.h"), t.join("sdk/usr/include/memory.h"))]);
        let all: std::collections::BTreeMap<PathBuf, PathBuf> = found.into_iter().chain(m).collect();
        std::fs::write(t.join("o.yaml"), super::header_case_overlay(&all)).unwrap();
        assert_eq!(super::read_header_case_overlay(&t.join("o.yaml")), all);
        let o: serde_json::Value = serde_json::from_str(&super::header_case_overlay(&all)).unwrap();
        assert_eq!(o["roots"][0]["name"], t.join("core/lib").display().to_string());
        assert_eq!(o["roots"][0]["contents"][0]["name"], "ioapi.h");
        std::fs::remove_dir_all(&t).unwrap();
    }
}
