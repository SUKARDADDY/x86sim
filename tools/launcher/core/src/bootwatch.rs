//! A boot that stalls before its home screen (`guard`, run by every boot: crate::boot; A64_BOOTWATCH=0: off): the phone
//! is restarted once. A boot counts as stalled when, its launchd_sim up and no home screen yet,
//!   - no frame with anything on it came within `A64_STALL_NOFRAME` s (default 180: a boot takes 8-20 s, a fresh
//!     device's first one up to a few minutes, with frames all along) and no process it had not run yet started in
//!     the last `A64_STALL_NOPROGRESS` s (default 60): a first boot rendered on the CPU (no GPU) takes about 5 min
//!     and starts new daemons all along, a hung one (every process waiting on a deadlocked darlingserver, spinning)
//!     starts none, or
//!   - the phone's processes used no CPU (under `A64_STALL_IDLE_CPU` %, default 5) for `A64_STALL_IDLE` s in a row
//!     (default 30) after the first GRACE s: a slow boot is a busy one; a hung one sits in its run loops (a lost Mach
//!     message or wakeup, a fresh device's LaunchServices database).
//!
//! Both clocks (no CPU, no new process) run at a tenth of their speed while the host is loaded (its 1-minute load at
//! least its CPUs: runnable and disk-waiting tasks both count, crate::limits::load1) or the phone waits on its disk
//! (`waiting`): a phone waiting on a page read or for a CPU there is not stalled (#451). A stall is declared only when
//! the host has spare CPU and the phone is not waiting on disk, or after ten times the wait. The phone's own disk
//! wait matters on an idle host: a boot whose pages are not in the page cache (the first one after its runtime's
//! dyld cache was built: the new cache's ~4 GB are not all in the page cache, and no prefetch record covers them yet)
//! reads them at its scope's X86SIM_IO_MAX cap (40 MB/s then; 400 MB/s since #728), launchd_sim alone in page reads at
//! no CPU for 30 s (#592).
//!
//! At home, its input must come up too (health.rs: the input socket answers and its SimulatorHID is there: Apple's
//! or x86Sim's own registered with host/indigohid) within `A64_INPUT_WAIT` s (default 60); a phone that reached home with input that never came up (about
//! one in eight cold pool starts on a loaded 8-core host, reported) is restarted like a stalled one.
//! A phone whose shell (SpringBoard ...) answers its simax reader is up, whatever the frames say (liveness.rs). The
//! restart is recorded in `<device>/.stall-restart` (its time and why): within `A64_STALL_COOLDOWN` s (default 600) of
//! one, a phone that stalls again is left as it is, for a look. The launcher's and the pool's first-boot check
//! (instance::first_boot_stalled) read and write the same record, so a stall is restarted once whoever sees it.
use crate::instance::{self, Instance, Phase};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// the phone's CPU % (all its processes) under which it counts as idle (A64_STALL_IDLE_CPU)
const IDLE_CPU: f64 = 5.0;
const GRACE_S: f64 = 20.0;
/// the share of the time (%, the scope's io.pressure "some avg10") from which a phone counts as waiting on its disk
const IO_BOUND: f64 = 25.0;
const POLL: Duration = Duration::from_secs(5);

fn env_s(name: &str, default: f64) -> f64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}


pub fn marker(dir: &Path) -> PathBuf {
    dir.join(".stall-restart")
}

/// The phone was restarted for a stall within the cooldown
pub fn restarted_recently(dir: &Path) -> bool {
    let t = last_restart(dir).map_or(0.0, |r| r.0);
    crate::now() - t < env_s("A64_STALL_COOLDOWN", 600.0)
}

/// Records a restart for a stall (`why`): the time, then the reason
pub fn note_restart(dir: &Path, why: &str) {
    let _ = std::fs::write(marker(dir), format!("{:.0}\n{why}\n", crate::now()));
}

