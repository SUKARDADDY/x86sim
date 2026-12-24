//! A phone's Darling container: its systemd scope, the start inside it, and its stop.
//!
//! Only this prefix's container is stopped. Its launchers (darling shell, and the `timeout` holding it) are found by
//! their command line (this device's path, this state dir, or tests/arm64/run.sh's a64home in this prefix), so the
//! x86_64 container's and the AOT builders' are never touched. Then darling shutdown, then a sweep of what it misses:
//! darling shutdown SIGKILLs darlingserver and the first entry of /proc/<darlingserver>/task/<main>/children only, and
//! launchd is often not a child of the main thread, so launchd -- pid 1 of the container's pid namespace -- survived,
//! reparented to the session's subreaper, with every daemon and app of the old boot under it. All of these run as the
//! user: plain kill works where sudo is not available.
use super::proc::{self, Proc, ProcId};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The darlingserver of `prefix` (its argv: darlingserver <prefix> ...)
pub fn darlingserver(prefix: &Path) -> Option<u32> {
    recorded_server(prefix).or_else(|| Proc::all().find(|p| is_server(p, prefix)).map(|p| p.0))
}

/// A darlingserver of `prefix`: its argv[1] names the same directory (proc::same_path: the text, else both resolved, so
/// a prefix reached through a symlink -- a worktree's `var` link, a moved home -- matches whichever form the boot gave
/// darling and whichever form the caller holds)
pub(crate) fn is_server(p: &Proc, prefix: &Path) -> bool {
    p.comm() == "darlingserver" && p.argv().get(1).is_some_and(|a| proc::same_path(Path::new(a), prefix))
}

/// The darlingserver <prefix>/.init.pid names, when that pid is still a darlingserver of `prefix` (no /proc scan):
/// the boot's container stop and jetsam's container lookup (crate::services::jetsam) both take it from here
pub(crate) fn recorded_server(prefix: &Path) -> Option<u32> {
    proc::pidfile(&prefix.join(".init.pid")).filter(|pid| is_server(&Proc(*pid), prefix))
}

/// The launchers of a phone's container (darling shell, and the `timeout` holding one): processes whose argv has the
/// darling binary and names this device's or state dir's files, or tests/arm64/run.sh's a64home. The a64home match only
/// for launchers of this prefix (their DPREFIX): the AOT builders run tests/arm64/run.sh in the shared test prefix
/// (a64testprefix) and every phone boot or stop killed them, mid-build, and once while one was starting that
/// container, which left its darlingserver without .init.pid: every AOT build after it refused to start (2026-11-29).
/// A launcher whose environment cannot be read (a setuid one) is matched as before.
/// In nonroot mode bin/darling is a script (darling-nonroot.sh) that execs Darling's launcher by another path: that one
/// is known by its name. Matched by the path alone it was there only while the script ran, so a boot that saw the script
/// took its end for the launcher's, and stopped a container that was still setting up its prefix ("darlingserver was
/// killed by signal 9 while setting up the prefix").
pub fn launchers(darling: &Path, dev: &Path, st: &Path, prefix: &Path) -> Vec<u32> {
    let (dev, st, darling) = (format!("{}/", dev.display()), format!("{}/", st.display()), darling.to_string_lossy());
    Proc::all()
        .filter(|p| {
            let argv = p.argv();
            if !argv.iter().any(|a| *a == darling) && p.comm() != "darling" {
                return false;
            }
            if argv.iter().any(|a| a.contains(&dev) || a.contains(&st)) {
                return true;
            }
            argv.iter().any(|a| a.contains("/a64home")) && p.var("DPREFIX").is_none_or(|d| d.is_empty() || Path::new(&d) == prefix)
        })
        .map(|p| p.0)
        .collect()
}

