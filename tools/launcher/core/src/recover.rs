//! Bringing back a booted phone whose backboardd or SpringBoard is stuck, without a reboot (`x86sim recover`, MCP
//! `sim_recover`, and the pool's reset of a hung member).
//!
//! What Apple's simulator does: its launchd_sim restarts a service that exits (KeepAlive; backboardd's exit takes
//! SpringBoard with it). x86Sim runs Apple's own launchd_sim, and it does the same here: a backboardd killed on the
//! host is back with a new SpringBoard within ~20 s, nothing to recover. Neither restarts a service that is alive but
//! stuck (a deadlock, a stopped process): on a Mac that is `xcrun simctl spawn booted launchctl kickstart -k
//! user/foreground/<label>` by hand, or a reboot. That is what this does, through the phone's own launchd (the
//! runtime's launchctl run in the phone, crate::simctl::spawn): launchd ends the stuck process and starts its job again,
//! as it would after a crash, and backboardd's restart brings a new SpringBoard. No host-side signal to a Darling
//! process, but in one case: the phone's launchctl is run by x86Sim's host/openurl, whose single request loop also
//! waits on SpringBoard (jetsam's frontmost request), so with SpringBoard stuck it runs nothing. Then the stuck process
//! is ended by its pid instead, as kickstart -k would have launchd do, and launchd_sim starts it again (`end_stuck`,
//! docs/WORKAROUNDS.md; faithful once openurl serves spawn on a loop of its own).
//!
//! What is stuck comes from the checks phones_list and the pool already make (crate::instance's summary: `hung`,
//! `hung_reason`, `backboardd`, `input`): backboardd gone past the home screen, stopped, or its SimulatorHID no longer
//! registered: backboardd; else SpringBoard not answering on its main thread (crate::liveness): the shell. The call
//! returns once a shell answers again and the input is up. While it runs, a marker in the phone's state dir makes
//! other commands on the phone wait for it (`wait_done`) rather than fail on the restarting services.
use crate::boot::proc::ProcId;
use crate::instance::Instance;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A service of the phone recovery restarts
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    /// backboardd: the display, input and the HID system (its restart restarts the shell too)
    Backboardd,
    /// the platform's shell: SpringBoard (iOS, iPadOS), PineBoard (tvOS), Carousel (watchOS), SurfBoard (visionOS)
    Shell,
}

impl Service {
    pub fn parse(s: &str) -> Option<Service> {
        match s.to_ascii_lowercase().as_str() {
            "backboardd" => Some(Service::Backboardd),
            "springboard" | "shell" | "pineboard" | "carousel" | "surfboard" => Some(Service::Shell),
            _ => None,
        }
    }

    /// Its launchd job label on `platform` (crate::boot::jobs' lists)
    pub fn label(self, platform: &str) -> &'static str {
        match (self, platform) {
            (Service::Backboardd, _) => "com.apple.backboardd",
            (Service::Shell, "tvos") => "com.apple.Pineboard",
            (Service::Shell, "watchos") => "com.apple.Carousel",
            (Service::Shell, "xros") => "com.apple.SurfBoard",
            (Service::Shell, "homeos") => "com.apple.BreadBoard",
            // (a Mac's Dock: WindowServer would end the user's session)
            (Service::Shell, "macos") => "com.apple.Dock.agent",
            (Service::Shell, _) => "com.apple.SpringBoard",
        }
    }
}

/// What `recover` did
#[derive(Debug, Clone, Serialize)]
pub struct Recovered {
    pub phone: String,
    /// the job restarted (None: nothing was stuck)
    pub restarted: Option<String>,
    /// why (the check that found it stuck, or that it was asked for)
    pub why: String,
    /// the restarted job's pid in the phone (launchctl kickstart -p)
    pub pid: Option<u32>,
    /// how it was ended for launchd to start again: "launchctl" (kickstart -k in the phone), "kill" (a retail device,
    /// which has no launchctl: SIGKILL in the device), "pid" (its launchctl did not answer: the stand-in, `end_stuck`);
    /// None when nothing was restarted
    pub via: Option<String>,
    /// from the restart until a shell answered and the input was up
    pub back_in_ms: u64,
}

/// What is stuck on a running phone at its home screen, and why; None when it answers. `s`: its summary with the
/// SpringBoard probe (crate::instance::readiness(.., true)).
pub fn stuck(s: &crate::instance::Summary) -> Option<(Service, String)> {
    if s.backboardd == Some(false) || s.hung_reason.contains("backboardd") || s.input.as_deref().is_some_and(|i| i.starts_with("socket up") || i.starts_with("down")) {
        let why = if s.hung_reason.is_empty() { format!("input {}", s.input.clone().unwrap_or_default()) } else { s.hung_reason.clone() };
        return Some((Service::Backboardd, why));
    }
    if s.hung || s.responsive == Some(false) {
        return Some((Service::Shell, if s.hung_reason.is_empty() { "SpringBoard does not answer".into() } else { s.hung_reason.clone() }));
    }
    None
}

