//! /proc reads for the boot: processes by exact checks (comm, argv, environment), never by pattern, and a detached spawn
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Proc(pub u32);

/// A process by pid and start time (/proc/<pid>/stat field 22, clock ticks since boot): a reused pid is another
/// process. Its text form is `pid:start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcId {
    pub pid: u32,
    pub start: u64,
}

impl ProcId {
    /// The process running as `pid` now, None if it is gone (a zombie, exited and not yet waited for, is gone)
    pub fn of(pid: u32) -> Option<ProcId> {
        Proc(pid).stat().filter(|s| !s.gone()).map(|s| ProcId { pid, start: s.start })
    }

    /// From the i64 pair the limits' files keep; None when either cannot be a process's
    pub fn from_i64(pid: i64, start: i64) -> Option<ProcId> {
        Some(ProcId { pid: pid.try_into().ok()?, start: start.try_into().ok()? })
    }

    /// The start time of `pid` as the limits' files keep it (i64), None when it is gone
    pub fn start_of(pid: i64) -> Option<i64> {
        ProcId::of(pid.try_into().ok()?)?.start.try_into().ok()
    }

    /// The same process still runs
    pub fn alive(self) -> bool {
        ProcId::of(self.pid) == Some(self)
    }
}

impl std::fmt::Display for ProcId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.pid, self.start)
    }
}

impl std::str::FromStr for ProcId {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<ProcId> {
        let (pid, start) = s.split_once(':').ok_or_else(|| anyhow::anyhow!("{s:?}: not pid:start"))?;
        Ok(ProcId { pid: pid.parse()?, start: start.parse()? })
    }
}

/// The fields of /proc/<pid>/stat this crate reads
#[derive(Debug, Clone, PartialEq)]
pub struct Stat {
    pub comm: String,
    /// R, S, D, ...; Z: a zombie, X: dead
    pub state: char,
    pub ppid: u32,
    pub pgid: u32,
    /// user + system CPU time, clock ticks ([`hz`])
    pub ticks: u64,
    /// start time, clock ticks since boot ([`boot_time`]): [`ProcId`]'s
    pub start: u64,
}

impl Stat {
    pub fn parse(s: &str) -> Option<Stat> {
        // (the command may hold spaces and parentheses: it ends at the last ')')
        let (head, rest) = s.rsplit_once(')')?;
        let f: Vec<&str> = rest.split_whitespace().collect();
        let n = |i: usize| f.get(i)?.parse::<u64>().ok();
        Some(Stat { comm: head.split_once('(')?.1.into(), state: f.first()?.chars().next()?, ppid: n(1)? as u32, pgid: n(2)? as u32, ticks: n(11)? + n(12)?, start: n(19)? })
    }

    /// It has ended (a zombie waits only for its parent to read its exit status)
    pub fn gone(&self) -> bool {
        matches!(self.state, 'Z' | 'X')
    }
}

/// The host's boot, seconds since the Unix epoch (/proc/stat's btime)
pub fn boot_time() -> f64 {
    crate::fsx::read("/proc/stat").lines().find_map(|l| l.strip_prefix("btime ")).and_then(|v| v.trim().parse().ok()).unwrap_or(0.0)
}

/// Clock ticks per second, the unit of /proc's times
pub fn hz() -> f64 {
    // SAFETY: sysconf has no preconditions
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64
}