/// This prefix's darlingserver and the pid-1 launchd of its namespace (Darling processes run under mldr; this
/// prefix's when its mount table has the prefix overlay mounted at exactly the prefix)
fn leftovers(prefix: &Path) -> Vec<u32> {
    // the kernel's mount table names the resolved path: a prefix reached through a symlink matches by that one
    let (pre, real) = (prefix.to_string_lossy(), proc::realpath(prefix));
    let real = real.to_string_lossy();
    Proc::all()
        .filter(|p| match p.comm().as_str() {
            "darlingserver" => is_server(p, prefix),
            "mldr" => p.status("NSpid").is_some_and(|v| v.split_whitespace().last() == Some("1")) && p.mountinfo().lines().any(|l| l.split(' ').nth(4).is_some_and(|m| m == pre || m == real)),
            _ => false,
        })
        .map(|p| p.0)
        .collect()
}

/// Stops the phone's container (its launchers, earlier boots of this device, darling shutdown, the leftovers)
pub fn stop(darling: &Path, dev: &Path, st: &Path, prefix: &Path) {
    let pids = launchers(darling, dev, st, prefix);
    if !pids.is_empty() {
        pids.iter().for_each(|p| proc::kill(*p, libc::SIGKILL));
        // the setuid darling launchers (real uid 0) refuse the user's signal; they exit with their container (a cached
        // sudo only: an unattended password prompt, repeated, trips faillock)
        let _ = Command::new("sudo").args(["-n", "kill", "-9"]).args(pids.iter().map(u32::to_string)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    // an earlier boot of this device (its 90 s AOT check, its watcher) outlived the stop and the launcher showed the
    // phone "starting" while one ran: those of this device end (not this process), with their children but an mtlvk
    let me = std::process::id();
    for b in super::boots().into_iter().filter(|b| b.pid != me && proc::same_path(&b.device, dev)) {
        for c in Proc::all().filter(|c| c.ppid() == b.pid && c.comm() != "mtlvk") {
            proc::kill(c.0, libc::SIGTERM);
        }
        proc::kill(b.pid, libc::SIGTERM);
    }
    let _ = crate::devlife::run_within(Command::new(darling).arg("shutdown").env("DPREFIX", prefix).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()), Duration::from_secs(30));
    for i in 0..50 {
        let left = leftovers(prefix);
        if left.is_empty() {
            break;
        }
        if i == 0 || i == 19 {
            tracing::info!("ending leftover container processes of {}: {left:?}", prefix.display());
        }
        left.iter().for_each(|p| proc::kill(*p, libc::SIGKILL));
        std::thread::sleep(Duration::from_millis(100));
    }
    // its scope's join loop polls on for up to 3 s: erase / clone right after a stop found the phone still starting
    for p in Proc::all().filter(|p| p.comm() == "x86sim-ctl" && p.argv().get(1..4).is_some_and(|a| a == ["ctl", "boot", "join"]) && p.var("DPREFIX").is_some_and(|d| Path::new(&d) == prefix)) {
        proc::kill(p.0, libc::SIGTERM);
    }
    let init = prefix.join(".init.pid");
    if proc::pidfile(&init).is_none_or(|p| !Proc(p).alive()) {
        let _ = std::fs::remove_file(init);
        let _ = std::fs::remove_file(prefix.join(".darlingserver.sock"));
    }
}

/// `argv` in a systemd user scope with a disk read/write cap and low IO/CPU weight (cli/lib/config.sh's limits: the
/// device's own values, then x86sim.env / limits.env). A cold boot re-reads the runtime from disk whenever the page
/// cache was evicted (~185 MB/s uncapped), which stalls the rest of the desktop; every process the stack spawns stays
/// in the scope. X86SIM_IO_MAX bytes/s (default limits::IO_MAX; 0 = no scope), X86SIM_IO_IOPS (limits::IO_IOPS), X86SIM_IO_DEV (default:
/// the block device holding the repo), X86SIM_CPU_WEIGHT (40; desktop apps are 100), X86SIM_CPU_QUOTA (e.g. 400%),
/// X86SIM_MEM_MAX. Every scope goes under x86sim.slice, whose MemoryMax is X86SIM_TOTAL_MEM_MAX (set again at each boot,
/// so a change applies to the devices already running). X86SIM_DEVICE_SWAP (auto|on|off): may the devices' memory go
/// to swap (core limits::device_swap: zram yes, a disk no). Delegate=yes: the scope owns its controllers so the
/// cgroup.procs joins below work. Without a systemd user manager the command runs as it is, uncapped.
/// `booting`: with X86SIM_IO_BOOT_MAX set (config.sh: 400M on a host with no desktop session, else opt-in), a boot's scope reads and writes at that until its home
/// screen, when `settle_io` puts it back to X86SIM_IO_MAX (#592: a cold iOS 27.2 boot read ~3 GB, 70 of its 88 s at 40 MB/s; 19 s
/// at a higher cap). The steady cap is what keeps a running phone's page faults off the desktop.
pub fn scope(var: &dyn Fn(&str) -> String, unit: &str, argv: &[&std::ffi::OsStr], booting: bool) -> Command {
    let io = io_max(var);
    let plain = || {
        let mut c = Command::new(argv[0]);
        c.args(&argv[1..]);
        c
    };
    if io == "0" {
        return plain();
    }
    if !crate::sim::user_systemd() {
        if ["X86SIM_MEM_MAX", "X86SIM_CPU_QUOTA", "X86SIM_TOTAL_MEM_MAX"].iter().any(|k| !var(k).is_empty()) {
            tracing::warn!("no systemd user manager: X86SIM_MEM_MAX / X86SIM_CPU_QUOTA / X86SIM_TOTAL_MEM_MAX not applied (no disk IO cap either)");
        }
        return plain();
    }
    let swap = if crate::limits::device_swap(&var("X86SIM_DEVICE_SWAP")).0 { "infinity" } else { "0" };
    let ctl = |props: &[String]| {
        let _ = Command::new("systemctl").args(["--user", "set-property", "--runtime", "x86sim.slice"]).args(props).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success());
    };
    let total = var("X86SIM_TOTAL_MEM_MAX");
    if !total.is_empty() {
        ctl(&[format!("MemoryMax={total}"), format!("MemorySwapMax={swap}")]);
    } else {
        ctl(&["MemoryMax=infinity".into(), "MemorySwapMax=infinity".into()]);
    }
    let dev = io_dev(var);
    let iops = io_iops(var);
    let weight = Some(var("X86SIM_CPU_WEIGHT")).filter(|v| !v.is_empty()).unwrap_or_else(|| "40".into());
    let mut c = Command::new("systemd-run");
    c.args(["--user", "--scope", "--quiet", "--collect", &format!("--unit={unit}"), "--slice=x86sim.slice", "-p", "Delegate=yes"]);
    let mut p = |kv: String| {
        c.args(["-p", &kv]);
    };
    if !var("X86SIM_CPU_QUOTA").is_empty() {
        p(format!("CPUQuota={}", var("X86SIM_CPU_QUOTA")));
    }
    p("IOWeight=10".into());
    p(format!("CPUWeight={weight}"));
    for kv in io_cap(&dev, &if booting { io_boot_max(var) } else { io }) {
        p(kv);
    }
    p(format!("IOReadIOPSMax={dev} {iops}"));
    if !var("X86SIM_MEM_MAX").is_empty() {
        p(format!("MemoryMax={}", var("X86SIM_MEM_MAX")));
    }
    p(format!("MemorySwapMax={swap}"));
    c.arg("--").args(argv);
    c
}