/// The newest frame came after `after` (unix s) and has something on it (not all black)
fn lit_frame(inst: &Instance, after: f64) -> bool {
    let lit = |path: &Path| {
        crate::ring::Ring::new(path).latest().filter(|f| f.t_ns as f64 / 1e9 >= after && f.w > 0 && f.h > 0).is_some_and(|f| {
            let (mut n, mut lit) = (0usize, 0usize);
            for gy in 0..64usize {
                let y = gy * f.h as usize / 64;
                for gx in 0..32usize {
                    let o = y * f.stride as usize + (gx * f.w as usize / 32) * 4;
                    if let Some(p) = f.bgra.get(o..o + 3) {
                        n += 1;
                        if p.iter().any(|c| *c > 24) {
                            lit += 1;
                        }
                    }
                }
            }
            n > 0 && lit * 100 >= n
        })
    };
    lit(&inst.ring) || inst.inner.as_ref().is_some_and(|d| lit(&d.ring))
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// at its home screen (or its shell answers)
    Home,
    /// stopped (or never started) while watched
    Off,
    /// stalled: why, in a sentence
    Stalled(String),
}

/// What the stall rules make of one moment of a boot: `uptime` s since launchd_sim started, a lit frame seen this boot,
/// `idle_for` s without CPU in a row, `still_for` s since a process it had not run yet started
fn judge(uptime: f64, framed: bool, idle_for: f64, still_for: f64, lim: &Limits) -> Option<String> {
    if !framed && uptime >= lim.no_frame_s && still_for >= lim.no_progress_s {
        return Some(format!("no frame {uptime:.0} s into the boot, no new process for {still_for:.0} s"));
    }
    if uptime >= GRACE_S && idle_for >= lim.idle_s {
        return Some(format!("no CPU for {idle_for:.0} s, {uptime:.0} s into the boot, before its home screen"));
    }
    None
}

/// The phone (its boot's state dir `st`) is waiting, not idle: the host is loaded (#451: a page read or a CPU there
/// takes long), or some process of the phone waited on disk at least IO_BOUND % of the last 10 s (#592: reading at its
/// scope's IO cap; a hung boot waits on locks and messages, not on the disk). The watchdog's clocks run at a tenth
/// then, and the pool's and hub's first-boot check (crate::instance::first_boot_stalled) leaves the retry to it.
pub(crate) fn waiting(st: &Path) -> bool {
    crate::limits::load1() >= crate::limits::nproc() as f64 || crate::oom::io_pressure(st).is_some_and(|p| p >= IO_BOUND)
}

/// At home: home, once its input is up (or the phone has none by design); else stalled
fn home_input(inst: &Instance) -> Verdict {
    match crate::health::wait_input(inst, Duration::from_secs_f64(env_s("A64_INPUT_WAIT", 60.0))) {
        st if st.ready() || matches!(st, crate::health::InputState::None(_)) => Verdict::Home,
        st => Verdict::Stalled(format!("home screen up, input never came up ({})", st.describe())),
    }
}

struct Limits {
    no_frame_s: f64,
    no_progress_s: f64,
    idle_s: f64,
}

/// Watches a boot until it reaches home, stops, or stalls. `test` (A64_STALL_TEST=1): home never counts.
pub fn watch(inst: &Instance, test: bool) -> Verdict {
    let lim = Limits { no_frame_s: env_s("A64_STALL_NOFRAME", 180.0), no_progress_s: env_s("A64_STALL_NOPROGRESS", 60.0), idle_s: env_s("A64_STALL_IDLE", 30.0) };
    let idle_cpu = env_s("A64_STALL_IDLE_CPU", IDLE_CPU);
    let mut mon = instance::Monitor::default();
    let t0 = Instant::now();
    let (mut framed, mut idle_since): (bool, Option<f64>) = (false, None);
    // the names of the processes this boot has run (a respawning one is no progress), and when the last new one came
    // (on the load-weighted clock `now`)
    let (mut seen, mut new_at) = (std::collections::HashSet::new(), 0.0);
    let (mut now, mut last) = (0.0, Instant::now());
    let mut boot = None;
    loop {
        let Some(st) = mon.poll_boot(inst) else { return Verdict::Off };
        match st.phase {
            Phase::Running if !test => return home_input(inst),
            Phase::Off | Phase::Stopping if t0.elapsed() > Duration::from_secs(60) || st.phase == Phase::Stopping => return Verdict::Off,
            _ => {}
        }
        if let (Some(b), Some(up)) = (st.boot_time, st.uptime_s) {
            if boot.is_some_and(|x: f64| (x - b).abs() > 1.0) {
                // another boot (restarted by someone else): start over
                framed = false;
                idle_since = None;
                seen.clear();
            }
            boot = Some(b);
            framed = framed || lit_frame(inst, b - 2.0);
            // the first poll has no CPU figure yet (sampled between polls)
            let slow = waiting(&st.state_dir);
            now += last.elapsed().as_secs_f64() / if slow { 10.0 } else { 1.0 };
            last = Instant::now();
            for p in &st.procs {
                if seen.insert(p.comm.clone()) {
                    new_at = now;
                }
            }
            if st.cpu_pct < idle_cpu && t0.elapsed() > POLL / 2 {
                idle_since.get_or_insert(now);
            } else {
                idle_since = None;
            }
            let idle_for = idle_since.map_or(0.0, |t| now - t);
            if let Some(why) = judge(up, framed, idle_for, now - new_at, &lim) {
                // a shell that answers its reader is up: its home frame is only not recognised
                if !test && crate::liveness::check(inst, b).responsive == Some(true) {
                    return home_input(inst);
                }
                return Verdict::Stalled(why);
            }
        } else {
            idle_since = None;
        }
        std::thread::sleep(POLL);
    }
}

