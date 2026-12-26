//! What a device can do, by groups of commands: the CLI, the MCP server and the hub ask here instead of testing for
//! the kind of device in each command. A simulator device can do them all (what its platform has not, a watch's
//! Safari, the commands say themselves); a retail device (crate::retail) the groups its guest parts serve so far
//! (crate::retail::guest; docs/RETAIL.md "Parity" lists every command). A command of a group the device has not
//! fails at once, saying so ([`check_command`], [`check_tool`]), instead of waiting for a part that is not there.
use crate::instance::Instance;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cap {
    /// launch, terminate, openurl, listapps, appinfo, get_app_container, uninstall, pidof (host/openurl in the device)
    Apps,
    /// spawn: a program in the device, its output and exit status (host/openurl)
    Spawn,
    /// the device's settings and services through host/openurl: ui, status_bar, locale, timezone, pasteboard,
    /// keychain, privacy, push, location, addmedia, env
    Settings,
    /// the screen as elements: snapshot, find, element targets, fill, wait-for, expect, set-value, ax-* (host/simax)
    Ax,
    /// network capture and mock answers (host/simnet)
    Network,
    /// Web Inspector (webinspectord's socket, which libsimshim moves to the host)
    WebInspector,
    /// the device features and their commands: motion, camera, bgtask, nfc, haptics, arkit, bluetooth (libsimshim's
    /// per-feature libraries, host stand-ins of the simulator's)
    Features,
    /// the device's clock at another speed (clock, catchup: the simulator's translator slows every clock in it)
    Clock,
    /// what Apple's Simulator menus do beyond touches, keys and buttons: shake, rotate, orientation, biometric,
    /// gamepad, memory warning, the software keyboard toggle (host/simhid)
    Simulate,
    /// os_log: log stream / show, an app's logs
    Log,
    /// LLDB and the CPU profiler (the simulator's translator, libarm64jit)
    Debug,
    /// XCTest (x86sim test, xcresulttool: the simulator runtime's xctest)
    Tests,
    /// CoreSimulator's watch pairing
    Pairing,
}

pub const ALL: [Cap; 13] = [Cap::Apps, Cap::Spawn, Cap::Settings, Cap::Ax, Cap::Network, Cap::WebInspector, Cap::Features, Cap::Clock, Cap::Simulate, Cap::Log, Cap::Debug, Cap::Tests, Cap::Pairing];

impl Cap {
    pub fn name(self) -> &'static str {
        match self {
            Cap::Apps => "apps",
            Cap::Spawn => "spawn",
            Cap::Settings => "settings",
            Cap::Ax => "ax",
            Cap::Network => "network",
            Cap::WebInspector => "web_inspector",
            Cap::Features => "features",
            Cap::Clock => "clock",
            Cap::Simulate => "simulate",
            Cap::Log => "log",
            Cap::Debug => "debug",
            Cap::Tests => "tests",
            Cap::Pairing => "pairing",
        }
    }

    /// Why a retail device has it not: None, it has it
    fn retail_lacks(self) -> Option<&'static str> {
        let built = |p: &str| crate::aot::repo_root().join(p).is_file();
        match self {
            Cap::Apps | Cap::Spawn | Cap::Settings if built("host/openurl/arm64-iphoneos/openurl") => None,
            Cap::Apps | Cap::Spawn | Cap::Settings => Some("host/openurl is not built for real iOS (host/openurl/arm64-iphoneos)"),
            Cap::Ax if built("host/simax/arm64-iphoneos/libsimax.dylib") && built("host/simshim/arm64-iphoneos/libsimshim.dylib") => None,
            Cap::Ax => Some("host/simax is not built for real iOS (host/simax/arm64-iphoneos)"),
            Cap::Network if built("host/simnet/arm64-iphoneos/libsimnet.dylib") && built("host/simshim/arm64-iphoneos/libsimshim.dylib") => None,
            Cap::Network => Some("host/simnet is not built for real iOS (host/simnet/arm64-iphoneos)"),
            Cap::WebInspector if built("host/simshim/arm64-iphoneos/libsimshim.dylib") => None,
            Cap::WebInspector => Some("host/simshim is not built for real iOS (host/simshim/arm64-iphoneos): its part in webinspectord listens for debuggers"),
            Cap::Features => Some("the features' libraries and host stand-ins are not built for real iOS yet"),
            Cap::Clock => Some("the clock is slowed by the simulator's translator; ikernel's own clock would have to be"),
            Cap::Simulate => None,
            Cap::Log => Some("the firmware has no log tool, and logd's records there have no process images to compose messages with (an app's own os_log: log stream --app, logs --relaunch)"),
            Cap::Debug => Some("LLDB and the profiler work through the simulator's translator, not ikernel's"),
            Cap::Tests => Some("XCTest runs in the simulator runtime; a retail device has none"),
            Cap::Pairing => Some("a retail device has no CoreSimulator pairing"),
        }
    }
}

