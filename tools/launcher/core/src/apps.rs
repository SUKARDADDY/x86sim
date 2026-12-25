//! Apps on a phone, as `xcrun simctl install|uninstall|launch|listapps`: install / uninstall go to the phone's
//! com.x86sim.openurl job (host/openurl) as one line each, launch / listapps / terminate as its JSON requests
//! (crate::simctl). It installs through InstallCoordination -> installd (LaunchServices registers the app, the home
//! screen shows its icon) and launches through FrontBoard. Used by `x86sim install|uninstall` (x86sim ctl simctl),
//! x86sim test, the hub ("Install app…") and the MCP tools app_install / app_uninstall / app_launch / app_list.
use crate::instance::Instance;
use crate::simctl::Dev;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The bundle id in an .app's Info.plist (CFBundleIdentifier), XML or binary plist
pub fn bundle_id(app: &Path) -> Option<String> {
    plist::Value::from_file(app.join("Info.plist")).ok()?.as_dictionary()?.get("CFBundleIdentifier")?.as_string().map(String::from)
}

#[derive(Debug, Clone, Serialize)]
pub struct Installed {
    pub bundle_id: String,
    /// installd's answer line (install <path> (<bundle id>): ok), and the AOT update's
    pub answer: String,
    /// a device build (.ipa, .xcarchive, device .app) converted for the simulator first (crate::devapp)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub converted: Option<crate::devapp::Prepared>,
    /// what the app's executable was built for (its LC_BUILD_VERSION)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
    /// what this device lacks for parts of the app (install_notes)
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// The extensions of an app at one extension point (PlugIns/*.appex whose NSExtensionPointIdentifier is `point`): each
/// bundle's name (NAME.appex) and Info.plist, sorted by name
pub fn extensions_at(app: &Path, point: &str) -> Vec<(String, plist::Dictionary)> {
    let mut v: Vec<(String, plist::Dictionary)> = std::fs::read_dir(app.join("PlugIns"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let d = plist::Value::from_file(e.path().join("Info.plist")).ok()?.into_dictionary()?;
            let at = d.get("NSExtension")?.as_dictionary()?.get("NSExtensionPointIdentifier")?.as_string()? == point;
            at.then(|| (e.file_name().to_string_lossy().into_owned(), d))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// The WidgetKit extensions of an app (extension point com.apple.widgetkit-extension): their bundle names, sorted
pub fn widget_extensions(app: &Path) -> Vec<String> {
    extensions_at(app, "com.apple.widgetkit-extension").into_iter().map(|(n, _)| n).collect()
}

/// What an install says the device lacks for the app: widgets and Live Activities need the device's "widgets" feature
/// (chronod and the widget renderers), off by default. Without it the widget gallery lists none of the app's widgets
/// and ActivityKit takes its Live Activities (Activity.request succeeds) but nothing draws them.
fn install_notes(dev: &Path, app: &Path) -> Vec<String> {
    let ext = widget_extensions(app);
    if ext.is_empty() || crate::features::load(dev).enabled("widgets") {
        return vec![];
    }
    let cost = crate::features::defs().features.iter().find(|f| f.id == "widgets").map_or(0, |f| f.cost_mb);
    vec![format!(
        "{} has a WidgetKit extension ({}): its widgets and Live Activities need the device's widgets feature, which is off: \
         x86sim aot --device {} features set widgets on, then restart the device (about {cost} MB more)",
        app.file_name().unwrap_or_default().to_string_lossy(),
        ext.join(", "),
        crate::instance::name_file(dev).unwrap_or_else(|| dev.display().to_string())
    )]
}

/// An executable's LC_BUILD_VERSION: the platform, the minimum OS it runs on and the SDK it was linked with
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Build {
    pub platform: String,
    pub minos: String,
    pub sdk: String,
}

/// The LC_BUILD_VERSION of an app's executable (its arm64 slice)
pub fn build_of(app: &Path) -> Option<Build> {
    let exe = plist::Value::from_file(app.join("Info.plist")).ok()?.as_dictionary()?.get("CFBundleExecutable")?.as_string().map(String::from)?;
    let file = std::fs::File::open(app.join(exe)).ok()?;
    let h = crate::macho::read_header(file).ok().flatten()?;
    Some(Build { platform: crate::macho::platform_name(h.platform?), minos: crate::macho::version(h.minos?), sdk: crate::macho::version(h.sdk?) })
}

/// Sends `line` to the device's host/openurl and waits for its answer line in the openurl log (the first new line
/// `is_answer` takes). An answer that says failed / error is an error.
fn line_request(data: &Path, line: &str, is_answer: impl Fn(&str) -> bool, timeout: u64) -> Result<String> {
    let answers = crate::openurl::Answers::new(data);
    crate::openurl::enqueue(data, line)?;
    let Some(l) = answers.wait(Duration::from_secs(timeout), |l| is_answer(l).then(|| l.to_string())) else {
        bail!("no answer in {timeout} s (is the device booted? see {})", crate::openurl::log(data).display());
    };
    if l.contains("failed") || l.contains("error") {
        bail!("{l}");
    }
    Ok(l)
}

/// How an install / uninstall updates the app tier of the AOT cache (X86SIM_APP_AOT, cli/lib/config.sh)
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AppAot {
    /// 1: queued, translated in the background (crate::appcache's drainer); the install returns at once
    Queued,
    /// sync: in the install, which waits for the cache dir's lock and the image (before #294, the only way)
    Sync,
    /// unset, 0 (anything else): never; apps run live, which opens them as fast (docs/ARCHITECTURE.md)
    Off,
}

pub fn app_aot_mode() -> AppAot {
    match std::env::var("X86SIM_APP_AOT").unwrap_or_default().trim() {
        "1" => AppAot::Queued,
        "sync" => AppAot::Sync,
        _ => AppAot::Off,
    }
}

/// The device's AOT cache dir and how installs update it (None: they don't)
fn app_aot_jc(dev: &Path) -> Option<(PathBuf, AppAot)> {
    let mode = app_aot_mode();
    if mode == AppAot::Off {
        return None;
    }
    Dev::new(dev).sim_env("X86SIM_A64_JITCACHE_DIR").map(|j| (PathBuf::from(j), mode))
}

/// `x86sim aot --jc <jc> --device <dev> app ...` (crate::appcache): the app tier's placement and image for an
/// install, in one transaction. Its last output line; None when it failed (the app then runs live).
fn aot_update(dev: &Path, jc: &Path, args: &[&std::ffi::OsStr]) -> Option<String> {
    // its progress goes to stderr; stdout's last line is the result
    let out = crate::aot::tool("aot").arg("--jc").arg(jc).arg("--device").arg(dev).arg("app").args(args).stdin(Stdio::null()).stderr(Stdio::inherit()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).lines().next_back().unwrap_or_default().to_string())
}

/// Queues an app install's AOT job and starts the drainer (crate::appcache): the answer line, None when it could not be
/// queued
fn aot_queue(dev: &Path, jc: &Path, path: &Path) -> Option<String> {
    let job = crate::appcache::Queued { kind: "install".into(), device: crate::devlife::realpath(dev), path: path.to_path_buf() };
    match crate::appcache::enqueue(jc, &job).and_then(|_| crate::appcache::spawn_drainer(jc)) {
        Ok(()) => Some(format!("AOT: queued; the app is translated in the background (see {})", crate::appcache::queue_log(jc).display())),
        Err(e) => {
            eprintln!("x86sim install: queueing the AOT update failed: {e:#}");
            None
        }
    }
}

/// Installs a simulator .app on a running device: staged into its data dir (visible in Darling; installd copies it
/// again), installed by installd, then with X86SIM_APP_AOT translated ahead of time: queued (1) or in the install (sync).
/// Returns the answer lines.
fn install_app(dev: &Path, app: &Path) -> Result<String> {
    let base = app.file_name().context("no app name")?.to_string_lossy().into_owned();
    let data = dev.join("data");
    // a directory of its own for each install: two installs of apps with the same name (two flavors' Runner.app) never
    // share a staged path, so the answer matched is this install's and its bundle id is this app's (NSBundle, in
    // openurl's bridge.m / own.m, keeps the first bundle it opened at a path and answered with the first app's id)
    let dir = format!("tmp/x86sim-install/{}", crate::simctl::rand_hex(8));
    let stage = data.join(&dir);
    std::fs::create_dir_all(&stage)?;
    let _ = std::fs::remove_dir_all(data.join("tmp/x86sim-install").join(&base));
    let st = Command::new("cp").arg("-a").arg(app).arg(&stage).status();
    if !st.as_ref().is_ok_and(|s| s.success()) {
        let _ = std::fs::remove_dir_all(&stage);
        anyhow::bail!("copying {} into the device failed", app.display());
    }
    let res = line_request(&data, &format!("install {dir}/{base}"), |l| l.starts_with("install ") && l.contains(&format!("{dir}/{base}")), 120);
    // #317: the staged copy goes once installd answered (ok or failed: it copied it or gave up), so
    // data/tmp/x86sim-install does not accumulate. Not on our timeout: the bridge may still be installing from it (it
    // waits up to 300 s); a pool reset sweeps what is left (pool.rs sweep_temp_leaks).
    if !matches!(&res, Err(e) if e.to_string().starts_with("no answer in")) {
        let _ = std::fs::remove_dir_all(&stage);
    }
    let answer = res?;
    let Some((jc, mode)) = app_aot_jc(dev) else { return Ok(answer) };
    // the installed copy: the newest container holding it
    let Some(inst) = std::fs::read_dir(data.join("Containers/Bundle/Application"))?
        .flatten()
        .map(|c| c.path().join(&base))
        .filter(|p| p.exists())
        .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
    else {
        return Ok(answer);
    };
    let r = if mode == AppAot::Sync { aot_update(dev, &jc, &["install".as_ref(), inst.as_os_str()]) } else { aot_queue(dev, &jc, &inst) };
    match r {
        Some(l) => Ok(format!("{answer}\n{l}")),
        None => {
            eprintln!("x86sim install: no AOT image for {base}: it runs live (placement and image unchanged)");
            Ok(answer)
        }
    }
}

/// Installs an .app, .ipa, .xcarchive, zip / tarball or http(s) URL of one on a running device (simctl install):
/// a device build is made a simulator .app first (crate::devapp; FairPlay-encrypted App Store apps are refused)
pub fn install_at(dev: &Path, input: &str) -> Result<Installed> {
    // a retail device: its own installer takes the .ipa / .app as it is (crate::retail::install)
    if crate::retail::is_retail(dev) {
        let src = crate::devapp::fetch(input)?;
        let (bundle_id, answer) = crate::retail::install::install(&crate::instance::load(dev), &src)?;
        return Ok(Installed { bundle_id, answer, build: None, notes: vec![], converted: None });
    }
    crate::simctl::need_booted(&Dev::new(dev))?;
    let src = crate::devapp::fetch(input)?;
    let work = crate::devapp::work_dir().join(format!("install-{}-{}", std::process::id(), crate::simctl::rand_hex(8)));
    let r = crate::devapp::prepare(&src, &work).and_then(|p| {
        anyhow::ensure!(p.app.join("Info.plist").is_file(), "{input}: not an app (no Info.plist)");
        let answer = install_app(dev, &p.app)?;
        let notes = install_notes(dev, &p.app);
        Ok(Installed { bundle_id: bundle_id(&p.app).unwrap_or_default(), answer, build: build_of(&p.app), notes, converted: p.converted.then_some(p) })
    });
    let _ = std::fs::remove_dir_all(&work);
    r
}

/// Uninstalls an app from a running device (simctl uninstall). The AOT image is left as it is: the app's rows in the
/// placement table and its code in the image stay until the next install's transaction drops them (crate::appcache),
/// so an uninstall writes no new image.
pub fn uninstall_at(dev: &Path, bundle_id: &str) -> Result<String> {
    crate::simctl::need_booted(&Dev::new(dev))?;
    if crate::retail::is_retail(dev) {
        retail_remove(dev, bundle_id)?;
    }
    line_request(&crate::devlife::data(dev), &format!("uninstall {bundle_id}"), |l| l.starts_with(&format!("uninstall {bundle_id}:")), 60)
}

/// A retail device's app out of its disk before openurl's uninstall rebuilds LaunchServices without it (host/openurl
/// own.m): its bundle and data containers, root's in the device and the host's here. Only a user app, by the paths the
/// device itself answers with.
fn retail_remove(dev: &Path, bundle_id: &str) -> Result<()> {
    let app = crate::simctl::app_info(&Dev::new(dev), bundle_id)?;
    anyhow::ensure!(app["ApplicationType"] == "User", crate::exit::fail(3, format!("{bundle_id} is not an installed user app")));
    let bundle = crate::devlife::host_path(dev, app["Path"].as_str().unwrap_or(""));
    let container = bundle.parent().filter(|c| is_container(c, "containers/Bundle/Application")).context("the app's bundle container")?;
    std::fs::remove_dir_all(container).with_context(|| format!("{}", container.display()))?;
    if let Some(d) = app["DataContainer"].as_str().filter(|d| !d.is_empty()) {
        let data = crate::devlife::host_path(dev, d.trim_start_matches("file://"));
        if is_container(&data, "Containers/Data/Application") {
            let _ = std::fs::remove_dir_all(data);
        }
    }
    Ok(())
}

/// Whether `p`, which the device named, is a container folder right in `root` (no way up in it): only such a folder is
/// deleted
fn is_container(p: &Path, root: &str) -> bool {
    use std::path::Component;
    p.parent().is_some_and(|d| d.ends_with(root)) && matches!(p.components().next_back(), Some(Component::Normal(_))) && !p.components().any(|c| c == Component::ParentDir)
}

/// Installs an app on a running phone (install_at)
pub fn install(inst: &Instance, app: &Path) -> Result<Installed> {
    install_at(&inst.dir, &app.to_string_lossy())
}

pub fn uninstall(inst: &Instance, bundle_id: &str) -> Result<String> {
    uninstall_at(&inst.dir, bundle_id)
}

/// Opens an app (simctl launch); extra arguments go to the app
pub fn launch(inst: &Instance, bundle_id: &str, args: &[String]) -> Result<String> {
    launch_env(inst, bundle_id, args, &[])
}

/// `launch` with environment variables for the app (simctl launch's SIMCTL_CHILD_*, `x86sim launch --env K=V`).
/// Answers simctl launch's line "<bundle id>: <pid>".
pub fn launch_env(inst: &Instance, bundle_id: &str, args: &[String], env: &[(String, String)]) -> Result<String> {
    for (k, _) in env {
        anyhow::ensure!(!k.is_empty() && !k.contains('=') && !k.contains('\0'), "environment variable name {k:?}: not empty, no '='");
    }
    let mut l = crate::simctl::Launch { bundle: bundle_id.to_string(), args: args.to_vec(), ..Default::default() };
    for (k, v) in env {
        l.env.insert(k.clone(), serde_json::json!(v));
    }
    crate::simctl::simctl_child_env(&mut l.env);
    let pid = crate::simctl::launch(&crate::simctl::Dev::of(inst), &l).map_err(|e| anyhow::anyhow!("launch {bundle_id}: {e}"))?;
    Ok(format!("{bundle_id}: {pid}"))
}

/// An app a device has, read from its files (no running phone needed)
#[derive(Clone, Debug, serde::Serialize)]
pub struct AppEntry {
    pub bundle_id: String,
    pub name: String,
    /// installed by the user (else one of Apple's in the runtime)
    pub user: bool,
}

/// The device's apps from disk: what was installed (data/Containers/Bundle/Application) first, then Apple's visible
/// apps in the runtime (RuntimeRoot/Applications: the ones with an icon, not hidden, launchable, no wallpapers), each
/// list by name
pub fn on_disk(inst: &Instance) -> Vec<AppEntry> {
    let mut plists = vec![];
    let user_root = crate::devlife::installed_apps(&inst.dir);
    let apps_in = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().map(|a| a.path()).filter(|p| p.extension().is_some_and(|e| e == "app"));
    for c in std::fs::read_dir(&user_root).into_iter().flatten().flatten() {
        plists.extend(apps_in(&c.path()).map(|a| (true, a.join("Info.plist"))));
    }
    plists.extend(apps_in(&inst.runtime_root.join("Applications")).map(|a| (false, a.join("Info.plist"))));
    let mut v: Vec<AppEntry> = plists
        .into_iter()
        .filter_map(|(user, p)| {
            let d = plist::Value::from_file(p).ok()?.into_dictionary()?;
            let s = |k: &str| d.get(k).and_then(|v| v.as_string()).filter(|s| !s.is_empty());
            let b = s("CFBundleIdentifier")?;
            let hidden = d.get("SBAppTags").and_then(|v| v.as_array()).is_some_and(|t| t.iter().any(|x| x.as_string() == Some("hidden")));
            let prohibited = d.get("LSApplicationLaunchProhibited").is_some_and(|v| v.as_boolean() != Some(false));
            let icon = ["CFBundleIcons", "CFBundleIconFiles", "CFBundleIconName"].iter().any(|k| d.get(k).is_some());
            if !user && (hidden || prohibited || !icon || b.contains("Poster")) {
                return None;
            }
            Some(AppEntry { bundle_id: b.to_string(), name: s("CFBundleDisplayName").or(s("CFBundleName")).unwrap_or(b).to_string(), user })
        })
        .collect();
    v.sort_by(|a, b| b.user.cmp(&a.user).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v.dedup_by(|a, b| a.bundle_id == b.bundle_id);
    v
}

/// Installed apps (simctl listapps): its table, a line per app (bundle id, type, name)
pub fn list(inst: &Instance) -> Result<String> {
    let apps = crate::simctl::listapps(&crate::simctl::Dev::of(inst)).map_err(|e| anyhow::anyhow!("listapps: {e}"))?;
    Ok(crate::simctl::listapps_text(&apps).trim().to_string())
}

/// Stops a running app (simctl terminate); answers nothing (as the command prints nothing)
pub fn terminate(inst: &Instance, bundle_id: &str) -> Result<String> {
    crate::simctl::terminate(&crate::simctl::Dev::of(inst), bundle_id).map_err(|e| anyhow::anyhow!("terminate {bundle_id}: {e}"))?;
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_container_folders_are_deleted() {
        let is = |p: &str| is_container(Path::new(p), "Containers/Data/Application");
        assert!(is("/proc/1/root/private/var/mobile/Containers/Data/Application/6F1C"));
        for p in ["/r/private/var/mobile/Containers/Data/Application", "/r/Containers/Data/Application/..", "/r/../x/Containers/Data/Application/6F1C", "/r/private/var/mobile/Documents", ""] {
            assert!(!is(p), "{p}");
        }
    }

    /// An app with a WidgetKit extension and another extension; NAME.app under a fresh temp dir
    fn app_with_extensions(tag: &str) -> PathBuf {
        let app = std::env::temp_dir().join(format!("x86sim-widgets-{tag}-{}/Lab.app", std::process::id()));
        for (name, point) in [("Widgets", "com.apple.widgetkit-extension"), ("Notify", "com.apple.usernotifications.service")] {
            let x = app.join(format!("PlugIns/{name}.appex"));
            std::fs::create_dir_all(&x).unwrap();
            let mut ext = plist::Dictionary::new();
            ext.insert("NSExtensionPointIdentifier".into(), point.into());
            let mut d = plist::Dictionary::new();
            d.insert("NSExtension".into(), plist::Value::Dictionary(ext));
            plist::Value::Dictionary(d).to_file_xml(x.join("Info.plist")).unwrap();
        }
        app
    }

    #[test]
    fn widget_extensions_by_extension_point() {
        let app = app_with_extensions("ext");
        assert_eq!(widget_extensions(&app), ["Widgets.appex"]);
        assert!(widget_extensions(&app.join("PlugIns/Widgets.appex")).is_empty());
        std::fs::remove_dir_all(app.parent().unwrap()).unwrap();
    }

    #[test]
    fn install_notes_only_while_widgets_are_off() {
        let app = app_with_extensions("notes");
        let dev = app.parent().unwrap().join("device");
        std::fs::create_dir_all(&dev).unwrap();
        // the default (off): one note naming the extension and the command
        let n = install_notes(&dev, &app);
        assert_eq!(n.len(), 1);
        assert!(n[0].starts_with("Lab.app has a WidgetKit extension (Widgets.appex)") && n[0].contains("features set widgets on"), "{}", n[0]);
        crate::features::set(&dev, "widgets", true).unwrap();
        assert!(install_notes(&dev, &app).is_empty());
        // an app without one: nothing either way
        crate::features::set(&dev, "widgets", false).unwrap();
        std::fs::remove_dir_all(app.join("PlugIns/Widgets.appex")).unwrap();
        assert!(install_notes(&dev, &app).is_empty());
        std::fs::remove_dir_all(app.parent().unwrap()).unwrap();
    }
}