fn io_max(var: &dyn Fn(&str) -> String) -> String {
    Some(var("X86SIM_IO_MAX")).filter(|v| !v.is_empty()).unwrap_or_else(|| crate::limits::IO_MAX.into())
}

fn io_iops(var: &dyn Fn(&str) -> String) -> String {
    Some(var("X86SIM_IO_IOPS")).filter(|v| !v.is_empty()).unwrap_or_else(|| crate::limits::IO_IOPS.into())
}

/// The cap while a phone boots: X86SIM_IO_BOOT_MAX when it is set (config.sh's default: 400M on a headless host) and higher than the steady one,
/// else the steady one (no change at home then)
fn io_boot_max(var: &dyn Fn(&str) -> String) -> String {
    lifted(&var("X86SIM_IO_BOOT_MAX"), io_max(var))
}

/// A cap lifted for a while (a boot, a UI test): `lift` when it is set and not under `steady`, else `steady`
fn lifted(lift: &str, steady: String) -> String {
    match (crate::limits::size_mb(lift), crate::limits::size_mb(&steady)) {
        _ if lift.is_empty() => steady,
        (Some(l), Some(s)) if s > l => steady,
        _ => lift.into(),
    }
}

/// A UI test's caps ((bytes/s, read IOPS) while it runs, then the phone's own): X86SIM_IO_TEST_MAX and
/// X86SIM_IO_TEST_IOPS, each where it is set and above the phone's own cap (its `x86sim limits device` value, else the
/// configuration's); None when they change nothing or the phone has no scope (X86SIM_IO_MAX=0)
fn test_caps(var: &dyn Fn(&str) -> String) -> Option<((String, String), (String, String))> {
    let (io, iops) = (io_max(var), io_iops(var));
    let up = (lifted(&var("X86SIM_IO_TEST_MAX"), io.clone()), lifted(&var("X86SIM_IO_TEST_IOPS"), iops.clone()));
    (io != "0" && up != (io.clone(), iops.clone())).then_some((up, (io, iops)))
}