/// Why a retail device cannot do this command or MCP tool of a group it has: None when it can
fn retail_lacks_command(c: &str) -> Option<&'static str> {
    match c {
        "memwarn" | "sim_memory_warning" => Some("iOS's memory warnings come from the kernel's memory status events, which ikernel does not send yet (EVFILT_MEMORYSTATUS)"),
        "shake" | "sim_shake" => Some("a real iOS finds a shake in the accelerometer's samples, which it does not ask the panel link for here (the simulator's UIKit takes a notification of its own)"),
        "biometric" | "sim_biometric" => Some("Face ID and Touch ID are the Secure Enclave's; the simulator's are SimulatorHID's, which a retail device has not"),
        "gamepad" | "sim_gamepad" => Some("the panel link's game controller (IDGD/IDGP) is not wired up yet"),
        "standby" | "gesture" | "trackpad" => Some("not on iDroid's panel link yet"),
        _ => None,
    }
}

/// Why `inst` cannot do `cap`: None when it can
pub fn lacks(inst: &Instance, cap: Cap) -> Option<&'static str> {
    inst.retail.as_ref()?;
    match cap {
        // x86Sim's guest parts go into an iPhone's or iPad's root only (retail::guest): a Mac, Apple TV, Watch or
        // HomeView has none of them, built or not
        Cap::Apps | Cap::Spawn | Cap::Settings | Cap::Ax | Cap::Network | Cap::WebInspector if !crate::retail::guest::serves(&inst.dir) => Some("x86Sim's guest parts are built for an iPhone's and an iPad's firmware only"),
        // the panel's settings need those parts, and what is left (turning, the App Switcher) only an iPhone or iPad has
        Cap::Simulate if !crate::retail::guest::serves(&inst.dir) => Some("turning the device, its App Switcher and on-screen keyboard are an iPhone's and an iPad's"),
        _ => cap.retail_lacks(),
    }
}

/// What `inst` can do, by name (the hub's page shows a panel for each)
pub fn of(inst: &Instance) -> Vec<&'static str> {
    ALL.iter().filter(|&&c| lacks(inst, c).is_none()).map(|c| c.name()).collect()
}

fn refuse(inst: &Instance, what: &str, name: &str, cap: Cap) -> anyhow::Result<()> {
    match lacks(inst, cap).or_else(|| inst.retail.as_ref().and_then(|_| retail_lacks_command(name))) {
        None => Ok(()),
        Some(why) => Err(crate::exit::fail(3, format!("{what}: not on a retail device yet ({}: {why}; docs/RETAIL.md \"Parity\")", inst.name))),
    }
}

/// The group of an x86sim command (its first word and arguments), when it needs one
pub fn of_command(c: &str, a: &[String]) -> Option<Cap> {
    let first = a.first().map(String::as_str).unwrap_or("");
    let num = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-');
    Some(match c {
        "launch" | "terminate" | "openurl" | "listapps" | "appinfo" | "get_app_container" | "uninstall" | "pidof" | "app" | "install_app_data" => Cap::Apps,
        "spawn" => Cap::Spawn,
        "ui" | "status_bar" | "pbcopy" | "pbpaste" | "pbsync" | "keychain" | "locale" | "timezone" | "privacy" | "push" | "location" | "addmedia" | "env" | "documents" => Cap::Settings,
        "snapshot" | "find" | "long-press" | "fill" | "drag" | "set-value" | "scroll" | "scroll-to" | "wait-for" | "expect" | "app-state" | "ax-inspect" | "ax-audit" | "ax-action" | "flow" => Cap::Ax,
        // with plain numbers: framebuffer pixels, the panel link's; else elements or snapshot points
        "tap" | "swipe" if !(a.len() >= 2 && num(first) && num(&a[1])) && !(c == "swipe" && matches!(first, "up" | "down" | "left" | "right" | "home" | "back")) => Cap::Ax,
        "type" if a.iter().any(|x| x == "--into") => Cap::Ax,
        "screenshot" if a.iter().any(|x| x.starts_with("--marks") || x == "--target") => Cap::Ax,
        "net" => Cap::Network,
        "inspect" => Cap::WebInspector,
        "motion" | "camera" | "bgtask" | "nfc" | "haptics" | "arkit" | "bluetooth" => Cap::Features,
        "clock" | "catchup" => Cap::Clock,
        "shake" | "rotate" | "orientation" | "memwarn" | "biometric" | "gamepad" | "keyboard" | "appswitcher" | "standby" | "gesture" | "trackpad" => Cap::Simulate,
        // (--app: the app's os_log through libsimshim's formatter, as on a simulator)
        "log" if !a.iter().any(|x| x == "--app") => Cap::Log,
        "debug" | "profile" => Cap::Debug,
        "test" | "xcresulttool" => Cap::Tests,
        // (saved, pool and pair name their devices themselves, and check them: pairs::can_pair)
        _ => return None,
    })
}

