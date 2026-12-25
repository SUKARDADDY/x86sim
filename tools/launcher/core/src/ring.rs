//! Reader for host/simfb's shared-memory frame ring (<rundir>/x86sim-<device>-simfb.ring, linked as $SIMFB_RING_LINUX;
//! layout: docs/protocols/SIMFB.md and host/simfb/simfb.c). Frames are BGRA; `latest` copies the newest slot and checks
//! its seq afterwards (torn read -> None). `wait` sleeps on the header's seq word with a futex (version-2 rings). The
//! fallback is the framebuffer.bgra dump ({w, h, stride, seq} u32 + rows) simfb writes every 2 s ([`latest_frame`]).
//!
//! The seq words simfb writes while a reader copies (the header's seq and latest, a slot record's seq) are read as
//! atomics, the slot's seq again after an acquire fence once its pixels are copied (a seqlock): read as plain bytes of
//! a `&[u8]`, the compiler may take the slice for unchanging and reuse the first read for the check.
use memmap2::{Mmap, MmapMut};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HDR: usize = 4096;

pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub seq: u64,
    pub t_ns: u64,
    pub bgra: Vec<u8>,
}

impl Frame {
    /// The frame upright as an RGB PNG. `rot`: the panel's mounting (as hid::unrotate; the viewer's convert turns it
    /// the same way): 270 = shown a quarter clockwise, 90 = counter-clockwise.
    pub fn png(&self, rot: u32) -> anyhow::Result<Vec<u8>> {
        self.png_reduced(rot, 1)
    }

    /// The frame as an RGB PNG, `div` times smaller (each output pixel the mean of its div x div box; a partial box at
    /// the right / bottom edge averaged over the pixels it has)
    pub fn png_reduced(&self, rot: u32, div: u32) -> anyhow::Result<Vec<u8>> {
        let (ow, oh, rgb) = self.rgb(rot, div);
        png_rgb(&rgb, ow, oh)
    }

    /// (width, height, RGB rows) of the frame turned by `rot` and reduced by `div` (png_reduced)
    pub fn rgb(&self, rot: u32, div: u32) -> (usize, usize, Vec<u8>) {
        let (w, h, s) = (self.w as usize, self.h as usize, self.stride as usize);
        let px = |x: usize, y: usize| {
            let o = y * s + x * 4;
            [self.bgra[o + 2], self.bgra[o + 1], self.bgra[o]]
        };
        let (ow, oh) = if rot % 180 == 90 { (h, w) } else { (w, h) };
        let mut rgb = Vec::with_capacity(ow * oh * 3);
        for yo in 0..oh {
            for xo in 0..ow {
                rgb.extend_from_slice(&match rot % 360 {
                    270 => px(yo, h - 1 - xo),
                    90 => px(w - 1 - yo, xo),
                    180 => px(w - 1 - xo, h - 1 - yo),
                    _ => px(xo, yo),
                });
            }
        }
        if div <= 1 {
            return (ow, oh, rgb);
        }
        let d = div as usize;
        let (rw, rh) = (ow.div_ceil(d), oh.div_ceil(d));
        let mut red = Vec::with_capacity(rw * rh * 3);
        for by in 0..rh {
            let ys = by * d..((by + 1) * d).min(oh);
            for bx in 0..rw {
                let xs = bx * d..((bx + 1) * d).min(ow);
                let n = (ys.len() * xs.len()) as u32;
                let mut sum = [0u32; 3];
                for y in ys.clone() {
                    for x in xs.clone() {
                        let o = (y * ow + x) * 3;
                        for c in 0..3 {
                            sum[c] += rgb[o + c] as u32;
                        }
                    }
                }
                red.extend(sum.map(|c| ((c + n / 2) / n) as u8));
            }
        }
        (rw, rh, red)
    }
}

/// A sparse sample of a frame for telling movement from noise ([`Sample::change`] over [`Sample::SHARE`]): the pixel
/// at every [`Sample::STEP`]th column of every STEP-th row, RGB. 1206x2622: 151 x 328 = ~50k samples, read in about a
/// millisecond.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    w: u32,
    h: u32,
    px: Vec<[u8; 3]>,
}

impl Sample {
    pub const STEP: usize = 8;
    /// A sample counts as changed when one of its channels moved by more than this (0-255): a fade of a few levels a
    /// frame stays under it until it adds up against the anchor (the frame movement was last seen on)
    pub const DIFF: u8 = 32;
    /// The screen moves when more than this share of the samples changed. Under it (measured on an iPhone 17 Pro): a
    /// text caret (0.016%), a 37 pt spinner (~0.075%), the status bar's clock turning a minute (at most ~0.17%). Over
    /// it: a push, a sheet, a scroll, a keyboard coming up, an alert (each well over 5%), a switch toggling (~0.4%), a
    /// 200 pt view moving (0.4-1%).
    pub const SHARE: f64 = 0.003;

