//! Pausing a running device: every process of its boot runs in one systemd scope (boot::container::scope; the guests
//! and Darling's loaders are moved in by join_scope), and cgroup v2 freezes a cgroup as a whole. A paused phone takes
//! no CPU and keeps its memory, so it resumes where it was, at once, with no boot. The GPU helper (mtlvk) runs outside
//! the scope (one helper may serve several phones) and keeps serving the others.
//!
//! The freeze is the cgroup's own `cgroup.freeze` (not `systemctl freeze`, which needs systemd 254), so the state
//! lives in the kernel: whoever asks sees it, and it ends with the scope. A stop thaws first (instance::stop_container):
//! `darling shutdown` talks to a darlingserver that has to answer. Only a phone at its home screen can be paused: the
//! boot's stall watch (bootwatch) would read a frozen boot as stalled and restart it.
//!
//! A phone that stays paused gives its memory back too: PAGE_OUT_AFTER later its anonymous and shared pages go to zram
//! (`memory.reclaim`; page_out), where they take about a quarter of the room, and come back page by page as the
//! resumed phone touches them.
use crate::instance::{Instance, Monitor, Phase};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// The scope's cgroup directory of the boot recorded in `st`, while it exists
fn scope_dir(st: &Path) -> Option<PathBuf> {
    let d = crate::oom::cgroup_dir(&crate::oom::unit(st)?);
    d.join("cgroup.freeze").exists().then_some(d)
}

/// The device whose state dir is `st` is paused (its scope frozen, or freezing)
pub fn paused(st: &Path) -> bool {
    scope_dir(st).is_some_and(|d| paused_dir(&d))
}

fn paused_dir(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("cgroup.freeze")).is_ok_and(|v| v.trim() == "1")
}

/// `frozen` of a cgroup.events file: every process of the cgroup is stopped
fn frozen(events: &str) -> Option<bool> {
    events.lines().find_map(|l| l.strip_prefix("frozen ")).map(|v| v.trim() == "1")
}

/// Freezes (`on`) or thaws the scope and waits up to 5 s for the kernel to say it is done
fn set(dir: &Path, on: bool) -> Result<()> {
    std::fs::write(dir.join("cgroup.freeze"), if on { "1" } else { "0" }).with_context(|| format!("writing {}", dir.join("cgroup.freeze").display()))?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(5) {
        if std::fs::read_to_string(dir.join("cgroup.events")).ok().as_deref().and_then(frozen) == Some(on) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // freezing waits for every task to reach a stop point (one in an uninterruptible disk read takes a moment): the
    // freeze is set and completes by itself
    if on {
        tracing::warn!("{}: not every process stopped within 5 s; the freeze completes when they do", dir.display());
        return Ok(());
    }
    bail!("{}: did not thaw within 5 s", dir.display())
}

/// How long a phone stays paused before its memory goes to zram: one resumed sooner (a pool's member taken again at
/// once) finds it in RAM
const PAGE_OUT_AFTER: Duration = Duration::from_secs(60);
/// Bytes asked for at once: a resume ends the paging after at most this much
const PAGE_OUT_STEP: u64 = 64 << 20;

/// A detached `x86sim ctl boot pageout DIR` (page_out): it outlives the CLI call or the pool worker that paused the
/// phone, and runs outside its scope, which is frozen
fn page_out_later(dir: &Path) {
    if !pages_out(dir) {
        return;
    }
    let mut c = crate::aot::tool("ctl");
    c.args(["boot", "pageout"]).arg(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Err(e) = crate::boot::proc::spawn_detached(&mut c, true, false) {
        tracing::warn!("{}: its memory stays in RAM while it is paused: {e}", dir.display());
    }
}

/// The scope may swap (X86SIM_DEVICE_SWAP, its MemorySwapMax) and all swap is zram: on a disk a resume would wait for
/// every page
fn pages_out(dir: &Path) -> bool {
    let swaps = crate::limits::swaps();
    !swaps.is_empty() && swaps.iter().all(|s| s.1) && crate::fsx::read(dir.join("memory.swap.max")).trim() != "0"
}

/// The bytes only swap can take, from a memory.stat (the page cache stays: the kernel drops it when it needs room)
fn swappable(stat: &str) -> u64 {
    stat.lines().filter_map(|l| l.strip_prefix("anon ").or_else(|| l.strip_prefix("shmem "))).filter_map(|v| v.trim().parse::<u64>().ok()).sum()
}

/// Waits until the phone was paused for `d`; false as soon as it is resumed or gone (the kernel wakes a poll of
/// cgroup.events when `frozen` or `populated` changes)
fn stays_paused(dir: &Path, d: Duration) -> bool {
    use std::io::{Read, Seek};
    use std::os::fd::AsRawFd;
    let Ok(mut f) = std::fs::File::open(dir.join("cgroup.events")) else { return false };
    let end = Instant::now() + d;
    while paused_dir(dir) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        // (a read arms the next wake)
        if f.rewind().and_then(|_| f.read_to_string(&mut String::new())).is_err() {
            return false;
        }
        let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
        // SAFETY: one valid pollfd
        unsafe { libc::poll(&mut p, 1, left.as_millis() as i32 + 1) };
    }
    false
}

/// `x86sim ctl boot pageout DIR`: the memory of the phone whose scope is `dir` goes to zram once it stayed paused for
/// PAGE_OUT_AFTER. A tenth of the swap stays free for the running phones. Ends when the phone is resumed.
pub fn page_out(dir: &Path) {
    if !pages_out(dir) || !stays_paused(dir, PAGE_OUT_AFTER) {
        return;
    }
    let file = dir.join("memory.reclaim");
    let before = swappable(&crate::fsx::read(dir.join("memory.stat")));
    let mut left = before;
    // anonymous and shared pages only (Linux 6.16); "200" prefers them (6.11). An older kernel takes neither: it
    // would drop the page cache first, which the resumed phone reads back from the disk
    let mut only = "max";
    while left > 0 && paused_dir(dir) {
        let (free, total) = crate::limits::swap_mb();
        if free < total / 10.0 {
            break;
        }
        let n = left.min(PAGE_OUT_STEP);
        match std::fs::write(&file, format!("{n} swappiness={only}")) {
            Ok(()) => left -= n,
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) && only == "max" => only = "200",
            // EAGAIN: less than asked could go (the rest is in use by the kernel, or there is no more)
            Err(_) => break,
        }
    }
    let after = swappable(&crate::fsx::read(dir.join("memory.stat")));
    tracing::info!("{}: paused, {} MB of its memory to zram", dir.display(), before.saturating_sub(after) >> 20);
}