/// The marker of a recovery in progress in a phone's state dir `st`: `<st>/recovering` = "pid start deadline"
fn marker(st: &Path) -> PathBuf {
    st.join("recovering")
}

/// The recovery in progress on the phone whose state dir is `st`, if any: its process and when it gives up (unix
/// seconds)
fn in_progress(st: &Path) -> Option<(ProcId, f64)> {
    let t = std::fs::read_to_string(marker(st)).ok()?;
    let mut w = t.split_whitespace();
    let (pid, start, until) = (w.next()?.parse().ok()?, w.next()?.parse().ok()?, w.next()?.parse::<f64>().ok()?);
    let p = ProcId { pid, start };
    (p.alive() && crate::now() < until).then_some((p, until))
}

/// Waits while another process recovers the phone (`recover`), up to the time it gives itself; true if it waited.
/// Commands that act on the phone call it first: they run once its services are back rather than fail meanwhile.
pub fn wait_done(inst: &Instance) -> bool {
    wait_done_in(&inst.state_dir, &inst.name)
}

fn wait_done_in(st: &Path, name: &str) -> bool {
    let mut waited = false;
    while let Some((p, until)) = in_progress(st).filter(|(p, _)| p.pid != std::process::id()) {
        if !waited {
            tracing::info!(device = %name, "waiting for its recovery (pid {}) to bring it back", p.pid);
        }
        waited = true;
        crate::boot::proc::wait_any(&[p], Duration::from_secs_f64((until - crate::now()).clamp(0.1, 1.0)));
    }
    waited
}

/// Restarts the stuck service of a running phone (`want`, else what `stuck` finds) through the phone's launchd
/// (`launchctl kickstart -k`), then waits up to `wait` for a shell to answer and the input to be up. A phone that
/// answers and was asked for nothing is left alone.
pub fn recover(inst: &Instance, want: Option<Service>, wait: Duration) -> Result<Recovered> {
    if let Some(off) = crate::ax::device_off(inst) {
        bail!("{off}");
    }
    let s = crate::instance::readiness(vec![inst.clone()], true).pop().context("no status")?;
    anyhow::ensure!(s.home, "{} has not reached its home screen yet: nothing to recover (x86sim wait home; a stalled boot is restarted by its boot watch)", inst.name);
    let found = stuck(&s);
    let (service, why) = match (want, found) {
        (Some(w), Some((f, why))) if w == f => (w, why),
        (Some(w), _) => (w, "asked for".to_string()),
        (None, Some(f)) => f,
        (None, None) => return Ok(Recovered { phone: inst.name.clone(), restarted: None, why: "it answers: nothing is stuck".into(), pid: None, via: None, back_in_ms: 0 }),
    };
    if wait_done(inst) {
        // another recovery just brought it back: looked at again
        return recover(inst, want, wait);
    }
    let label = service.label(&inst.platform);
    // its marker: other commands on the phone wait for it (wait_done); a dead process's or a stale one is ignored
    let deadline = crate::now() + wait.as_secs_f64() + 70.0;
    let me = ProcId::of(std::process::id()).context("own process")?;
    let m = marker(&inst.state_dir);
    std::fs::write(&m, format!("{} {} {deadline}\n", me.pid, me.start)).with_context(|| m.display().to_string())?;
    let r = restart_job(inst, service, label, wait);
    let _ = std::fs::remove_file(&m);
    let (pid, kicked, back) = r?;
    let via = match (kicked, inst.retail.is_some()) {
        (true, true) => "kill",
        (true, false) => "launchctl",
        _ => "pid",
    };
    tracing::info!(device = %inst.name, "{label} restarted by its launchd ({why}; {}); back in {:.1} s", ended_how(via), back.as_secs_f64());
    Ok(Recovered { phone: inst.name.clone(), restarted: Some(label.into()), why, pid, via: Some(via.into()), back_in_ms: back.as_millis() as u64 })
}

/// What `Recovered::via` says, in words
pub fn ended_how(via: &str) -> &'static str {
    match via {
        "launchctl" => "launchctl kickstart -k",
        "kill" => "ended by a SIGKILL in the device (it has no launchctl)",
        _ => "ended by its pid: its launchctl did not answer",
    }
}

