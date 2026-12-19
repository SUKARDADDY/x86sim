//! A retail device's boot (`x86sim ctl retail run DIR`): one process, [`super::COMM`], for as long as the device runs.
//!
//! 1. A user and mount namespace of its own (no privileges needed): the device's overlay is mounted at `DIR/root`,
//!    the firmware's prepared root below (read-only, shared), `DIR/volume/upper` above (the device's own writes: its
//!    Data volume and anything else). Nothing outside the boot sees the mount.
//! 2. ikernel runs as pid 1 of a PID namespace (and a mount namespace with that namespace's /proc: ikernel reads
//!    /proc/<pid> of the pids its forks return). A middle process makes those and waits; ending it ends ikernel by
//!    its parent-death signal, and ikernel's end ends every process of the device: a stop never looks for processes
//!    by name (guest processes rename themselves SpringBoard, backboardd, ... as a simulator device's do).
//! 3. The panel bridge ([`super::panel`]): frames into the device's ring, simhid's socket into touches and buttons;
//!    a full battery on ikernel's battery link.
//! 4. launchd's reboot() ends ikernel with `DIR/ikernel.reboot` saying "restart" (Settings > Shut Down says "halt"):
//!    a restart boots again in a new PID namespace, a halt ends the boot.
use super::{bin, of_dir, paths, COMM};
use anyhow::{bail, Context, Result};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

static SIGNAL: AtomicI32 = AtomicI32::new(0);
extern "C" fn on_signal(sig: libc::c_int) {
    SIGNAL.store(sig, Ordering::SeqCst);
}

fn cstr(p: impl AsRef<std::ffi::OsStr>) -> CString {
    CString::new(p.as_ref().as_bytes()).unwrap_or_default()
}

fn write_file(p: &str, s: &str) -> Result<()> {
    std::fs::write(p, s).with_context(|| format!("writing {p}"))
}

fn sys(r: libc::c_int, what: &str) -> Result<()> {
    if r != 0 {
        bail!("{what}: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

/// The user and mount namespace, and the overlay in it
fn enter(lower: &Path, upper: &Path, work: &Path, root: &Path) -> Result<()> {
    // SAFETY: plain libc calls on this (still single-threaded) process
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    sys(unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) }, "unshare (user and mount namespace; kernel.unprivileged_userns_clone, AppArmor's restrict_unprivileged_userns)")?;
    write_file("/proc/self/setgroups", "deny")?;
    write_file("/proc/self/uid_map", &format!("{uid} {uid} 1"))?;
    write_file("/proc/self/gid_map", &format!("{gid} {gid} 1"))?;
    // SAFETY: mount(2) with NUL-terminated strings that live across the calls
    sys(unsafe { libc::mount(c"none".as_ptr(), c"/".as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()) }, "making mounts private")?;
    let opts = cstr(format!("lowerdir={},upperdir={},workdir={},userxattr", lower.display(), upper.display(), work.display()));
    for p in [lower, upper, work] {
        anyhow::ensure!(!p.as_os_str().as_bytes().iter().any(|b| matches!(b, b',' | b':')), "{}: a comma or colon in the path (overlayfs options)", p.display());
    }
    let target = cstr(root);
    sys(unsafe { libc::mount(c"overlay".as_ptr(), target.as_ptr(), c"overlay".as_ptr(), 0, opts.as_ptr().cast()) }, "mounting the device's overlay")?;
    Ok(())
}

/// Forks the middle process, which makes ikernel pid 1 of a new PID namespace and waits for it; its pid
fn spawn_ikernel(dir: &Path, argv: &[CString], log: &Path) -> Result<libc::pid_t> {
    let prog = argv[0].clone();
    let mut ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let cdir = cstr(dir);
    let logf = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
    let log_fd = std::os::fd::AsRawFd::as_raw_fd(&logf);
    // SAFETY: getpid has no preconditions
    let outer = unsafe { libc::getpid() };
    // SAFETY: fork in a process with threads (the bridge): the children make async-signal-safe calls only (prctl,
    // unshare, fork, mount, dup2, chdir, close_range, waitpid, execv, _exit) on data made before the fork
    let middle = unsafe { libc::fork() };
    if middle < 0 {
        bail!("fork: {}", std::io::Error::last_os_error());
    }
    if middle > 0 {
        return Ok(middle);
    }
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        if libc::getppid() != outer || libc::unshare(libc::CLONE_NEWPID | libc::CLONE_NEWNS) != 0 {
            libc::_exit(120);
        }
        let ik = libc::fork();
        if ik < 0 {
            libc::_exit(121);
        }
        if ik == 0 {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            if libc::mount(c"proc".as_ptr(), c"/proc".as_ptr(), c"proc".as_ptr(), libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, std::ptr::null()) != 0 {
                libc::_exit(122);
            }
            let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
            libc::dup2(null, 0);
            libc::dup2(log_fd, 1);
            libc::dup2(log_fd, 2);
            libc::chdir(cdir.as_ptr());
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 4u32 /* CLOSE_RANGE_CLOEXEC */);
            // ikernel without ASLR (it is static: its own addresses are fixed; the guest's layout is ikernel's own):
            // every boot then has the same translator layout, so the saved translations' relocated image is mapped
            // as it is, shared, by every process of every boot (ikernel --jit-cache)
            libc::personality(0x0040000 /* ADDR_NO_RANDOMIZE */);
            libc::execv(prog.as_ptr(), ptrs.as_ptr());
            libc::_exit(127);
        }
        // the middle: nothing open but what it needs (the spawner's pipes stay closed), then wait
        libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
        let mut st = 0;
        while libc::waitpid(ik, &mut st, 0) < 0 {}
        libc::_exit(if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) });
    }
}