fn io_props(dev: &str, (rate, iops): &(String, String)) -> Vec<String> {
    let mut p = io_cap(dev, rate).to_vec();
    p.push(format!("IOReadIOPSMax={dev} {iops}"));
    p
}

/// The block device the caps apply to: X86SIM_IO_DEV, else the one holding the repo
fn io_dev(var: &dyn Fn(&str) -> String) -> String {
    Some(var("X86SIM_IO_DEV")).filter(|v| !v.is_empty()).unwrap_or_else(|| {
        let out = Command::new("df").arg("--output=source").arg(crate::aot::repo_root()).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        out.lines().last().unwrap_or("").trim().to_string()
    })
}

fn io_cap(dev: &str, rate: &str) -> [String; 2] {
    [format!("IOReadBandwidthMax={dev} {rate}"), format!("IOWriteBandwidthMax={dev} {rate}")]
}

/// The scope properties that put a booted phone's scope back to the steady cap (`scope`'s `booting`); None when a
/// boot gets no scope or its boot cap is the steady one
pub fn settle_props(var: &dyn Fn(&str) -> String) -> Option<[String; 2]> {
    let io = io_max(var);
    (io != "0" && io_boot_max(var) != io && crate::sim::user_systemd()).then(|| io_cap(&io_dev(var), &io))
}

/// `systemctl --user set-property --runtime UNIT PROPS...`
fn set_props(unit: &str, props: &[String]) -> Command {
    let mut c = Command::new("systemctl");
    c.args(["--user", "set-property", "--runtime", unit]).args(props).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c
}

/// The phone's own scope (`unit`, "x86sim-N.scope": crate::oom::unit) back to the steady cap, once it is at home
pub fn settle_io(unit: &str, props: &[String]) {
    let ok = set_props(unit, props).status().is_ok_and(|s| s.success());
    if ok {
        tracing::info!("disk cap back to {} after the boot", props[0].rsplit(' ').next().unwrap_or(""));
    } else {
        tracing::warn!("{unit}: could not set its disk cap back ({})", props.join(" "));
    }
}

