//! What a boot writes into the device and the Darling prefix before the container starts (all as property lists, the
//! formats the simulator's own programs read).
use crate::mksimdevice::{read_dict, write_binary, write_xml};
use anyhow::Result;
use plist::{Dictionary, Uid, Value};
use serde_json::json;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

const DV: &str = "/Volumes/SystemRoot";

/// `ln -sfn target at` (an existing real directory is left alone)
fn link(target: impl AsRef<Path>, at: &Path) {
    if at.is_symlink() || at.is_file() {
        let _ = std::fs::remove_file(at);
    } else if at.is_dir() {
        return;
    }
    if let Some(p) = at.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _ = std::os::unix::fs::symlink(target, at);
}

fn dv(p: &Path) -> PathBuf {
    PathBuf::from(format!("{DV}{}", p.display()))
}

fn uuid4() -> String {
    let mut b = [0u8; 16];
    let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b));
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

fn strs(v: &[&str]) -> Value {
    Value::Array(v.iter().map(|s| Value::from(*s)).collect())
}

fn dict<const N: usize>(kv: [(&str, Value); N]) -> Value {
    Value::Dictionary(kv.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// A home screen element that is a widget (or the Shortcuts widget: elementType shortcutsSingle / shortcutsStack, no
/// widgetIdentifier), or any other custom grid element that is not a folder or a widget stack, or an emptied stack
fn widget(d: &Dictionary) -> bool {
    let et = d.get("elementType").and_then(Value::as_string);
    let custom = d.get("iconType").and_then(Value::as_string) == Some("custom");
    if matches!(et, Some("widget" | "shortcutsSingle" | "shortcutsStack")) || d.contains_key("widgetIdentifier") || (custom && !matches!(et, None | Some("folder" | "stack"))) {
        return true;
    }
    let empty = d.get("elements").is_none_or(|e| e.as_array().is_some_and(Vec::is_empty));
    const CHROME: [&str; 7] = ["allowsExternalSuggestions", "allowsSuggestions", "displayIdentifier", "elements", "gridSize", "iconType", "uniqueIdentifier"];
    custom && empty && et != Some("folder") && d.keys().all(|k| CHROME.contains(&k.as_str()))
}

fn strip(v: Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(
            a.into_iter()
                .filter(|x| !x.as_dictionary().is_some_and(widget))
                .map(strip)
                .filter(|x| {
                    !x.as_dictionary().is_some_and(|d| d.get("iconType").and_then(Value::as_string) == Some("custom") && d.get("elements").and_then(Value::as_array).is_some_and(Vec::is_empty))
                })
                .collect(),
        ),
        Value::Dictionary(d) => Value::Dictionary(d.into_iter().map(|(k, v)| (k, strip(v))).collect()),
        v => v,
    }
}

/// Strip home-screen / Today widgets so SpringBoard does not demand WidgetRenderer (even with park). Speed 9: a fresh
/// device has no IconState yet, so SpringBoard wrote its default layout on the first boot, with the Maps and Calendar
/// widgets (two blank white tiles: no chronod / WidgetRenderer): the same layout is seeded without widgets. iPad:
/// SpringBoard's iPad default (DefaultIconState~ipad.plist: Files, Reminders, Maps, News, Settings on the first page,
/// Messages / Safari / Calendar / Photos / Siri in the dock, as Apple's iPad simulator shows them) without its widgets
/// ("today", and the "small" / "medium" / "large" slots of its first page).
pub fn icon_state(sb: &Path, suffix: &str, sbapp: &Path) -> Result<()> {
    std::fs::create_dir_all(sb)?;
    let seed = sb.join("IconState.plist");
    if !seed.exists() {
        let ids = |n: usize| (0..n).map(|_| uuid4()).collect::<Vec<_>>();
        let layout = match read_dict(&sbapp.join("DefaultIconState~ipad.plist")).filter(|_| suffix == "ipad") {
            Some(d) => {
                // apps and folders only: widget slots are names ("small" ...) or custom elements
                let keep = |x: &&Value| match x {
                    Value::String(s) => !matches!(s.as_str(), "small" | "medium" | "large" | "extraLarge"),
                    Value::Dictionary(f) => f.get("listType").and_then(Value::as_string) == Some("folder"),
                    _ => false,
                };
                let lists: Vec<Vec<Value>> = d
                    .get("iconLists")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|l| Some(l.as_array()?.iter().filter(keep).cloned().collect()))
                    .filter(|l: &Vec<Value>| !l.is_empty())
                    .collect();
                json!({"buttonBar": d.get("buttonBar").cloned().unwrap_or(Value::Array(vec![])), "defaultDisplayName": "Folder", "displayName": "Folder",
                    "listUniqueIdentifiers": ids(lists.len()), "iconLists": lists, "ignored": d.get("ignored").cloned().unwrap_or(Value::Array(vec![])), "today": [], "uniqueIdentifier": uuid4()})
            }
            None => json!({"buttonBar": ["com.apple.mobilesafari", "com.apple.MobileSMS"], "defaultDisplayName": "Folder", "displayName": "Folder",
                "iconLists": [["com.apple.mobilecal", "com.apple.mobileslideshow", "com.apple.Maps", "com.apple.news", "com.apple.Health", "com.apple.Passbook", "com.apple.SiriApp", "com.apple.Preferences"],
                    ["com.apple.Fitness", "com.apple.Bridge", "com.apple.reminders", "com.apple.DocumentsApp", "com.apple.Preview",
                        {"defaultDisplayName": "Utilities", "displayName": "Utilities", "listType": "folder", "iconLists": [["com.apple.shortcuts", "com.apple.Passwords"]], "listUniqueIdentifiers": ids(1), "uniqueIdentifier": uuid4()},
                        "com.apple.MobileAddressBook"]],
                "ignored": ["com.apple.TVRemoteApp"], "listUniqueIdentifiers": ids(2), "today": [], "uniqueIdentifier": uuid4()}),
        };
        write_xml(&seed, plist::to_value(&layout)?)?;
        info!("seeded a widget-free IconState.plist (fresh {})", if suffix.is_empty() { "device" } else { suffix });
    }
    for name in ["IconState.plist", "DesiredIconState.plist"] {
        let path = sb.join(name);
        let Ok(v) = Value::from_file(&path) else { continue };
        let s = strip(v.clone());
        if s != v {
            write_xml(&path, s)?;
            info!("stripped widgets from {name}");
        }
    }
    Ok(())
}