/// A full battery on ikernel's battery link ('IDBT', kernel/hostlink.h): 100 %, full, on AC power. Sent once each
/// time the link is there (it is served from launchd's start; MobileGestalt reads whether there is a battery once).
fn serve_battery(sock: std::path::PathBuf, alive: Arc<AtomicBool>) {
    let mut rec = Vec::with_capacity(40);
    rec.extend_from_slice(b"IDBT");
    // percent, status (BatteryManager FULL), plugged (AC), present, 0.1 °C, mV, mA, mAh left, cycles
    for v in [100i32, 5, 1, 1, 250, 4300, 0, -1, -1] {
        rec.extend_from_slice(&v.to_le_bytes());
    }
    while alive.load(Ordering::SeqCst) {
        if let Ok(mut s) = std::os::unix::net::UnixStream::connect(&sock) {
            if std::io::Write::write_all(&mut s, &rec).is_ok() {
                // held open: the link ends when ikernel does
                let mut b = [0u8; 64];
                while std::io::Read::read(&mut s, &mut b).is_ok_and(|n| n > 0) {}
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

pub fn run(dir: &Path) -> Result<i32> {
    let dir = &crate::devlife::realpath(dir);
    let inst = crate::instance::load(dir);
    let fw = of_dir(dir).with_context(|| format!("{}: not a retail device (no {})", dir.display(), super::MARKER))?;
    anyhow::ensure!(fw.ready(), "{} is not prepared: x86sim firmware fetch {}", fw.id(), fw.model_id);
    let p = paths(dir, &inst.id, &inst.state_dir);
    let ikernel = bin("ikernel");
    anyhow::ensure!(ikernel.is_file(), "{} is missing: make retail", ikernel.display());
    // SAFETY: plain libc calls on this process
    unsafe {
        let name = cstr(COMM);
        libc::prctl(libc::PR_SET_NAME, name.as_ptr());
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(s, on_signal as *const () as libc::sighandler_t);
        }
    }
    std::fs::create_dir_all(&inst.state_dir)?;
    let me = crate::boot::proc::ProcId::of(std::process::id()).context("this process in /proc")?;
    std::fs::write(&p.pidfile, me.to_string())?;
    let _ = std::fs::remove_file(dir.join("ikernel.reboot"));
    // stale state of an earlier boot that ended without its cleanup (its shared memory: a boot on it hangs)
    let _ = std::fs::remove_dir_all(dir.join(".ikernel-shm"));
    for s in [&p.panel, &p.audio] {
        let _ = std::fs::remove_file(s);
    }
    enter(&fw.root(), &p.upper, &p.work, &p.root)?;
    eprintln!("retail: {} ({} {}) on {}", inst.name, fw.model, fw.os(), fw.root().display());
    // its first boot: a device identity of its own (ikernel makes one where there is none; the firmware's root has the
    // one fwprep made for it)
    let reset = dir.join(".identity");
    if !reset.exists() {
        for f in ["private/var/db/idroid/device-identity", "private/var/db/idroid/.device-identity.lock"] {
            let _ = std::fs::remove_file(p.root.join(f));
        }
        std::fs::write(&reset, "new\n")?;
    }
    let alive = Arc::new(AtomicBool::new(true));
    let link = super::panel::Link::default();
    {
        let (sock, ring, link, alive) = (p.panel.clone(), inst.ring.clone(), link.clone(), alive.clone());
        std::thread::spawn(move || super::panel::serve_frames(sock, ring, link, alive));
    }
    {
        let (sock, link, alive) = (inst.sock.clone(), link.clone(), alive.clone());
        std::thread::spawn(move || {
            if let Err(e) = super::panel::serve_input(sock.clone(), link, alive) {
                eprintln!("retail: input socket {}: {e}", sock.display());
            }
        });
    }
    let battery = inst.state_dir.join("battery.sock");
    let _ = std::fs::remove_file(&battery);
    {
        let (sock, alive) = (battery.clone(), alive.clone());
        std::thread::spawn(move || serve_battery(sock, alive));
    }
    let refresh = std::env::var("X86SIM_RETAIL_REFRESH").ok().filter(|v| v.parse::<u32>().is_ok()).unwrap_or_else(|| "60".into());
    let mut args: Vec<String> = vec![ikernel.display().to_string(), "--root".into(), p.root.display().to_string(), "--panel-port".into(), "0".into()];
    args.extend(["--panel-socket".into(), p.panel.display().to_string(), "--audio-socket".into(), p.audio.display().to_string()]);
    args.extend(["--battery-socket".into(), battery.display().to_string(), "--refresh".into(), refresh, "--log".into(), "missing".into()]);
    // Core Animation's commits drawn as they come (software rendering: the asynchronous path's extra thread only waits)
    args.extend(["--system-env".into(), "CA_DISABLE_ASYNCHRONOUS=1".into()]);
    for kv in std::env::var("X86SIM_RETAIL_ENV").unwrap_or_default().split_whitespace() {
        args.extend(["--system-env".into(), kv.into()]);
    }
    // the shared cache's translations saved across boots (ikernel --jit-cache): opt-in, X86SIM_RETAIL_JITCACHE=1.
    // Experimental: SpringBoard's image (~290 MB) loaded in launchd made the warm boot slower, not faster (every
    // process wrote to its pages; 21 GB used); docs/RETAIL.md
    if std::env::var("X86SIM_RETAIL_JITCACHE").as_deref() == Ok("1") {
        let jc = super::jit_cache_dir(fw);
        let _ = std::fs::create_dir_all(&jc);
        args.extend(["--jit-cache".into(), jc.display().to_string()]);
    }
    args.push("/sbin/launchd".into());
    let argv: Vec<CString> = args.iter().map(cstr).collect();
    let _ = std::fs::write(&p.log, b"");
    let mut code = 0;
    loop {
        let middle = spawn_ikernel(dir, &argv, &p.log)?;
        eprintln!("retail: ikernel started (pid {middle}'s child; log {})", p.log.display());
        let st = loop {
            let mut st = 0;
            // SAFETY: waitpid on our own child
            let r = unsafe { libc::waitpid(middle, &mut st, libc::WNOHANG) };
            if r == middle {
                break Some(st);
            }
            if SIGNAL.load(Ordering::SeqCst) != 0 {
                // SAFETY: our own child; its death ends ikernel (parent-death signal) and so the whole device
                unsafe {
                    libc::kill(middle, libc::SIGKILL);
                    libc::waitpid(middle, &mut st, 0);
                }
                break None;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let Some(st) = st else {
            eprintln!("retail: stopped");
            break;
        };
        code = if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) };
        let word = std::fs::read_to_string(dir.join("ikernel.reboot")).unwrap_or_default();
        let _ = std::fs::remove_file(dir.join("ikernel.reboot"));
        // launchd's exit status says it too, when the file could not be written ('R' restart, 'H' halt)
        if word.trim() == "restart" || (word.is_empty() && code == 'R' as i32) {
            eprintln!("retail: restart");
            let _ = std::fs::remove_dir_all(dir.join(".ikernel-shm"));
            continue;
        }
        eprintln!("retail: ikernel ended ({})", if word.trim() == "halt" || code == 'H' as i32 { "shut down".to_string() } else { format!("status {code}") });
        if code == 'H' as i32 {
            code = 0;
        }
        break;
    }
    alive.store(false, Ordering::SeqCst);
    let _ = std::fs::remove_file(&p.pidfile);
    for s in [&p.panel, &p.audio, &battery, &inst.sock] {
        let _ = std::fs::remove_file(s);
    }
    Ok(code)
}