    /// The sample of a frame (`px`: its BGRA rows, `f.stride` apart; `f.bgra` or Ring::latest_with's slice)
    pub fn of(f: &Frame, px: &[u8]) -> Sample {
        let (w, h, s) = (f.w as usize, f.h as usize, f.stride as usize);
        let mut v = Vec::with_capacity(w.div_ceil(Self::STEP) * h.div_ceil(Self::STEP));
        for y in (0..h).step_by(Self::STEP) {
            for x in (0..w).step_by(Self::STEP) {
                let o = y * s + x * 4;
                if let Some(p) = px.get(o..o + 3) {
                    v.push([p[2], p[1], p[0]]);
                }
            }
        }
        Sample { w: f.w, h: f.h, px: v }
    }

    /// The share of samples that changed between `self` and `b` (0.0 to 1.0); another size (a rotation) is 1.0
    pub fn change(&self, b: &Sample) -> f64 {
        if (self.w, self.h) != (b.w, b.h) || self.px.len() != b.px.len() {
            return 1.0;
        }
        if self.px.is_empty() {
            return 0.0;
        }
        let n = self.px.iter().zip(&b.px).filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > Self::DIFF)).count();
        n as f64 / self.px.len() as f64
    }

    /// Whether the screen moved from `self` to `b`: more than SHARE of the samples changed by more than DIFF (as ax's
    /// wait decides it; the tests pin the threshold with it)
    #[cfg(test)]
    pub fn moved(&self, b: &Sample) -> bool {
        self.change(b) > Self::SHARE
    }
}

/// RGB pixels as a PNG: every screenshot's encoder (CLI, MCP, marks, the hub's /screenshot, simctl io, compare).
/// Compression::Fast (fdeflate): a 1206x2622 home screen in ~17 ms instead of the default (Balanced) level's 250-600 ms,
/// for a file ~15% larger; at the MCP's one pixel per point 2 ms instead of 30-70 ms.
pub fn png_rgb(rgb: &[u8], w: usize, h: usize) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w as u32, h as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    e.write_header()?.write_image_data(rgb)?;
    Ok(out)
}

/// The longest a caller may wait for a fresh frame (Ring::latest_since): the hub's ?fresh=, MCP's fresh and the CLI's
/// --fresh=MS all go through it, so a caller cannot hold a hub connection thread for longer (GitHub #309 review)
pub const FRESH_MAX: std::time::Duration = std::time::Duration::from_secs(10);

pub struct Ring {
    pub path: PathBuf,
    mm: Option<Mmap>,
    ino: Option<(u64, u64)>,
    fx: Option<MmapMut>,
    stamped: Option<Instant>,
}

/// Load 1: header offset 48, u64: the wall time (CLOCK_REALTIME ns) until which a reader wants frames. Every read
/// (seq, latest, latest_with: a viewer, a settle, a screenshot) moves it to now + WANT_AHEAD; while it is past, simfb
/// publishes a changed screen at most once a second (the newest present is held and published then, or at once when a
/// reader comes back) instead of copying every frame no one looks at (~20% of backboardd's CPU under load).
const WANT_AT: usize = 48;
const WANT_AHEAD: Duration = Duration::from_secs(3);
/// header offset 56, u64: 1 while simfb holds a newer present unpublished; it publishes it within ~100 ms of a stamp,
/// so a reader that finds it set waits for that frame (at most HELD_WAIT) before reading pixels
const HELD_AT: usize = 56;
const HELD_WAIT: Duration = Duration::from_millis(250);

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
/// A u64 simfb stores atomically (a seq), read with acquire: what simfb wrote before storing it is visible after
fn seq_at(b: &[u8], o: usize) -> u64 {
    assert!(o.is_multiple_of(8) && o + 8 <= b.len());
    // SAFETY: an aligned u64 inside the mapping (pages are 4 KiB aligned); simfb writes it with atomic stores
    unsafe { (*(b.as_ptr().add(o) as *const std::sync::atomic::AtomicU64)).load(std::sync::atomic::Ordering::Acquire) }
}
/// The header's latest slot (a u32 simfb stores atomically), read with acquire
fn latest_at(b: &[u8]) -> usize {
    // SAFETY: offset 40 of the 4 KiB header, aligned
    unsafe { (*(b.as_ptr().add(40) as *const std::sync::atomic::AtomicU32)).load(std::sync::atomic::Ordering::Acquire) as usize }
}
/// After a slot's pixels were read: its seq now (the reads are ordered before it)
fn seq_after(b: &[u8], o: usize) -> u64 {
    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
    seq_at(b, o)
}

/// Slot `i`'s frame, copied; None: it holds none, or it was written again while it was copied
fn copy_slot(mm: &[u8], i: usize) -> Option<Frame> {
    let (o, slot_bytes) = (64 + 32 * i, u32_at(mm, 12) as usize);
    let seq = seq_at(mm, o);
    let t_ns = u64_at(mm, o + 8);
    let (w, h, stride) = (u32_at(mm, o + 16), u32_at(mm, o + 20), u32_at(mm, o + 24));
    let len = stride as usize * h as usize;
    if seq == 0 || len > slot_bytes {
        return None;
    }
    let base = HDR + i * slot_bytes;
    let bgra = mm.get(base..base + len)?.to_vec();
    (seq_after(mm, o) == seq).then_some(Frame { w, h, stride, seq, t_ns, bgra })
}

