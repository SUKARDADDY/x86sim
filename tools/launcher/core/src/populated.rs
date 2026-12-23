//! Whether a device's screen is filled in, not only still (`x86sim screenshot --populated`, MCP screenshot's
//! `populated`). A screen of placeholders is perfectly still: after a boot the Home Screen's icons and widgets, and
//! after an app's first open its row icons, are drawn seconds to minutes later by other processes. So a screen counts
//! as filled in once the device reached its home screen, nothing moved for [`QUIET`] (ring::Sample: a caret, the clock
//! or a spinner are no movement) and what draws content ([`draws_content`]) was idle as long: no CPU time, and not
//! waiting for the disk either (on a host that swaps, for longer than QUIET at a time). The device's CPU as a whole
//! says nothing: after a boot its daemons (Spotlight, Siri's assets, mail) work on for minutes behind a finished screen.
//! So can the content's own makers, on widgets and posters that are not on this screen: then it counts once
//! nothing moved for [`UNCHANGED`].
use crate::instance::Instance;
use crate::ring::{Ring, Sample};
use anyhow::{bail, Result};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// The longest wait unless the caller says
pub const MAX: Duration = Duration::from_secs(180);
/// One maker of content waits on another (iconservicesagent on the Metal compiler: a second without CPU time)
const QUIET: Duration = Duration::from_secs(3);
/// Longer than any pause between two icons or widgets coming in (first boots on a host at load 50: 6 s on a retail
/// iPhone, 13 s on a simulator)
const UNCHANGED: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(500);
/// Percent of a core over [`QUIET`]: SpringBoard's and an app's idle work stays under it
const BUSY_PCT: f64 = 5.0;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Busy {
    pub name: String,
    pub cpu_pct: f64,
}

/// How a wait ended
#[derive(Debug, Clone, Serialize, Default)]
pub struct Populated {
    /// false: the time ran out first; the fields below say on what
    pub populated: bool,
    pub waited_ms: u64,
    /// this boot reached its home screen
    pub home: bool,
    /// nothing moved for the last seconds (a video, a game or an endless animation never is still)
    pub still: bool,
    /// what still drew content, busiest first; with `populated`: nothing that came onto the screen for UNCHANGED
    pub busy: Vec<Busy>,
}

impl Populated {
    pub fn text(&self) -> String {
        let secs = self.waited_ms as f64 / 1000.0;
        let at = |b: &Busy| if b.cpu_pct < BUSY_PCT { "waiting for the disk".to_string() } else { format!("{:.0}% CPU", b.cpu_pct) };
        let busy = self.busy.iter().map(|b| format!("{} ({})", b.name, at(b))).collect::<Vec<_>>().join(", ");
        if self.populated {
            let behind = if busy.is_empty() { String::new() } else { format!(" (unchanged for {} s; still busy behind it: {busy})", UNCHANGED.as_secs()) };
            return format!("filled in after {secs:.1} s{behind}");
        }
        let mut why = vec![];
        if !self.home {
            why.push("the home screen was not reached yet".to_string());
        }
        if !self.still {
            why.push("the screen was still moving".to_string());
        }
        if !busy.is_empty() {
            why.push(format!("still busy: {busy}"));
        }
        format!("not known to be filled in after {secs:.1} s: {}", why.join("; "))
    }
}

/// Icons, widgets and shaders: daemons whose work ends up on the screen
const MAKERS: &[&str] = &["iconservicesagent", "chronod", "MTLCompilerService", "SpringBoard", "PosterBoard"];

/// Whether a program (its path; only a name, cut to 15 characters, where a retail device's jetsam is off) draws what
/// the screen shows: MAKERS, apps and the system's shells (one in the background is suspended, so idle), widget and
/// poster extensions. Not other extensions: Settings starts ~40 App Intents ones, one by one, behind its finished list.
fn draws_content(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    if MAKERS.iter().any(|m| *m == name || (name.len() == 15 && m.starts_with(name))) {
        return true;
    }
    if path.contains(".appex/") {
        return ["Widget", "Poster"].iter().any(|k| name.contains(k));
    }
    path.contains(".app/") && ["/Applications/", "/Bundle/Application/", "/CoreServices/"].iter().any(|r| path.contains(r))
}

/// By (pid, start time): CPU ticks, and whether it waited for the disk (state D)
type Ticks = HashMap<(u32, u64), (u64, bool)>;

/// The device's CPU use over the last [`QUIET`]
#[derive(Default)]
struct Window(VecDeque<(Instant, Ticks)>);

impl Window {
    fn push(&mut self, at: Instant, t: Ticks) {
        self.0.push_back((at, t));
        // the oldest sample kept is the last one at least QUIET old
        while self.0.get(1).is_some_and(|s| at - s.0 >= QUIET) {
            self.0.pop_front();
        }
    }