/// A UI test's disk cap (test_caps) on the phone's own scope while `lock` is held: the test's per-phone lock
/// (crate::xctest::hold_services), which this process must hold shared. testmanagerd gives an app launch 30 s, and a
/// cold launch on a host that evicted the phone's file pages reads 1.5-3 GB back (docs/LIMITS.md, "UI tests").
/// A detached `flock -x LOCK systemctl ...` puts the phone's own cap back once the last runner on the phone let go
/// of the lock: at its end, its failure, or its kill (SIGKILL too); it runs before a runner that waits for the lock
/// raises the cap again. A boot's new scope starts at the phone's own caps anyway. Returns the raised caps.
pub fn lift_io(dev: &Path, lock: &Path) -> Option<(String, String)> {
    let unit = crate::oom::unit(&crate::instance::load(dev).state_dir)?;
    let cfg = crate::config::source(None, &crate::limits::device_vars(dev)).ok()?;
    let (up, own) = test_caps(&|k| cfg.all.get(k).cloned().unwrap_or_default())?;
    let io_dev = io_dev(&|k| cfg.all.get(k).cloned().unwrap_or_default());
    let set = set_props(&unit, &io_props(&io_dev, &own));
    let mut back = Command::new("flock");
    back.arg("-x").arg(lock).arg(set.get_program()).args(set.get_args()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Err(e) = proc::spawn_detached(&mut back, true, false) {
        tracing::warn!("{unit}: no disk cap lift for the UI test (flock: {e})");
        return None;
    }
    if !set_props(&unit, &io_props(&io_dev, &up)).status().is_ok_and(|s| s.success()) {
        tracing::warn!("{unit}: could not lift its disk cap for the UI test");
        return None;
    }
    tracing::debug!("{unit}: disk cap {} / {} IOPS while the UI test runs (then {} / {})", up.0, up.1, own.0, own.1);
    Some(up)
}

/// A stop and restart can reuse the same prefix and UDID between sweeps.
/// The process that created this scope must still own this boot.
fn same_boot(owner: Option<&str>) -> bool {
    owner.is_none_or(|o| o.parse().is_ok_and(ProcId::alive))
}

/// Moves this phone's processes that run outside its scope into it (the one this process runs in), so MemoryMax
/// counts real guest RSS: its darlingserver (a first darling touch from elsewhere), its guests (SIMULATOR_UDID),
/// Darling's loaders (__mldr_sockpath, A64_DPREFIX) and host helpers (DPREFIX). Every phone's processes have
/// X86SIM_A64_*, and taking those pulled the other running phones into this scope (stopping this phone then killed
/// them too). A process that ends during the scan is skipped (issue #122).
pub fn join_scope(prefix: &Path, udid: &str) {
    let Some(cg) = Proc(std::process::id()).cgroup() else { return };
    let scope = Path::new("/sys/fs/cgroup").join(cg.trim_start_matches('/'));
    let procs = scope.join("cgroup.procs");
    let pre = prefix.to_string_lossy();
    let want = [format!("DPREFIX={pre}"), format!("A64_DPREFIX={pre}"), format!("__mldr_sockpath={pre}/.darlingserver.sock"), format!("SIMULATOR_UDID={udid}")];
    let want = if udid.is_empty() { &want[..3] } else { &want[..] };
    // Every 3 s during startup. Moving processes already in this scope
    // locks the cgroup for no benefit. Still check escapees on every pass.
    let joined: std::collections::HashSet<u32> = crate::oom::cgroup_pids(&scope).unwrap_or_default().into_iter().collect();
    let owner = std::env::var("A64_SCOPE_OWNER").ok();
    let server = recorded_server(prefix);
    for p in Proc::all().filter(|p| !joined.contains(&p.0)) {
        let mine = server.map_or_else(|| is_server(&p, prefix), |pid| pid == p.0) || p.has_env(want);
        if !mine {
            continue;
        }
        if !same_boot(owner.as_deref()) || (std::fs::write(&procs, p.0.to_string()).is_err() && std::fs::metadata(&procs).is_err()) {
            return;
        }
    }
}

/// The darlingserver <prefix>/.init.pid names runs (no /proc scan)
pub(crate) fn darlingserver_recorded(prefix: &Path) -> bool {
    recorded_server(prefix).is_some()
}

/// `x86sim ctl boot inner` (in the scope): warm the page cache with the last boot's hot ranges (A64_PREFETCH_HOT,
/// read from inside the scope so they count against its IO cap), join the phone's escapees for 90 s (a child, ending
/// with the darlingserver), then become `timeout A64_TIMEOUT darling shell sh -c <A64_CMDFILE>` (A64_TIMEOUT 0: no
/// limit, `darling shell ...` itself).
pub fn inner() -> anyhow::Result<i32> {
    use std::os::unix::process::CommandExt;
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let me = crate::aot::bin();
    let hot = var("A64_PREFETCH_HOT");
    if !hot.is_empty() {
        let _ = proc::spawn_detached(Command::new(&me).args(["ctl", "prefetch", "apply"]).args(hot.split_whitespace()).stdout(Stdio::null()).stderr(Stdio::null()), false, false);
    }
    let cmd = std::fs::read_to_string(var("A64_CMDFILE"))?;
    let udid = cmd.split("SIMULATOR_UDID=").nth(1).map(|r| r.chars().take_while(|c| c.is_ascii_hexdigit() || *c == '-').collect::<String>()).unwrap_or_default();
    join_scope(Path::new(&var("DPREFIX")), &udid);
    let _ = proc::spawn_detached(Command::new(&me).args(["ctl", "boot", "join"]).env("A64_UDID", &udid).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()), false, false);
    let err = launcher(&var("A64_TIMEOUT"), &var("X86SIM_DARLING")).args(["shell", "sh", "-c", &cmd]).stdin(Stdio::null()).exec();
    Err(err.into())
}