impl Proc {
    pub fn all() -> impl Iterator<Item = Proc> {
        std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok().map(Proc))
    }

    fn file(&self, f: &str) -> Vec<u8> {
        crate::fsx::read_small(format!("/proc/{}/{f}", self.0)).unwrap_or_default()
    }

    pub fn comm(&self) -> String {
        String::from_utf8_lossy(&self.file("comm")).trim_end().to_string()
    }

    pub fn argv(&self) -> Vec<String> {
        split0(&self.file("cmdline"))
    }

    /// The environment it was started with (unreadable for a setuid process: empty)
    pub fn env(&self) -> Vec<String> {
        split0(&self.file("environ"))
    }

    pub fn var(&self, k: &str) -> Option<String> {
        let k = format!("{k}=");
        self.file("environ").split(|&b| b == 0).find_map(|kv| kv.strip_prefix(k.as_bytes()).map(|v| String::from_utf8_lossy(v).into_owned()))
    }

    /// Its environment has one of `want` (whole `K=V` entries), without decoding the rest: scope joins ask it of every
    /// process on the host
    pub(super) fn has_env(&self, want: &[String]) -> bool {
        env_matches(&self.file("environ"), want)
    }

    pub fn alive(&self) -> bool {
        Path::new(&format!("/proc/{}", self.0)).exists() && !self.zombie()
    }

    pub fn zombie(&self) -> bool {
        self.stat().is_some_and(|s| s.state == 'Z')
    }

    pub fn ppid(&self) -> u32 {
        self.stat().map_or(0, |s| s.ppid)
    }

    /// The process this id belongs to: /proc/<id> answers for a thread's id too (only a listing of /proc leaves threads
    /// out). The id itself when it is gone.
    pub fn tgid(&self) -> u32 {
        String::from_utf8_lossy(&self.file("status")).lines().find_map(|l| l.strip_prefix("Tgid:")?.trim().parse().ok()).unwrap_or(self.0)
    }

    pub fn stat(&self) -> Option<Stat> {
        Stat::parse(&String::from_utf8_lossy(&self.file("stat")))
    }

    /// Its cgroup (v2) path under /sys/fs/cgroup
    pub fn cgroup(&self) -> Option<String> {
        String::from_utf8_lossy(&self.file("cgroup")).lines().find_map(|l| l.strip_prefix("0::").map(str::to_string))
    }

    pub fn status(&self, key: &str) -> Option<String> {
        String::from_utf8_lossy(&self.file("status")).lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':').map(|v| v.trim().to_string()))
    }

    pub fn mountinfo(&self) -> String {
        String::from_utf8_lossy(&self.file("mountinfo")).into_owned()
    }
}

fn env_matches(env: &[u8], want: &[String]) -> bool {
    env.split(|&b| b == 0).any(|v| want.iter().any(|s| v == s.as_bytes()))
}

#[cfg(test)]
mod env_tests {
    use super::env_matches;

    #[test]
    fn scope_membership_requires_a_whole_variable() {
        let want = ["DPREFIX=/sim/one".into(), "SIMULATOR_UDID=abc".into()];
        assert!(env_matches(b"OTHER=\xff\0DPREFIX=/sim/one\0", &want));
        assert!(env_matches(b"SIMULATOR_UDID=abc", &want));
        assert!(!env_matches(b"DPREFIX=/sim/one-two\0A64_DPREFIX=/sim/one\0SIMULATOR_UDID=ab\0", &want));
    }
}

fn split0(b: &[u8]) -> Vec<String> {
    b.split(|c| *c == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}

/// The process (comm `comm`) is alive, not a zombie, and still that program
pub fn is(pid: u32, comm: &str) -> bool {
    let p = Proc(pid);
    p.comm() == comm && !p.zombie()
}

pub fn pidfile(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Raises this process's soft open-files limit to its hard one, at most CAP, and returns the hard limit (None when
/// getrlimit fails). Children inherit it: Darling's processes, Swift Build's tasks and SwiftPM's compiles open more
/// than the usual 1024. Only root could raise the hard limit; callers say what to do when it is too low.
pub fn raise_nofile(cap: u64) -> Option<u64> {
    let (soft, hard) = nofile_limits()?;
    let want = hard.min(cap);
    if soft < want {
        let r = libc::rlimit { rlim_cur: want as libc::rlim_t, rlim_max: hard as libc::rlim_t };
        // SAFETY: a plain libc call on a local struct
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &r) };
    }
    Some(hard)
}

/// This process's open-files limits: (soft, hard)
pub fn nofile_limits() -> Option<(u64, u64)> {
    let mut r = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: a plain libc call on a local struct
    (unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) } == 0).then_some((r.rlim_cur as u64, r.rlim_max as u64))
}

pub fn kill(pid: u32, sig: i32) {
    // SAFETY: plain libc call
    unsafe { libc::kill(pid as i32, sig) };
}

/// A pidfd of `pid` (pidfd_open): it keeps naming that process after its pid is reused, and polls readable once the
/// process ends. Err(ENOSYS) on a kernel before 5.3.
pub fn pidfd(pid: u32) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    let pid = libc::pid_t::try_from(pid).map_err(|_| std::io::Error::from_raw_os_error(libc::ESRCH))?;
    // SAFETY: pidfd_open takes a pid and no flags; a successful call returns a new descriptor, owned from here on
    match unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } {
        -1 => Err(std::io::Error::last_os_error()),
        fd => Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) }),
    }
}