/// Accessibility off at boot, as on a fresh simulator. host/simax turns automation and app accessibility on the first
/// time a process is asked for its tree, and those are the device's preferences: they stayed on across boots, so every
/// app of a phone inspected once exposed its accessibility elements as if VoiceOver ran (sdkcov
/// func:SwiftUI.p27-accessibility-elements: 4 elements, Apple's simulator 0). simax turns them on again when needed.
pub fn accessibility_off(path: &Path) -> Result<()> {
    let Some(mut d) = read_dict(path) else { return Ok(()) };
    let truthy = |v: &Value| v.as_boolean().unwrap_or(false) || v.as_signed_integer().is_some_and(|i| i != 0) || v.as_real().is_some_and(|r| r != 0.0);
    let on: Vec<&str> = ["AutomationEnabled", "ApplicationAccessibilityEnabled"].into_iter().filter(|k| d.get(k).is_some_and(truthy)).collect();
    if on.is_empty() {
        return Ok(());
    }
    on.iter().for_each(|k| drop(d.insert(k.to_string(), 0.into())));
    let new = path.with_extension("plist.new");
    write_binary(&new, d)?;
    std::fs::rename(&new, path)?;
    info!("accessibility automation off (left on by an inspection: {})", on.join(", "));
    Ok(())
}

/// Drops `keys` (and keys starting with `prefix`) from a binary preferences plist; nothing when none is there
pub fn drop_prefs(path: &Path, keys: &[&str], prefix: Option<&str>) -> Result<()> {
    let Some(mut d) = read_dict(path) else { return Ok(()) };
    let gone: Vec<String> = d.keys().filter(|k| keys.contains(&k.as_str()) || prefix.is_some_and(|p| k.starts_with(p))).cloned().collect();
    if !gone.is_empty() {
        gone.iter().for_each(|k| drop(d.remove(k)));
        write_binary(path, d)?;
    }
    Ok(())
}