/// The job restarted (kicked: with the phone's launchctl, else by the stand-in), then the wait for a shell that
/// answers and the input: (its new pid, kicked, how long the wait took)
fn restart_job(inst: &Instance, service: Service, label: &str, wait: Duration) -> Result<(Option<u32>, bool, Duration)> {
    // the shell on screen now (answering or not): the one that answers afterwards must be another
    let old = crate::liveness::shell_on_screen(inst);
    let dev = crate::simctl::Dev::new(&inst.dir);
    // The phone's launchctl is run by host/openurl, whose one request loop also asks SpringBoard (jetsam's frontmost
    // request): with SpringBoard stuck that loop waits on it and takes no other request. Seen by a request that needs
    // nothing of anyone (kill of pid 0, answered at once with an error); the stand-in then (`end_stuck`)
    let kicked = crate::simctl::request(&dev, "kill", serde_json::json!({"pid": 0}), 5).is_ok();
    let pid = if kicked && inst.retail.is_some() {
        kill_in_device(inst, &dev, service)?;
        None
    } else if kicked {
        kickstart(inst, &dev, label)?
    } else {
        end_stuck(inst, service)?;
        None
    };
    let t0 = Instant::now();
    crate::liveness::wait_new_shell(inst, old, wait).with_context(|| format!("{}: {label} was restarted but no SpringBoard answered within {} s (restart the phone: x86sim restart {})", inst.name, wait.as_secs(), inst.name))?;
    let left = wait.saturating_sub(t0.elapsed()).max(Duration::from_secs(10));
    let input = crate::health::wait_input(inst, left);
    anyhow::ensure!(input.ready() || matches!(input, crate::health::InputState::None(_)), "{}: {label} was restarted, its input is still {} (restart the phone: x86sim restart {})", inst.name, input.describe(), inst.name);
    Ok((pid, kicked, t0.elapsed()))
}

/// The process names of a service's job (what /proc says of them)
fn comms(service: Service, platform: &str) -> &'static [&'static str] {
    match (service, platform) {
        (Service::Backboardd, _) => &["backboardd"],
        (Service::Shell, "tvos") => &["PineBoard"],
        (Service::Shell, "watchos") => &["Carousel"],
        (Service::Shell, "xros") => &["SurfBoard"],
        (Service::Shell, "homeos") => &["BreadBoard"],
        (Service::Shell, "macos") => &["Dock"],
        (Service::Shell, _) => &["SpringBoard"],
    }
}

/// Stand-in (docs/WORKAROUNDS.md) for `launchctl kickstart -k` when the phone's launchctl cannot be run (host/openurl
/// waiting on the stuck SpringBoard): the stuck process, found by name among the processes of this phone's own scope,
/// is ended with SIGKILL by its pid, which is what kickstart -k has launchd do; the phone's launchd_sim then starts its
/// job again (KeepAlive), as after any crash. Faithful once host/openurl serves spawn off the loop that asks SpringBoard.
fn end_stuck(inst: &Instance, service: Service) -> Result<()> {
    let st = crate::instance::Monitor::lifecycle(std::slice::from_ref(inst)).into_iter().next().map(|s| s.state_dir).unwrap_or_else(|| inst.state_dir.clone());
    let unit = crate::oom::unit(&st).with_context(|| format!("{}: its launchctl does not answer and it runs without a scope of its own: restart it (x86sim restart {})", inst.name, inst.name))?;
    let pids = crate::oom::cgroup_pids(&crate::oom::cgroup_dir(&unit)).unwrap_or_default();
    let names = comms(service, &inst.platform);
    let hit: Vec<u32> = pids.into_iter().filter(|&p| names.contains(&crate::boot::proc::Proc(p).comm().as_str())).collect();
    anyhow::ensure!(!hit.is_empty(), "{}: its launchctl does not answer and no {} runs in it: restart it (x86sim restart {})", inst.name, names.join("/"), inst.name);
    for p in hit {
        tracing::info!(device = %inst.name, "its launchctl does not answer (openurl waits on SpringBoard): ending {} (pid {p}) for its launchd to start again", names.join("/"));
        crate::boot::proc::kill(p, libc::SIGKILL);
    }
    Ok(())
}

/// A retail device's firmware has no launchctl: the SIGKILL `kickstart -k` has launchd send is sent in the device
/// (host/openurl's kill), and its launchd starts the job again (KeepAlive), as after any crash
fn kill_in_device(inst: &Instance, dev: &crate::simctl::Dev, service: Service) -> Result<()> {
    let names = comms(service, &inst.platform);
    let procs = crate::procs::list(inst, None, None)?;
    let p = procs.iter().find(|p| names.contains(&p.name.as_str())).with_context(|| format!("{}: no {} runs in it", inst.name, names.join("/")))?;
    crate::simctl::check(crate::simctl::request(dev, "kill", serde_json::json!({"pid": p.pid, "signal": 9}), 10)?, "kill")?;
    Ok(())
}