impl Ring {
    pub fn new(path: &Path) -> Ring {
        Ring { path: path.to_path_buf(), mm: None, ino: None, fx: None, stamped: None }
    }

    fn open(&mut self) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(st) = std::fs::metadata(&self.path) else {
            self.mm = None;
            return false;
        };
        let key = (st.dev(), st.ino());
        if let Some(mm) = &self.mm {
            if self.ino == Some(key) && mm.len() as u64 == st.len() {
                return true;
            }
        }
        if st.len() < HDR as u64 {
            return false;
        }
        let Ok(f) = std::fs::File::open(&self.path) else { return false };
        let Ok(mm) = (unsafe { Mmap::map(&f) }) else { return false };
        self.mm = Some(mm);
        self.ino = Some(key);
        self.fx = None;
        self.stamped = None;
        true
    }

    /// Marks frames as wanted for the next WANT_AHEAD (at most every 500 ms: one header store, no syscall but the first
    /// mapping). An older simfb leaves the word alone (it is padding there).
    fn stamp(&mut self) {
        if self.stamped.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) || !self.map_header_rw() {
            return;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let until = (now + WANT_AHEAD).as_nanos() as u64;
        let fx = self.fx.as_mut().unwrap();
        // SAFETY: an aligned u64 inside the mapped 4 KiB header; simfb only reads it
        unsafe { (*(fx.as_mut_ptr().add(WANT_AT) as *const std::sync::atomic::AtomicU64)).store(until, std::sync::atomic::Ordering::Relaxed) };
        self.stamped = Some(Instant::now());
    }

    /// After a stamp: if simfb holds a newer present, wait for it to be published (stamp first: the hold ends on it).
    fn take_held(&mut self) {
        let Some(mm) = self.mm.as_ref() else { return };
        if seq_at(mm, HELD_AT) == 1 {
            let seq = seq_at(mm, 32);
            self.wait(seq, HELD_WAIT);
        }
    }

    fn map_header_rw(&mut self) -> bool {
        if self.fx.is_none() {
            let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(&self.path) else { return false };
            let Ok(m) = (unsafe { memmap2::MmapOptions::new().len(HDR).map_mut(&f) }) else { return false };
            self.fx = Some(m);
        }
        true
    }

    /// The mapped ring, if it is one
    fn header(&mut self) -> Option<&Mmap> {
        if !self.open() {
            return None;
        }
        self.mm.as_ref().filter(|mm| &mm[..4] == b"SFBR")
    }

    pub fn seq(&mut self) -> u64 {
        if self.header().is_none() {
            return 0;
        }
        self.stamp();
        seq_at(self.mm.as_ref().unwrap(), 32)
    }

    /// Every slot's record that holds a frame: (seq, time_ns, age_us), in slot order
    pub fn slots(&mut self) -> Vec<(u64, u64, u32)> {
        self.slots_at().into_iter().map(|(_, s)| s).collect()
    }

    /// [`Ring::slots`] with each one's slot
    fn slots_at(&mut self) -> Vec<(usize, (u64, u64, u32))> {
        let Some(mm) = self.header() else { return vec![] };
        let n = (u32_at(mm, 8) as usize).min((HDR - 64) / 32);
        let rec = |o: usize| (seq_at(mm, o), u64_at(mm, o + 8), u32_at(mm, o + 28));
        (0..n).map(|i| (i, rec(64 + 32 * i))).filter(|(_, s)| s.0 != 0).collect()
    }

    /// simfb's present statistics (header offset 192, u64 each: submits, superseded,
    /// watchdog, copied, ready_at_submit, wait_ns, wait_max_ns, copy_ns, copy_max_ns, pid), None without a ring
    pub fn stats(&mut self) -> Option<[u64; 10]> {
        let mm = self.header()?;
        Some(std::array::from_fn(|i| u64_at(mm, 192 + 8 * i)))
    }

    pub fn size(&mut self) -> Option<(u32, u32)> {
        let mm = self.header()?;
        Some((u32_at(mm, 16), u32_at(mm, 20)))
    }

    pub fn latest(&mut self) -> Option<Frame> {
        if !self.open() {
            return None;
        }
        self.stamp();
        self.take_held();
        let mm = self.mm.as_ref().unwrap();
        if &mm[..4] != b"SFBR" {
            return None;
        }
        let nslots = u32_at(mm, 8) as usize;
        for _ in 0..4 {
            let seq = seq_at(mm, 32);
            let latest = latest_at(mm);
            if seq == 0 || latest >= nslots {
                return None;
            }
            if let Some(f) = copy_slot(mm, latest) {
                return Some(f);
            }
        }
        None
    }

    /// The oldest frame published after frame `seq` that the ring still holds; None: no newer one. A reader that asks
    /// on with the seq it got has every frame once and in order; it holds the last few, so a reader that comes too late
    /// finds a jump in seq: the frames it lost. A ring made anew (backboardd started again) begins with its newest.
    pub fn next(&mut self, seq: u64) -> Option<Frame> {
        if self.seq() < seq {
            return self.latest();
        }
        // (a slot written again while it was copied: the oldest is another one now)
        (0..4).find_map(|_| {
            let i = self.slots_at().into_iter().filter(|(_, s)| s.0 > seq).min_by_key(|(_, s)| s.0)?.0;
            copy_slot(self.mm.as_ref()?, i).filter(|f| f.seq > seq)
        })
    }

    /// Share: runs `f` on the newest slot in place, without copying the frame (a Frame whose `bgra` is empty; the pixels
    /// are the slice), and returns its result if the slot was not rewritten meanwhile (a torn read gives None).
    pub fn latest_with<R>(&mut self, f: impl FnOnce(&Frame, &[u8]) -> R) -> Option<R> {
        if !self.open() {
            return None;
        }
        self.stamp();
        self.take_held();
        let mm = self.mm.as_ref().unwrap();
        if &mm[..4] != b"SFBR" {
            return None;
        }
        let nslots = u32_at(mm, 8) as usize;
        let slot_bytes = u32_at(mm, 12) as usize;
        let latest = latest_at(mm);
        if seq_at(mm, 32) == 0 || latest >= nslots {
            return None;
        }
        let o = 64 + 32 * latest;
        let sseq = seq_at(mm, o);
        let (w, h, stride) = (u32_at(mm, o + 16), u32_at(mm, o + 20), u32_at(mm, o + 24));
        let base = HDR + latest * slot_bytes;
        let end = base + stride as usize * h as usize;
        if sseq == 0 || (stride as usize) * (h as usize) > slot_bytes || end > mm.len() || (stride as usize) < w as usize * 4 {
            return None;
        }
        let fr = Frame { w, h, stride, seq: sseq, t_ns: u64_at(mm, o + 8), bgra: Vec::new() };
        let r = f(&fr, &mm[base..end]);
        (seq_after(mm, o) == sseq).then_some(r)
    }

    /// The newest frame, waiting up to `timeout` for one published after `seq0` (a [`Ring::seq`] taken when the
    /// caller was asked for a frame) if there is none yet. The frame's own seq tells which it got: newer than `seq0`
    /// is a frame published after the request; not newer, none came in time (a still screen publishes nothing, or
    /// what was asked for has not drawn yet).
    pub fn latest_since(&mut self, seq0: u64, timeout: Duration) -> Option<Frame> {
        if self.seq() <= seq0 {
            // capped: the wait comes from callers (the hub's ?fresh=, MCP, the CLI), and a still screen publishes no
            // frame, so an uncapped wait held a hub connection thread for as long as the caller asked
            self.wait(seq0, timeout.min(FRESH_MAX));
        }
        self.latest()
    }

    /// Blocks until seq differs from `seq`, the ring is recreated, or `timeout` passes.
    pub fn wait(&mut self, seq: u64, timeout: Duration) -> u64 {
        let now = Instant::now();
        // (a timeout past what Instant can hold: as long as it can, not a panic)
        let end = now.checked_add(timeout).unwrap_or_else(|| now + Duration::from_secs(86400 * 365));
        loop {
            let cur = self.seq();
            if cur != seq || self.mm.is_none() {
                return cur;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return cur;
            }
            let v2 = self.mm.as_ref().is_some_and(|m| u32_at(m, 4) >= 2);
            if !v2 || !self.futex_wait(cur, left.min(Duration::from_secs(1))) {
                std::thread::sleep(left.min(Duration::from_millis(4)));
            }
        }
    }

    fn futex_wait(&mut self, seq: u64, d: Duration) -> bool {
        if !self.map_header_rw() {
            return false;
        }
        let fx = self.fx.as_mut().unwrap();
        let addr = unsafe { fx.as_mut_ptr().add(32) } as *mut u32;
        let ts = libc::timespec { tv_sec: d.as_secs() as libc::time_t, tv_nsec: d.subsec_nanos() as libc::c_long };
        unsafe {
            libc::syscall(libc::SYS_futex, addr, 0 as libc::c_int /* FUTEX_WAIT */, (seq & 0xffff_ffff) as u32, &ts as *const libc::timespec, std::ptr::null::<u32>(), 0u32);
        }
        true
    }

    /// The sample ([`Sample`]) of the newest frame, read in place; None without a frame or on a torn read
    pub fn sample(&mut self) -> Option<Sample> {
        self.latest_with(Sample::of)
    }

    /// The launcher's home test on the newest frame published after `after_unix_s`: not the boot logo (~98% dark)
    /// and either colourful wallpaper (mean saturation > 25) or enough bright pixels (icons/dock, > 5%).
    /// `tvos`: the tvOS home is a dim, grey shelf (almost no saturation or bright pixels), told from the black boot
    /// screen with its white logo by its share of dark pixels alone.
    pub fn home_frame(&mut self, after_unix_s: f64, tvos: bool) -> bool {
        let Some(f) = self.latest() else { return false };
        if (f.t_ns as f64) / 1e9 < after_unix_s {
            return false;
        }
        let (gw, gh) = (118usize, 256usize);
        let (mut dark, mut bright, mut sat_sum) = (0usize, 0usize, 0f64);
        for gy in 0..gh {
            let y = gy * f.h as usize / gh;
            for gx in 0..gw {
                let x = gx * f.w as usize / gw;
                let o = y * f.stride as usize + x * 4;
                let (b, g, r) = (f.bgra[o] as f64, f.bgra[o + 1] as f64, f.bgra[o + 2] as f64);
                let luma = 0.299 * r + 0.587 * g + 0.114 * b;
                if luma < 30.0 {
                    dark += 1;
                }
                if luma > 200.0 {
                    bright += 1;
                }
                let mx = r.max(g).max(b);
                let mn = r.min(g).min(b);
                sat_sum += if mx > 0.0 { (mx - mn) / mx * 255.0 } else { 0.0 };
            }
        }
        let n = (gw * gh) as f64;
        let dark_f = dark as f64 / n;
        if tvos {
            return dark_f < 0.9;
        }
        dark_f < 0.98 && (sat_sum / n > 25.0 || bright as f64 / n > 0.05)
    }
}