/// An empty Network Extension configuration store: NEConfigurationManager (NEVPNManager / NERelayManager /
/// NETunnelProviderManager loadFromPreferences) reads /Library/Preferences/com.apple.networkextension.plist by
/// absolute path, on a Mac the host's own (a keyed archive: Version, Generation, Index {UserMap,
/// ConfigurationProperties} + one entry per configuration). When it can't read it it asks com.apple.nehelper, which the
/// simulator runtime does not have: every load failed "IPC failed" (NEVPNErrorDomain 5, NEConfigurationErrorDomain 11)
/// where Apple's tvOS 27.2 simulator answers ok / 0 managers.
pub fn network_extension(path: &Path) -> Result<()> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > 0) {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().unwrap_or(Path::new("/")))?;
    let u = |n| Value::Uid(Uid::new(n));
    let empty = || dict([("NS.keys", Value::Array(vec![])), ("NS.objects", Value::Array(vec![])), ("$class", u(6))]);
    let objs = vec![
        "$null".into(),
        dict([("NS.keys", Value::Array(vec![u(2), u(4)])), ("NS.objects", Value::Array(vec![u(3), u(5)])), ("$class", u(6))]),
        "UserMap".into(),
        empty(),
        "ConfigurationProperties".into(),
        empty(),
        dict([("$classname", "NSMutableDictionary".into()), ("$classes", strs(&["NSMutableDictionary", "NSDictionary", "NSObject"]))]),
    ];
    let top = dict([("Version", 1.into()), ("Generation", 1.into()), ("Index", u(1))]);
    write_binary(path, dict([("$archiver", "NSKeyedArchiver".into()), ("$version", 100000.into()), ("$objects", Value::Array(objs)), ("$top", top)]))
}