/// `launchctl kickstart -k -p user/foreground/<label>` in the phone: the new pid
fn kickstart(inst: &Instance, dev: &crate::simctl::Dev, label: &str) -> Result<Option<u32>> {
    let mut out = Vec::new();
    let mut err = String::new();
    let args: Vec<String> = ["kickstart", "-k", "-p", &format!("user/foreground/{label}")].map(String::from).into();
    let st = crate::simctl::spawn(dev, "launchctl", &args, &serde_json::Map::new(), 60.0, &mut |b| out.extend_from_slice(b), &mut |e| err += e)
        .with_context(|| format!("{}: the phone's launchctl could not be run (restart the phone: x86sim restart {})", inst.name, inst.name))?;
    let text = String::from_utf8_lossy(&out);
    let said = || text.lines().chain(err.lines()).filter(|l| !l.starts_with("arm64host:") && !l.trim().is_empty()).collect::<Vec<_>>().join(" / ");
    anyhow::ensure!(st == Some(0), "{}: launchctl kickstart {label} failed ({}): {} (restart the phone: x86sim restart {})", inst.name, st.map_or("no answer within 60 s".into(), |c| format!("exit {c}")), said(), inst.name);
    Ok(text.lines().find_map(|l| l.trim().parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::Summary;

    fn running() -> Summary {
        Summary { state: "running".into(), home: true, responsive: Some(true), backboardd: Some(true), input: Some("ready".into()), ..Default::default() }
    }

    #[test]
    fn what_is_stuck() {
        assert_eq!(stuck(&running()), None);
        let s = Summary { backboardd: Some(false), hung: true, hung_reason: "backboardd is not running (the screen and input are dead)".into(), ..running() };
        assert_eq!(stuck(&s).map(|x| x.0), Some(Service::Backboardd));
        let s = Summary { hung: true, hung_reason: "backboardd is stopped (SIGSTOP): the screen and input are dead".into(), ..running() };
        assert_eq!(stuck(&s).map(|x| x.0), Some(Service::Backboardd));
        let s = Summary { input: Some("socket up, Apple's SimulatorHID not registered (touches are dropped)".into()), ..running() };
        assert_eq!(stuck(&s).map(|x| x.0), Some(Service::Backboardd));
        let s = Summary { hung: true, responsive: Some(false), hung_reason: "no answer in 2.5 s".into(), ..running() };
        assert_eq!(stuck(&s), Some((Service::Shell, "no answer in 2.5 s".into())));
        // a phone with no input by design is not stuck for it
        assert_eq!(stuck(&Summary { input: Some("none: X86SIM_HID=0".into()), ..running() }), None);
    }

    #[test]
    fn labels_and_names() {
        assert_eq!(Service::Shell.label("ios"), "com.apple.SpringBoard");
        assert_eq!(Service::Shell.label("tvos"), "com.apple.Pineboard");
        assert_eq!(Service::Shell.label("watchos"), "com.apple.Carousel");
        assert_eq!(Service::Backboardd.label("watchos"), "com.apple.backboardd");
        assert_eq!(comms(Service::Shell, "homeos"), ["BreadBoard"]);
        assert_eq!(comms(Service::Shell, "macos"), ["Dock"]);
        assert_eq!(Service::parse("SpringBoard"), Some(Service::Shell));
        assert_eq!(Service::parse("backboardd"), Some(Service::Backboardd));
        assert_eq!(Service::parse("launchd"), None);
    }

    #[test]
    fn a_stale_marker_is_no_recovery() {
        let d = std::env::temp_dir().join(format!("x86sim-recover-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(in_progress(&d).is_none());
        // a process that is gone, and one whose time is up
        std::fs::write(marker(&d), format!("{} 1 {}\n", u32::MAX - 1, crate::now() + 60.0)).unwrap();
        assert!(in_progress(&d).is_none());
        let me = ProcId::of(std::process::id()).unwrap();
        std::fs::write(marker(&d), format!("{} {} {}\n", me.pid, me.start, crate::now() - 1.0)).unwrap();
        assert!(in_progress(&d).is_none());
        std::fs::write(marker(&d), format!("{} {} {}\n", me.pid, me.start, crate::now() + 60.0)).unwrap();
        assert!(in_progress(&d).is_some());
        // its own recovery: not waited for
        assert!(!wait_done_in(&d, "x"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
