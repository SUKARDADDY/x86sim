//! Xcode projects and workspaces: built with Swift Build by the xcodebuild stand-in (`x86sim tool xcodebuild`, a child
//! process: its console is the build log), products in project::derived_data(DIR) (Xcode's DerivedData layout).
use super::{tool, Say};
use crate::dev::project::{entries, xcode_last_app};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// The workspace or project in D, as xcodebuild picks it: the .xcworkspace (a CocoaPods workspace sits next to its
/// project: the workspace wins), else the .xcodeproj. (flag, path). A folder named .xcworkspace with no
/// contents.xcworkspacedata (only shared data left behind) is no workspace, for Xcode either
pub fn container(d: &Path) -> Option<(&'static str, PathBuf)> {
    let e = entries(d);
    let with = |x: &str| e.iter().find(|p| p.extension().is_some_and(|v| v == x) && (x != "xcworkspace" || p.join("contents.xcworkspacedata").is_file())).cloned();
    with("xcworkspace").map(|p| ("-workspace", p)).or_else(|| with("xcodeproj").map(|p| ("-project", p)))
}

#[derive(serde::Deserialize, Default)]
struct List {
    #[serde(default)]
    project: Schemes,
    #[serde(default)]
    workspace: Schemes,
}

#[derive(serde::Deserialize, Default)]
struct Schemes {
    #[serde(default)]
    schemes: Vec<serde_json::Value>,
}

/// The scheme to build: $XCODE_SCHEME, else the one named like the project / workspace, else the first
pub fn scheme(d: &Path, flag: &str, path: &Path) -> Result<String> {
    if let Some(s) = std::env::var("XCODE_SCHEME").ok().filter(|s| !s.is_empty()) {
        return Ok(s);
    }
    let o = tool("xcodebuild").arg(flag).arg(path).args(["-list", "-json"]).current_dir(d).stdin(std::process::Stdio::null()).output()?;
    let l: List = serde_json::from_slice(&o.stdout).with_context(|| format!("xcodebuild -list: {}", String::from_utf8_lossy(&o.stderr).trim()))?;
    let schemes: Vec<&str> = l.project.schemes.iter().chain(&l.workspace.schemes).filter_map(|s| s.as_str()).collect();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    match schemes.iter().find(|s| **s == stem).or(schemes.first()) {
        Some(s) => Ok(s.to_string()),
        None => bail!("the project has no scheme"),
    }
}

/// A build of the project in D for PLATFORM (ios, tvos, watchos, xros): a simulator's, or (DEVICE) an unsigned device
/// build that x86Sim converts for its simulator at install. CONFIG: the build configuration, None for the scheme's own
/// (its Run configuration, as Xcode's Run builds it). SETTINGS: KEY=VALUE build settings, given to xcodebuild. The .app
pub fn build(d: &Path, platform: &str, device: bool, config: Option<&str>, settings: &[String], say: Say) -> Result<PathBuf> {
    let (flag, path) = container(d).context("no .xcodeproj or .xcworkspace")?;
    anyhow::ensure!(crate::dev::setup::swiftbuild::sweetpad().is_some(), "Swift Build is not installed: x86sim dev setup swiftbuild");
    let s = scheme(d, flag, &path)?;
    let platform = match platform == "xros" && designed_for_ipad(d, flag, &path, &s) {
        true => {
            say("== the scheme's app has no visionOS: built for iPad, as Xcode's \"Apple Vision Pro (Designed for iPad)\" destination does");
            "ios"
        }
        false => platform,
    };
    let dest = format!("generic/platform={}{}", crate::sim::platform_name(platform), if device { "" } else { " Simulator" });
    let cfg = config.unwrap_or("the scheme's Run configuration");
    say(&format!("== build {s} ({dest}, {cfg}{}){}", if device { ", unsigned: converted for the simulator at install" } else { "" }, settings.iter().map(|x| format!(" {x}")).collect::<String>()));
    let mut c = tool("xcodebuild");
    c.args(build_args(flag, &path, &s, &dest, &crate::dev::project::derived_data(d), device, config)).args(settings).current_dir(d);
    let mut product = None;
    let rc = crate::dev::stream(c, &mut |l: &str| {
        if let Some(p) = l.strip_prefix("product: ") {
            product = Some(PathBuf::from(p.trim()));
        }
        say(l);
    })?;
    anyhow::ensure!(rc == 0, "the build failed (exit {rc})");
    let app = product.filter(|p| p.extension().is_some_and(|e| e == "app"));
    match app.or_else(|| (!device).then(|| xcode_last_app(d)).flatten()) {
        Some(a) => Ok(a),
        None => bail!("the build named no .app (is the scheme an app?)"),
    }
}

