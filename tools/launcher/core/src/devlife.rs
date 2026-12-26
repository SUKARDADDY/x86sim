//! A device's life, for the tools that act on a whole device folder (erase, clone, saved, simenv, simctl): is it
//! running, is anything booting or stopping it, the lifecycle lock, and what a copy of a device needs.
use std::os::unix::io::AsRawFd;
use std::path::{Component, Path, PathBuf};

/// The path with symlinks resolved as far as it exists, the rest kept (lexically normalized)
pub fn realpath(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let norm = abs.components().fold(PathBuf::from("/"), |mut n, c| {
        match c {
            Component::ParentDir => drop(n.pop()),
            Component::Normal(x) => n.push(x),
            _ => {}
        }
        n
    });
    let resolved = |a: &Path| {
        let (real, rest) = (std::fs::canonicalize(a).ok()?, norm.strip_prefix(a).ok()?);
        Some(if rest.as_os_str().is_empty() { real } else { real.join(rest) })
    };
    norm.ancestors().find_map(resolved).unwrap_or(norm)
}

/// The device's data, where core reads and writes what is in it (preferences, logs, openurl's queue, staged files): a
/// simulator device's `data/` (its user's home, and /private/var, in Darling); a retail device's user's home,
/// /private/var/mobile (crate::retail::guest)
pub fn data(dev: &Path) -> PathBuf {
    if crate::retail::is_retail(dev) {
        return crate::retail::guest::data(dev);
    }
    dev.join("data")
}

/// The folder of the apps installed on the device, one container folder each (a simulator's in its data, a real iOS's
/// /private/var/containers/Bundle/Application)
pub fn installed_apps(dev: &Path) -> PathBuf {
    if crate::retail::is_retail(dev) {
        return crate::retail::guest::at_root(dev, "/private/var/containers/Bundle/Application");
    }
    dev.join("data/Containers/Bundle/Application")
}

/// A path in the device as a path here: a simulator's are Darling's view of the host's (/Volumes/SystemRoot/...); a
/// retail device's are in its root (crate::retail::guest)
pub fn host_path(dev: &Path, p: &str) -> PathBuf {
    if crate::retail::is_retail(dev) && p.starts_with('/') {
        // (iOS answers /var/...: /var is a link to private/var)
        let p = if p.starts_with("/var/") { format!("/private{p}") } else { p.to_string() };
        return crate::retail::guest::at_root(dev, &p);
    }
    PathBuf::from(crate::appstate::linux_path(p))
}

/// The device's launchd_sim is alive (as the launcher's Monitor finds it)
pub fn running(dev: &Path) -> bool {
    launchd_pid(dev).is_some()
}

/// What the command line of the launchd_sim of the device folder `dir` (as written, or resolved) holds: its bootstrap
/// plist in the Darling view
pub(crate) fn launchd_marker(dir: impl std::fmt::Display) -> String {
    format!("/Volumes/SystemRoot{dir}{BOOTSTRAP}")
}

const BOOTSTRAP: &str = "/data/var/run/launchd_bootstrap.plist";

/// The device folder a launchd_sim's command line names (the inverse of [`launchd_marker`])
pub(crate) fn launchd_dir(cmdline: &str) -> Option<&str> {
    cmdline.split("/Volumes/SystemRoot").find_map(|s| s.split_once(BOOTSTRAP).map(|(d, _)| d))
}

/// The home marker is a hint. A cloned device can have its template's pid,
/// a restarted device its last boot's, and the kernel can reuse a pid.
/// Check the same comm and bootstrap path as in the full scan every time.
pub(crate) fn launchd_pid(dev: &Path) -> Option<u32> {
    // a retail device: its boot (crate::retail::run), whose tree is the device's processes
    if crate::retail::is_retail(dev) {
        return crate::retail::boot_pid(&crate::instance::load(dev).state_dir, dev);
    }
    let real = realpath(dev);
    let marks = [real.as_path(), dev].map(|d| launchd_marker(d.display()));
    let matches = |pid: &u32| {
        crate::fsx::text(format!("/proc/{pid}/comm")).is_some_and(|c| c.trim() == "launchd_sim")
            && crate::fsx::text(format!("/proc/{pid}/cmdline")).is_some_and(|cl| marks.iter().any(|m| cl.contains(m.as_str())))
    };
    let hint = crate::boot::proc::pidfile(&crate::instance::home_marker(dev));
    let proc = crate::boot::proc::Proc;
    resolve_launchd(hint, matches, || crate::boot::proc::Proc::all().map(|p| p.0)).map(|pid| oldest(pid, matches, |p| proc(p).tgid(), |p| proc(p).ppid()))
}