    /// The pids over [`BUSY_PCT`] or seen waiting for the disk, busiest first; None before QUIET has passed. A process
    /// that started meanwhile counts with all it used.
    fn busy(&self, hz: f64) -> Option<Vec<(u32, f64)>> {
        let ((t0, old), (t1, new)) = (self.0.front()?, self.0.back()?);
        let secs = (*t1 - *t0).as_secs_f64();
        if secs < QUIET.as_secs_f64() {
            return None;
        }
        let pct = |k: &(u32, u64), n: u64| n.saturating_sub(old.get(k).map_or(0, |o| o.0)) as f64 / hz / secs * 100.0;
        let waited = |k: &(u32, u64)| self.0.iter().any(|s| s.1.get(k).is_some_and(|t| t.1));
        let mut v: Vec<_> = new.iter().map(|(k, n)| (k, pct(k, n.0))).filter(|(k, p)| *p >= BUSY_PCT || waited(k)).map(|(k, p)| (k.0, p)).collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        Some(v)
    }
}

/// Waits until the screen is filled in, at most `max`
pub fn wait(inst: &Instance, max: Duration) -> Result<Populated> {
    let (t0, hz) = (Instant::now(), crate::boot::proc::hz());
    let mut ring = Ring::new(&crate::ax::screen_ring(inst));
    let (mut anchor, mut moved_at, mut cpu): (Option<Sample>, _, _) = (None, t0, Window::default());
    loop {
        let procs = crate::appstate::scan();
        let pids = crate::appstate::phone_pids(inst, &procs);
        let boot = pids.first().and_then(|l| Some((*l, procs.get(l)?)));
        // `x86sim start` returns before its boot runs, and a simulator's boot runs for seconds before its launchd
        if boot.is_none() && t0.elapsed() >= QUIET && !crate::boot::booting(&inst.dir) {
            bail!("{} is not running", inst.name);
        }
        let now = Instant::now();
        cpu.push(now, pids.iter().filter_map(|p| procs.get(p).map(|r| ((*p, r.start), (r.ticks, r.state == 'D')))).collect());
        let s = ring.sample();
        if !matches!((&anchor, &s), (Some(a), Some(b)) if a.change(b) <= Sample::SHARE) {
            (anchor, moved_at) = (s, now);
        }
        let (busy, unmoved) = (cpu.busy(hz), now - moved_at);
        let mut r = Populated {
            populated: false,
            waited_ms: t0.elapsed().as_millis() as u64,
            home: boot.is_some_and(|(l, r)| crate::instance::reached_home(inst, l, crate::boot::proc::boot_time() + r.start as f64 / hz)),
            still: unmoved >= QUIET,
            busy: vec![],
        };
        let known = busy.is_some();
        for (pid, cpu_pct) in busy.unwrap_or_default() {
            let path = crate::procs::program(inst, pid);
            if draws_content(&path) {
                r.busy.push(Busy { name: path.rsplit('/').next().unwrap_or(&path).to_string(), cpu_pct: cpu_pct.round() });
            }
        }
        r.populated = known && r.home && r.still && (r.busy.is_empty() || unmoved >= UNCHANGED);
        let left = max.saturating_sub(t0.elapsed());
        if r.populated || left.is_zero() {
            return Ok(r);
        }
        crate::cancel::sleep(TICK.min(left))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_draws_content() {
        for p in [
            "/System/Library/PrivateFrameworks/IconServices.framework/Support/iconservicesagent",
            "iconservicesage",
            "/System/Library/CoreServices/SpringBoard.app/SpringBoard",
            "/Applications/Preferences.app/Preferences",
            "/private/var/containers/Bundle/Application/2F/App.app/App",
            "/Applications/Weather.app/PlugIns/WeatherWidget.appex/WeatherWidget",
        ] {
            assert!(draws_content(p), "{p}");
        }
        // busy for minutes behind a finished screen (measured after boots and after Settings' first open)
        for p in [
            "/usr/libexec/lsd",
            "STExtractionSer",
            "/System/Library/PrivateFrameworks/IDS.framework/identityservicesd.app/identityservicesd",
            "/System/Library/ExtensionKit/Extensions/CameraSettingsAppIntentsExtension.appex/CameraSettingsAppIntentsExtension",
        ] {
            assert!(!draws_content(p), "{p}");
        }
    }

    #[test]
    fn busy_over_the_quiet_time_only() {
        let (t0, mut w) = (Instant::now(), Window::default());
        let mut push = |ms: u64, t: &[(u32, u64, u64)], disk: bool| {
            w.push(t0 + Duration::from_millis(ms), t.iter().map(|&(p, start, n)| ((p, start), (n, disk))).collect());
            w.busy(100.0)
        };
        let mut at = |ms: u64, t: &[(u32, u64, u64)]| push(ms, t, false);
        assert_eq!(at(0, &[(7, 1, 1000)]), None);
        assert_eq!(at(1500, &[(7, 1, 1150)]), None, "no verdict before QUIET has passed");
        assert_eq!(at(3000, &[(7, 1, 1150)]), Some(vec![(7, 50.0)]), "idle now, but it worked within QUIET");
        assert_eq!(at(4500, &[(7, 1, 1150)]), Some(vec![]));
        // started meanwhile: all it used counts; a reused pid is another process
        assert_eq!(at(6000, &[(7, 9, 30), (8, 5, 60)]), Some(vec![(8, 20.0), (7, 10.0)]));
        // waiting for the disk is no idleness, until QUIET after it
        assert_eq!(push(9000, &[(7, 9, 30)], true), Some(vec![(7, 0.0)]));
        assert_eq!(push(11000, &[(7, 9, 30)], false), Some(vec![(7, 0.0)]));
        assert_eq!(push(14000, &[(7, 9, 30)], false), Some(vec![]));
    }
}