/// RAM 14: the container's own macOS daemons (Darling's launchd jobs, x86_64) that the simulator never needs at load.
/// Mach-service daemons start on demand instead (a lookup from the guest still starts them); eventmonitor (launchd's
/// WatchPaths for the container's own jobs) and settingsd (the Linux desktop's appearance for macOS apps) not at all.
/// ~35 MB per phone. The copies in the prefix's upper layer are made from the installed ones at every boot.
/// launchd skips a job whose plist (or a folder above it) others can write, as on macOS, and the system bootstrap then
/// never started shellspawn: no phone booted where the user's umask is 002 (Ubuntu's default for login users).
pub fn host_daemons(lower: &Path, prefix: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    const ONDEMAND: [&str; 6] = ["com.apple.usernoted", "com.apple.locationd", "com.apple.coreservices.launchservicesd", "com.apple.securityd", "com.apple.aslmanager", "com.apple.diskarbitrationd"];
    const OFF: [&str; 2] = ["org.darlinghq.eventmonitor", "com.darlinghq.settingsd"];
    let (src, dst) = (lower.join("System/Library/LaunchDaemons"), prefix.join("System/Library/LaunchDaemons"));
    std::fs::create_dir_all(&dst)?;
    for d in [prefix.join("System"), prefix.join("System/Library"), dst.clone()] {
        if std::fs::metadata(&d)?.permissions().mode() & 0o022 != 0 {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    for name in ONDEMAND.iter().chain(&OFF) {
        let Some(mut p) = read_dict(&src.join(format!("{name}.plist"))) else { continue };
        if OFF.contains(name) {
            p.insert("Disabled".into(), true.into());
        } else if p.get("MachServices").is_some_and(|m| m.as_dictionary().is_none_or(|d| !d.is_empty())) {
            p.remove("RunAtLoad");
            p.remove("KeepAlive");
        } else {
            continue;
        }
        let f = dst.join(format!("{name}.plist"));
        write_xml(&f, p)?;
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// Bundles a Mac host has under /System/Library that the simulator opens there by absolute path, not under its runtime
/// root; the booted runtime's own copies are linked into the prefix's upper layer at every boot:
/// - Speed 27: CoreSpotlight's localized strings ([NSBundle bundleWithPath:@"/System/Library/Frameworks/
///   CoreSpotlight.framework"]): without them every CoreSpotlight string was nil and Spotlight crashed on the first
///   typed letter; _ManagedAppDistribution_SwiftUI (visionOS) likewise (ManagedContentView's offer button had no label).
/// - the LinguisticData catalog: DataDeliveryServices (kbd) reads the UAF locales of the linguistic assets from
///   /System/Library/LinguisticData/Info.plist; without it no locale was supported, the mBERT asset was never downloaded
///   and NLContextualEmbedding.hasAvailableAssets stayed false where Apple's visionOS 27.2 simulator answers true.
/// - TextToSpeechMauiSupport (the built-in voices): without it AVSpeechSynthesisVoice.speechVoices() was empty
///   ([`maui_voices`]: a copy shaped as a Mac's, not a link).
/// - the SF Symbols catalogs (CoreGlyphs*.bundle): without them CLLocationButton.sizeThatFits was 1x1 (Apple: 204x51).
/// - AuthKitUI: the Sign in with Apple button's logo PDF and strings (+[AKUIBundleProvider bundle]). Darling's own tree
///   has a macOS stub there (its x86_64 binary stays): the runtime copy's entries it lacks are linked into a real
///   directory in the upper layer, which the overlay merges with Darling's. With the stub alone every app showing an
///   ASAuthorizationAppleIDButton aborted (assertion "page" in _DrawLogoPDFIntoContext).
/// - CoreTypes.bundle's Resources (the ErrnoErrors tables): CFError's NSPOSIXErrorDomain provider takes strerror's
///   localized text from them; with Darling's Info.plist-only bundle every POSIX error read "The operation couldn't be
///   completed. (POSIX error 2 - No such file or directory)" where Apple's simulator says "The operation couldn't be
///   completed. No such file or directory". Linked into the upper layer's bundle; Darling's Info.plist stays.
/// - ARKitCore (no runtime has it: the host's macOS framework, Info.plist only): ARKit's errors take their descriptions
///   from it (the description is the key, e.g. "Adding an object failed."); with no such bundle visionOS
///   WorldTrackingProvider.addAnchor failed "com.apple.arkit error 200". A bundle with the host's identifier.
/// - Speed 27: geod seeds its resource manifest from /System/Library/GeoServicesData/ResourceManifest.json (the runtime
///   has none); without it Maps drew a bare globe grid. The seed only has to name a tile group: geod then fetches
///   Apple's current manifest and every resource in it itself (runtimes/geo-seed; 2611252: a tile group of Apple's
///   manifest, 2026-11-25).
pub fn host_bundles(runtime: &Path, prefix: &Path, lower: &Path, root: &Path) -> Result<()> {
    let rt = std::fs::canonicalize(runtime).unwrap_or_else(|_| runtime.to_path_buf());
    let sl = |p: &str| rt.join("System/Library").join(p);
    for p in [
        "Frameworks/CoreSpotlight.framework",
        "Frameworks/_ManagedAppDistribution_SwiftUI.framework",
        "LinguisticData",
        "CoreServices/CoreGlyphs.bundle",
        "CoreServices/CoreGlyphsPriority.bundle",
        "CoreServices/CoreGlyphsPrivate.bundle",
    ] {
        if sl(p).is_dir() {
            link(dv(&sl(p)), &prefix.join("System/Library").join(p));
        }
    }
    maui_voices(&sl("PrivateFrameworks/TextToSpeechMauiSupport.framework"), &prefix.join("System/Library/PrivateFrameworks/TextToSpeechMauiSupport.framework"))?;
    // CoreTypes.bundle's ErrnoErrors tables (above)
    let ct = "CoreServices/CoreTypes.bundle/Contents";
    if sl(ct).join("Resources").is_dir() && !lower.join("System/Library").join(ct).join("Resources").exists() {
        let dst = prefix.join("System/Library").join(ct);
        std::fs::create_dir_all(&dst)?;
        link(dv(&sl(ct).join("Resources")), &dst.join("Resources"));
    }
    let auth = "PrivateFrameworks/AuthKitUI.framework";
    if sl(auth).is_dir() {
        let dst = prefix.join("System/Library").join(auth);
        if dst.is_symlink() {
            std::fs::remove_file(&dst)?;
        }
        std::fs::create_dir_all(&dst)?;
        for e in std::fs::read_dir(sl(auth))?.flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.')) {
            if !lower.join("System/Library").join(auth).join(e.file_name()).exists() {
                link(dv(&e.path()), &dst.join(e.file_name()));
            }
        }
    }
    let ar = prefix.join("System/Library/PrivateFrameworks/ARKitCore.framework");
    if !lower.join("System/Library/PrivateFrameworks/ARKitCore.framework").exists() && !ar.join("Info.plist").is_file() {
        std::fs::create_dir_all(&ar)?;
        let info = [
            ("CFBundleIdentifier", "com.apple.ARKitCore"),
            ("CFBundleName", "ARKitCore"),
            ("CFBundlePackageType", "FMWK"),
            ("CFBundleDevelopmentRegion", "en"),
            ("CFBundleInfoDictionaryVersion", "6.0"),
        ];
        write_xml(&ar.join("Info.plist"), Value::Dictionary(info.into_iter().map(|(k, v)| (k.to_string(), Value::from(v))).collect()))?;
    }
    let g = root.join("runtimes/geo-seed/GeoServicesData");
    if !g.join("ResourceManifest.json").is_file() {
        std::fs::create_dir_all(&g)?;
        std::fs::write(g.join("ResourceManifest.json"), "{\"tileGroup\": [{\"identifier\": 2611252}], \"resource\": []}\n")?;
    }
    link(dv(&g), &prefix.join("System/Library/GeoServicesData"));
    Ok(())
}

/// The built-in voices where a Mac host has them: TextToSpeech opens /System/Library/PrivateFrameworks/
/// TextToSpeechMauiSupport.framework by absolute path and finds each voice's folder in its Resources/TTSResources (on
/// a Mac, the host's own macOS framework). Here a bundle of that shape (Versions/A/Resources, the Current and Resources
/// links) holding the runtime framework's Info.plist and TTSResources, hard-linked (copied across filesystems), made
/// again when the runtime's Info.plist changes. Not a link to the runtime's copy: TextToSpeech takes a voice folder's
/// resolved path through a URL and back with the space of "iOS 27.2.simruntime" left percent-encoded, so the voice had
/// no path (MauiAUSP "Voice path is nil") and speech failed until a downloaded voice asset landed (#726). A Mac's /System
/// path has no space.
fn maui_voices(src: &Path, fw: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let res = fw.join("Versions/A/Resources");
    let stamp = |p: &Path| std::fs::metadata(p.join("Info.plist")).ok().map(|m| (m.len(), m.mtime()));
    if !src.join("TTSResources").is_dir() || (fw.is_dir() && !fw.is_symlink() && stamp(&res).is_some() && stamp(&res) == stamp(src)) {
        return Ok(());
    }
    if fw.is_symlink() {
        std::fs::remove_file(fw)?;
    } else if fw.exists() {
        std::fs::remove_dir_all(fw)?;
    }
    let how = crate::fsx::How { hard_link: true, ..Default::default() };
    // Info.plist last: a copy cut short is made again at the next boot
    crate::fsx::copy_tree(&src.join("TTSResources"), &res.join("TTSResources"), how)?;
    crate::fsx::copy_tree(&src.join("Info.plist"), &res.join("Info.plist"), how)?;
    std::os::unix::fs::symlink("A", fw.join("Versions/Current"))?;
    std::os::unix::fs::symlink("Versions/Current/Resources", fw.join("Resources"))?;
    Ok(())
}

/// Retags a thin x86_64 Mach-O's LC_BUILD_VERSION as the iOS simulator's (platform 7, minos 14.0): dyld_sim refuses
/// macOS-platform images that are not the host's /usr/lib/system libraries (as tools/debug/set_macho_platform.py)
fn sim_platform(mut b: Vec<u8>) -> Option<Vec<u8>> {
    let u32at = |b: &[u8], o: usize| Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?));
    if u32at(&b, 0)? != 0xFEED_FACF {
        return None;
    }
    let (mut off, mut done) = (32, false);
    for _ in 0..u32at(&b, 16)? {
        let (cmd, size) = (u32at(&b, off)?, u32at(&b, off + 4)? as usize);
        if cmd == 0x32 {
            let minos: u32 = 14 << 16;
            for (i, v) in [7, minos, minos].into_iter().enumerate() {
                b.get_mut(off + 8 + i * 4..off + 12 + i * 4)?.copy_from_slice(&v.to_le_bytes());
            }
            done = true;
        }
        off += size;
    }
    done.then_some(b)
}


/// Copy + rename (running processes keep their mapping), with the source's mtime (the age check compares build times)
fn install(bytes: &[u8], when: Option<std::time::SystemTime>, mode: Option<std::fs::Permissions>, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst.parent().unwrap_or(Path::new("/")))?;
    let tmp = PathBuf::from(format!("{}.heal.{}", dst.display(), std::process::id()));
    std::fs::write(&tmp, bytes)?;
    // the build output's mode: a new file is 0644, and darlingserver without its execute bit starts no container
    if let Some(m) = mode {
        std::fs::set_permissions(&tmp, m)?;
    }
    if let Some(t) = when {
        std::fs::File::options().write(true).open(&tmp)?.set_modified(t)?;
    }
    std::fs::rename(&tmp, dst)?;
    info!("prefix heal: installed {}", dst.display());
    Ok(())
}

