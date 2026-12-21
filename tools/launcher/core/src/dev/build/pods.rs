//! React Native and Expo apps: the iOS project from `expo prebuild` (or the app's own ios/), its pods from `pod install`
//! (`x86sim dev setup cocoapods`), the build by the CocoaPods workspace builder (`x86sim tool xcbuild`). Metro for their
//! Debug builds: the JavaScript is served from this computer (127.0.0.1:8081 only, which the phones reach as their own
//! localhost); started by `x86sim dev run`, reloaded by `x86sim dev reload`.
use super::js::{node_module, node_modules, Js};
use super::{titled, tool, Say};
use crate::dev::project::entries;
use crate::dev::{stream, work_dir, Kind};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// The app's React Native: (major, minor)
fn rn_version(d: &Path) -> Option<(u32, u32)> {
    let f = node_module(d, "react-native/package.json")?;
    let j: serde_json::Value = serde_json::from_slice(&std::fs::read(f).ok()?).ok()?;
    let mut v = j["version"].as_str()?.split('.').map(|n| n.parse().ok());
    Some((v.next()??, v.next()??))
}

/// The ios/ workspace pod install made: (ios dir, workspace)
fn workspace(d: &Path) -> Option<(PathBuf, PathBuf)> {
    let ios = d.join("ios");
    let ws = entries(&ios).into_iter().find(|p| p.extension().is_some_and(|e| e == "xcworkspace"))?;
    Some((ios, ws))
}


/// node_modules, ios/ (expo prebuild), pods: what the build needs, done when missing or out of date
fn prepare(d: &Path, kind: Kind, say: Say) -> Result<Js> {
    let js = node_modules(d, say)?;
    let ios = d.join("ios");
    if kind == Kind::Expo && !ios.is_dir() {
        let mut c = js.cmd("npx");
        c.args(["expo", "prebuild", "--platform", "ios", "--no-install"]).env("CI", "1").current_dir(d);
        titled(c, "expo prebuild --platform ios", say)?;
    }
    anyhow::ensure!(ios.join("Podfile").exists(), "{}: no ios/Podfile (a React Native app has one; Expo makes one with expo prebuild)", d.display());
    let podlock = std::fs::read(ios.join("Podfile.lock")).ok();
    let manifest = std::fs::read(ios.join("Pods/Manifest.lock")).ok();
    if podlock.is_none() || podlock != manifest || crate::fsx::mtime(&ios.join("Podfile")) > crate::fsx::mtime(&ios.join("Pods/Manifest.lock")) || workspace(d).is_none() {
        let mut c = js.cmd(crate::dev::setup::pods::pod().context("CocoaPods is not installed: x86sim dev setup cocoapods")?);
        c.arg("install").current_dir(&ios);
        // React Native 0.82 dropped the old architecture: use_react_native! sets RCT_NEW_ARCH_ENABLED=1, but pods
        // the Podfile reads before it (use_expo_modules!, use_native_modules!) check it already
        if std::env::var_os("RCT_NEW_ARCH_ENABLED").is_none() && rn_version(d).is_some_and(|v| v >= (0, 82)) {
            c.env("RCT_NEW_ARCH_ENABLED", "1");
        }
        titled(c, "pod install", say)?;
    }
    Ok(js)
}

/// A simulator (or DEVICE: sdk iphoneos) build of a React Native / Expo app: the .app
pub fn build(d: &Path, kind: Kind, device: bool, release: bool, say: Say) -> Result<PathBuf> {
    let js = prepare(d, kind, say)?;
    let (ios, ws) = workspace(d).context("no .xcworkspace in ios/ after pod install")?;
    let scheme = ws.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let sdk = if device { "iphoneos" } else { "iphonesimulator" };
    let cfg = if release { "Release" } else { "Debug" };
    let mut c = tool("xcbuild");
    js.apply(&mut c);
    c.arg("-workspace").arg(&ws).args(["-scheme", &scheme, "-sdk", sdk, "-configuration", cfg]).current_dir(&ios);
    if std::env::var_os("XCBUILD_JOBS").is_none() {
        c.args(["-jobs", "4"]);
    }
    say(&format!("== build {scheme} ({sdk}, {cfg})"));
    let mut app = None;
    let rc = stream(c, &mut |l: &str| {
        if let Some(a) = l.strip_prefix("app: ") {
            app = Some(PathBuf::from(a.trim()));
        }
        // ld64.lld says this for every image; it is not news
        if !l.contains("does not support linking for platform") {
            say(l);
        }
    })?;
    anyhow::ensure!(rc == 0, "the build failed (exit {rc})");
    app.context("the build named no .app")
}

