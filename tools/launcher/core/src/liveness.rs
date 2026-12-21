//! Is the phone's shell (SpringBoard; PineBoard, Carousel, SurfBoard on the other platforms) still answering?
//!
//! A phone whose SpringBoard main thread is stuck keeps every process, so the monitor (processes + a home frame once
//! seen) went on calling it "running" while taps, launches and snapshots timed out. The check asks the shell's simax
//! reader (host/simax) for `info`, which runs on the shell's main queue: a healthy shell answers in milliseconds, a
//! stuck one answers "busy" (simax's listener thread is alive, the main thread is not) or nothing.
//!
//! One slow answer is no hang: a boot or a heavy app keeps every core busy for seconds, and simax serves one client
//! at a time (a snapshot in progress queues the probe). The phone is called hung only after `MISSES` probes in a row
//! failed over at least `HUNG_AFTER`, and only once the shell has answered at least once this boot (a phone whose
//! shell never loads simax, X86SIM_AX_OFF, stays "unknown", never hung). The state (misses, the shell's socket) is kept
//! per boot in `<state dir>/shell-liveness.json`, so the MCP server, the CLI and the pool share one count; probes are
//! at most every `PROBE_EVERY` per phone, whoever asks.
use crate::ax;
use crate::instance::Instance;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one probe waits for the answer
const PROBE_TIMEOUT: Duration = Duration::from_millis(2500);
/// No new probe within this many seconds of the last one: its result stands
const PROBE_EVERY: f64 = 3.0;
/// Failed probes in a row (and the time they span) before the phone counts as hung
const MISSES: u32 = 3;
const HUNG_AFTER: f64 = 10.0;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// the boot these counts are of (launchd_sim's start, unix seconds)
    boot: f64,
    /// the shell answered at least once this boot
    seen: bool,
    /// its reader's socket (kept: Carousel drops its .fg marker while an app is in front, and still answers)
    sock: Option<PathBuf>,
    misses: u32,
    first_miss: f64,
    last_probe: f64,
    /// what the last failed probe saw
    why: String,
    /// the shell's word in its last answer: the device is locked (SpringBoard's Lock Screen is up)
    locked: Option<bool>,
}

/// The shell's liveness, as phones_list / pool status show it
#[derive(Debug, Clone, Serialize)]
pub struct Liveness {
    /// None: not known (not at home yet, or the shell never answered this boot); Some(false): it does not answer now
    pub responsive: Option<bool>,
    /// failed probes in a row over at least HUNG_AFTER s: the shell is stuck (restart the phone)
    pub hung: bool,
    /// the last failed probe's reason
    pub why: String,
    /// SpringBoard's last answer said the device is locked (None: not known, or not an iPhone / iPad shell)
    pub locked: Option<bool>,
}

fn path(inst: &Instance) -> PathBuf {
    inst.state_dir.join("shell-liveness.json")
}


fn load(p: &Path) -> State {
    std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(p: &Path, st: &State) {
    let tmp = p.with_extension(format!("json.{}", std::process::id()));
    if std::fs::write(&tmp, serde_json::to_vec(st).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, p);
    }
}

/// The shell's reader sockets on screen (by their .fg marker), the remembered one first
fn shell_socks(inst: &Instance, known: Option<&PathBuf>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = known.filter(|k| k.exists()).cloned().into_iter().collect();
    for e in ax::endpoints(inst) {
        if e.fg && ax::SHELLS.contains(&ax::fg_bundle(&e.sock).as_str()) && !v.contains(&e.sock) {
            v.push(e.sock);
        }
    }
    v
}

/// One probe: Ok((socket, locked)) when the shell answered, Err(why) when not, None when there is no shell socket to ask
fn probe(inst: &Instance, known: Option<&PathBuf>) -> Option<Result<(PathBuf, Option<bool>), String>> {
    let socks = shell_socks(inst, known);
    if socks.is_empty() {
        return None;
    }
    let mut why = String::new();
    for s in socks {
        match ax::ask(&s, &json!({"op": "info"}), PROBE_TIMEOUT) {
            Ok(Some(v)) if v.get("error").is_none() => return Some(Ok((s, v["locked"].as_bool()))),
            Ok(Some(v)) => why = v["error"].as_str().unwrap_or("error").to_string(),
            // the process is gone (its socket was removed)
            Ok(None) => why = "its process is gone".into(),
            Err(e) => why = format!("no answer in {:.1} s ({e:#})", PROBE_TIMEOUT.as_secs_f64()),
        }
    }
    Some(Err(why))
}

