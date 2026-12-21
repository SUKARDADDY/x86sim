//! The Runner and its plugins as one SwiftPM package (from .flutter-plugins-dependencies and each plugin's own
//! Package.swift; the app's Swift sources and plugin registrant copied in, the bridging header become an `import
//! PluginRegistrant`), and the plugins with only a podspec built with CocoaPods and `x86sim tool xcbuild`, linked into
//! the same Runner. The pods come from the app's own ios/Podfile (its extra pods and extension targets kept), run with
//! Flutter's pod helpers replaced (podfile()).
use crate::dev::project::entries;
use crate::dev::ship::glob_dir;
use crate::exit::Exit;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(serde::Deserialize)]
struct Deps {
    plugins: Platforms,
}

#[derive(serde::Deserialize)]
struct Platforms {
    #[serde(default)]
    ios: Vec<Plugin>,
}

#[derive(serde::Deserialize)]
struct Plugin {
    name: String,
    path: String,
    #[serde(default = "yes")]
    native_build: bool,
    #[serde(default)]
    dev_dependency: bool,
}

fn yes() -> bool {
    true
}

/// A CocoaPods-only plugin: its name and the directory holding its podspec
pub struct PodPlugin {
    pub name: String,
    pub dir: PathBuf,
}

fn re(p: &str) -> regex_lite::Regex {
    regex_lite::Regex::new(p).unwrap()
}

fn fail(msg: String) -> anyhow::Error {
    Exit(1, msg).into()
}

/// `cp -RL` without .build / .swiftpm at any level (a package may link its sources from the plugin's parent directory:
/// a relative link would point nowhere once the package has moved)
fn copy_followed(from: &Path, to: &Path) -> Result<()> {
    if from.metadata()?.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in entries(from) {
            let n = e.file_name().unwrap();
            if n != ".build" && n != ".swiftpm" {
                copy_followed(&e, &to.join(n))?;
            }
        }
    } else {
        std::fs::copy(from, to)?;
    }
    Ok(())
}

