//! The GPU helper (mtlvk) of a boot: one per GPU choice of a state dir (`<its socket dir>/mtlvk<key>.{sock,pid,log,gpu}`,
//! crate::rundir::sockets), shared by every phone that wants that GPU.
//!
//! Its lifetime is its clients'. Killing an mtlvk another phone renders through crashed that phone's metalhostd ->
//! backboardd -> SpringBoard and every app (a black screen with a spinner for ~30-60 s, open apps lost; software
//! rendering if no mtlvk came back): a CLI boot, a launcher phone with sharing off, and every non-KEEP boot's exit did
//! it. Users are the darlingservers whose environment names the socket (X86SIM_MTLVK_SOCKET) and the boots still
//! starting that were given it (A64_MTLVK_SOCKET: a phone still booting has no darlingserver yet, and stopping the
//! mtlvk's owner in that window took the booting phone's Metal away). Paths compare resolved (RAM 14): a phone booted
//! through another root naming the same state dir (a worktree's mirror of symlinks) has a textually different path.
use super::proc::{self, Proc};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The GPU a boot asks for: MTLVK_DEVICE_ID when its environment gives one, else the phone's own setting
/// (BootSettings::gpu, crate::gpu); none for auto (the boot then takes x86sim.env's MTLVK_DEVICE_ID, else
/// MTLVK_DEVICE's index)
pub fn device_id(given: &str, setting: &str) -> Option<String> {
    Some(given).filter(|v| !v.is_empty()).or(Some(setting).filter(|v| !matches!(*v, "" | "auto"))).map(str::to_string)
}

/// The helper's key for a GPU choice: MTLVK_DEVICE_ID (`device_id`: auto, cpu, or a GPU's
/// "<deviceUUID>,<vendor>:<device>"; linux/mtlvk/src/gpus.rs), else MTLVK_DEVICE=<n> (the n-th, in the
/// Vulkan loader's order). auto: plain mtlvk.sock. A phone switched to another GPU never reuses (or stops) the helper
/// other phones still render through on the old one; phones share a helper only when they want the same GPU.
pub fn key(device_id: Option<&str>, device_index: Option<&str>) -> String {
    match device_id.unwrap_or("auto") {
        "auto" => device_index.filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).map(|n| format!("-i{n}")).unwrap_or_default(),
        "cpu" => "-cpu".into(),
        w => {
            let id: String = w.split(',').next().unwrap_or("").chars().filter(|c| c.is_ascii_hexdigit() || *c == ':').map(|c| if c == ':' { '-' } else { c.to_ascii_lowercase() }).collect();
            format!("-{}", &id[..id.len().min(8)])
        }
    }
}

fn with(base: &Path, ext: &str) -> PathBuf {
    PathBuf::from(format!("{}.{ext}", base.display()))
}

/// The helper of `base` (<state>/mtlvk<key>) runs and has its socket
pub fn live(base: &Path) -> Option<u32> {
    proc::pidfile(&with(base, "pid")).filter(|p| proc::is(*p, "mtlvk") && with(base, "sock").exists())
}

/// How many phones render through `sock`, besides the one in `own_prefix`: their prefixes, from their darlingservers
/// and their boots (a running phone has both, and counts once). A boot counts when it was given the socket
/// (A64_MTLVK_SOCKET) or when the socket is in its own state dir's socket dir: the helper's own phone, which starts it
/// before its container, so no darlingserver names it yet (`owns`).
pub fn users(sock: &Path, own_prefix: Option<&Path>) -> usize {
    let mine = |pre: &str| own_prefix.is_some_and(|o| Path::new(pre) == o);
    let on = |p: &Proc, k: &str| p.var(k).is_some_and(|v| proc::same_path(Path::new(&v), sock));
    let me = std::process::id();
    let prefixes: std::collections::HashSet<PathBuf> = Proc::all()
        .filter_map(|p| match p.comm().as_str() {
            "darlingserver" => p.argv().get(1).cloned().filter(|_| on(&p, "X86SIM_MTLVK_SOCKET")),
            // (a boot without its prefix named counts on its own; a boot never counts itself)
            super::COMM if p.0 != me => (on(&p, "A64_MTLVK_SOCKET") || owns(&p, sock)).then(|| p.var("A64_DPREFIX").unwrap_or_else(|| format!("boot {}", p.0))),
            _ => None,
        })
        .filter(|pre| !mine(pre))
        .map(|pre| proc::realpath(Path::new(&pre)))
        .collect();
    prefixes.len()
}

