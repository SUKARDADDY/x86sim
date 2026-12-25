//! A phone's clock at another speed (`x86sim clock`; linux/arm64jit/clock.cpp, which says how). With the
//! device feature "clock" (off by default) a boot makes <device>/clock, and every process of the phone reads its clocks
//! and times its waits through it. The phone's clock is the real one minus a lag: slowed, it falls behind, and stays
//! behind at speed 1 again until it caught up (or until the next start). The file is there exactly while the phone's boot
//! has the clock.
use crate::instance::Instance;
use anyhow::{bail, Context, Result};
use memmap2::MmapMut;
use std::path::{Path, PathBuf};
use std::sync::atomic::{fence, AtomicU64, Ordering};
use std::time::Duration;

/// The speeds a phone can be set to
const SPEEDS: std::ops::RangeInclusive<f64> = 0.05..=1.0;
/// A phone catches up at twice real time, and takes at least this long (ns)
const CATCH_UP: i64 = 100_000_000;

// The file, u64s: the magic, `cur` (its lowest bit: which of the two pairs is good), the pairs. A pair is two stretches of
// constant speed, the one before `now.r0` and the one from it on.
const MAGIC: u64 = u64::from_le_bytes(*b"64CLOCK1");
const WORDS: usize = 2 + 2 * 6;
const ONE: u64 = 1 << 20;
/// How far ahead a change is set (ns), so that every process changes speed at the same moment
const AHEAD: u64 = 10_000_000;

/// A stretch of constant speed from r0 (ns, CLOCK_MONOTONIC): the lag then (ns) and the speed * 2^20
#[derive(Debug, Clone, Copy, PartialEq)]
struct Stretch {
    r0: u64,
    lag0: i64,
    q: u64,
}

impl Stretch {
    fn lag(&self, n: u64) -> i64 {
        self.lag0 + (((n.wrapping_sub(self.r0) as i64) as i128 * (ONE as i128 - self.q as i128)) >> 20) as i64
    }
}

fn mono() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: writes the timespec
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

fn path(dir: &Path) -> PathBuf {
    dir.join("clock")
}

/// At a boot: a new clock on real time if the feature is on (its path, for the phone's processes), else none
pub fn boot(dir: &Path) -> Result<Option<PathBuf>> {
    let p = path(dir);
    if !crate::features::load(dir).enabled("clock") {
        let _ = std::fs::remove_file(&p);
        return Ok(None);
    }
    let one = [0, 0, ONE];
    let words = [&[MAGIC, 0][..], &one, &one, &one, &one].concat();
    let new = p.with_extension("new");
    std::fs::write(&new, words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()).with_context(|| new.display().to_string())?;
    std::fs::rename(&new, &p)?;
    Ok(Some(p))
}

struct File {
    m: MmapMut,
    f: std::fs::File,
}

impl File {
    fn open(dir: &Path) -> Option<File> {
        let f = std::fs::OpenOptions::new().read(true).write(true).open(path(dir)).ok()?;
        // SAFETY: the words are only used as atomics
        let m = unsafe { MmapMut::map_mut(&f) }.ok()?;
        let c = File { m, f };
        (c.m.len() >= WORDS * 8 && c.word(0).load(Ordering::Relaxed) == MAGIC).then_some(c)
    }

    fn word(&self, i: usize) -> &AtomicU64 {
        assert!((i + 1) * 8 <= self.m.len());
        // SAFETY: aligned (a page) and inside the mapping
        unsafe { &*(self.m.as_ptr() as *const AtomicU64).add(i) }
    }

    fn pair(&self) -> (Stretch, Stretch) {
        loop {
            let c = self.word(1).load(Ordering::Acquire);
            let at = 2 + 6 * (c & 1) as usize;
            let w: [u64; 6] = std::array::from_fn(|k| self.word(at + k).load(Ordering::Relaxed));
            fence(Ordering::Acquire);
            if self.word(1).load(Ordering::Relaxed) == c {
                let s = |k: usize| Stretch { r0: w[k], lag0: w[k + 1] as i64, q: w[k + 2] };
                return (s(0), s(3));
            }
        }
    }

    fn at(&self, n: u64) -> Stretch {
        let (before, now) = self.pair();
        if n >= now.r0 { now } else { before }
    }

    /// Writes the pair that is not in use, then makes it the good one; not if `now` is about to begin: a clock read since
    /// would go back
    fn put(&self, before: Stretch, now: Stretch) -> bool {
        let c = self.word(1).load(Ordering::Relaxed);
        fence(Ordering::Release);
        let at = 2 + 6 * ((c + 1) & 1) as usize;
        for (k, w) in [before.r0, before.lag0 as u64, before.q, now.r0, now.lag0 as u64, now.q].into_iter().enumerate() {
            self.word(at + k).store(w, Ordering::Relaxed);
        }
        let in_time = mono() + AHEAD / 2 < now.r0;
        if in_time {
            self.word(1).store(c + 1, Ordering::Release);
        }
        in_time
    }

    /// A new speed (`q` of the lag then) from a moment ahead, which it waits for; the stretch that begins there
    fn set(&self, q: impl Fn(i64) -> u64) -> Stretch {
        loop {
            let n = mono();
            let r0 = n + AHEAD;
            let (_, next) = self.pair();
            if (n..=r0).contains(&next.r0) {
                sleep_until(next.r0); // the end of a catch-up comes first
                continue;
            }
            let before = self.at(n);
            let lag0 = before.lag(r0);
            let now = Stretch { r0, lag0, q: q(lag0) };
            if self.put(before, now) {
                sleep_until(r0);
                return now;
            }
        }
    }