/// `([\[,]\s*)"FlutterFramework"\s*,?(?=\s*[\],])` -> `$1`: an array element removed, its delimiter kept
fn drop_elements(line: &str) -> String {
    let r = re(r#"([\[,]\s*)"FlutterFramework"\s*,?(\s*[\],])"#);
    let mut s = line.to_string();
    let mut at = 0;
    while let Some(c) = r.captures_at(&s, at) {
        let (start, keep) = (c.get(0).unwrap().start(), c.get(1).unwrap().len());
        s.replace_range(start + keep..c.get(2).unwrap().start(), "");
        at = start + keep;
    }
    s
}

/// A plugin's Package.swift without its FlutterFramework dependency (on a Mac that product vends Flutter.xcframework;
/// here Flutter comes from the framework search path, and the placeholder in the graph makes Swift Build abort
/// "linked as a static library by ... and ..."). Only the dependency goes: a whole single-line .package / .product
/// call, an inline array element, or an element on its own line after array context; anything else fails closed.
pub fn scrub_manifest(text: &str) -> std::result::Result<String, String> {
    let call = re(r#"\.(package|product)\([^()]*"FlutterFramework"[^()]*\)\s*,?\s*"#);
    let alone = re(r#"^\s*"FlutterFramework"\s*,?\s*$"#);
    let mut kept: Vec<String> = vec![];
    for line in text.split('\n') {
        if !line.contains("FlutterFramework") {
            kept.push(line.into());
            continue;
        }
        let prev = kept.iter().rev().map(|k| k.trim()).find(|k| !k.is_empty()).unwrap_or("").to_string();
        let mut l = drop_elements(&call.replace_all(line, ""));
        let standalone = alone.is_match(&l);
        if standalone && (prev.ends_with('[') || prev.ends_with(',')) {
            l.clear();
        }
        if l.contains("FlutterFramework") {
            return Err(l.trim().to_string());
        }
        if !l.trim().is_empty() || standalone {
            kept.push(l);
        }
    }
    Ok(kept.join("\n"))
}

/// Writes the RunnerShell package into OUT; POD_BUILD builds the CocoaPods-only plugins (with [`pods`]) and gives the
/// registrant's C flags for their headers. Returns the summary line.
pub fn shell(app: &Path, out: &Path, min_ios: &str, pod_build: impl FnOnce(&[PodPlugin]) -> Result<Vec<String>>) -> Result<String> {
    let runner = app.join("ios/Runner");
    // Flutter (3.50 and later) writes no .flutter-plugins-dependencies for an app without plugins
    let deps_file = app.join(".flutter-plugins-dependencies");
    let deps: Deps = match std::fs::read(&deps_file) {
        Ok(b) => serde_json::from_slice(&b).with_context(|| deps_file.display().to_string())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Deps { plugins: Platforms { ios: vec![] } },
        Err(e) => return Err(anyhow::Error::new(e).context(deps_file.display().to_string())),
    };
    let (mut plugins, mut pods) = (vec![], vec![]);
    for p in deps.plugins.ios.into_iter().filter(|p| p.native_build && !p.dev_dependency) {
        let root = Path::new(&p.path);
        let in_platform = |file: &str| ["ios", "darwin"].iter().map(|d| root.join(d)).find(|d| d.join(file).is_file());
        let Some(pkg) = in_platform(&format!("{}/Package.swift", p.name)).map(|d| d.join(&p.name)) else {
            let dir = in_platform(&format!("{}.podspec", p.name)).ok_or_else(|| fail(format!("{}: no ios/ or darwin/ Package.swift or {}.podspec", p.name, p.name)))?;
            pods.push(PodPlugin { name: p.name, dir });
            continue;
        };
        let manifest = std::fs::read_to_string(pkg.join("Package.swift"))?;
        let product = re(r#"\.library\(\s*name:\s*"([^"]+)""#).captures(&manifest).map(|c| c[1].to_string());
        let product = product.ok_or_else(|| fail(format!("{}: {}/Package.swift declares no .library product to link", p.name, pkg.display())))?;
        plugins.push((p.name, pkg, product));
    }
    let (src_runner, src_reg) = (out.join("Sources/Runner"), out.join("Sources/PluginRegistrant"));
    std::fs::create_dir_all(&src_runner)?;
    std::fs::create_dir_all(src_reg.join("include"))?;
    for f in glob_dir(&runner, "", ".swift") {
        let body = std::fs::read_to_string(&f)?;
        let body = if body.contains("GeneratedPluginRegistrant") { format!("import PluginRegistrant\n{body}") } else { body };
        std::fs::write(src_runner.join(f.file_name().unwrap()), body)?;
    }
    std::fs::copy(runner.join("GeneratedPluginRegistrant.h"), src_reg.join("include/GeneratedPluginRegistrant.h"))?;

    // only the plugins this build links: dev dependencies are registered in the generated file but are not part of a
    // release app
    let kept: Vec<&str> = plugins.iter().map(|(n, _, _)| n.as_str()).chain(pods.iter().map(|p| p.name.as_str())).collect();
    let registrant = std::fs::read_to_string(runner.join("GeneratedPluginRegistrant.m"))?;
    let registrant =
        re(r"(?s)#if __has_include\(<([^/]+)/[^>]+>\)\n.*?#endif\n").replace_all(&registrant, |c: &regex_lite::Captures| if kept.contains(&&c[1]) { c[0].to_string() } else { String::new() });
    let imported: Vec<String> = re(r"#import <[^/]+/([A-Za-z0-9_]+)\.h>").captures_iter(&registrant).map(|c| c[1].to_string()).collect();
    let call = re(r"^\s*\[([A-Za-z0-9_]+) registerWithRegistrar");
    let registrant: Vec<&str> = registrant.split('\n').filter(|l| call.captures(l).is_none_or(|c| imported.iter().any(|i| *i == c[1]))).collect();
    std::fs::write(src_reg.join("GeneratedPluginRegistrant.m"), registrant.join("\n"))?;

    // plugins under Packages/ beside a FlutterFramework package, as Flutter generates on a Mac, where a newer plugin
    // manifest's `.package(name: "FlutterFramework", path: "../FlutterFramework")` resolves to it (a placeholder: the
    // Flutter module comes from the framework search path, and scrub_manifest drops that dependency from the copies)
    let packages = out.join("Packages");
    if packages.is_dir() {
        crate::dev::ship::remove_tree(&packages)?;
    }
    let fw = packages.join("FlutterFramework");
    std::fs::create_dir_all(fw.join("Sources/FlutterFramework"))?;
    std::fs::write(
        fw.join("Package.swift"),
        "// swift-tools-version: 5.9\n// Generated by x86sim dev flutter. Do not edit.\nimport PackageDescription\n\nlet package = Package(\n  name: \"FlutterFramework\",\n  products: [.library(name: \"FlutterFramework\", targets: [\"FlutterFramework\"])],\n  targets: [.target(name: \"FlutterFramework\")]\n)\n",
    )?;
    std::fs::write(fw.join("Sources/FlutterFramework/FlutterFramework.swift"), "// Placeholder: plugins that declare a FlutterFramework dependency link this.\n")?;
    let base = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    // a plugin's package at the depth it has in the plugin (Packages/<name>/<ios|darwin>/<package>), the rest of each
    // level linked to the original: a manifest reads files relative to #file (FlutterFire: ../../pubspec.yaml,
    // ../generated_firebase_sdk_version.txt), which on a Mac resolve through Flutter's link to the plugin's package
    let mirrored = |name: &str, pkg: &Path| Path::new(name).join(pkg.parent().unwrap().file_name().unwrap()).join(base(pkg));
    // a dependency on another plugin of the app by its sibling path, `path: "../<plugin>"` (Flutter rewrites it to its
    // own layout too, _copyPluginAndUpdateManifest), goes to that plugin's copy
    let sibling = re(r#"(path:\s*)"\.\./([^"/]+)""#);
    for (name, pkg, _) in &plugins {
        let dest = packages.join(mirrored(name, pkg));
        let (platform, root) = (pkg.parent().unwrap(), pkg.parent().unwrap().parent().unwrap());
        let (dest_platform, dest_root) = (dest.parent().unwrap(), dest.parent().unwrap().parent().unwrap());
        std::fs::create_dir_all(dest_platform)?;
        for (orig, at, own) in [(platform, dest_platform, pkg.as_path()), (root, dest_root, platform)] {
            for e in entries(orig).into_iter().filter(|e| e != own) {
                std::os::unix::fs::symlink(std::path::absolute(&e)?, at.join(e.file_name().unwrap())).map_err(|err| fail(format!("{name}: cannot link {} into the shell package: {err}", e.display())))?;
            }
        }
        copy_followed(pkg, &dest).map_err(|e| fail(format!("{name}: cannot copy {} into the shell package: {e}", pkg.display())))?;
        let m = dest.join("Package.swift");
        let text = scrub_manifest(&std::fs::read_to_string(&m)?).map_err(|l| fail(format!("{name}: unsupported FlutterFramework reference in {}: {l}", m.display())))?;
        let text = sibling.replace_all(&text, |c: &regex_lite::Captures| match plugins.iter().find(|(n, _, _)| *n == c[2]) {
            Some((n, p, _)) => format!("{}\"../../../{}\"", &c[1], mirrored(n, p).display()),
            None => c[0].to_string(),
        });
        std::fs::write(&m, text.as_ref())?;
    }

    // the registrant reads the CocoaPods plugins' headers from the pods build
    let reg_flags = pod_build(&pods)?;
    let reg_settings = if reg_flags.is_empty() {
        String::new()
    } else {
        let flags: Vec<String> = reg_flags.iter().map(|f| serde_json::to_string(f).unwrap()).collect();
        format!("\n      cSettings: [.unsafeFlags([{}])],", flags.join(", "))
    };
    let deps: String = plugins.iter().map(|(name, pkg, _)| format!("    .package(path: \"Packages/{}\"),\n", mirrored(name, pkg).display())).collect();
    let prods: String = plugins.iter().map(|(_, pkg, product)| format!("        .product(name: \"{product}\", package: \"{}\"),\n", base(pkg))).collect();
    std::fs::write(
        out.join("Package.swift"),
        format!(
            "// swift-tools-version: 5.9\n// Generated by x86sim dev flutter. Do not edit.\nimport PackageDescription\n\nlet package = Package(\n  name: \"RunnerShell\",\n  platforms: [.iOS(\"{min_ios}\")],\n  dependencies: [\n{deps}  ],\n  targets: [\n    .target(\n      name: \"PluginRegistrant\",\n      dependencies: [\n{prods}      ],{reg_settings}\n    ),\n    .executableTarget(\n      name: \"Runner\",\n      dependencies: [\"PluginRegistrant\"],\n      swiftSettings: [.unsafeFlags([\"-parse-as-library\"])]\n    ),\n  ]\n)\n"
        ),
    )?;
    let mut line = format!("shell package: {} plugins: {}", plugins.len(), plugins.iter().map(|(n, _, _)| n.as_str()).collect::<Vec<_>>().join(", "));
    if !pods.is_empty() {
        line += &format!("; CocoaPods plugins: {}", pods.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "));
    }
    Ok(line)
}

/// What CocoaPods brings to one target of the app (the Runner, an extension)
#[derive(Default, Debug, Clone)]
pub struct Linked {
    /// swiftc flags that find the pods' modules
    pub compile: Vec<String>,
    /// link flags, each behind -Xlinker
    pub link: Vec<String>,
    /// the pods' resource bundles, for the target's bundle root
    pub bundles: Vec<PathBuf>,
}

impl Linked {
    /// as `swift build` arguments
    pub fn swift_args(&self) -> Vec<String> {
        self.compile.iter().flat_map(|f| ["-Xswiftc".to_string(), f.clone()]).chain(self.link.iter().cloned()).collect()
    }
}

/// What the pods bring to the app
#[derive(Default, Debug)]
pub struct Pods {
    pub runner: Linked,
    /// by extension target name: the pods the app's Podfile gives that target
    pub exts: std::collections::BTreeMap<String, Linked>,
    /// dynamic frameworks for Frameworks/ (built or vendored by a pod; Flutter's excluded)
    pub embed: Vec<PathBuf>,
    /// the registrant's C flags for the CocoaPods plugins' headers
    pub registrant: Vec<String>,
}

fn split(v: &str) -> Vec<String> {
    crate::dev::pypath::split(v).unwrap_or_else(|| v.split_whitespace().map(String::from).collect())
}

/// Where and how the CocoaPods plugins are built: the SDK (iphoneos, iphonesimulator) and configuration (Release, Debug)
pub struct PodTarget<'a> {
    pub sdk: &'a str,
    pub configuration: &'a str,
}

fn ruby(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Whether the app's ios/Podfile adds pods of its own (beyond Flutter's helpers)
pub fn declares_pods(podfile: &str) -> bool {
    re(r"(?m)^\s*pod\s").is_match(podfile)
}

/// The Podfile pods() installs from: the app's own ios/Podfile (if any) evaluated with Flutter's podhelper replaced, as
/// `flutter build ios` runs it on a Mac. Its targets, extra pods (relative paths taken from ios/, as there) and hooks
/// stay; flutter_install_all_ios_pods adds the Flutter pod (vendoring the engine framework the build links) and only
/// the plugins with no Package.swift (the rest are in the shell package), and links .symlinks/plugins as Flutter does.
/// Without an app Podfile: target 'Runner' with those pods (static libraries).
/// The post_install hook also writes x86sim-targets.json: each aggregate target, its app target and its pod targets.
pub fn podfile(ios: &Path, pods: &Path, plugins: &[PodPlugin], min_ios: &str) -> String {
    let lines: String = plugins.iter().map(|p| format!("  pod {}, :path => {}\n", ruby(&p.name), ruby(&p.dir.to_string_lossy()))).collect();
    let app = ios.join("Podfile");
    let body = if app.is_file() {
        format!("instance_eval(File.read({0}), {0})", ruby(&app.to_string_lossy()))
    } else {
        format!("project {}\ntarget 'Runner' do\n  flutter_install_all_ios_pods\nend", ruby("Runner"))
    };
    format!(
        r#"# Generated by x86sim dev flutter. Do not edit.
require 'json'
require 'fileutils'
X86SIM_IOS = {ios}
def platform(*args)
  @x86sim_platform = true if current_target_definition.root?
  super(*args)
end
def flutter_ios_podfile_setup; end
def flutter_additional_ios_build_settings(_target); end
def flutter_install_ios_engine_pod(_dir = nil)
  pod 'Flutter', :path => {flutter}
end
def flutter_install_plugin_pods(_dir = nil, *_rest)
  links = File.join(X86SIM_IOS, '.symlinks')
  FileUtils.rm_rf(links)
  FileUtils.mkdir_p(File.join(links, 'plugins'))
  deps = JSON.parse(File.read(File.join(X86SIM_IOS, '..', '.flutter-plugins-dependencies')))
  (deps.dig('plugins', 'ios') || []).each {{ |p| File.symlink(p['path'], File.join(links, 'plugins', p['name'])) if p.fetch('native_build', true) }}
{lines}end
def flutter_install_all_ios_pods(dir = nil)
  flutter_install_ios_engine_pod(dir)
  flutter_install_plugin_pods(dir)
end
def pod(name = nil, *req)
  o = req.last.is_a?(Hash) ? req.last : {{}}
  [:path, :podspec].each {{ |k| o[k] = File.expand_path(o[k], X86SIM_IOS) if o[k].is_a?(String) && o[k] !~ %r{{\A\w+://}} }}
  super(name, *req)
end
def project(path, *rest)
  super(File.expand_path(path, X86SIM_IOS), *rest)
end
def xcodeproj(*args)
  project(*args)
end
def post_install(&block)
  @x86sim_post = block
end
{body}
platform :ios, '{min_ios}' unless @x86sim_platform
method, options = installation_method
install! method, options.merge(:integrate_targets => false, :warn_for_unused_master_specs_repo => false)
Pod::Podfile::DSL.instance_method(:post_install).bind_call(self) do |installer|
  @x86sim_post.call(installer) if @x86sim_post
  installer.pods_project.targets.each do |t|
    t.build_configurations.each {{ |c| c.build_settings['IPHONEOS_DEPLOYMENT_TARGET'] = '{min_ios}' }}
  end
  File.write('x86sim-targets.json', JSON.generate(installer.aggregate_targets.map {{ |t| {{ 'name' => t.name, 'target' => t.target_definition.name, 'pods' => t.pod_targets.map(&:name) }} }}))
end
"#,
        ios = ruby(&ios.to_string_lossy()),
        flutter = ruby(&pods.join("Flutter").to_string_lossy()),
    )
}

#[derive(serde::Deserialize)]
struct Aggregate {
    name: String,
    target: String,
    pods: Vec<String>,
}

/// Installs the pods in SHELL/pods from [`podfile`] (`pod install` without integrating into the app's project) and
/// builds, for T's SDK in T's configuration by xcbuild, the aggregate target of the Runner and of each extension in
/// EXTS that the Podfile gives pods. Output of pod and xcbuild goes to LOG.
pub fn pods(app: &Path, shell: &Path, asm: &Path, plugins: &[PodPlugin], exts: &[String], min_ios: &str, t: &PodTarget, log: &Path) -> Result<Pods> {
    let ios = app.join("ios");
    if plugins.is_empty() && !std::fs::read_to_string(ios.join("Podfile")).is_ok_and(|p| declares_pods(&p)) {
        return Ok(Pods::default());
    }
    std::fs::write(log, "")?;
    let logf = || -> Result<Stdio> { Ok(std::fs::OpenOptions::new().append(true).open(log)?.into()) };
    let say = |l: &str| -> Result<()> { Ok(std::io::Write::write_all(&mut std::fs::OpenOptions::new().append(true).open(log)?, format!("{l}\n").as_bytes())?) };
    let pods = shell.join("pods");
    std::fs::create_dir_all(pods.join("Flutter"))?;
    let fw = pods.join("Flutter/Flutter.framework");
    if fw.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir_all(&fw)?;
    } else {
        let _ = std::fs::remove_file(&fw);
    }
    std::os::unix::fs::symlink(asm.join("Flutter.framework"), &fw)?;
    std::fs::write(
        pods.join("Flutter/Flutter.podspec"),
        "# Generated by x86sim dev flutter: the engine framework the build links, for the plugins' `dependency 'Flutter'`
Pod::Spec.new do |s|
  s.name = 'Flutter'
  s.version = '1.0.0'
  s.summary = 'Flutter engine'
  s.homepage = 'https://flutter.dev'
  s.license = { :type => 'BSD' }
  s.author = { 'Flutter Dev Team' => 'flutter-dev@googlegroups.com' }
  s.source = { :git => 'https://github.com/flutter/engine.git' }
  s.ios.deployment_target = '13.0'
  s.vendored_frameworks = 'Flutter.framework'
end
",
    )?;
    let podfile = podfile(&ios, &pods, plugins, min_ios);
    let pf = pods.join("Podfile");
    if std::fs::read_to_string(&pf).ok().as_deref() != Some(&podfile) {
        std::fs::write(&pf, &podfile)?;
    }
    let pod = crate::dev::which("pod").or_else(crate::dev::setup::pods::pod).ok_or_else(|| fail("this app's pods need CocoaPods: x86sim dev setup cocoapods".into()))?;
    let (lock, manifest) = (std::fs::read(pods.join("Podfile.lock")).ok(), std::fs::read(pods.join("Pods/Manifest.lock")).ok());
    let mtime = |p: &Path| p.metadata().and_then(|m| m.modified()).ok();
    let stale = [pf.clone(), ios.join("Podfile")].iter().any(|p| mtime(p) > mtime(&pods.join("Pods/Manifest.lock")));
    if lock.is_none() || lock != manifest || stale || !pods.join("x86sim-targets.json").is_file() {
        say("== pod install")?;
        if !Command::new(&pod).arg("install").current_dir(&pods).stdout(logf()?).stderr(logf()?).status()?.success() {
            bail!("pod install failed (log: {})", log.display());
        }
    }
    let aggregates: Vec<Aggregate> = serde_json::from_slice(&std::fs::read(pods.join("x86sim-targets.json"))?)?;
    let xcbuild = |target: &str, extra: &[&str]| {
        let mut c = Command::new(crate::dev::tools::exe());
        // the toolchain's environment (its Swift, swift-frontend), as the rest of the build has it
        c.envs(crate::dev::env());
        c.args(["tool", "xcbuild", "-project"]).arg(pods.join("Pods/Pods.xcodeproj"));
        c.args(["-target", target, "-sdk", t.sdk, "-configuration", t.configuration, "-derivedDataPath"]).arg(pods.join("build/xcbuild")).args(extra).current_dir(&pods);
        // a pod's script phase may run cargo (cargokit's Rust libraries): the iOS linker and C toolchain, as Xcode
        // gives cargo on a Mac
        crate::dev::build::rust::ios_env(&mut c, t.sdk == "iphoneos", min_ios)?;
        anyhow::Ok(c)
    };
    let mut r = Pods::default();
    let mut products = pods.join(format!("build/xcbuild/Build/Products/{}-{}", t.configuration, t.sdk));
    for a in &aggregates {
        let user = &a.target;
        if user != "Runner" && !exts.contains(user) {
            continue;
        }
        say(&format!("== xcbuild {} ({user}: {})", a.name, a.pods.join(", ")))?;
        if !xcbuild(&a.name, &[])?.stdout(logf()?).stderr(logf()?).status()?.success() {
            bail!("building the pods of {user} failed (log: {})", log.display());
        }
        let linked = linked(&pods, &a.name, &a.pods, t.configuration, &mut products, &xcbuild)?;
        if user == "Runner" {
            r.runner = linked;
        } else {
            r.exts.insert(user.clone(), linked);
        }
    }
    // the registrant finds a plugin pod's headers in its framework (use_frameworks!), else in the public headers and
    // its Swift header
    r.registrant = vec!["-fmodules".into(), "-I".into(), pods.join("Pods/Headers/Public").display().to_string()];
    for p in plugins {
        let dir = products.join(&p.name);
        if glob_dir(&dir, "", ".framework").is_empty() {
            r.registrant.extend(["-I".into(), pods.join("Pods/Headers/Public").join(&p.name).display().to_string(), "-I".into(), dir.join("Swift Compatibility Header").display().to_string()]);
        } else {
            r.registrant.extend(["-F".into(), dir.display().to_string()]);
        }
    }
    // and the module maps and search paths the app's settings give (linked): a plugin's headers import its own module
    // and the pods it depends on (google_maps_flutter_ios: GoogleMaps, GoogleMapsUtils), as clang flags
    r.registrant.extend(registrant_flags(&r.runner.compile));
    // dynamic frameworks, built or vendored: a Mach-O image, not an ar archive
    let mut stack: Vec<PathBuf> = aggregates.iter().flat_map(|a| a.pods.iter().map(|p| products.join(p))).collect();
    stack.push(products.join("XCFrameworkIntermediates"));
    while let Some(d) = stack.pop() {
        for e in entries(&d).into_iter().filter(|e| e.is_dir()) {
            let n = e.file_name().unwrap().to_string_lossy().into_owned();
            match n.strip_suffix(".framework") {
                Some(stem) if n != "Flutter.framework" => {
                    let mut magic = [0u8; 4];
                    if std::fs::File::open(e.join(stem)).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic)).is_ok()
                        && magic == *b"\xcf\xfa\xed\xfe"
                        && !r.embed.iter().any(|x| x.file_name() == e.file_name())
                    {
                        r.embed.push(e);
                    }
                }
                Some(_) => {}
                None => stack.push(e),
            }
        }
    }
    r.embed.sort();
    Ok(r)
}

/// The clang flags in swiftc's COMPILE flags (`-Xcc X`, `-I D`, `-F D`); a flag of one word (`-DDEBUG`) takes no
/// value, so it never pairs with the next one
pub(super) fn registrant_flags(compile: &[String]) -> Vec<String> {
    let mut out = vec![];
    let mut it = compile.iter();
    while let Some(f) = it.next() {
        match f.as_str() {
            "-Xcc" | "-F" | "-I" | "-D" => {
                let Some(v) = it.next() else { break };
                match f.as_str() {
                    "-Xcc" => out.push(v.clone()),
                    "-F" | "-I" => out.extend([f.clone(), v.clone()]),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

/// V with its build setting references (`${NAME}`, `$(NAME)`) replaced by their values in VARS; `$(inherited)` and
/// unknown names by nothing
pub(super) fn expand(v: &str, vars: &std::collections::HashMap<&str, &str>) -> String {
    let mut out = String::new();
    let mut rest = v;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let close = match after.chars().next() {
            Some('{') => '}',
            Some('(') => ')',
            _ => {
                out.push('$');
                rest = after;
                continue;
            }
        };
        match after.find(close) {
            Some(j) => {
                out.push_str(vars.get(&after[1..j]).copied().unwrap_or(""));
                rest = &after[j + 1..];
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The flags that give a target AGGREGATE's pods (product directories PODS): their modules and libraries, from the
/// aggregate's build settings and its CONFIGURATION's xcconfig; sets PRODUCTS to where xcbuild put them
fn linked(pods: &Path, aggregate: &str, pod_targets: &[String], configuration: &str, products: &mut PathBuf, xcbuild: &dyn Fn(&str, &[&str]) -> Result<Command>) -> Result<Linked> {
    let show = String::from_utf8_lossy(&xcbuild(aggregate, &["-showBuildSettings"])?.stderr(Stdio::null()).output()?.stdout).into_owned();
    let st: std::collections::HashMap<&str, &str> = show.lines().filter_map(|l| l.trim().split_once(" = ")).collect();
    if let Some(p) = st.get("PODS_CONFIGURATION_BUILD_DIR").filter(|v| !v.is_empty()) {
        *products = PathBuf::from(p);
    }
    let mut r = Linked::default();
    for p in pod_targets {
        let dir = products.join(p);
        if !glob_dir(&dir, "", ".framework").is_empty() {
            r.compile.extend(["-F".into(), dir.display().to_string()]);
        } else if !glob_dir(&dir, "", ".swiftmodule").is_empty() {
            r.compile.extend(["-I".into(), dir.display().to_string()]);
        }
        r.bundles.extend(glob_dir(&dir, "", ".bundle"));
    }
    // the app's settings, as CocoaPods writes them for the app target: its xcconfig for CONFIGURATION, with the
    // aggregate's build settings for the variables in it (PODS_ROOT, PODS_CONFIGURATION_BUILD_DIR, ...)
    let xcc = std::fs::read_to_string(pods.join(format!("Pods/Target Support Files/{aggregate}/{aggregate}.{}.xcconfig", configuration.to_lowercase()))).unwrap_or_default();
    let (pods_root, build_dir) = (pods.join("Pods").display().to_string(), products.display().to_string());
    let xcframeworks = products.join("XCFrameworkIntermediates").display().to_string();
    let mut vars = st.clone();
    vars.entry("PODS_ROOT").or_insert(&pods_root);
    vars.insert("PODS_CONFIGURATION_BUILD_DIR", &build_dir);
    vars.entry("PODS_XCFRAMEWORKS_BUILD_DIR").or_insert(&xcframeworks);
    let setting = |k: &str| -> Vec<String> {
        let v = xcc.lines().rev().filter_map(|l| l.split_once('=')).find(|(key, _)| key.trim() == k).map(|(_, v)| v).unwrap_or("");
        split(&expand(v, &vars)).into_iter().filter(|t| !t.is_empty()).collect()
    };
    // the compile flags: the app's module maps (each named for its module, from wherever the pod has it), header and
    // framework search paths. Xcode gives the app these; without them a pod that is not a Swift module of its own
    // name (an ObjC pod, GoogleMapsUtils, a vendored GoogleMaps.framework) cannot be imported.
    let swift = setting("OTHER_SWIFT_FLAGS");
    let mut i = 0;
    while i < swift.len() {
        match (swift[i].as_str(), swift.get(i + 1)) {
            ("-Xcc", Some(v)) => {
                // a module map the build did not make (a pod not built for this configuration) is not an error, as
                // before: clang stops at a -fmodule-map-file that is missing
                if v.strip_prefix("-fmodule-map-file=").is_none_or(|m| Path::new(m).is_file()) {
                    r.compile.extend(["-Xcc".into(), v.clone()]);
                }
                i += 1;
            }
            ("-D", Some(v)) => {
                r.compile.extend(["-D".into(), v.clone()]);
                i += 1;
            }
            (x, _) if x.starts_with("-D") && x.len() > 2 => r.compile.push(x.into()),
            _ => {}
        }
        i += 1;
    }
    for d in setting("HEADER_SEARCH_PATHS") {
        if d.starts_with('/') && Path::new(&d).is_dir() {
            r.compile.extend(["-Xcc".into(), format!("-I{d}")]);
        }
    }
    for d in setting("SWIFT_INCLUDE_PATHS") {
        if d.starts_with('/') && Path::new(&d).is_dir() {
            r.compile.extend(["-I".into(), d]);
        }
    }
    let mut fw_dirs = setting("FRAMEWORK_SEARCH_PATHS");
    fw_dirs.extend(split(st.get("FRAMEWORK_SEARCH_PATHS").unwrap_or(&"")));
    fw_dirs.push(xcframeworks.clone());
    let mut seen = std::collections::HashSet::new();
    fw_dirs.retain(|d| d.starts_with('/') && Path::new(d).is_dir() && seen.insert(d.clone()));
    // the build gives the Flutter module itself (the engine framework it assembles), not CocoaPods' copy
    for d in fw_dirs.iter().filter(|d| !Path::new(d).join("Flutter.framework").exists()) {
        r.compile.extend(["-F".into(), d.clone()]);
    }
    let mut add = |a: &[&str]| r.link.extend(a.iter().map(|s| s.to_string()));
    for d in split(st.get("LIBRARY_SEARCH_PATHS").unwrap_or(&"")) {
        if d.starts_with('/') && Path::new(&d).is_dir() {
            add(&["-Xlinker", "-L", "-Xlinker", &d]);
        }
    }
    for d in &fw_dirs {
        add(&["-Xlinker", "-F", "-Xlinker", d]);
    }
    // the aggregate target clears OTHER_LDFLAGS for itself; the app's flags are in its xcconfig
    let ld = setting("OTHER_LDFLAGS");
    let mut i = 0;
    while i < ld.len() {
        let (x, next) = (ld[i].as_str(), ld.get(i + 1).map(String::as_str));
        match (x, next) {
            ("-framework", Some(n)) => {
                if n != "Flutter" {
                    add(&["-Xlinker", "-framework", "-Xlinker", n]); // the build links Flutter itself
                }
                i += 1;
            }
            ("-weak_framework", Some(n)) => {
                add(&["-Xlinker", x, "-Xlinker", n]);
                i += 1;
            }
            _ if x.starts_with("-l") || x == "-ObjC" => add(&["-Xlinker", x]),
            _ => {}
        }
        i += 1;
    }
    Ok(r)
}