/// Counts one probe's result into the state (at time `t`)
fn record(st: &mut State, r: Option<Result<(PathBuf, Option<bool>), String>>, t: f64) {
    st.last_probe = t;
    match r {
        Some(Ok((s, locked))) => {
            st.seen = true;
            st.sock = Some(s);
            st.locked = locked;
            st.misses = 0;
            st.why.clear();
        }
        // nothing answered: unknown until the shell answered once this boot; after that a miss (a silent shell, or
        // no shell socket at all: SpringBoard crashed and is not back)
        _ if !st.seen => {}
        other => {
            if st.misses == 0 {
                st.first_miss = t;
            }
            st.misses += 1;
            st.why = match other {
                Some(Err(w)) => w,
                _ => "no SpringBoard process answers".into(),
            };
        }
    }
}

fn verdict(st: &State, t: f64) -> Liveness {
    let hung = st.seen && st.misses >= MISSES && t - st.first_miss >= HUNG_AFTER;
    Liveness { responsive: if st.seen { Some(st.misses == 0) } else { None }, hung, why: st.why.clone(), locked: if st.misses == 0 { st.locked } else { None } }
}

/// The liveness of a running phone at its home screen (`boot`: its launchd_sim start). Probes when the last probe is
/// older than PROBE_EVERY, else answers from the shared state.
pub fn check(inst: &Instance, boot: f64) -> Liveness {
    let p = path(inst);
    let of_boot = |st: State| if (st.boot - boot).abs() > 1.0 { State { boot, ..Default::default() } } else { st };
    let mut st = of_boot(load(&p));
    let t = crate::now();
    if t - st.last_probe >= PROBE_EVERY {
        // claimed first: callers in parallel (the pool's take loop, phones_list) don't all wait on a stuck shell
        st.last_probe = t;
        save(&p, &st);
        let r = probe(inst, st.sock.as_ref());
        // counted into the state as it is now (another caller may have counted meanwhile)
        st = of_boot(load(&p));
        record(&mut st, r, t);
        save(&p, &st);
    }
    verdict(&st, crate::now())
}

/// The pid (inside the phone) of a shell on screen that answers on its main queue, other than `not`
fn answering_shell(inst: &Instance, not: Option<u32>) -> Option<u32> {
    let shells = ax::endpoints(inst).into_iter().filter(|e| e.fg && ax::SHELLS.contains(&ax::fg_bundle(&e.sock).as_str()));
    shells.map(|e| e.sock).filter(|s| Some(ax::pid_of_sock(s)) != not).find(|s| matches!(ax::ask(s, &json!({"op": "info"}), PROBE_TIMEOUT), Ok(Some(v)) if v.get("error").is_none())).map(|s| ax::pid_of_sock(&s))
}

/// The shell on screen (its pid inside the phone), whether it answers or not
pub fn shell_on_screen(inst: &Instance) -> Option<u32> {
    ax::endpoints(inst).into_iter().find(|e| e.fg && ax::SHELLS.contains(&ax::fg_bundle(&e.sock).as_str())).map(|e| ax::pid_of_sock(&e.sock))
}

/// The shell answering now (its pid inside the phone), None when none does
pub fn shell_pid(inst: &Instance) -> Option<u32> {
    answering_shell(inst, None)
}