/// Whether another phone than the one in `own_prefix` renders through a helper whose socket is in `dir` (a phone's
/// socket dir, crate::rundir::sockets): the helper of the phone that started first serves the others, and outlives it.
pub fn serves_others(dir: &Path, own_prefix: Option<&Path>) -> bool {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).any(|p| {
        p.extension().is_some_and(|x| x == "sock") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("mtlvk")) && users(&p, own_prefix) > 0
    })
}

/// Ends the helper of `base` unless another phone uses it; its files go. `own_prefix`: the phone being stopped or
/// rebooted (its own container does not count).
pub fn stop(base: &Path, own_prefix: Option<&Path>) {
    if let Some(pid) = live(base) {
        let n = users(&with(base, "sock"), own_prefix);
        if n > 0 {
            tracing::info!("keeping mtlvk (pid {pid}): {n} other phone(s) render through it");
            return;
        }
    }
    // by pid and start time: the pidfile may be another phone's, and its pid reused
    if let Some(id) = proc::pidfile(&with(base, "pid")).filter(|p| proc::is(*p, "mtlvk")).and_then(proc::ProcId::of) {
        let signal = |sig| {
            if id.alive() {
                proc::kill(id.pid, sig);
            }
        };
        signal(libc::SIGTERM);
        for _ in 0..20 {
            if !id.alive() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        signal(libc::SIGKILL);
    }
    for ext in ["pid", "sock", "gpu", "sock.state"] {
        let _ = std::fs::remove_file(with(base, ext));
    }
}

/// A boot `p` of the state dir whose socket dir holds `sock` (its A64_STATE, else the default beside its device, as
/// super::state_of)
fn owns(p: &Proc, sock: &Path) -> bool {
    let st = p.var("A64_STATE").map(PathBuf::from).or_else(|| {
        let dev = PathBuf::from(p.var("A64_DEVICE")?);
        Some(dev.parent()?.join(format!("run-a64{}", super::sfx(&dev))))
    });
    st.zip(sock.parent()).is_some_and(|(st, dir)| proc::same_path(&crate::rundir::sockets(&st), dir))
}

/// The record of a shared helper (`<socket dir>/mtlvk.shared`: its socket): a phone that renders through another
/// state dir's helper (A64_MTLVK_SOCKET) has no pidfile of it, so its stops (`stop_all`) find that helper here.
fn shared_record(state: &Path) -> PathBuf {
    crate::rundir::sockets(state).join("mtlvk.shared")
}

/// Records `sock` as the helper a boot of `state` renders through, when it is another state dir's (one of its own has
/// its pidfile). Only `stop_all` removes the record: a restart that moved off the helper leaves it for the stop.
pub fn record_shared(state: &Path, sock: &Path) {
    let dir = crate::rundir::sockets(state);
    if sock.parent().is_some_and(|d| proc::same_path(d, &dir)) {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(shared_record(state), format!("{}\n", sock.display()));
}

/// Every helper a state dir started (one per GPU it was booted on) and the one it shared (`record_shared`), each
/// unless another phone uses it. A shared helper outlived its last phone when the phone that started it stopped first:
/// this phone's stop looked only at its own state dir. Each is checked and stopped with its lock held (`lock`): a
/// boot or a watch starting one there is waited for, and then counts (`users`).
pub fn stop_all(state: &Path, own_prefix: Option<&Path>) {
    let shared = std::fs::read_to_string(shared_record(state)).ok().map(|s| PathBuf::from(s.trim())).filter(|s| s.is_absolute());
    let bases = crate::gpu::pidfiles_in(state).into_iter().map(|p| p.with_extension("")).chain(shared.map(|s| s.with_extension("")));
    for base in bases {
        let _l = lock(&base);
        stop(&base, own_prefix);
    }
    let _ = std::fs::remove_file(shared_record(state));
}

/// The processes of one phone that its boot moves into its scope carry these (container::join_scope): the helper,
/// which serves every phone, never gets them.
const PHONE_VARS: [&str; 6] = ["A64_DEVICE", "X86SIM_DEVICE", "DPREFIX", "A64_DPREFIX", "__mldr_sockpath", "SIMULATOR_UDID"];

/// Starts a helper on `base`.sock (log appended or new), not as this process's child: a stop that ends an earlier
/// boot's children must not take a helper other phones started sharing. Waits for its socket while it runs, up to
/// START_WAIT. It gets the boot's environment without the device's own variables: it belongs to no one phone, and with
/// A64_DEVICE the phone that started it looked booted for as long as any phone rendered through it
/// (devlife::boot_processes, #293).
///
/// Issue #307: it runs in a systemd scope of its own (x86sim-mtlvk<key>-*, under x86sim.slice: counted in
/// X86SIM_TOTAL_MEM_MAX, never in one phone's X86SIM_MEM_MAX). In the scope of the phone that started it, its shared
/// memory (~4.8 GB after hours of drawing for 20 phones) filled that phone's 6 GB cap, and the OOM kill took Metal from
/// every phone on the computer. Without a systemd user manager it runs where the boot runs, as before. Call it with
/// the helper's lock held (`lock`).
pub fn start(bin: &Path, base: &Path, env: &[(String, String)], append_log: bool) -> Option<u32> {
    let shared: Vec<_> = env.iter().filter(|(k, _)| !PHONE_VARS.contains(&k.as_str())).cloned().collect();
    let in_scope = crate::sim::user_systemd();
    let pid = spawn(bin, base, &shared, append_log, in_scope).or_else(|| if in_scope { spawn(bin, base, &shared, true, false) } else { None })?;
    Some(pid)
}

/// One try of `start`: in a scope of its own when `in_scope`. None when it did not come up (a scope systemd refused).
fn spawn(bin: &Path, base: &Path, env: &[(String, String)], append_log: bool, in_scope: bool) -> Option<u32> {
    let log = std::fs::OpenOptions::new().create(true).write(true).append(append_log).truncate(!append_log).open(with(base, "log")).ok()?;
    let mut cmd = if in_scope {
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--scope", "--quiet", "--collect", &format!("--unit={}", unit(base)), "--slice=x86sim.slice", "--"]).arg(bin);
        c
    } else {
        Command::new(bin)
    };
    cmd.arg(with(base, "sock")).env_clear().envs(env.iter().map(|(k, v)| (k, v))).stdin(Stdio::null()).stdout(log.try_clone().ok()?).stderr(log);
    if in_scope {
        // systemd-run --user reaches the user manager through these (an environment without them: no scope)
        for k in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
            if let (false, Some(v)) = (env.iter().any(|(e, _)| e == k), std::env::var_os(k)) {
                cmd.env(k, v);
            }
        }
    }
    let pid = proc::spawn_detached(&mut cmd, true, false).ok()?;
    // pid and start time (kept across systemd-run's exec of mtlvk): a reused pid is not it
    let id = proc::ProcId::of(pid);
    let _ = std::fs::write(with(base, "pid"), format!("{pid}\n"));
    let t0 = std::time::Instant::now();
    while t0.elapsed() < START_WAIT {
        if with(base, "sock").exists() {
            break;
        }
        if !id.is_some_and(proc::ProcId::alive) {
            // systemd-run that could not make the scope exits without running mtlvk
            if in_scope {
                tracing::warn!("mtlvk: no scope of its own ({} did not start it): running it here", unit(base));
                return None;
            }
            // a helper that found no device has ended: no reason to wait on
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Some(pid)
}

/// How long a helper that is still starting may take to listen. It was 5 s whatever the helper did: on WSL 2 the first
/// start of Mesa's Dozen (Vulkan on Direct3D 12) after its files left the page cache took 4.5 s to enumerate the
/// adapters alone, and GPU boots on a loaded host went on with Metal off, the helper they had started stopped half way
/// (its log empty). One that ends (no device, a crash) ends the wait at once.
const START_WAIT: Duration = Duration::from_secs(30);

/// The helper's scope unit: x86sim-mtlvk<key>-<this pid>-<ms> (unique: an ended helper's scope may still be
/// collected while the next one starts)
fn unit(base: &Path) -> String {
    let name = base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "mtlvk".into());
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() % 1_000_000).unwrap_or(0);
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    format!("x86sim-{name}-{}-{ms}", std::process::id())
}

/// The lock on the helper of `base` (`base`.lock, flock): whoever checks whether it runs and starts one holds it, so
/// phones that see it gone at the same moment start one, not one each. Issue #307: when the helper ended under 20
/// phones, each phone's `watch` started its own on the same socket; 20 ran, only the last to bind was reachable.
pub struct Lock(Option<std::fs::File>);

pub fn lock(base: &Path) -> Lock {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(with(base, "lock")).ok();
    if let Some(f) = &f {
        // SAFETY: flock on a file we own; EINTR retried
        while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {}
    }
    Lock(f)
}

impl Drop for Lock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        if let Some(f) = &self.0 {
            // SAFETY: as above
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

/// Load 1: the helper comes back if it goes while the phone runs. An mtlvk that ended under a running phone (a stop
/// from another root that did not see the phone using it, a crash, a host OOM) left metalhostd refusing every client
/// for good: backboardd and SpringBoard restarted onto software rendering until the phone was rebooted. While this
/// boot's darlingserver runs and names `base`.sock, a new mtlvk is started on the same socket when none serves it,
/// inside the 5 s metalhostd retries its connect for after a restart. Every stop path ends mtlvk only when no
/// darlingserver uses it, so this never races them; it ends with the darlingserver. The helper watched is the one
/// this phone renders through: its own, or the one it shares (another phone's state dir: a new helper there gets that
/// dir's pidfile, so its owner's stops treat it as before). Log: <state>/mtlvk-watch.log.
pub fn watch(bin: &Path, base: &Path, prefix: &Path, env: &[(String, String)], log: &Path) {
    let ds = (0..180).find_map(|i| {
        if i > 0 {
            std::thread::sleep(Duration::from_secs(1));
        }
        super::container::darlingserver(prefix)
    });
    let Some(ds) = ds else { return };
    let sock = with(base, "sock");
    crate::log::to_file("mtlvk", log, true);
    let _c = crate::log::component("mtlvk");
    while proc::is(ds, "darlingserver") {
        std::thread::sleep(Duration::from_secs(1));
        if live(base).is_some() {
            continue;
        }
        if Proc(ds).var("X86SIM_MTLVK_SOCKET").as_deref() != Some(&*sock.to_string_lossy()) {
            return;
        }
        // a boot of this state dir, or another phone's watch, may be starting one right now: it holds the lock
        let _l = lock(base);
        if live(base).is_some() {
            continue;
        }
        tracing::warn!("mtlvk gone under a running phone (pid {:?}, {}): starting a new one", proc::pidfile(&with(base, "pid")), sock.display());
        let _ = std::fs::remove_file(&sock);
        start(bin, base, env, true);
        match live(base) {
            Some(p) => tracing::info!("mtlvk up (pid {p})"),
            None => tracing::warn!("mtlvk did not start"),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keys() {
        use super::key;
        assert_eq!(key(None, None), "");
        assert_eq!(key(Some("auto"), Some("1")), "-i1");
        assert_eq!(key(Some("auto"), Some("x")), "");
        assert_eq!(key(Some("cpu"), None), "-cpu");
        assert_eq!(key(Some("AB12:CD34-ef,1002:15bf"), None), "-ab12-cd3");
    }

    /// Issue #668: a boot asks for the phone's own GPU setting; an explicit MTLVK_DEVICE_ID wins
    #[test]
    fn device_id_from_setting() {
        use super::device_id;
        let id = "AB12CD34-0000-0000-0000-000000000000,10de:2b85";
        assert_eq!(device_id("", "cpu").as_deref(), Some("cpu"));
        assert_eq!(device_id("", id).as_deref(), Some(id));
        assert_eq!(device_id("", "auto"), None);
        assert_eq!(device_id("", ""), None);
        assert_eq!(device_id("auto", "cpu").as_deref(), Some("auto"));
        assert_eq!(device_id(id, "cpu").as_deref(), Some(id));
    }

    /// Issue #307: the helper starts without the phone's variables (no phone's join takes it into its scope), in a
    /// systemd scope of its own when there is a user manager
    #[test]
    fn starts_outside_the_phone() {
        use std::os::unix::fs::PermissionsExt;
        let t = crate::aot::scratch().join(format!("x86sim-mtlvk-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        // a stand-in named mtlvk: makes its socket file, then waits
        let bin = t.join("mtlvk");
        std::fs::write(&bin, "#!/bin/sh\ntouch \"$1\"\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let base = t.join("mtlvk-i0");
        let env: Vec<(String, String)> = [("PATH", "/usr/bin:/bin"), ("DPREFIX", "/p"), ("A64_DEVICE", "/d"), ("MTLVK_DEVICE", "0")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let pid = {
            let _l = super::lock(&base);
            super::start(&bin, &base, &env, false).expect("started")
        };
        let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        let environ = String::from_utf8_lossy(&environ);
        let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
        super::proc::kill(pid, libc::SIGKILL);
        let _ = std::fs::remove_dir_all(&t);
        assert!(environ.contains("MTLVK_DEVICE=0"), "{environ}");
        assert!(!environ.contains("DPREFIX=") && !environ.contains("A64_DEVICE="), "{environ}");
        if crate::sim::user_systemd() {
            assert!(cgroup.contains("/x86sim.slice/x86sim-mtlvk-i0-"), "{cgroup}");
        }
    }

    /// A test dir (removed when dropped) with a stand-in helper named mtlvk (makes its socket file, waits, ends on
    /// SIGTERM) and a stand-in boot named x86sim-boot (waits, ends on SIGTERM)
    struct Rig(std::path::PathBuf, Vec<std::process::Child>);

    impl Rig {
        fn new(name: &str) -> Rig {
            use std::os::unix::fs::PermissionsExt;
            let t = crate::aot::scratch().join(format!("x86sim-mtlvk-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&t).unwrap();
            // (scripts: a process's name is its file's; a symlink to coreutils' sleep refuses another name)
            for (name, touch) in [("mtlvk", "touch \"$1\"\n"), (super::super::COMM, "")] {
                std::fs::write(t.join(name), format!("#!/bin/sh\ntrap 'kill $!; exit 0' TERM\n{touch}sleep 60 &\nwait\n")).unwrap();
                std::fs::set_permissions(t.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            Rig(t, vec![])
        }

        /// A helper of state dir `st` on the cpu (its pidfile and socket in st's socket dir); its base
        fn helper(&mut self, st: &std::path::Path) -> std::path::PathBuf {
            let base = crate::rundir::sockets(st).join("mtlvk-cpu");
            std::fs::create_dir_all(base.parent().unwrap()).unwrap();
            let c = std::process::Command::new(self.0.join("mtlvk")).arg(super::with(&base, "sock")).spawn().unwrap();
            std::fs::write(super::with(&base, "pid"), format!("{}\n", c.id())).unwrap();
            self.1.push(c);
            self.wait(|| super::live(&base).is_some());
            base
        }

        /// A boot of state dir `st` with its prefix
        fn boot(&mut self, st: &std::path::Path, prefix: &str) -> u32 {
            let c = std::process::Command::new(self.0.join(super::super::COMM)).env("A64_STATE", st).env("A64_DPREFIX", prefix).spawn().unwrap();
            let pid = c.id();
            self.1.push(c);
            self.wait(|| super::proc::is(pid, super::super::COMM));
            pid
        }

        fn wait(&self, f: impl Fn() -> bool) {
            let t0 = std::time::Instant::now();
            while !f() {
                assert!(t0.elapsed().as_secs() < 10, "timed out");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            for c in &mut self.1 {
                // (their sleep goes with them)
                super::proc::kill(c.id(), libc::SIGTERM);
                let _ = c.wait();
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Two phones on one GPU, the second sharing the first's helper: when the first stopped first, the second's stop
    /// looked only at its own state dir and the helper outlived both. The sharer's stop ends it (its record), and
    /// keeps it while the helper's own phone boots (no darlingserver names the socket yet)
    #[test]
    fn sharer_stops_the_helper_it_shared() {
        let mut r = Rig::new("shared");
        let (owner, sharer) = (r.0.join("run-a64-gpu1"), r.0.join("run-a64-gpu2"));
        let base = r.helper(&owner);
        let sock = super::with(&base, "sock");
        super::record_shared(&sharer, &sock);
        assert!(super::shared_record(&sharer).exists());
        // the owner booting again: it counts, the sharer's stop keeps the helper
        let boot = r.boot(&owner, "/p1");
        assert_eq!(super::users(&sock, Some(std::path::Path::new("/p2"))), 1);
        assert_eq!(super::users(&sock, Some(std::path::Path::new("/p1"))), 0, "a boot does not count for its own prefix");
        // deleting a phone keeps the socket dir another one renders through (instance.rs delete_plan)
        let dir = crate::rundir::sockets(&owner);
        assert!(super::serves_others(&dir, Some(std::path::Path::new("/p2"))));
        assert!(!super::serves_others(&dir, Some(std::path::Path::new("/p1"))));
        assert!(!super::serves_others(&r.0.join("none"), None));
        super::stop_all(&sharer, Some(std::path::Path::new("/p2")));
        assert!(super::live(&base).is_some(), "stopped while its own phone booted");
        super::proc::kill(boot, libc::SIGTERM);
        r.wait(|| !super::proc::is(boot, super::super::COMM));
        // its last phone stops: it ends, and so does the record
        super::record_shared(&sharer, &sock);
        super::stop_all(&sharer, Some(std::path::Path::new("/p2")));
        let gone = super::live(&base).is_none();
        let record = super::shared_record(&sharer).exists();
        for st in [&owner, &sharer] {
            let _ = std::fs::remove_dir_all(crate::rundir::sockets(st));
        }
        assert!(gone, "the shared helper outlived its last phone");
        assert!(!record);
    }

    /// A phone on its own state dir's helper records nothing (its pidfile is the record)
    #[test]
    fn own_helper_not_recorded() {
        let t = crate::aot::scratch().join(format!("x86sim-mtlvk-own-{}", std::process::id()));
        let st = t.join("run-a64-x");
        super::record_shared(&st, &crate::rundir::sockets(&st).join("mtlvk.sock"));
        let recorded = super::shared_record(&st).exists();
        let _ = std::fs::remove_dir_all(crate::rundir::sockets(&st));
        let _ = std::fs::remove_dir_all(&t);
        assert!(!recorded);
    }

    /// Issue #307: phones that find the helper gone together wait for one another's start
    #[test]
    fn lock_serializes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let t = crate::aot::scratch().join(format!("x86sim-mtlvk-lock-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        let base = t.join("mtlvk");
        let (inside, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let ts: Vec<_> = (0..8)
            .map(|_| {
                let (base, inside, most) = (base.clone(), inside.clone(), most.clone());
                std::thread::spawn(move || {
                    let _l = super::lock(&base);
                    let n = inside.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(n, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    inside.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for t in ts {
            t.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&t);
        assert_eq!(most.load(Ordering::SeqCst), 1);
    }
}
