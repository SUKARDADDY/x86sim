//! VoiceOver turned on and left on by automation (#297).
//!
//! XCTest's `XCUIDevice.shared.voiceOverService.enable()` goes to testmanagerd, which calls AccessibilityUtilities'
//! `-[AXVoiceOverAutomationClient enableVoiceOverWithTimeout:error:]`: it writes the VoiceOver preferences
//! (libAccessibility's `_AXSVoiceOverTouchSetUserHasReadNoHomeButtonGestureDescription`, `...SetUsageConfirmed`,
//! `...SetEnabled(1)`, the keys below in `com.apple.Accessibility`) and then waits for VoiceOver's service
//! (`com.apple.accessibility.AXVoiceOverServer`, the runtime's `vot`, job `com.apple.VoiceOverTouch`) to answer. The boot
//! does not run that job (core boot/jobs.rs), so the wait times out (AXVoiceOverAutomationErrorDomain 2) and the
//! preferences stay (measured with the client called directly on an iPhone 17 Pro, iOS 27.2: 10.0 s, then
//! VoiceOverTouchEnabled 1 and the three others). `disableVoiceOverWithTimeout:` sets VoiceOverTouchEnabled back to 0
//! in cfprefsd at once (0.02 s) but leaves the others, and the preferences file follows cfprefsd's write-back seconds
//! later, so a device stopped right after keeps the 1. An app that runs while it is on reads VoiceOver as on
//! (`UIAccessibility.isVoiceOverRunning`) with no VoiceOver there, across reboots and pool leases. Since VoiceOver cannot
//! run here, a VoiceOver preference that is on only misleads apps; the keys are cleared when the device boots, when a
//! pool lease ends, and after an `x86sim test` run that left it on (it was off before).
use crate::mksimdevice::{read_dict, write_binary};
use crate::simctl::Dev;
use anyhow::Result;
use std::path::{Path, PathBuf};

/// The preferences domain (data/Library/Preferences/<it>.plist)
pub const DOMAIN: &str = "com.apple.Accessibility";

/// The keys AXVoiceOverAutomationClient's enable writes (`VoiceOverSkipNotificationAuthForAutomation` through AXSettings'
/// `setSkipVOTNotificationAuthForAutomation:`), and `VoiceOverTouchEnabledByiTunes`, which `_AXSVoiceOverTouchSetEnabled`
/// clears when it differs; each with the notification libAccessibility posts when it changes (its processes' caches
/// read the key again on it)
pub const KEYS: [(&str, &str); 5] = [
    ("VoiceOverTouchEnabled", "com.apple.accessibility.cache.vot"),
    ("VoiceOverTouchUsageConfirmed", "com.apple.accessibility.cache.vo.usage.confirm"),
    ("VoiceOverTouchUserHasReadNoHomeButtonGestureDescription", "com.apple.accessibility.cache.vo.user.has.read.no.home.button.gesture"),
    ("VoiceOverSkipNotificationAuthForAutomation", "com.apple.accessibility.cache.vot"),
    ("VoiceOverTouchEnabledByiTunes", "com.apple.accessibility.cache.vot"),
];

fn prefs(dev: &Path) -> PathBuf {
    crate::devlife::data(dev).join("Library/Preferences").join(format!("{DOMAIN}.plist"))
}

fn on(v: &plist::Value) -> bool {
    v.as_boolean().unwrap_or(false) || v.as_signed_integer().is_some_and(|i| i != 0) || v.as_real().is_some_and(|r| r != 0.0)
}

/// Device off (the boot, before its container starts): the keys go from the preferences file. The keys it dropped.
pub fn clear_offline(dev: &Path) -> Result<Vec<&'static str>> {
    let path = prefs(dev);
    let Some(mut d) = read_dict(&path) else { return Ok(vec![]) };
    let gone: Vec<&'static str> = KEYS.iter().map(|k| k.0).filter(|k| d.remove(k).is_some()).collect();
    if !gone.is_empty() {
        let new = path.with_extension("plist.x86sim-new");
        write_binary(&new, d)?;
        std::fs::rename(&new, &path)?;
    }
    Ok(gone)
}