/// Waits until a shell other than `old` is on screen and answers on its main queue (it took over from `old`, a
/// SpringBoard that restarted or crashed: launches go to it); its pid
pub fn wait_new_shell(inst: &Instance, old: Option<u32>, timeout: Duration) -> anyhow::Result<u32> {
    let end = std::time::Instant::now() + timeout;
    loop {
        if let Some(p) = answering_shell(inst, old) {
            return Ok(p);
        }
        anyhow::ensure!(std::time::Instant::now() < end, "no new SpringBoard answered within {} s", timeout.as_secs());
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Does an error read as a phone that did not answer in time (a snapshot, tap, launch or wait that timed out)?
fn reads_as_timeout(err: &str) -> bool {
    let l = err.to_lowercase();
    ["no answer", "timed out", "timeout", "did not answer", "not answering", "busy"].iter().any(|w| l.contains(w))
}

/// What to say after a tool's error on a phone whose SpringBoard is not answering (it is unresponsive, and how to
/// restart it): any error once the phone counts as hung (a stuck shell's elements are left out, so a tap there fails
/// with "nothing matches", not a timeout), an error that reads as a timeout while the shell misses its probes.
/// `phone`: the name or id the call named; else the one phone that is not off. None when the shell answers.
pub fn unresponsive_hint(phone: Option<&str>, err: &str) -> Option<String> {
    let s = match phone {
        Some(k) => {
            let inst = crate::instance::find(k)?;
            crate::instance::readiness(vec![inst], true).pop()?
        }
        None => {
            let mut up: Vec<_> = crate::instance::summaries(0).into_iter().filter(|s| s.state != "off").collect();
            if up.len() != 1 {
                return None;
            }
            up.pop()?
        }
    };
    if !s.hung && !(s.responsive == Some(false) && reads_as_timeout(err)) {
        return None;
    }
    let why = if s.hung_reason.is_empty() { String::new() } else { format!(" ({})", s.hung_reason) };
    Some(format!(
        "{} is unresponsive: its SpringBoard does not answer{why}{}. Recover it: MCP sim_recover phone={} restarts the stuck service through the phone's launchd (x86sim recover); if that fails, sim_restart (or Restart in the launcher)",
        s.name,
        if s.hung { "" } else { " right now (it may still be busy)" },
        s.name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn miss() -> Option<Result<(PathBuf, Option<bool>), String>> {
        Some(Err("busy".into()))
    }

    #[test]
    fn unknown_until_the_shell_answered_once() {
        let mut st = State::default();
        for i in 0..10 {
            record(&mut st, if i % 2 == 0 { None } else { miss() }, i as f64 * 3.0);
        }
        let v = verdict(&st, 30.0);
        assert_eq!(v.responsive, None);
        assert!(!v.hung);
    }

    #[test]
    fn hung_after_several_misses_over_time() {
        let mut st = State::default();
        record(&mut st, Some(Ok((PathBuf::from("/s"), Some(true)))), 0.0);
        assert_eq!(verdict(&st, 0.0).responsive, Some(true));
        // SpringBoard's word on the lock, while it answers
        assert_eq!(verdict(&st, 0.0).locked, Some(true));
        // three quick misses: not responsive, not hung yet (a busy boot or a long snapshot)
        for t in [3.0, 6.0, 9.0] {
            record(&mut st, miss(), t);
        }
        let v = verdict(&st, 9.0);
        assert_eq!(v.responsive, Some(false));
        assert!(!v.hung);
        assert_eq!(v.locked, None);
        record(&mut st, None, 13.0);
        let v = verdict(&st, 13.0);
        assert!(v.hung, "{v:?}");
        assert_eq!(v.why, "no SpringBoard process answers");
        // one answer clears it
        record(&mut st, Some(Ok((PathBuf::from("/s2"), None))), 16.0);
        let v = verdict(&st, 16.0);
        assert!(!v.hung);
        assert_eq!(v.responsive, Some(true));
        assert_eq!(st.sock, Some(PathBuf::from("/s2")));
    }

    #[test]
    fn timeouts_are_told_apart() {
        assert!(reads_as_timeout("snapshot: SpringBoard (pid 88: no answer in 8.0 s)"));
        assert!(reads_as_timeout("launch com.x: timed out"));
        assert!(!reads_as_timeout("nothing on screen matches \"OK\""));
        assert!(unresponsive_hint(Some("no-such-phone-here"), "timed out").is_none());
    }

    #[test]
    fn two_slow_answers_do_not_make_a_hang() {
        let mut st = State::default();
        record(&mut st, Some(Ok((PathBuf::from("/s"), Some(true)))), 0.0);
        record(&mut st, miss(), 3.0);
        record(&mut st, miss(), 30.0);
        assert!(!verdict(&st, 30.0).hung);
    }
}