/// Metro's answer on port 8081 (any app's Metro)
pub fn metro_running() -> bool {
    use std::io::{Read, Write};
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&"127.0.0.1:8081".parse().unwrap(), std::time::Duration::from_secs(1)) else { return false };
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(3)));
    let _ = s.write_all(b"GET /status HTTP/1.0\r\nHost: localhost\r\n\r\n");
    let mut b = String::new();
    let _ = s.read_to_string(&mut b);
    b.contains("packager-status:running")
}

fn metro_files(dir: &Path) -> (PathBuf, PathBuf) {
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (work_dir().join(format!("metro-{name}.log")), work_dir().join(format!("metro-{name}.pid")))
}

/// Starts Metro for the app (expo start / react-native start) in the background unless one answers on 8081.
/// Its log and pid are in the dev work dir; it keeps running for edits (Fast Refresh) until `x86sim dev metro --stop`.
pub fn start_metro(dir: &Path, kind: &str, say: &mut dyn FnMut(&str)) -> Result<()> {
    if metro_running() {
        say("Metro already answers on localhost:8081");
        return Ok(());
    }
    let (log, pidf) = metro_files(dir);
    std::fs::create_dir_all(work_dir())?;
    let mut c = Js::of(dir)?.cmd("setsid");
    c.arg("npx");
    // on this computer only: both listen on every interface by default (Expo's host type lan, React Native's empty
    // --host), which serves the app's source to the network; the phones reach it as their own localhost, and device
    // builds (dev device) are Release builds with the JavaScript inside
    if kind == "expo" {
        c.args(["expo", "start", "--port", "8081", "--host", "localhost"]);
    } else {
        c.args(["react-native", "start", "--port", "8081", "--host", "127.0.0.1"]);
    }
    c.current_dir(dir).env("BROWSER", "none").env("EXPO_NO_TELEMETRY", "1").env_remove("CI");
    let f = std::fs::File::create(&log)?;
    c.stdin(std::process::Stdio::null()).stdout(f.try_clone()?).stderr(f);
    let mut child = c.spawn().map_err(|e| anyhow::anyhow!("starting Metro: {e}"))?;
    std::fs::write(&pidf, child.id().to_string())?;
    std::thread::spawn(move || child.wait());
    say(&format!("== Metro (log {})", log.display()));
    for _ in 0..90 {
        if metro_running() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    anyhow::bail!("Metro did not answer on localhost:8081 within 90 s (log: {})", log.display())
}

/// Stops the Metro this module started for DIR (its process group, by the recorded pid)
pub fn stop_metro(dir: &Path) -> Result<bool> {
    let (_, pidf) = metro_files(dir);
    let Some(pid) = std::fs::read_to_string(&pidf).ok().and_then(|s| s.trim().parse::<i32>().ok()) else { return Ok(false) };
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }
    let _ = std::fs::remove_file(pidf);
    Ok(true)
}

/// Reloads the JavaScript of every app connected to Metro (what `r` in Metro's terminal does)
pub fn reload() -> Result<()> {
    use std::io::{Read, Write};
    anyhow::ensure!(metro_running(), "Metro is not running on localhost:8081 (x86sim dev run starts it)");
    let mut s = std::net::TcpStream::connect("127.0.0.1:8081")?;
    s.write_all(b"POST /reload HTTP/1.0\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n")?;
    let mut b = String::new();
    let _ = s.read_to_string(&mut b);
    anyhow::ensure!(b.starts_with("HTTP/1.1 200") || b.starts_with("HTTP/1.0 200"), "Metro refused the reload: {}", b.lines().next().unwrap_or(""));
    Ok(())
}

#[cfg(test)]
mod tests {
    /// The app's React Native: its workspace root's, or its own when it has one
    #[test]
    fn rn_version() {
        let t = crate::aot::scratch().join(format!("rnver-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let (root, app) = (t.join("repo"), t.join("repo/packages/app"));
        std::fs::create_dir_all(&app).unwrap();
        assert_eq!(super::rn_version(&app), None);
        std::fs::create_dir_all(root.join("node_modules/react-native")).unwrap();
        std::fs::write(root.join("node_modules/react-native/package.json"), r#"{"version": "0.88.2"}"#).unwrap();
        assert_eq!(super::rn_version(&app), Some((0, 88)));
        std::fs::create_dir_all(app.join("node_modules/react-native")).unwrap();
        std::fs::write(app.join("node_modules/react-native/package.json"), r#"{"version": "0.83.9"}"#).unwrap();
        assert_eq!(super::rn_version(&app), Some((0, 83)));
        std::fs::remove_dir_all(&t).unwrap();
    }
}