/// A command the configured device cannot do: its error
pub fn check_command(c: &str, a: &[String], dev: &std::path::Path) -> anyhow::Result<()> {
    let Some(cap) = of_command(c, a) else { return Ok(()) };
    if !crate::retail::is_retail(dev) {
        return Ok(());
    }
    refuse(&crate::instance::load(dev), &format!("x86sim {c}"), c, cap)
}

/// The group of an MCP tool, when it needs one
pub fn of_tool(name: &str) -> Option<Cap> {
    Some(match name {
        "app_launch" | "app_terminate" | "app_list" | "app_uninstall" | "open_url" | "sim_appinfo" | "sim_install_app_data" => Cap::Apps,
        "sim_ui" | "sim_status_bar" | "sim_pasteboard" | "sim_keychain_reset" | "sim_locale" | "sim_timezone" | "sim_privacy" | "sim_push" | "sim_location" | "sim_addmedia" | "sim_env" | "sim_documents" => Cap::Settings,
        "snapshot" | "tap" | "long_press" | "type" | "fill" | "drag" | "set_value" | "scroll" | "scroll_to" | "wait_for" | "expect" | "app_state" | "ax_inspect" | "ax_audit" | "ax_action" | "flow_run" | "flow_record" | "flow_shrink" => Cap::Ax,
        "net_capture" | "net_log" | "net_mock" | "net_request" => Cap::Network,
        "web_console" | "web_dom" | "web_eval" | "web_network" | "web_targets" => Cap::WebInspector,
        "features_list" | "feature_get" | "feature_set" | "features_preset" => Cap::Features,
        "sim_shake" | "sim_orientation" | "sim_memory_warning" | "sim_biometric" | "sim_gamepad" | "sim_keyboard" => Cap::Simulate,
        "debug_start" | "debug_command" | "debug_stop" | "profile_start" | "profile_stop" => Cap::Debug,
        "xctest_run" => Cap::Tests,
        "sim_pair" | "sim_unpair" | "sim_pair_activate" | "sim_pair_set" => Cap::Pairing,
        _ => return None,
    })
}

/// An MCP tool the device cannot do: its error
pub fn check_tool(name: &str, inst: &Instance) -> anyhow::Result<()> {
    match of_tool(name) {
        Some(cap) => refuse(inst, name, name, cap),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_by_their_arguments() {
        let v = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        // framebuffer pixels, directions and keys go over a retail device's panel link; elements need the reader
        assert_eq!(of_command("tap", &v("100 200")), None);
        assert_eq!(of_command("tap", &v("General")), Some(Cap::Ax));
        assert_eq!(of_command("swipe", &v("up")), None);
        assert_eq!(of_command("type", &v("hello")), None);
        assert_eq!(of_command("log", &v("stream --app com.example")), None);
        assert_eq!(of_command("log", &v("show --last 5m")), Some(Cap::Log));
        assert_eq!(of_command("type", &v("hello --into id:name")), Some(Cap::Ax));
        assert_eq!(of_command("device", &v("list")), None);
    }

    /// A retail device has the simulate group, but refuses its commands the panel link cannot do yet, CLI and MCP alike
    #[test]
    fn a_retail_device_refuses_some_of_the_simulate_group() {
        for c in ["rotate", "orientation", "appswitcher", "keyboard", "sim_orientation", "sim_keyboard"] {
            assert_eq!(retail_lacks_command(c), None, "{c}");
        }
        for c in ["shake", "memwarn", "biometric", "sim_shake", "sim_memory_warning", "sim_biometric"] {
            assert!(retail_lacks_command(c).is_some(), "{c}");
        }
    }

    #[test]
    fn a_retail_mac_has_none_of_the_guest_parts_groups() {
        let t = crate::dev::testutil::tmp("caps-retail-mac");
        std::fs::write(t.join(crate::retail::MARKER), r#"{"firmware": "MacBookAir10-1_27.3.1_26C91"}"#).unwrap();
        let mac = crate::instance::load(&t);
        for c in [Cap::Apps, Cap::Spawn, Cap::Settings, Cap::Ax] {
            assert!(lacks(&mac, c).is_some_and(|why| why.contains("iPhone")), "{c:?}");
        }
        assert_eq!(lacks(&mac, Cap::Log), Cap::Log.retail_lacks());
        assert!(lacks(&mac, Cap::Simulate).is_some());
        std::fs::remove_dir_all(t).unwrap();
    }
}