/// The domain as the device's cfprefsd has it now (`defaults export`): what a running device's processes read. The file
/// lags behind: cfprefsd writes it back later (a disable() that set VoiceOverTouchEnabled to 0 was still 1 in the file
/// 20 s after, and a container stopped before the write-back boots with the file's value).
fn live_domain(d: &Dev) -> Result<plist::Dictionary> {
    let mut out = Vec::new();
    let st = crate::simctl::spawn(d, "defaults", &["export".into(), DOMAIN.into(), "-".into()], &serde_json::Map::new(), 30.0, &mut |b| out.extend_from_slice(b), &mut |_| {})?;
    anyhow::ensure!(crate::simctl::spawn_exit(st) == 0, "defaults export {DOMAIN}: exit {}", crate::simctl::spawn_exit(st));
    // (the translator's own lines share the output, before and after the plist)
    let start = out.windows(5).position(|w| w == b"<?xml").unwrap_or(0);
    let end = out.windows(8).rposition(|w| w == b"</plist>").map_or(out.len(), |i| i + 8);
    Ok(plist::Value::from_reader_xml(&out[start..end.max(start)])?.into_dictionary().unwrap_or_default())
}

/// Device running: through its cfprefsd (`defaults delete`, as the preferences of running processes live there),
/// then libAccessibility's notifications, so that the processes that cached VoiceOver on (SpringBoard, apps) read it
/// again. The keys it dropped.
pub fn clear_live(dev: &Path) -> Result<Vec<&'static str>> {
    let d = Dev::new(dev);
    let live = live_domain(&d)?;
    let keys: Vec<&'static str> = KEYS.iter().map(|k| k.0).filter(|k| live.contains_key(k)).collect();
    if keys.is_empty() {
        return Ok(keys);
    }
    let env = serde_json::Map::new();
    let run = |prog: &str, args: Vec<String>| -> Result<()> {
        let st = crate::simctl::spawn(&d, prog, &args, &env, 30.0, &mut |_| {}, &mut |_| {})?;
        anyhow::ensure!(crate::simctl::spawn_exit(st) == 0, "{prog} {}: exit {}", args.join(" "), crate::simctl::spawn_exit(st));
        Ok(())
    };
    for k in &keys {
        run("defaults", vec!["delete".into(), DOMAIN.into(), k.to_string()])?;
    }
    let mut posts: Vec<&str> = KEYS.iter().filter(|k| keys.contains(&k.0)).map(|k| k.1).collect();
    posts.sort();
    posts.dedup();
    run("notifyutil", posts.iter().flat_map(|n| ["-p".to_string(), n.to_string()]).collect())?;
    Ok(keys)
}

/// Whether VoiceOver is on in the device's preferences: as its cfprefsd has it when it runs, else its file
pub fn enabled(dev: &Path) -> bool {
    let d = if crate::devlife::running(dev) { live_domain(&Dev::new(dev)).ok() } else { None }.or_else(|| read_dict(&prefs(dev))).unwrap_or_default();
    d.get(KEYS[0].0).is_some_and(on)
}

/// Whichever the device's state calls for (logged when something was cleared)
pub fn clear(dev: &Path) -> Result<Vec<&'static str>> {
    let live = crate::devlife::running(dev);
    let gone = if live { clear_live(dev)? } else { clear_offline(dev)? };
    if !gone.is_empty() {
        tracing::info!(component = "axreset", device = %dev.display(), "VoiceOver left on by automation, turned off ({}{})", gone.join(", "), if live { "" } else { "; device off" });
    }
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use plist::Value;

    #[test]
    fn offline_drops_only_voiceover() {
        let dir = std::env::temp_dir().join(format!("x86sim-axreset-{}", std::process::id()));
        let p = prefs(&dir);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut d = plist::Dictionary::new();
        d.insert("VoiceOverTouchEnabled".into(), Value::Boolean(true));
        d.insert("VoiceOverTouchUsageConfirmed".into(), Value::Boolean(true));
        d.insert("VoiceOverTouchUserHasReadNoHomeButtonGestureDescription".into(), Value::Boolean(true));
        d.insert("ReduceMotionEnabled".into(), Value::Integer(1.into()));
        write_binary(&p, d).unwrap();
        assert!(enabled(&dir));
        assert_eq!(clear_offline(&dir).unwrap().len(), 3);
        let d = read_dict(&p).unwrap();
        assert_eq!(d.keys().collect::<Vec<_>>(), ["ReduceMotionEnabled"]);
        assert!(!enabled(&dir));
        assert!(clear_offline(&dir).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
