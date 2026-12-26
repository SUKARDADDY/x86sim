//! A phone at its home screen that still can't be used: its input never came up, or its backboardd is gone.
//!
//! Input: host/indigohid (the job backboardd's SimulatorHID, Apple's or x86Sim's own drop-in, starts when it registers
//! at IndigoHIDRegistrationPort) listens on <device>/data/simhid.sock and answers `ping` with "pong hid=1" once SimulatorHID is there (docs/protocols/SIMHID.md). A socket that refuses connections, never answers, or answers hid=0 long after the home
//! screen means every touch fails: the boot watch restarts such a phone once, and phones_list / the pool say so.
//!
//! backboardd: Apple's launchd_sim starts it again at once when it dies, and SpringBoard with it (Apple's iOS 27.2
//! simulator, SIGKILL and SIGABRT, 2026-12-02); a phone past its home screen without one is stuck.
use crate::instance::{Instance, Proc};
use serde::Serialize;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputState {
    /// the socket answers and SimulatorHID has registered: touches, keys and buttons arrive
    Ready,
    /// the socket answers, SimulatorHID has not registered yet (backboardd starting, or gone)
    NoHid,
    /// no socket file, nothing listening on it, or no answer: why
    Down(String),
    /// this phone has no input by design (X86SIM_HID=0, or no SimulatorHID at all: neither Apple's nor ours): why
    None(String),
}

impl InputState {
    pub fn ready(&self) -> bool {
        matches!(self, InputState::Ready)
    }
    /// a sentence for status lines
    pub fn describe(&self) -> String {
        match self {
            InputState::Ready => "ready".into(),
            InputState::NoHid => "socket up, Apple's SimulatorHID not registered (touches are dropped)".into(),
            InputState::Down(why) => format!("down: {why}"),
            InputState::None(why) => format!("none: {why}"),
        }
    }
}

/// Probes the input socket at `sock` (a symlink to a short path is followed) within `timeout`.
pub fn probe_socket(sock: &Path, timeout: Duration) -> InputState {
    if std::fs::symlink_metadata(sock).is_err() {
        return InputState::Down("no input socket yet".into());
    }
    let path = std::fs::canonicalize(sock).unwrap_or_else(|_| sock.to_path_buf());
    // a connect that never blocks (#294): a listener that stopped accepting (a phone stuck under load) with its backlog
    // full made a blocking connect wait forever, and `x86sim pool status` / `check` with it, for half an hour
    let mut s: UnixStream = match crate::ax::connect_nb(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => return InputState::Down("nothing listens on the input socket".into()),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return InputState::Down(format!("the input socket did not answer within {:.0} s (busy: its backlog is full)", timeout.as_secs_f64())),
        Err(e) => return InputState::Down(format!("input socket: {e}")),
    };
    let _ = s.set_read_timeout(Some(timeout));
    let _ = s.set_write_timeout(Some(timeout));
    if s.write_all(b"ping\n").is_err() {
        return InputState::Down("the input socket took no command".into());
    }
    let t0 = Instant::now();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64];
    while !buf.contains(&b'\n') && t0.elapsed() < timeout {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let reply = String::from_utf8_lossy(&buf);
    match reply.trim() {
        "pong hid=1" => InputState::Ready,
        "pong hid=0" => InputState::NoHid,
        "" => InputState::Down(format!("the input socket did not answer within {:.0} s", timeout.as_secs_f64())),
        other => InputState::Down(format!("the input socket answered {other:?}")),
    }
}

/// The phone's input. An indigohid from before `ping` (a phone booted by an older install) leaves the probe
/// unanswered; its log then tells whether SimulatorHID registered.
pub fn input(inst: &Instance) -> InputState {
    // (a retail device's input is iDroid's panel link behind the same socket, not a SimulatorHID)
    if inst.retail.is_none() {
        if let crate::applesim::Hid::None(why) = chosen_hid(&inst.dir, &inst.platform, &inst.runtime_root) {
            return InputState::None(why);
        }
    }
    let st = probe_socket(&inst.sock, Duration::from_secs(2));
    if let InputState::Down(why) = &st {
        let log = inst.dir.join("data/var/log/x86sim-indigohid.log");
        // no log at all: a phone booted before the input job (an older x86Sim's own SimulatorHID, which read the socket
        // in backboardd and answers nothing)
        if why.contains("did not answer") && (!log.exists() || log_says_registered(&log)) {
            return InputState::Ready;
        }
    }
    st
}