/// Waits up to `timeout` for any of `procs` to end (not at all when one has already); a kernel without pidfds sleeps
/// the whole `timeout`
pub fn wait_any(procs: &[ProcId], timeout: std::time::Duration) {
    use std::os::fd::AsRawFd;
    let mut fds = vec![];
    for &p in procs {
        // (opened first: a process that ends after this check still wakes the poll)
        fds.extend(pidfd(p.pid).ok());
        if !p.alive() {
            return;
        }
    }
    if fds.is_empty() {
        std::thread::sleep(timeout);
        return;
    }
    let mut pollfds: Vec<_> = fds.iter().map(|fd| libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
    // SAFETY: pollfds is writable for the stated number of elements.
    unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, timeout.as_millis().min(i32::MAX as u128) as i32) };
}

/// Sends SIGTERM to `p` if `matches` says it is the process meant. It is pinned (a pidfd) before the check, so a stale
/// pidfile or a pid reused between reading /proc and the signal never selects another process; a kernel without pidfds
/// checks its start time instead.
pub(crate) fn end_if(p: &Proc, matches: impl FnOnce(&Proc) -> bool) {
    use std::os::fd::AsRawFd;
    if p.0 <= 1 || p.0 == std::process::id() {
        return;
    }
    match pidfd(p.0) {
        Ok(fd) => {
            if matches(p) {
                // SAFETY: the pidfd still refers to the original task. No siginfo or flags.
                unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), libc::SIGTERM, std::ptr::null::<libc::siginfo_t>(), 0) };
            }
        }
        Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => {
            let Some(id) = ProcId::of(p.0) else { return };
            if matches(p) && id.alive() {
                kill(p.0, libc::SIGTERM);
            }
        }
        Err(_) => {}
    }
}

/// Same file: text, else both resolved (a socket already gone compares by its directory)
pub fn same_path(a: &Path, b: &Path) -> bool {
    a == b || {
        let canon = |p: &Path| std::fs::canonicalize(p).ok().or_else(|| Some(std::fs::canonicalize(p.parent()?).ok()?.join(p.file_name()?)));
        matches!((canon(a), canon(b)), (Some(x), Some(y)) if x == y)
    }
}

pub fn realpath(p: &Path) -> PathBuf {
    crate::devlife::realpath(p)
}

/// A caller (for instance a shell in a cleanup trap) can ignore or block SIGTERM.
/// Both survive exec and setsid. A later stop's SIGTERM would then do nothing and
/// leave jetsam, simaudio and mDNS running through every subsequent boot.
pub(super) fn enable_stop_signal() -> std::io::Result<()> {
    // SAFETY: the boot runs in its own process. Restore only the signal stop uses,
    // before starting any threads or children. The sets are initialized before use.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut term = std::mem::zeroed();
        libc::sigemptyset(&mut term);
        libc::sigaddset(&mut term, libc::SIGTERM);
        let err = libc::pthread_sigmask(libc::SIG_UNBLOCK, &term, std::ptr::null_mut());
        if err != 0 {
            return Err(std::io::Error::from_raw_os_error(err));
        }
    }
    Ok(())
}