/// <state>/boot-stalled: why this boot stalled, once the watchdog leaves it as it is (the boot removes it when it starts)
pub fn stall_file(st: &Path) -> PathBuf {
    st.join("boot-stalled")
}

/// Why the phone's boot (state dir `st`) stalled and was left as it is (#440): waits for its home screen give up with it
pub fn stalled(st: &Path) -> Option<String> {
    std::fs::read_to_string(stall_file(st)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// A missing pre-translated image: every process translates its code itself, and a boot slows down enough to stall (#499)
fn image_missing(dev: &Path) -> String {
    let rt = crate::sim::device_runtime(dev);
    let p = crate::aot::Paths::new(&crate::sim::jc_for(&rt));
    let Ok(c) = crate::dyldcache::Cache::open(&rt) else { return String::new() };
    let img = p.jc.join(crate::key::image_name(&c.uuid_hex(), crate::key::build_id(&p.placement())));
    if img.exists() {
        return String::new();
    }
    format!("; its pre-translated image {} is missing (x86sim aot --device {} update builds it)", img.display(), dev.file_name().unwrap_or_default().to_string_lossy())
}

/// When the phone was last restarted for a stall, and why
pub fn last_restart(dir: &Path) -> Option<(f64, String)> {
    let t = std::fs::read_to_string(marker(dir)).ok()?;
    let mut l = t.lines();
    Some((l.next()?.trim().parse().ok()?, l.next().unwrap_or("").to_string()))
}

/// Watches a boot (`watch`); a stalled one gets its diagnostics saved to <state>/stall-<time>/ (the launchd log, every
/// thread of the phone's processes: comm, wchan, syscall), a line in <state>/bootwatch.log and the boot's log, and one
/// restart, outside this boot (the restart's stop ends it) in a transient scope (a service's end would kill the
/// restarted boot). Within the cooldown a phone that stalls again is left as it is, for a look. A64_STALL_CORES=1 also
/// takes cores of fork children stuck on a futex (a single thread in __futex_wait: launchd's spawn children were): the
/// registers name the lock; their signal handlers may swallow one signal, so QUIT, then ABRT, then SEGV.
pub fn guard(dev: &Path, st: &Path, prefix: &Path, at_home: impl FnOnce()) {
    let inst = instance::load(dev);
    crate::log::to_file("bootwatch", &st.join("bootwatch.log"), true);
    let _c = crate::log::component("bootwatch");
    let v = watch(&inst, std::env::var("A64_STALL_TEST").is_ok_and(|v| v == "1"));
    tracing::debug!("{v:?}");
    let Verdict::Stalled(why) = v else {
        if v == Verdict::Home {
            at_home();
        }
        return;
    };
    let why = why + &image_missing(dev);
    if restarted_recently(dev) {
        let _ = std::fs::write(stall_file(st), format!("stalled again ({why}) within {:.0} s of a restart for a stall: left as it is (see {})\n", env_s("A64_STALL_COOLDOWN", 600.0), st.join("bootwatch.log").display()));
        return tracing::warn!("{}: stalled again ({why}), within {:.0} s of the last restart: left as it is", inst.name, env_s("A64_STALL_COOLDOWN", 600.0));
    }
    note_restart(dev, &why);
    let now = crate::capture::local_time(crate::now()).replace('-', "").replace(' ', "-").replace(':', "");
    let out = st.join(format!("stall-{now}"));
    let _ = std::fs::create_dir_all(&out);
    let _ = std::fs::copy(st.join("launchd.log"), out.join("launchd.log"));
    let (env_a, env_b) = (format!("DPREFIX={}", prefix.display()), format!("__mldr_sockpath={}/.darlingserver.sock", prefix.display()));
    let phone: Vec<crate::boot::proc::Proc> = crate::boot::proc::Proc::all().filter(|p| p.env().iter().any(|kv| *kv == env_a || *kv == env_b)).collect();
    let rd = |p: String| std::fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let mut threads = String::new();
    for p in &phone {
        for t in std::fs::read_dir(format!("/proc/{}/task", p.0)).into_iter().flatten().flatten() {
            let t = t.path();
            let sc = rd(format!("{}/syscall", t.display()));
            let sc: Vec<&str> = sc.split(' ').take(3).collect();
            threads += &format!(
                "{} {} {} {} {} {}\n",
                p.comm(),
                p.0,
                t.file_name().unwrap_or_default().to_string_lossy(),
                rd(format!("{}/comm", t.display())),
                rd(format!("{}/wchan", t.display())),
                sc.join(" ")
            );
        }
    }
    let _ = std::fs::write(out.join("threads.txt"), threads);
    if std::env::var("A64_STALL_CORES").is_ok_and(|v| v == "1") {
        for p in phone.iter().filter(|p| std::fs::read_dir(format!("/proc/{}/task", p.0)).map(|d| d.count()).unwrap_or(0) == 1 && rd(format!("/proc/{}/wchan", p.0)) == "__futex_wait") {
            let _ =
                std::fs::OpenOptions::new().create(true).append(true).open(out.join("forkstuck.txt")).and_then(|mut f| std::io::Write::write_all(&mut f, format!("{} {}\n", p.0, p.comm()).as_bytes()));
            for sig in [libc::SIGQUIT, libc::SIGABRT, libc::SIGSEGV] {
                if !p.alive() {
                    break;
                }
                crate::boot::proc::kill(p.0, sig);
                std::thread::sleep(Duration::from_secs(3));
            }
            std::thread::sleep(Duration::from_secs(2));
            let _ = std::process::Command::new("coredumpctl").args(["--no-pager", "dump", &p.0.to_string(), "-o"]).arg(out.join(format!("core.{}", p.0))).output();
        }
    }
    tracing::warn!("{}: boot stalled ({why}): restarting it once (diagnostics in {})", inst.name, out.display());
    let aot = crate::aot::bin();
    let ph = dev.file_name().unwrap_or_default().to_string_lossy();
    let unit = format!("--unit=x86sim-bootwatch-{}-{now}", ph.strip_prefix("device-a64-").unwrap_or(&ph));
    let mut c = std::process::Command::new("systemd-run");
    c.args(["--user", "--quiet", "--scope", &unit]).arg(&aot).arg("aot");
    if !crate::sim::user_systemd() {
        c = crate::aot::tool("aot");
    }
    c.arg("--device").arg(dev).args(["sim", "restart"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let _ = crate::boot::proc::spawn_detached(&mut c, true, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stall_rules() {
        let lim = Limits { no_frame_s: 180.0, no_progress_s: 60.0, idle_s: 30.0 };
        // a busy boot with frames: never
        assert_eq!(judge(400.0, true, 0.0, 999.0, &lim), None);
        // no frame: only after the limit, and once no new process has started for a while
        assert_eq!(judge(170.0, false, 0.0, 170.0, &lim), None);
        assert!(judge(181.0, false, 0.0, 60.0, &lim).unwrap().starts_with("no frame"));
        // a slow boot (rendered on the CPU) still starting daemons: not yet
        assert_eq!(judge(300.0, false, 0.0, 10.0, &lim), None);
        // idle: 30 s in a row, after the grace
        assert_eq!(judge(40.0, true, 29.0, 0.0, &lim), None);
        assert!(judge(40.0, true, 30.0, 0.0, &lim).unwrap().starts_with("no CPU for 30 s"));
        assert_eq!(judge(15.0, true, 30.0, 0.0, &lim), None);
        let d = std::env::temp_dir().join(format!("bootwatch-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(!restarted_recently(&d));
        note_restart(&d, "test");
        assert!(restarted_recently(&d));
        let _ = std::fs::remove_dir_all(&d);
    }
}