/// The ring a tool reads when not given one: $SIMFB_RING_LINUX, which cli/lib/config.sh
/// and `x86sim --phone` set to the device's ring, else the main phone's old fixed path
pub fn default_path() -> PathBuf {
    std::env::var_os("SIMFB_RING_LINUX").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/dev/shm/x86sim-a64-simfb.ring"))
}

/// The ring's newest frame, else the old framebuffer.bgra dump ({w, h, stride, seq} u32 +
/// BGRA rows, which simfb still writes every 2 s) if written in the last 10 s (an old dump is a dead sim's, or another
/// device's); None if neither. A frame from the dump has t_ns 0.
pub fn latest_frame(ring: &Path, dump: &Path) -> Option<Frame> {
    if let Some(f) = Ring::new(ring).latest() {
        return Some(f);
    }
    let age = std::fs::metadata(dump).ok()?.modified().ok()?.elapsed().unwrap_or_default();
    if age > Duration::from_secs(10) {
        return None;
    }
    parse_dump(&std::fs::read(dump).ok()?)
}

/// A framebuffer.bgra dump's frame ({w, h, stride, seq} u32 + BGRA rows; the rows as far as the file has them)
pub fn parse_dump(b: &[u8]) -> Option<Frame> {
    if b.len() < 16 {
        return None;
    }
    let (w, h, stride, seq) = (u32_at(b, 0), u32_at(b, 4), u32_at(b, 8), u32_at(b, 12));
    let end = (16 + stride as usize * h as usize).min(b.len());
    Some(Frame { w, h, stride, seq: seq as u64, t_ns: 0, bgra: b[16..end].to_vec() })
}