/// The container's launcher: `darling` under `timeout SECS`, or with no limit ("0" or none: a kept boot, #763) on its
/// own in a process group of its own, as `timeout` puts it
fn launcher(secs: &str, darling: &str) -> Command {
    use std::os::unix::process::CommandExt;
    match secs.trim() {
        "" | "0" => {
            let mut c = Command::new(darling);
            c.process_group(0);
            c
        }
        s => {
            let mut c = Command::new("timeout");
            c.args([s, darling]);
            c
        }
    }
}

/// `x86sim ctl boot join`: join_scope every 3 s for 90 s, or until the phone's darlingserver is gone
pub fn join_loop() -> anyhow::Result<i32> {
    let prefix = std::path::PathBuf::from(std::env::var("DPREFIX").unwrap_or_default());
    let udid = std::env::var("A64_UDID").unwrap_or_default();
    let owner = std::env::var("A64_SCOPE_OWNER").ok();
    for _ in 0..30 {
        std::thread::sleep(Duration::from_secs(3));
        // a stopped phone's loop ended only after its 90 s: it kept moving the next boot's processes into this
        // (stopped) scope
        if !same_boot(owner.as_deref()) || darlingserver(&prefix).is_none() {
            break;
        }
        join_scope(&prefix, &udid);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #763: a kept boot's container (A64_TIMEOUT 0) runs with no time limit; another boot's under `timeout SECS`
    #[test]
    fn container_launcher_limit() {
        let args = |c: &Command| c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>();
        for none in ["0", "", " 0\n"] {
            let c = launcher(none, "/p/bin/darling");
            assert_eq!(c.get_program(), "/p/bin/darling");
            assert!(args(&c).is_empty());
        }
        let c = launcher("95", "/p/bin/darling");
        assert_eq!(c.get_program(), "timeout");
        assert_eq!(args(&c), ["95", "/p/bin/darling"]);
    }

    /// A phone's stop ends only its own container's launchers: never the AOT builders running tests/arm64/run.sh in
    /// the shared test prefix (their command line has a64home too), nor another phone's. Stand-ins: sh processes whose
    /// argv are the darling path and a launcher's arguments.
    #[test]
    fn launchers_of_one_prefix() {
        let t = std::env::temp_dir().join(format!("x86sim-launchers-{}", std::process::id()));
        let (darling, dev, st, phone, test) = (t.join("bin/darling"), t.join("devices/phone"), t.join("run-a64-phone"), t.join("a64prefix-phone"), t.join("a64testprefix"));
        let mut kids = vec![];
        let mut launcher = |dp: Option<&Path>, args: &[String]| -> u32 {
            let mut c = Command::new("sh");
            c.args(["-c", "while :; do sleep 0.2; done"]).arg(&darling).args(args).stdout(Stdio::null());
            match dp {
                Some(d) => c.env("DPREFIX", d),
                None => c.env_remove("DPREFIX"),
            };
            let ch = c.spawn().unwrap();
            let pid = ch.id();
            kids.push(ch);
            pid
        };
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let a64home = s(&["shell", "env", "HOME=/Volumes/SystemRoot/x/a64home", "/bin/true"]);
        let p1 = launcher(Some(&phone), &s(&["shell", "sh", "-c", &format!("cat {}/sim.env", dev.display())]));
        let p2 = launcher(Some(&phone), &s(&["shell", "sh", "-c", &format!("ls {}/simhost.cmd", st.display())]));
        let p3 = launcher(Some(&phone), &a64home);
        let builder = launcher(Some(&test), &s(&["shell", "env", "HOME=/Volumes/SystemRoot/x/a64home", "/x/aotbuilder"]));
        let noenv = launcher(None, &a64home);
        launcher(Some(&t.join("a64prefix-other")), &s(&["shell", "sh", "-c", &format!("cat {}/devices/other/sim.env", t.display())]));
        // nonroot mode: the launcher the script at `darling` execs, by its own path
        std::fs::create_dir_all(t.join("real")).unwrap();
        let real = t.join("real/darling");
        std::fs::copy("/bin/sh", &real).unwrap();
        let nonroot = Command::new(&real).args(["-c", "while :; do sleep 0.2; done", "shell"]).arg(format!("{}/simhost.cmd", st.display())).env("DPREFIX", &phone).stdout(Stdio::null()).spawn().unwrap();
        let p4 = nonroot.id();
        kids.push(nonroot);
        std::thread::sleep(Duration::from_millis(300));
        let sorted = |mut v: Vec<u32>| {
            v.sort();
            v
        };
        let got = (sorted(launchers(&darling, &dev, &st, &phone)), sorted(launchers(&darling, &t.join("devices/none"), &t.join("run-none"), &test)));
        for mut k in kids {
            let _ = k.kill();
            let _ = k.wait();
        }
        let _ = std::fs::remove_dir_all(&t);
        assert_eq!(got.0, sorted(vec![p1, p2, p3, p4, noenv]), "a phone's stop");
        assert_eq!(got.1, sorted(vec![builder, noenv]), "the test prefix");
    }

    /// Issue #122: the scan survives processes that end between listing /proc and reading them
    #[test]
    fn stale_scope_owners_cannot_claim_a_restarted_phone() {
        let ProcId { pid, start } = ProcId::of(std::process::id()).unwrap();
        assert!(same_boot(None));
        assert!(same_boot(Some(&format!("{pid}:{start}"))));
        assert!(!same_boot(Some(&format!("{pid}:{}", start + 1))));
        assert!(!same_boot(Some("0:1")));
        assert!(!same_boot(Some("bad")));
    }

    #[test]
    fn join_survives_churn() {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s = stop.clone();
        let churn = std::thread::spawn(move || {
            while !s.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = Command::new("sh").args(["-c", "sleep 0.003", "darlingserver-churn"]).status();
            }
        });
        for _ in 0..100 {
            join_scope(Path::new("/nonexistent-x86sim-test"), "");
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        churn.join().unwrap();
    }

    /// a boot's disk cap: X86SIM_IO_BOOT_MAX when set (config.sh: 400M on a headless host, else off), never under the steady X86SIM_IO_MAX
    #[test]
    fn boot_cap_is_never_under_the_steady_one() {
        let cap = |io: &'static str, boot: &'static str| {
            super::io_boot_max(&move |k: &str| match k {
                "X86SIM_IO_MAX" => io.to_string(),
                "X86SIM_IO_BOOT_MAX" => boot.to_string(),
                _ => String::new(),
            })
        };
        // off unless set: the steady cap (at the defaults the boot lift changes nothing)
        assert_eq!(cap("", ""), "400M");
        assert_eq!(cap("", "400M"), "400M");
        assert_eq!(cap("40M", ""), "40M");
        assert_eq!(cap("40M", "400M"), "400M");
        assert_eq!(cap("40M", "1G"), "1G");
        assert_eq!(cap("1G", "400M"), "1G");
        assert_eq!(cap("40M", "40M"), "40M");
        assert_eq!(cap("40M", "max"), "max");
    }

    /// a UI test's disk cap: X86SIM_IO_TEST_MAX / _IOPS where set and above the phone's own (theirs when higher), the
    /// phone's own back after; nothing to do when they change nothing or the phone has no scope
    #[test]
    fn test_cap_lifts_only_what_is_lower() {
        let caps = |io: &'static str, iops: &'static str, t: &'static str, ti: &'static str| {
            super::test_caps(&move |k: &str| match k {
                "X86SIM_IO_MAX" => io.to_string(),
                "X86SIM_IO_IOPS" => iops.to_string(),
                "X86SIM_IO_TEST_MAX" => t.to_string(),
                "X86SIM_IO_TEST_IOPS" => ti.to_string(),
                _ => String::new(),
            })
        };
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        // config.sh's defaults over the phone's defaults: the same since #728, nothing to lift
        assert_eq!(caps("", "", "400M", "40000"), None);
        // a device's own lower cap is lifted and put back; a higher one is kept, the other cap still lifted
        assert_eq!(caps("80M", "2000", "400M", "40000"), Some((s("400M", "40000"), s("80M", "2000"))));
        assert_eq!(caps("1G", "4000", "400M", "40000"), Some((s("1G", "40000"), s("1G", "4000"))));
        assert_eq!(caps("1G", "100000", "400M", "40000"), None);
        // empty: that cap stays; both empty: no lift
        assert_eq!(caps("40M", "4000", "", "40000"), Some((s("40M", "40000"), s("40M", "4000"))));
        assert_eq!(caps("40M", "4000", "400M", ""), Some((s("400M", "4000"), s("40M", "4000"))));
        assert_eq!(caps("", "", "", ""), None);
        // no scope (X86SIM_IO_MAX=0): nothing to lift
        assert_eq!(caps("0", "", "400M", "40000"), None);
    }

    /// the restore waits for every runner's shared hold of the lock, then runs, also when a holder died
    #[test]
    fn restore_runs_once_the_last_holder_lets_go() {
        let d = std::env::temp_dir().join(format!("x86sim-iolift-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (a, b) = (std::fs::File::open(&d).unwrap(), std::fs::File::open(&d).unwrap());
        a.lock_shared().unwrap();
        b.lock_shared().unwrap();
        let done = d.join("done");
        let mut back = Command::new("flock");
        back.arg("-x").arg(&d).args(["touch"]).arg(&done);
        proc::spawn_detached(&mut back, true, false).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!done.exists());
        drop(a);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!done.exists());
        drop(b);
        let t = std::time::Instant::now();
        while !done.exists() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(done.exists());
        std::fs::remove_dir_all(d).unwrap();
    }
}