/// launchd_sim itself, not one of its threads and not a job it is just starting. /proc/<pid> answers for a thread's id too,
/// with launchd_sim's comm and arguments, and a job has both until its exec, and keeps its pid and start time after it. The
/// last boot's pid (the hint) can name either: a phone in a container gets nearly the same pids at every start. The boot then
/// watched a thread or a service in place of the phone and stopped the phone when that ended (its launchd_sim (pid 262)
/// ended, 38 s after the start; launchd_sim was 251).
fn oldest(pid: u32, matches: impl Fn(&u32) -> bool, process: impl Fn(u32) -> u32, parent: impl Fn(u32) -> u32) -> u32 {
    let mut pid = process(pid);
    loop {
        match parent(pid) {
            p if p > 1 && p != pid && matches(&p) => pid = p,
            _ => return pid,
        }
    }
}

fn resolve_launchd<I: Iterator<Item = u32>>(hint: Option<u32>, matches: impl Fn(&u32) -> bool, all: impl FnOnce() -> I) -> Option<u32> {
    hint.filter(&matches).or_else(|| all().find(matches))
}

/// Pids of anything booting, running or stopping the device: a process whose environment names it in A64_DEVICE
/// (relative: against its cwd; a boot always has it, crate::boot), or -1 for its launchd_sim. This process and its
/// ancestors never count, nor does a GPU helper (mtlvk): one phone's boot starts it, every phone on that GPU shares it
/// and it outlives that phone, and before boot::mtlvk::start dropped the device's variables it had the boot's
/// A64_DEVICE, so the phone that started it stayed "running" (a pool's re-clone never saw it stop, #293).
pub fn boot_processes(dev: &Path) -> Vec<i64> {
    let real = realpath(dev);
    let mut mine = std::collections::HashSet::new();
    let mut q = std::process::id() as i64;
    while q > 1 && mine.insert(q) {
        q = crate::boot::proc::Proc(q as u32).ppid() as i64;
    }
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i64>().ok()) else { continue };
            if mine.contains(&pid) || crate::fsx::text(format!("/proc/{pid}/comm")).is_some_and(|c| c.trim() == "mtlvk") {
                continue;
            }
            let Ok(env) = std::fs::read(format!("/proc/{pid}/environ")) else { continue };
            let Some(mut v) = env.split(|b| *b == 0).find_map(|e| e.strip_prefix(b"A64_DEVICE=")).map(|v| String::from_utf8_lossy(v).into_owned()) else { continue };
            if !v.starts_with('/') {
                match std::fs::read_link(format!("/proc/{pid}/cwd")) {
                    Ok(cwd) => v = cwd.join(v).display().to_string(),
                    Err(_) => continue,
                }
            }
            if realpath(Path::new(&v)) == real {
                out.push(pid);
            }
        }
    }
    if running(dev) {
        out.push(-1);
    }
    out
}

/// The exclusive flock on <device>/.lifecycle.lock that erase / clone / save hold while they work: the boot refuses to
/// start a device whose lock is held. Let go when dropped.
pub struct Lifecycle {
    _f: std::fs::File,
}

impl Lifecycle {
    /// Takes the lock for `what` (erase, clone, save); Err when another holds it or the device is running, starting or
    /// stopping
    pub fn take(dev: &Path, what: &str) -> anyhow::Result<Lifecycle> {
        let f = std::fs::OpenOptions::new().append(true).create(true).open(dev.join(".lifecycle.lock")).map_err(|e| anyhow::anyhow!("x86sim {what}: {e}"))?;
        // SAFETY: a valid open descriptor
        anyhow::ensure!(unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0, "x86sim {what}: the device is being erased or cloned already");
        anyhow::ensure!(boot_processes(dev).is_empty(), "x86sim {what}: stop the device first: it is running, starting or stopping (as simctl: Unable to {what} in current state: Booted)");
        Ok(Lifecycle { _f: f })
    }
}

/// The configured device: $X86SIM_DEVICE (x86sim sets it to the device named; a device's name works too, #487), else
/// config.sh's
pub fn configured_device() -> PathBuf {
    let Some(v) = crate::config::get("X86SIM_DEVICE") else { return crate::aot::repo_root().join("var/device-a64") };
    let p = PathBuf::from(&v);
    if p.exists() || v.contains('/') {
        return p;
    }
    crate::instance::find(&v).filter(|_| crate::instance::ambiguous(&v).is_none()).map_or(p, |i| i.dir)
}

/// A copied device's folder name from its name (device-a64-<slug>; create, clone, saved): lower case letters and digits, "-"
/// between, 24 at most. Empty when the name has no letter or digit.
pub fn slug(name: &str) -> String {
    let s: String = slug_full(name).chars().take(24).collect();
    s.trim_matches('-').to_string()
}

/// [`slug`] before it is cut to 24
pub fn slug_full(name: &str) -> String {
    let mut s = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    s.trim_matches('-').to_string()
}