/// xcodebuild's arguments for the build in CONFIG; None: the scheme's own (no -configuration: its LaunchAction's, as
/// Xcode's Run and `xcodebuild build -scheme` build it; projects name theirs Development, Staging, ... and may have no
/// Debug)
fn build_args(flag: &str, path: &Path, scheme: &str, dest: &str, derived: &Path, device: bool, config: Option<&str>) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = vec![flag.into(), path.into(), "-scheme".into(), scheme.into()];
    if let Some(c) = config {
        a.extend(["-configuration".into(), c.into()]);
    }
    a.extend(["-destination".into(), dest.into(), "-derivedDataPath".into(), derived.into()]);
    if device {
        a.push("CODE_SIGNING_ALLOWED=NO".into());
    }
    a.push("build".into());
    a
}

/// Whether the scheme's app runs on Apple Vision Pro only as an iPad app ("Designed for iPad"): its target supports
/// the iOS simulator and not visionOS's, and doesn't turn that off (SUPPORTS_XR_DESIGNED_FOR_IPHONE_IPAD)
fn designed_for_ipad(d: &Path, flag: &str, path: &Path, scheme: &str) -> bool {
    let mut c = tool("xcodebuild");
    c.arg(flag).arg(path).args(["-scheme", scheme, "-destination", "generic/platform=iOS Simulator", "-showBuildSettings", "-json"]).current_dir(d);
    let rows: Vec<serde_json::Value> = crate::dev::stdout(&mut c).and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_default();
    let app = rows.iter().map(|r| &r["buildSettings"]).find(|b| b["WRAPPER_EXTENSION"] == "app");
    app.is_some_and(|b| {
        let p: Vec<&str> = b["SUPPORTED_PLATFORMS"].as_str().unwrap_or("").split_whitespace().collect();
        p.contains(&"iphonesimulator") && !p.contains(&"xrsimulator") && b["SUPPORTS_XR_DESIGNED_FOR_IPHONE_IPAD"] != "NO"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a simulator build takes the scheme's own configuration, as Xcode's Run does: no -configuration (a project with
    /// Development / Production and no Debug failed: Unknown configuration "Debug"); one named: that one
    #[test]
    fn configuration_is_the_schemes() {
        let args = |device, config| build_args("-project", Path::new("/p/App.xcodeproj"), "App", "generic/platform=iOS Simulator", Path::new("/dd"), device, config);
        let s = |v: Vec<std::ffi::OsString>| v.into_iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ");
        assert_eq!(s(args(false, None)), "-project /p/App.xcodeproj -scheme App -destination generic/platform=iOS Simulator -derivedDataPath /dd build");
        assert_eq!(s(args(false, Some("Release"))), "-project /p/App.xcodeproj -scheme App -configuration Release -destination generic/platform=iOS Simulator -derivedDataPath /dd build");
        assert_eq!(s(args(true, Some("Debug"))), "-project /p/App.xcodeproj -scheme App -configuration Debug -destination generic/platform=iOS Simulator -derivedDataPath /dd CODE_SIGNING_ALLOWED=NO build");
    }
}