/// The SimulatorHID the phone's boot chose (sim.env's record: x86sim.env's X86SIM_HID counted, whatever the parts or
/// the settings say now); for a phone booted by an older x86Sim, decided again here
fn chosen_hid(dev: &Path, platform: &str, runtime: &Path) -> crate::applesim::Hid {
    crate::applesim::recorded(dev, crate::applesim::HID_USE)
        .and_then(|r| crate::applesim::Hid::parse(&r))
        .unwrap_or_else(|| crate::applesim::hid(platform, &std::env::var("X86SIM_HID").unwrap_or_default(), runtime))
}

/// indigohid's log: after its last start, SimulatorHID registered (or its port was kept from the run before)
fn log_says_registered(log: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(log) else { return false };
    let last_start = text.rfind("indigohid: ").unwrap_or(0);
    let tail = &text[last_start..];
    let reg = tail.rfind("SimulatorHID registered").max(tail.rfind("SimulatorHID's port from the last run"));
    // and its port did not go away after (backboardd died and no new one registered: "message dropped")
    reg.is_some_and(|r| !tail[r..].contains("message dropped"))
}

/// Waits up to `max` for the phone's input; returns the last state seen.
pub fn wait_input(inst: &Instance, max: Duration) -> InputState {
    let t0 = Instant::now();
    loop {
        let st = input(inst);
        if st.ready() || matches!(st, InputState::None(_)) || t0.elapsed() >= max {
            return st;
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
}

/// Whether the phone's app-list service (host/openurl's listapps, simctl.rs) answers within `max`: one request. A
/// phone whose home screen is drawn may not answer yet for a while after its first boot (#443). A phone booted with no
/// Bridge (applesim::Bridge::None) has none to wait for.
pub fn apps_answer(inst: &Instance, max: Duration) -> bool {
    use crate::applesim::{recorded, Bridge, BRIDGE_USE};
    recorded(&inst.dir, BRIDGE_USE).and_then(|r| Bridge::parse(&r)).is_some_and(|b| matches!(b, Bridge::None(_)))
        || crate::simctl::request(&crate::simctl::Dev::new(&inst.dir), "listapps", serde_json::json!({}), max.as_secs().max(1)).is_ok_and(|r| r["ok"] == true)
}

/// Whether SpringBoard's accessibility names the home screen's icons within `max`: what a tap on an icon by name right
/// after the home screen needs. The first request turns accessibility on in SpringBoard, as a phone's first snapshot
/// does, and its icons have labels once its accessibility bundles are in: about 1 s on an idle phone, several while a
/// fresh boot settles (a tap right after `wait home` found no icon "Safari" in 5 of 6 boots). Asked again every half
/// second until then. An iPhone or iPad only (an Apple TV's or a watch's home screen is another process); a phone whose
/// SpringBoard has no reader (host/simax not loaded) has nothing to wait for.
pub fn icons_answer(inst: &Instance, max: Duration) -> bool {
    if inst.platform != "ios" {
        return true;
    }
    let end = Instant::now() + max;
    loop {
        let eps = crate::ax::endpoints(inst);
        if eps.is_empty() {
            return true;
        }
        // its reader's .fg marker names it while it is on screen
        if let Some(sb) = eps.into_iter().find(|e| e.fg && crate::ax::fg_bundle(&e.sock) == "com.apple.springboard") {
            let left = end.saturating_duration_since(Instant::now());
            let req = serde_json::json!({"op": "tree", "fg": true});
            if let Ok(Some(v)) = crate::ax::ask(&sb.sock, &req, left.clamp(Duration::from_secs(1), Duration::from_secs(5))) {
                if labelled_icons(&v) > 0 {
                    return true;
                }
            }
        }
        if Instant::now() + Duration::from_millis(500) >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// SpringBoard's home screen icons that have a name in a simax `tree` answer
fn labelled_icons(v: &serde_json::Value) -> usize {
    v["elements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["class"].as_str().is_some_and(|c| c.ends_with("IconView")) && e["label"].as_str().is_some_and(|l| !l.is_empty()))
        .count()
}

/// Of a running phone's processes: is backboardd there?
pub fn has_backboardd(procs: &[Proc]) -> bool {
    procs.iter().any(|p| p.comm == "backboardd")
}

/// Of a running phone's processes: is its backboardd stopped (SIGSTOP: state T)? It is alive, so launchd_sim starts
/// no other, its SpringBoard answers and indigohid still says the input is up, while the screen and every touch are dead
/// (crate::recover restarts it). A debugger's stop (state t) is someone's on purpose: not counted.
pub fn backboardd_stopped(procs: &[Proc]) -> bool {
    procs.iter().filter(|p| p.comm == "backboardd").any(|p| crate::boot::proc::Proc(p.pid).status("State").is_some_and(|s| s.starts_with('T')))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;

    #[test]
    fn probe_reads_the_answer() {
        let t = std::env::temp_dir().join(format!("x86sim-health-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        let sock = t.join("simhid.sock");
        assert!(matches!(probe_socket(&sock, Duration::from_millis(200)), InputState::Down(w) if w.contains("no input socket")));
        // a server that answers like indigohid
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        for answer in ["pong hid=1\n", "pong hid=0\n", ""] {
            let l2 = l.try_clone().unwrap();
            let h = std::thread::spawn(move || {
                let (mut c, _) = l2.accept().unwrap();
                let mut line = String::new();
                std::io::BufReader::new(c.try_clone().unwrap()).read_line(&mut line).unwrap();
                assert_eq!(line, "ping\n");
                c.write_all(answer.as_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(400));
            });
            let st = probe_socket(&sock, Duration::from_millis(300));
            match answer {
                "pong hid=1\n" => assert_eq!(st, InputState::Ready),
                "pong hid=0\n" => assert_eq!(st, InputState::NoHid),
                _ => assert!(matches!(st, InputState::Down(ref w) if w.contains("did not answer")), "{st:?}"),
            }
            h.join().unwrap();
        }
        // A concurrent test can have a copy of the listener between fork and exec.
        // Stop accepting on the socket itself before checking the stale path.
        use std::os::fd::AsRawFd;
        // SAFETY: l owns this listening Unix socket throughout the call.
        assert_eq!(unsafe { libc::shutdown(l.as_raw_fd(), libc::SHUT_RDWR) }, 0);
        drop(l);
        let st = probe_socket(&sock, Duration::from_millis(200));
        assert!(matches!(&st, InputState::Down(w) if w.contains("nothing listens")), "{st:?}");
        // an older indigohid's log
        let log = t.join("x86sim-indigohid.log");
        std::fs::write(&log, "1 indigohid: iPhone (iOS)\n2 SimulatorHID registered (port 0x1)\n3 indigohid: iPhone (iOS)\n").unwrap();
        assert!(!log_says_registered(&log));
        std::fs::write(&log, "1 indigohid: iPhone (iOS)\n2 listening\n3 SimulatorHID registered (port 0xc03)\n").unwrap();
        assert!(log_says_registered(&log));
        std::fs::write(&log, "1 indigohid: iPhone (iOS)\n2 SimulatorHID registered (port 0xc03)\n3 send to SimulatorHID: 0x10000003\n4 no SimulatorHID registered: message dropped\n").unwrap();
        assert!(!log_says_registered(&log));
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn icons_with_names() {
        // SpringBoard before its accessibility bundles: icons without labels are not in the answer at all (simax
        // leaves out elements with nothing to say), the page dots are
        let before = serde_json::json!({"elements": [{"role": "adjustable", "class": "SBIconListPageControl", "value": "page 1 of 2"}]});
        assert_eq!(labelled_icons(&before), 0);
        let after = serde_json::json!({"elements": [{"role": "icon", "class": "SBIconView", "label": "Safari"}, {"role": "icon", "class": "SBFolderIconView", "label": ""}]});
        assert_eq!(labelled_icons(&after), 1);
        assert_eq!(labelled_icons(&serde_json::json!({"error": "busy"})), 0);
    }

    #[test]
    fn input_is_what_the_boot_chose() {
        let t = std::env::temp_dir().join(format!("x86sim-health-hid-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        // X86SIM_HID=apple in x86sim.env without Apple's parts: no input by design, whatever this process's environment says
        let none = crate::applesim::Hid::None("X86SIM_HID=apple: not set up".into());
        std::fs::write(t.join("sim.env"), format!("SIMULATOR_UDID=X\n{}={}\n", crate::applesim::HID_USE, none.record())).unwrap();
        assert_eq!(chosen_hid(&t, "ios", Path::new("/none")), none);
        let own = crate::applesim::Hid::Own("/r/host/simhid/arm64/SimulatorHID.framework".into());
        std::fs::write(t.join("sim.env"), format!("{}={}\n", crate::applesim::HID_USE, own.record())).unwrap();
        assert_eq!(chosen_hid(&t, "ios", Path::new("/none")), own);
        std::fs::remove_dir_all(&t).unwrap();
    }
}