    fn catch_up(&self) {
        while self.lag() != 0 {
            let long = |lag: i64| lag.abs().max(CATCH_UP);
            // (rounded down: the last step, under 1 us, goes forward)
            let fast = self.set(|lag| (ONE as i128 + (lag as i128 * ONE as i128).div_euclid(long(lag) as i128)) as u64);
            if self.put(fast, Stretch { r0: fast.r0 + long(fast.lag0) as u64, lag0: 0, q: ONE }) {
                break;
            }
        }
    }

    /// How far the phone's clock is behind real time
    fn lag(&self) -> i64 {
        let n = mono();
        self.at(n).lag(n)
    }

    /// One writer at a time (the lock goes with the file)
    fn lock(&self) -> Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: a file this owns
        anyhow::ensure!(unsafe { libc::flock(self.f.as_raw_fd(), libc::LOCK_EX) } == 0, "locking the clock: {}", std::io::Error::last_os_error());
        Ok(())
    }
}

fn sleep_until(n: u64) {
    while let Some(left) = n.checked_sub(mono()).filter(|l| *l > 0) {
        std::thread::sleep(Duration::from_nanos(left));
    }
}

/// The phone's date, as seconds since 1970 ([`crate::now`] on the phone's clock)
pub fn date(dir: &Path) -> f64 {
    crate::now() - File::open(dir).map_or(0, |c| c.lag()) as f64 / 1e9
}

/// How long the phone takes for `d` of its own time (a touch's moves come at the pace its clock goes)
pub fn real(dir: &Path, d: Duration) -> Duration {
    File::open(dir).map_or(d, |c| d.mul_f64(ONE as f64 / c.at(mono()).q as f64))
}

/// One line: how fast the phone's clock goes and how far it is behind
pub fn status(inst: &Instance) -> String {
    let c = File::open(&inst.dir).filter(|_| crate::devlife::running(&inst.dir)); // (a phone that is off keeps its last one)
    let Some(c) = c else { return "real time".into() };
    let n = mono();
    let s = c.at(n);
    let (speed, lag) = ((s.q as f64 / ONE as f64 * 1e4).round() / 1e4, s.lag(n));
    match lag {
        0 => format!("speed {speed}"),
        _ => format!("{} {speed}, {:.3} s behind real time", if speed > 1.0 { "catching up at" } else { "speed" }, lag as f64 / 1e9),
    }
}

fn active(inst: &Instance) -> Result<File> {
    anyhow::ensure!(crate::devlife::running(&inst.dir), "{} is off: its clock starts on real time (x86sim start)", inst.name);
    let Some(c) = File::open(&inst.dir) else {
        bail!("{} runs on real time: its clock can be slowed when it started with the feature \"clock\" (x86sim aot features set clock on, then x86sim restart)", inst.name);
    };
    c.lock()?;
    Ok(c)
}

/// Every clock and timer of the phone at `speed` of real time, from now on
pub fn set(inst: &Instance, speed: f64) -> Result<()> {
    anyhow::ensure!(SPEEDS.contains(&speed), "speed: {} to {}, not {speed}", SPEEDS.start(), SPEEDS.end());
    active(inst)?.set(|_| (speed * ONE as f64).round() as u64);
    Ok(())
}

/// Brings the phone's clock back to real time without a restart: it runs twice as fast until it is there, then at 1 by
/// itself. Returns when that has begun.
pub fn catch_up(inst: &Instance) -> Result<()> {
    active(inst)?.catch_up();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The layout clock.cpp reads, and a clock that goes on without a step through every change of speed
    #[test]
    fn slows_and_catches_up_without_a_step() {
        let dir = crate::aot::scratch().join(format!("clock-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        const AT: Duration = Duration::from_millis(100);
        assert_eq!((boot(&dir).unwrap(), real(&dir, AT)), (None, AT));
        crate::features::set(&dir, "clock", true).unwrap();
        let p = boot(&dir).unwrap().unwrap();
        let words: Vec<u64> = std::fs::read(&p).unwrap().chunks(8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).collect();
        assert_eq!((words.len(), words[0], words[1], &words[2..5]), (14, 0x314b434f4c433436, 0, &[0, 0, 1 << 20][..]));
        let c = File::open(&dir).unwrap();
        assert_eq!(c.lag(), 0);
        for speed in [0.5, 0.25, 1.0] {
            c.set(|_| (speed * ONE as f64) as u64);
            assert!((real(&dir, AT).as_secs_f64() * speed - 0.1).abs() < 1e-6);
            let (before, now) = c.pair();
            assert_eq!(before.lag(now.r0), now.lag(now.r0), "a step at the change to {speed}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(c.lag() > 20_000_000, "20 ms at 0.5 and at 0.25");
        c.catch_up();
        let (fast, end) = c.pair();
        assert!(fast.q > ONE && (0..1000).contains(&fast.lag(end.r0)) && (end.lag0, end.q) == (0, ONE));
        c.set(|_| ONE / 2); // in the middle of it
        c.catch_up();
        sleep_until(c.pair().1.r0);
        assert_eq!((c.at(mono()).q, c.lag()), (ONE, 0));
        crate::features::set(&dir, "clock", false).unwrap();
        assert!(boot(&dir).unwrap().is_none() && File::open(&dir).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