/// Opens <prefix>/private/var/mobile for its owner: the last boot left it read-only (mod.rs write_cmdfile) and without
/// its plain files, one of which (.forward) is from Darling's system image. In nonroot mode darlingserver copies what a
/// prefix lacks of the image at every start, as the user, and a file it cannot create ends the start: a device made
/// there started once and never again ("Cannot stage private/var/mobile/.forward: Permission denied"). The boot makes
/// the folder read-only again.
pub fn open_mobile(prefix: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mobile = prefix.join("private/var/mobile");
    if let Ok(m) = std::fs::symlink_metadata(&mobile) {
        let mode = m.permissions().mode();
        if m.is_dir() && mode & 0o200 == 0 {
            if let Err(e) = std::fs::set_permissions(&mobile, std::fs::Permissions::from_mode(mode | 0o200)) {
                warn!("{}: {e}", mobile.display());
            }
        }
    }
}

/// Makes the Darling pieces a boot uses match our build, so a recreated prefix can't lose fixes again (2026-11-01: the
/// prefix was recreated and lost the libsystem_kernel whose dserver RPC fix stops "Bad S2C call" aborts). A piece whose
/// build output (external/darling/build) is newer than the installed one goes into the install root (the lower layer
/// every prefix overlays); a differing copy in the prefix's own upper layer would shadow it and is replaced the same
/// way. Never older (2026-12-02): every checkout heals from its own build into the shared install, so a boot from a
/// checkout with an older Darling build put the old pieces back (the long AF_UNIX path fix: XCTest lost its IDE
/// session). libsystem_kernel and darlingserver share one RPC call table, so darlingserver follows libsystem_kernel's
/// choice (installed without it, every container's darlingserver aborted in its first calls, 2026-11-27).
/// libkqueue_sim is retagged for the simulator first. A64_PREFIX_HEAL=force: install the build even when older. `b`:
/// the Darling build (X86SIM_DARLING_BUILD).
pub fn heal(b: &Path, lower: &Path, prefix: &Path, force: bool) {
    const PIECES: [(&str, &str); 5] = [
        ("src/external/xnu/darling/src/libsystem_kernel/libsystem_kernel.dylib", "usr/lib/system/libsystem_kernel.dylib"),
        ("src/external/libc/libsystem_c.dylib", "usr/lib/system/libsystem_c.dylib"),
        ("src/external/libsystem/libSystem.B.dylib", "usr/lib/libSystem.B.dylib"),
        ("src/external/libkqueue/libkqueue_sim.dylib", "usr/lib/darling/libkqueue_sim.dylib"),
        ("src/external/darlingserver/darlingserver", "../../bin/darlingserver"),
    ];
    if let Some(w) = crate::setup::darling_behind() {
        warn!("prefix heal: {w}");
    }
    // no Darling build at all (an AppImage install, whose launcher a dev wrapper runs without AppRun's
    // A64_PREFIX_HEAL=0, #809): nothing to heal from
    if !b.is_dir() {
        return;
    }
    let (rpc, ds) = (b.join("../src/external/darlingserver/scripts/generate-rpc-wrappers.py"), b.join(PIECES[4].0));
    if crate::fsx::mtime(&rpc).zip(crate::fsx::mtime(&ds)).is_some_and(|(r, d)| r > d) {
        warn!("prefix heal: {} is older than its RPC table: rebuild it (ninja -C {} darlingserver)", ds.display(), b.display());
    }
    let mut kern_new = None;
    for (src, dst) in PIECES {
        let (built, inst) = (b.join(src), lower.join(dst));
        let Ok(mut bytes) = std::fs::read(&built) else {
            warn!("prefix heal: no build output {src} (not built?)");
            continue;
        };
        if dst.ends_with("libkqueue_sim.dylib") {
            let Some(t) = sim_platform(bytes) else { continue };
            bytes = t;
        }
        let host = dst.starts_with("..");
        if std::fs::read(&inst).ok().as_deref() != Some(&bytes[..]) {
            let mut new = force || crate::fsx::mtime(&inst).is_none_or(|i| crate::fsx::mtime(&built).is_some_and(|m| m > i));
            if host {
                new = kern_new.unwrap_or(new);
            }
            if dst.ends_with("libsystem_kernel.dylib") {
                kern_new = Some(new);
            }
            if new {
                if let Err(e) = install(&bytes, crate::fsx::mtime(&built), std::fs::metadata(&built).ok().map(|m| m.permissions()), &inst) {
                    warn!("prefix heal: {}: {e:#}", inst.display());
                }
            } else {
                info!("prefix heal: kept the installed {} (newer than this checkout's build)", Path::new(dst).file_name().unwrap_or_default().to_string_lossy());
            }
        }
        let p = prefix.join(dst);
        if host || !p.is_file() {
            continue;
        }
        if let Ok(i) = std::fs::read(&inst) {
            if std::fs::read(&p).ok().as_deref() != Some(&i[..]) {
                let _ = install(&i, crate::fsx::mtime(&inst), std::fs::metadata(&inst).ok().map(|m| m.permissions()), &p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_only_mobile_folder_opens_for_the_next_start() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let t = std::env::temp_dir().join(format!("x86sim-open-mobile-{}", std::process::id()));
        let mobile = t.join("prefix/private/var/mobile");
        std::fs::create_dir_all(&mobile).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        std::fs::set_permissions(&mobile, std::fs::Permissions::from_mode(0o500)).unwrap();
        open_mobile(&t.join("prefix"));
        assert_eq!(mode(&mobile), 0o700);
        // a link in its place is not followed, and a prefix not made yet is no error
        std::fs::set_permissions(&mobile, std::fs::Permissions::from_mode(0o500)).unwrap();
        std::fs::create_dir_all(t.join("linked/private/var")).unwrap();
        symlink(&mobile, t.join("linked/private/var/mobile")).unwrap();
        open_mobile(&t.join("linked"));
        assert_eq!(mode(&mobile), 0o500);
        open_mobile(&t.join("none"));
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn strips_widgets() {
        let d = |kv: &[(&str, Value)]| Value::Dictionary(kv.iter().map(|(k, v)| (k.to_string(), v.clone())).collect());
        let folder = d(&[("listType", "folder".into()), ("iconLists", Value::Array(vec![strs(&["a"])]))]);
        let stack = d(&[("iconType", "custom".into()), ("elementType", "stack".into()), ("elements", Value::Array(vec![d(&[("widgetIdentifier", "w".into())])]))]);
        let page = Value::Array(vec![
            "com.apple.app".into(),
            d(&[("elementType", "widget".into())]),
            d(&[("elementType", "shortcutsSingle".into())]),
            d(&[("iconType", "custom".into()), ("elementType", "suggestions".into())]),
            d(&[("iconType", "custom".into()), ("uniqueIdentifier", "x".into())]),
            folder.clone(),
            stack,
        ]);
        let got = strip(d(&[("iconLists", Value::Array(vec![page]))]));
        assert_eq!(got, d(&[("iconLists", Value::Array(vec![Value::Array(vec!["com.apple.app".into(), folder])]))]));
    }

    #[test]
    fn retags_build_version() {
        let mut b = vec![0u8; 32 + 24];
        b[..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
        b[16..20].copy_from_slice(&1u32.to_le_bytes());
        b[32..36].copy_from_slice(&0x32u32.to_le_bytes());
        b[36..40].copy_from_slice(&24u32.to_le_bytes());
        b[40..44].copy_from_slice(&1u32.to_le_bytes());
        let t = sim_platform(b).unwrap();
        assert_eq!(&t[40..52], &[7, 0, 0, 0, 0, 0, 14, 0, 0, 0, 14, 0]);
    }
}

#[cfg(test)]
mod heal_mode_tests {
    #[test]
    fn install_keeps_the_build_outputs_mode() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("x86sim-heal-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let dst = d.join("bin/darlingserver");
        super::install(b"\x7fELF", None, Some(std::fs::Permissions::from_mode(0o755)), &dst).unwrap();
        assert_eq!(std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o755);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