#[cfg(test)]
mod tests {
    use super::Frame;

    /// The header as the module doc and simfb.c lay it out
    #[test]
    fn layout_as_documented() {
        use super::Ring;
        let t = std::env::temp_dir().join(format!("x86sim-ring-{}", std::process::id()));
        let (w, h, stride, nslots) = (3u32, 2u32, 16u32, 2u32);
        let slot = stride * h;
        let mut b = vec![0u8; 4096 + (slot * nslots) as usize];
        b[0..4].copy_from_slice(b"SFBR");
        for (o, v) in [(4usize, 2u32), (8, nslots), (12, slot), (16, w), (20, h), (24, stride)] {
            b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        b[32..40].copy_from_slice(&7u64.to_le_bytes()); // seq
        b[40..44].copy_from_slice(&1u32.to_le_bytes()); // latest slot
        let o = 64 + 32; // slot 1's record
        b[o..o + 8].copy_from_slice(&7u64.to_le_bytes());
        b[o + 8..o + 16].copy_from_slice(&123u64.to_le_bytes());
        for (k, v) in [(16usize, w), (20, h), (24, stride)] {
            b[o + k..o + k + 4].copy_from_slice(&v.to_le_bytes());
        }
        let px = 4096 + slot as usize;
        b[px] = 0xab;
        std::fs::write(&t, &b).unwrap();
        let mut r = Ring::new(&t);
        assert_eq!(r.size(), Some((3, 2)));
        let f = r.latest().unwrap();
        assert_eq!((f.w, f.h, f.stride, f.seq, f.t_ns, f.bgra.len(), f.bgra[0]), (3, 2, 16, 7, 123, 32, 0xab));
        // a reader stamps want_ns (offset 48) about 3 s ahead
        let want = u64::from_le_bytes(std::fs::read(&t).unwrap()[48..56].try_into().unwrap());
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
        assert!(want > now && want < now + 4_000_000_000);
        std::fs::remove_file(&t).unwrap();
        let d = super::parse_dump(&[2, 0, 0, 0, 1, 0, 0, 0, 8, 0, 0, 0, 5, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        assert_eq!((d.w, d.h, d.stride, d.seq, d.bgra.len()), (2, 1, 8, 5, 8));
    }

    /// simfb's publish (host/simfb/simfb.c dump) on a mapped ring: the next slot's seq zeroed, its pixels written,
    /// then its seq, the header's latest and seq. Every byte of frame n is `fill(n)`.
    struct Writer {
        m: memmap2::MmapMut,
        slot_bytes: usize,
        n: u64,
    }
    fn fill(n: u64) -> u8 {
        (n % 251) as u8 + 1
    }
    impl Writer {
        const NSLOTS: usize = 3;
        fn new(path: &std::path::Path, w: u32, h: u32) -> Writer {
            let stride = w * 4;
            let slot_bytes = ((stride * h) as usize + 4095) & !4095;
            let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path).unwrap();
            f.set_len((4096 + Self::NSLOTS * slot_bytes) as u64).unwrap();
            let mut m = unsafe { memmap2::MmapMut::map_mut(&f).unwrap() };
            for (o, v) in [(4usize, 3u32), (8, Self::NSLOTS as u32), (12, slot_bytes as u32), (16, w), (20, h), (24, stride)] {
                m[o..o + 4].copy_from_slice(&v.to_le_bytes());
            }
            for i in 0..Self::NSLOTS {
                let o = 64 + 32 * i;
                for (k, v) in [(16usize, w), (20, h), (24, stride)] {
                    m[o + k..o + k + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
            m[0..4].copy_from_slice(b"SFBR");
            Writer { m, slot_bytes, n: 0 }
        }
        fn a64(&self, o: usize) -> &std::sync::atomic::AtomicU64 {
            unsafe { &*(self.m.as_ptr().add(o) as *const std::sync::atomic::AtomicU64) }
        }
        fn a32(&self, o: usize) -> &std::sync::atomic::AtomicU32 {
            unsafe { &*(self.m.as_ptr().add(o) as *const std::sync::atomic::AtomicU32) }
        }
        fn publish(&mut self) {
            use std::sync::atomic::{fence, Ordering::*};
            let slot = (self.a32(40).load(Relaxed) as usize + 1) % Self::NSLOTS;
            let rec = 64 + 32 * slot;
            self.a64(rec).store(0, Relaxed);
            fence(Release);
            self.n += 1;
            let base = 4096 + slot * self.slot_bytes;
            let len = self.slot_bytes;
            // volatile, row by row as a memcpy would (the compiler may not sink these stores past the seq store)
            let p = unsafe { self.m.as_mut_ptr().add(base) };
            for i in 0..len {
                unsafe { p.add(i).write_volatile(fill(self.n)) };
            }
            self.a64(rec).store(self.n, Release);
            self.a32(40).store(slot as u32, Release);
            self.a64(32).store(self.n, Release);
        }
        /// simfb's idle trim (ring_trim_tick): the slots but the latest given back (zero pages), their records'
        /// seq zeroed first so a reader still on one finds it rewritten
        fn trim(&mut self) {
            use std::sync::atomic::{fence, Ordering::*};
            let latest = self.a32(40).load(Relaxed) as usize;
            for k in (0..Self::NSLOTS).filter(|&k| k != latest) {
                self.a64(64 + 32 * k).store(0, Relaxed);
                fence(SeqCst);
                let base = 4096 + k * self.slot_bytes;
                self.m[base..base + self.slot_bytes].fill(0);
            }
        }
    }

    /// A reader still on a slot that simfb then trims (two publishes and 1.5 s idle later) gets None, not zeros
    #[test]
    fn trimmed_slot_reads_as_torn() {
        let dir = std::env::temp_dir().join(format!("x86sim-ring-trim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("trim.ring");
        let mut w = Writer::new(&path, 8, 4);
        w.publish();
        let mut r = super::Ring::new(&path);
        let got = r.latest_with(|f, px| {
            assert_eq!(f.seq, 1);
            w.publish();
            w.trim();
            px.iter().all(|&b| b == fill(1))
        });
        assert_eq!(got, None);
        assert_eq!(r.latest().map(|f| (f.seq, f.bgra.iter().all(|&b| b == fill(2)))), Some((2, true)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A writer publishing as fast as it can while readers copy (`latest`) and read in place (`latest_with`, slowly,
    /// so the writer laps them): every frame a reader gets is whole (one frame's bytes, matching its seq) and no
    /// reader ever gets a frame older than one it already had.
    #[test]
    fn no_torn_frames_under_a_fast_writer() {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
        use std::sync::Arc;
        let dir = std::env::temp_dir().join(format!("x86sim-ring-hammer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hammer.ring");
        let mut w = Writer::new(&path, 64, 16);
        w.publish();
        let stop = Arc::new(AtomicBool::new(false));
        let (got, torn) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let readers: Vec<_> = (0..4)
            .map(|k| {
                let (path, stop, got, torn) = (path.clone(), stop.clone(), got.clone(), torn.clone());
                std::thread::spawn(move || {
                    let mut r = super::Ring::new(&path);
                    let mut last = 0u64;
                    while !stop.load(Relaxed) {
                        let f = if k % 2 == 0 {
                            r.latest().map(|f| (f.seq, f.bgra.iter().all(|&b| b == fill(f.seq))))
                        } else {
                            r.latest_with(|f, px| {
                                let mut ok = true;
                                for (i, &b) in px.iter().enumerate() {
                                    ok &= std::hint::black_box(b) == fill(f.seq);
                                    if i % 1024 == 0 {
                                        std::thread::yield_now();
                                    }
                                }
                                (f.seq, ok)
                            })
                        };
                        let Some((seq, whole)) = f else { continue };
                        got.fetch_add(1, Relaxed);
                        if !whole || seq < last {
                            torn.fetch_add(1, Relaxed);
                        }
                        last = seq;
                    }
                })
            })
            .collect();
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_millis(1500) {
            w.publish();
        }
        stop.store(true, Relaxed);
        for r in readers {
            r.join().unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
        let (got, torn) = (got.load(Relaxed), torn.load(Relaxed));
        assert!(got > 100, "readers got {got} frames");
        assert_eq!(torn, 0, "{torn} of {got} frames read were torn or older than one read before ({} published)", w.n);
    }

    /// latest_since caps the wait at FRESH_MAX (a caller's huge timeout must not hold a hub thread); wait takes any
    /// timeout without overflowing
    #[test]
    fn fresh_wait_is_capped_and_never_overflows() {
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("x86sim-ring-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cap.ring");
        let mut w = Writer::new(&path, 8, 4);
        w.publish();
        let mut r = super::Ring::new(&path);
        let s0 = r.seq();
        // a still screen and a huge timeout (?fresh=18446744073709551615): back after FRESH_MAX, no panic
        let t0 = Instant::now();
        assert!(r.latest_since(s0, Duration::from_millis(u64::MAX)).is_some());
        let took = t0.elapsed();
        assert!(took >= super::FRESH_MAX && took < super::FRESH_MAX + Duration::from_secs(5), "{took:?}");
        // wait itself with Duration::MAX returns at once when seq already differs (and does not overflow Instant)
        assert_eq!(r.wait(s0 + 1, Duration::MAX), s0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// latest_since: a frame published after the request when one comes in time, else the newest (not newer)
    #[test]
    fn latest_since_waits_for_a_newer_frame() {
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("x86sim-ring-since-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("since.ring");
        let mut w = Writer::new(&path, 8, 4);
        w.publish();
        let mut r = super::Ring::new(&path);
        let s0 = r.seq();
        assert_eq!(s0, 1);
        // nothing new: the newest frame after the timeout, not newer than the request
        let t0 = Instant::now();
        let f = r.latest_since(s0, Duration::from_millis(150)).unwrap();
        assert!(t0.elapsed() >= Duration::from_millis(140));
        assert_eq!(f.seq, s0);
        // a frame published 100 ms after the request: that one, well before the timeout
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            w.publish();
            w
        });
        let t0 = Instant::now();
        let f = r.latest_since(s0, Duration::from_secs(5)).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(4));
        assert_eq!((f.seq, f.bgra.iter().all(|&b| b == fill(2))), (2, true));
        // already newer than the request: no wait
        let mut w = t.join().unwrap();
        w.publish();
        let t0 = Instant::now();
        assert_eq!(r.latest_since(s0, Duration::from_secs(5)).unwrap().seq, 3);
        assert!(t0.elapsed() < Duration::from_secs(1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let mut r = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        (info.width, info.height, buf[..info.buffer_size()].to_vec())
    }

    #[test]
    fn png_upright_and_rotated() {
        // 2x1 BGRA, stride 12 (padding): left pixel red, right pixel blue
        let f = Frame { w: 2, h: 1, stride: 12, seq: 1, t_ns: 0, bgra: vec![0, 0, 255, 255, 255, 0, 0, 255, 9, 9, 9, 9] };
        assert_eq!(decode(&f.png(0).unwrap()), (2, 1, vec![255, 0, 0, 0, 0, 255]));
        // 270 (the viewer's convert): framebuffer x runs down the picture
        assert_eq!(decode(&f.png(270).unwrap()), (1, 2, vec![255, 0, 0, 0, 0, 255]));
        assert_eq!(decode(&f.png(90).unwrap()), (1, 2, vec![0, 0, 255, 255, 0, 0]));
        assert_eq!(decode(&f.png(180).unwrap()), (2, 1, vec![0, 0, 255, 255, 0, 0]));
    }

    #[test]
    fn reduce_as_pillow() {
        // 3x1 grey 10, 21, 200 by 2: a full box (10+21 -> (31+1)>>1 = 16) and a partial one (200 alone), size rounded up
        let f = Frame { w: 3, h: 1, stride: 12, seq: 1, t_ns: 0, bgra: [10u8, 21, 200].iter().flat_map(|&v| [v, v, v, 255]).collect() };
        assert_eq!(decode(&f.png_reduced(0, 2).unwrap()), (2, 1, vec![16, 16, 16, 200, 200, 200]));
        // 3x3 box: (sum + 4) * floor(2^32 / 2304 in float32) >> 24
        let f = Frame {
            w: 3,
            h: 3,
            stride: 12,
            seq: 1,
            t_ns: 0,
            bgra: (0..9)
                .flat_map(|i| {
                    let v = [0u8, 255][i % 2];
                    [v, v, v, 255]
                })
                .collect(),
        };
        assert_eq!(decode(&f.png_reduced(0, 3).unwrap()), (1, 1, vec![113, 113, 113]));
    }

    /// A rectangle (x, y, w, h) in pixels and its grey level
    type Rect = ((usize, usize, usize, usize), u8);
    /// A frame of an iPhone 17 Pro's size, all `bg` (grey), with `rects` drawn on it
    fn screen(bg: u8, rects: &[Rect]) -> Frame {
        let (w, h) = (1206usize, 2622usize);
        let mut bgra = vec![bg; w * h * 4];
        for &((x0, y0, rw, rh), v) in rects {
            for y in y0..y0 + rh {
                for x in x0..x0 + rw {
                    bgra[(y * w + x) * 4..(y * w + x) * 4 + 3].fill(v);
                }
            }
        }
        Frame { w: w as u32, h: h as u32, stride: (w * 4) as u32, seq: 1, t_ns: 0, bgra }
    }
    fn sample(f: &Frame) -> super::Sample {
        super::Sample::of(f, &f.bgra)
    }

    /// Movement is told from noise on the sparse grid: a still screen, a caret's blink, the clock's minute and a
    /// fade's single step are not movement; a page change, a switch toggling, the fade over a few frames and a
    /// rotation are
    #[test]
    fn motion_on_a_sparse_grid() {
        let white = sample(&screen(255, &[]));
        assert_eq!(white.change(&sample(&screen(255, &[]))), 0.0);
        assert!(!white.moved(&white));
        // a text caret: 2 pt x 22 pt (6 x 66 px), on a sampled column (the worst case)
        let caret = sample(&screen(255, &[((200, 600, 6, 66), 0)]));
        assert!(caret.change(&white) > 0.0 && !white.moved(&caret), "{}", white.change(&caret));
        // the status bar's clock: every pixel of "10:00" (45 x 13 pt) changed at once
        let clock = sample(&screen(255, &[((80, 40, 135, 40), 0)]));
        assert!(!white.moved(&clock), "{}", white.change(&clock));
        // a spinner (37 pt: a 111 px ring, 12 px thick) redrawn all round (measured on a phone: ~0.075%)
        let ring = |v: u8| sample(&screen(255, &[((540, 1200, 111, 12), v), ((540, 1299, 111, 12), v), ((540, 1212, 12, 87), v), ((639, 1212, 12, 87), v)]));
        assert!(!ring(200).moved(&ring(60)), "{}", ring(200).change(&ring(60)));
        // a whole 37 pt square redrawn is over it (a small view changing is movement)
        let square = sample(&screen(255, &[((540, 1200, 111, 111), 0)]));
        assert!(white.moved(&square), "{}", white.change(&square));
        // a switch toggling (51 x 31 pt: green on, grey off) is
        let off = sample(&screen(255, &[((1000, 900, 153, 93), 220)]));
        let on = sample(&screen(255, &[((1000, 900, 153, 93), 80)]));
        assert!(off.moved(&on), "{}", off.change(&on));
        // a page change: a list replaced by another (rows moved)
        let rows = |dy: usize| sample(&screen(255, &(0..15).map(|i| ((48, 300 + i * 132 + dy, 1110, 60), 30)).collect::<Vec<_>>()));
        assert!(rows(0).moved(&rows(66)));
        // a fade from white to black in 12-level steps: each step alone is under DIFF, against the anchor (the frame
        // before the fade) the third one is over it
        let fade = |k: u8| sample(&screen(255 - 12 * k, &[]));
        assert!((1..=5).all(|k| !fade(k - 1).moved(&fade(k))));
        let anchor = fade(0);
        assert!(!anchor.moved(&fade(2)) && anchor.moved(&fade(3)));
        // a rotation (another size): moved
        let turned = super::Sample::of(&Frame { w: 2622, h: 1206, stride: 2622 * 4, seq: 1, t_ns: 0, bgra: vec![255; 2622 * 1206 * 4] }, &vec![255; 2622 * 1206 * 4]);
        assert!(white.moved(&turned));
    }

    /// Ring::sample reads the newest frame in place, as Sample::of on a copy of it would
    #[test]
    fn ring_sample_is_the_newest_frame() {
        let dir = std::env::temp_dir().join(format!("x86sim-ring-sample-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.ring");
        let mut w = Writer::new(&path, 40, 24);
        let mut r = super::Ring::new(&path);
        assert!(r.sample().is_none());
        w.publish();
        let a = r.sample().unwrap();
        assert_eq!(a, super::Sample::of(&r.latest().unwrap(), &r.latest().unwrap().bgra));
        // every pixel of the next frame differs by 1 level: not moved
        w.publish();
        assert!(!a.moved(&r.sample().unwrap()));
        // 100 levels later: moved
        for _ in 0..100 {
            w.publish();
        }
        assert!(a.moved(&r.sample().unwrap()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