/// The running device's scope, or why it cannot be paused / resumed
fn running_scope(inst: &Instance, what: &str) -> Result<PathBuf> {
    let s = Monitor::default().poll(std::slice::from_ref(inst)).into_iter().next().context("no status")?;
    match s.phase {
        Phase::Off => bail!("{}{}", inst.name, crate::ax::OFF_MARK),
        Phase::Stopping => bail!("{} is stopping", inst.name),
        Phase::Starting | Phase::Running if !s.home && !paused(&s.state_dir) => bail!("{} is still starting: {what} it once it reached its home screen", inst.name),
        _ => {}
    }
    scope_dir(&s.state_dir).with_context(|| format!("{} runs without its own systemd scope (no systemd user manager, or X86SIM_IO_MAX=0): it cannot be paused", inst.name))
}

/// Pauses a running device; false when it was paused already
pub fn pause(inst: &Instance) -> Result<bool> {
    let dir = running_scope(inst, "pause")?;
    if paused_dir(&dir) {
        return Ok(false);
    }
    set(&dir, true)?;
    page_out_later(&dir);
    tracing::info!(device = %inst.name, "paused");
    Ok(true)
}

/// Resumes a paused device; false when it was not paused
pub fn resume(inst: &Instance) -> Result<bool> {
    let dir = running_scope(inst, "resume")?;
    if !paused_dir(&dir) {
        return Ok(false);
    }
    set(&dir, false)?;
    tracing::info!(device = %inst.name, "resumed");
    Ok(true)
}

/// Thaws the boot recorded in `st` if it is paused (before a stop); quiet
pub fn thaw(st: &Path) {
    if let Some(dir) = scope_dir(st).filter(|d| paused_dir(d)) {
        if let Err(e) = set(&dir, false) {
            tracing::warn!("thawing before the stop: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_frozen_from_events() {
        assert_eq!(frozen("populated 1\nfrozen 1\n"), Some(true));
        assert_eq!(frozen("populated 1\nfrozen 0\n"), Some(false));
        assert_eq!(frozen("populated 0\n"), None);
    }

    #[test]
    fn counts_what_only_swap_takes() {
        assert_eq!(swappable("anon 4096\nfile 999\nshmem 8192\nshmem_thp 7\nanon_thp 5\ninactive_anon 3\n"), 12288);
        assert_eq!(swappable(""), 0);
    }

    /// A phone resumed (or gone) while the page-out waits keeps its memory in RAM
    #[test]
    fn a_resumed_phone_is_not_paged_out() {
        let d = std::env::temp_dir().join(format!("x86sim-pageout-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(!stays_paused(&d, Duration::ZERO));
        std::fs::write(d.join("cgroup.events"), "populated 1\nfrozen 1\n").unwrap();
        std::fs::write(d.join("cgroup.freeze"), "1\n").unwrap();
        assert!(stays_paused(&d, Duration::ZERO));
        std::fs::write(d.join("cgroup.freeze"), "0\n").unwrap();
        assert!(!stays_paused(&d, Duration::from_secs(60)));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_device_without_a_scope_is_not_paused() {
        let d = std::env::temp_dir().join(format!("x86sim-pause-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(!paused(&d));
        // a recorded scope that no longer exists (the phone stopped some other way)
        crate::oom::record_scope(&d, "x86sim-1");
        assert!(!paused(&d));
        thaw(&d);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