/// A device's folders of run state: logs, run files and tmp (emptied in a copy, `clean_copy`)
pub const RUN_DIRS: [&str; 3] = ["data/var/log", "data/var/run", "data/tmp"];

/// What must not travel with a copy of a device (clone, saved): logs, run state and tmp emptied; sockets, the frame
/// buffer and locks removed. Err: the folder that could not be made again.
pub fn clean_copy(d: &Path) -> Result<(), (PathBuf, std::io::Error)> {
    clean_run_state(d)?;
    let _ = std::fs::remove_file(d.join(".lifecycle.lock"));
    Ok(())
}

/// [`clean_copy`] but the lifecycle lock, which stays: a device folder made a copy again in place by the holder of
/// its lock (the pool's re-sync from its template)
pub fn clean_run_state(d: &Path) -> Result<(), (PathBuf, std::io::Error)> {
    for x in RUN_DIRS {
        let p = d.join(x);
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).map_err(|e| (p, e))?;
    }
    for x in ["data/simhid.sock", "data/framebuffer.bgra", "launcher.json.lock"] {
        let _ = std::fs::remove_file(d.join(x));
    }
    Ok(())
}

/// The device's runtimes/ folder name (its `runtime` file)
pub fn runtime_dir(dev: &Path) -> String {
    std::fs::read_to_string(dev.join("runtime")).map(|s| s.trim().to_string()).unwrap_or_else(|_| "ios-27.2-24B8117-arm64".into())
}

/// sim.env, capabilities and LaunchDaemons made anew for a device (crate::mksimdevice, as device create runs it;
/// erase, clone, saved restore), on its own runtime
pub fn regenerate(dev: &Path, root: &Path) -> anyhow::Result<()> {
    if crate::retail::is_retail(dev) {
        return crate::retail::copies::renew(dev);
    }
    let env = crate::mksimdevice::Env::process()
        .set("X86SIM_ARCH", "arm64")
        .set("X86SIM_DEVICE", dev)
        .set("X86SIM_RUNTIME", root.join("runtimes").join(runtime_dir(dev)).join("RuntimeRoot"))
        .set("X86SIM_JOBLOG", "1")
        .unset("X86SIM_STATE");
    crate::mksimdevice::make(dev, &[], &env).map(drop)
}

/// Processes whose command line names the phone's data dir: not shells, interpreters or
/// tools whose command line merely mentions the path (a script running `grep ... <dev>/data/...` is not the phone)
pub fn data_procs(dev: &Path) -> usize {
    let key = format!("{}/data/", dev.canonicalize().unwrap_or_else(|_| dev.to_path_buf()).display());
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter(|e| {
            !matches!(
                std::fs::read_to_string(e.path().join("comm")).unwrap_or_default().trim(),
                "bash" | "sh" | "dash" | "zsh" | "fish" | "python3" | "python" | "grep" | "find" | "cp" | "rm" | "x86sim" | "x86sim-mcp" | "x86sim-ctl" | "timeout" | "sleep" | "tail"
            )
        })
        .filter(|e| std::fs::read(e.path().join("cmdline")).is_ok_and(|c| c.windows(key.len()).any(|w| w == key.as_bytes())))
        .count()
}

/// Runs `cmd` with stdin closed and its output captured, for up to `limit`. Err: it did not start; Ok(None): still
/// running at the limit, killed (by its pid).
pub fn run_within(cmd: &mut std::process::Command, limit: std::time::Duration) -> std::io::Result<Option<std::process::Output>> {
    use std::process::Stdio;
    wait_within(cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?, limit)
}

/// [`run_within`], None also when it did not start
pub fn output_within(cmd: &mut std::process::Command, limit: std::time::Duration) -> Option<std::process::Output> {
    run_within(cmd, limit).ok().flatten()
}

/// [`output_within`] with `input` written to the command's stdin (then closed)
pub fn output_within_input(cmd: &mut std::process::Command, input: &[u8], limit: std::time::Duration) -> Option<std::process::Output> {
    use std::io::Write;
    use std::process::Stdio;
    let mut c = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    let (mut sin, data) = (c.stdin.take()?, input.to_vec());
    // a writer of its own: a command that answers before it read all of its input must not block us
    std::thread::spawn(move || sin.write_all(&data));
    wait_within(c, limit).ok().flatten()
}