/// Starts `cmd` so that it is not this process's child (no zombie, and a stop that ends this process's children
/// spares it): fork twice, the grandchild runs `cmd`, `setsid` makes it a session of its own, `oom` gives it (and
/// what it starts) the highest OOM score. Returns its pid.
pub fn spawn_detached(cmd: &mut Command, setsid: bool, oom: bool) -> std::io::Result<u32> {
    let mut fds = [0; 2];
    // SAFETY: plain libc calls; the closure runs in the forked child and only makes async-signal-safe calls
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let w = fds[1];
        cmd.pre_exec(move || {
            if oom {
                let fd = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY);
                if fd >= 0 {
                    libc::write(fd, b"1000".as_ptr().cast(), 4);
                    libc::close(fd);
                }
            }
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => {
                    if setsid {
                        libc::setsid();
                    }
                    Ok(())
                }
                pid => {
                    libc::write(w, (&pid as *const i32).cast(), 4);
                    libc::_exit(0)
                }
            }
        });
    }
    let r = cmd.spawn();
    // SAFETY: our copy of the write end
    unsafe { libc::close(fds[1]) };
    let mut pid = 0i32;
    let got = r.map(|mut c| {
        let _ = c.wait();
        // SAFETY: reads 4 bytes into pid
        unsafe { libc::read(fds[0], (&mut pid as *mut i32).cast(), 4) }
    });
    // SAFETY: our read end
    unsafe { libc::close(fds[0]) };
    match got? {
        4 => Ok(pid as u32),
        _ => Err(std::io::Error::other("detached spawn: no pid")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn a_threads_id_names_its_process() {
        let me = std::process::id();
        let tid = std::thread::spawn(|| {
            // SAFETY: gettid has no preconditions
            let tid = unsafe { libc::gettid() } as u32;
            assert_eq!(Proc(tid).tgid(), std::process::id());
            tid
        });
        assert_ne!(tid.join().unwrap(), me);
        assert_eq!(Proc(me).tgid(), me);
    }

    #[test]
    fn proc_ids_tell_a_reused_pid_and_read_back_their_text() {
        let me = ProcId::of(std::process::id()).unwrap();
        assert!(me.alive());
        assert!(!ProcId { start: me.start + 1, ..me }.alive());
        assert_eq!(me.to_string().parse::<ProcId>().unwrap(), me);
        assert_eq!("12:345".parse::<ProcId>().unwrap(), ProcId { pid: 12, start: 345 });
        for bad in ["bad", "12", "12:", ":3", "-1:3", "1:2:3"] {
            assert!(bad.parse::<ProcId>().is_err(), "{bad}");
        }
        assert_eq!(ProcId::from_i64(12, 345), Some(ProcId { pid: 12, start: 345 }));
        assert_eq!(ProcId::from_i64(-1, 345), None);
        assert_eq!(ProcId::from_i64(1 << 40, 345), None);
        assert_eq!(ProcId::from_i64(12, -1), None);
        let mut child = Command::new("cat").stdin(std::process::Stdio::piped()).spawn().unwrap();
        let id = ProcId::of(child.id()).unwrap();
        drop(child.stdin.take());
        while ProcId::of(child.id()).is_some() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!id.alive(), "a zombie is gone");
        child.wait().unwrap();
    }

    /// a command with spaces and parentheses ends at the last ')'; a zombie has ended
    #[test]
    fn stat_fields() {
        let line = "42 (a) b (c)) Z 7 9 9 0 -1 4194560 1 0 0 0 5 6 0 0 20 0 1 0 12345 0 0";
        let s = Stat::parse(line).unwrap();
        assert_eq!(s, Stat { comm: "a) b (c)".into(), state: 'Z', ppid: 7, pgid: 9, ticks: 11, start: 12345 });
        assert!(s.gone() && Stat::parse("42 (x) S 1").is_none());
        let me = Proc(std::process::id()).stat().unwrap();
        assert_eq!(Some(me.start), ProcId::of(std::process::id()).map(|p| p.start));
        assert!(!me.gone() && boot_time() > 1e9 && hz() >= 1.0);
    }

    /// a take waiting for a pool member's reset wakes when the worker ends, not at the end of its wait
    #[test]
    fn wait_any_wakes_when_a_process_ends() {
        use std::time::{Duration, Instant};
        let mut child = Command::new("sleep").arg("0.2").spawn().unwrap();
        let id = ProcId::of(child.id()).unwrap();
        let t0 = Instant::now();
        wait_any(&[id], Duration::from_secs(30));
        assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
        child.wait().unwrap();
        // one that is gone already (a reused pid is another process): at once
        let t0 = Instant::now();
        wait_any(&[ProcId { start: id.start + 1, ..ProcId::of(std::process::id()).unwrap() }], Duration::from_secs(30));
        assert!(t0.elapsed() < Duration::from_secs(20));
        assert!(pidfd(u32::MAX).is_err());
    }

    #[test]
    fn boot_services_can_be_stopped_even_in_a_cleanup_trap() {
        // Change the child's signal handling only. An ignored or blocked TERM
        // would let the shell reach exit 0 instead of terminating on the signal.
        let mut child = Command::new("sh");
        child.args(["-c", "kill -TERM $$; exit 0"]);
        // SAFETY: async-signal-safe calls in the child before exec.
        unsafe {
            child.pre_exec(|| {
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
                let mut term = std::mem::zeroed();
                libc::sigemptyset(&mut term);
                libc::sigaddset(&mut term, libc::SIGTERM);
                libc::pthread_sigmask(libc::SIG_BLOCK, &term, std::ptr::null_mut());
                enable_stop_signal()
            });
        }
        assert_eq!(child.status().unwrap().signal(), Some(libc::SIGTERM));
    }
}