/// Waits for a started command at most `limit`, reading its stdout / stderr (where piped) meanwhile, so a command with
/// more output than a pipe holds does not stall. Ok(None): still running at the limit, killed (by its pid).
pub fn wait_within(mut c: std::process::Child, limit: std::time::Duration) -> std::io::Result<Option<std::process::Output>> {
    let (o, e) = (crate::cancel::drain(c.stdout.take()), crate::cancel::drain(c.stderr.take()));
    let t0 = std::time::Instant::now();
    loop {
        if let Some(status) = c.try_wait()? {
            return Ok(Some(std::process::Output { status, stdout: o.join().unwrap_or_default(), stderr: e.join().unwrap_or_default() }));
        }
        if t0.elapsed() >= limit {
            let _ = c.kill();
            let _ = c.wait();
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_within_a_time_limit() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        // more output than a pipe holds (64 KiB) on both streams: read meanwhile, not after the exit
        let big = run_within(Command::new("sh").args(["-c", "head -c 300000 /dev/zero; head -c 200000 /dev/zero >&2"]), Duration::from_secs(20)).unwrap().unwrap();
        assert!(big.status.success());
        assert_eq!((big.stdout.len(), big.stderr.len()), (300_000, 200_000));
        // input on stdin, larger than a pipe too
        let input = b"line\n".repeat(40_000);
        let o = output_within_input(&mut Command::new("cat"), &input, Duration::from_secs(20)).unwrap();
        assert_eq!(o.stdout, input);
        // still running at the limit: killed, None
        let t0 = Instant::now();
        assert!(output_within(Command::new("sleep").arg("30"), Duration::from_millis(200)).is_none());
        assert!(t0.elapsed() < Duration::from_secs(10));
        // a command started by the caller (its stdin fed there)
        let c = Command::new("sh").args(["-c", "echo out; echo err >&2; exit 3"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let o = wait_within(c, Duration::from_secs(20)).unwrap().unwrap();
        assert_eq!((o.status.code(), &o.stdout[..], &o.stderr[..]), (Some(3), &b"out\n"[..], &b"err\n"[..]));
        // a program that is not there
        assert!(run_within(&mut Command::new("/nonexistent/x86sim-test"), Duration::from_secs(1)).is_err());
    }

    #[test]
    fn a_verified_marker_skips_the_scan_but_a_stale_or_absent_one_cannot_hide_a_boot() {
        let matches = |p: &u32| *p == 43;
        assert_eq!(resolve_launchd(Some(43), matches, || -> std::ops::Range<u32> { panic!("unnecessary scan") }), Some(43));
        assert_eq!(resolve_launchd(Some(42), matches, || 39..48), Some(43));
        assert_eq!(resolve_launchd(None, matches, || 39..48), Some(43));
        assert_eq!(resolve_launchd(Some(42), matches, || 39..43), None);
        // 252 launchd_sim, 255 its thread, 257 a job before its exec, 260 that job's own fork; 200 what started launchd_sim
        let phone = |p: &u32| [252, 255, 257, 260].contains(p);
        let process = |p: u32| if p == 255 { 252 } else { p };
        let parent = |p: u32| match p { 260 => 257, 257 => 252, 252 | 255 => 200, _ => 1 };
        for pid in [252, 255, 257, 260] {
            assert_eq!(oldest(pid, phone, process, parent), 252);
        }
    }

    #[test]
    fn realpath_of_missing_paths() {
        assert_eq!(realpath(Path::new("/v/device-a64-phone")), PathBuf::from("/v/device-a64-phone"));
        assert_eq!(realpath(Path::new("/tmp/")), std::fs::canonicalize("/tmp").unwrap(), "no trailing slash");
        assert_eq!(realpath(Path::new("/tmp/../tmp/./nope/x")), std::fs::canonicalize("/tmp").unwrap().join("nope/x"));
        assert_eq!(realpath(Path::new("/no-such-dir-x86sim/../tmp/x")), std::fs::canonicalize("/tmp").unwrap().join("x"));
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("My Phone 2"), "my-phone-2");
        assert_eq!(slug("  --\u{dc}n\u{ef}code!! "), "n-code");
        assert_eq!(slug("!!!"), "");
        assert_eq!(slug("a very long device name that goes on"), "a-very-long-device-name");
    }

    #[test]
    fn clean_copy_empties_run_state() {
        let d = std::env::temp_dir().join(format!("x86sim-devlife-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("data/var/log")).unwrap();
        std::fs::write(d.join("data/var/log/a.log"), "x").unwrap();
        std::fs::write(d.join(".lifecycle.lock"), "").unwrap();
        std::fs::write(d.join("name"), "keep\n").unwrap();
        clean_copy(&d).unwrap();
        assert!(d.join("data/var/log").is_dir() && !d.join("data/var/log/a.log").exists());
        assert!(d.join("data/var/run").is_dir() && d.join("data/tmp").is_dir());
        assert!(!d.join(".lifecycle.lock").exists() && d.join("name").exists());
        // in place, under the folder's lock: the lock stays
        std::fs::write(d.join(".lifecycle.lock"), "").unwrap();
        std::fs::write(d.join("data/var/log/b.log"), "x").unwrap();
        clean_run_state(&d).unwrap();
        assert!(d.join(".lifecycle.lock").exists() && !d.join("data/var/log/b.log").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
