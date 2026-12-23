//! Share: frames of a phone's screen for the browser. A `Streamer` per (phone, codec, width, quality, fps) reads the
//! phone's frame ring (sleeping on its futex while the screen is still), turns the frame upright as the launcher's
//! viewer does (the device orientation, a two-screen phone's inner panel), scales it with an area filter and encodes
//! it once for every viewer of that stream: H.264 (NVIDIA's encoder where there is one, retail/libav.rs; else OpenH264,
//! built from source into the binary: the AppImage carries no ffmpeg) or JPEG. A viewer that falls behind skips to the next key frame instead of queueing.
use crate::hid;
use crate::instance::Instance;
use crate::retail::libav::{Encoder, Picture};
use crate::ring::{Frame, Ring};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{debug, warn};

/// What a browser sees of a phone and where its touches go (the launcher's Viewer::set_display rule)
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub ring: PathBuf,
    /// the screen's size upright, device pixels
    pub size: (u32, u32),
    /// the picture's turn (hid::unrotate / Frame::png convention)
    pub rot: u32,
    /// for hid: a second display (SFB id, its turn) and the main screen's turn
    pub display: Option<(u32, u32)>,
    pub main_rot: u32,
}

/// Which screen a stream shows: `Auto` the one in use (target), or a two-screen phone's inner or outer screen as it
/// is, never turned by the device orientation (the web page's 3D model turns the phone instead, as duo3d.rs does)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Screen {
    Auto,
    Inner,
    Outer,
}

/// The screen `which` shows (`Auto`: target's rule)
pub fn target_of(inst: &Instance, which: Screen, orient: &mut u32) -> Target {
    match (which, &inst.inner) {
        (Screen::Inner, Some(d)) => Target { ring: d.ring.clone(), size: d.upright(), rot: d.rotation, display: Some((d.id, d.rotation)), main_rot: 0 },
        (Screen::Outer, Some(_)) => Target { ring: inst.ring.clone(), size: inst.screen, rot: 0, display: None, main_rot: 0 },
        _ => target(inst, orient),
    }
}

/// The screen shown: a two-screen phone's inner one while the hinge is open; an iPhone / iPad turned to landscape is
/// shown turned (`orient` keeps the last turn for faceUp / faceDown, as Apple's Simulator does)
pub fn target(inst: &Instance, orient: &mut u32) -> Target {
    if inst.platform == "ios" {
        if let Some(o) = inst.orientation().and_then(|o| hid::orientation_rot(&o)) {
            *orient = o;
        }
    }
    let o = *orient;
    let (ring, screen, panel) = match &inst.inner {
        Some(d) if inst.inner_active() => (d.ring.clone(), d.upright(), Some((d.id, d.rotation))),
        _ => (inst.ring.clone(), inst.screen, None),
    };
    let size = if o % 180 == 90 { (screen.1, screen.0) } else { screen };
    Target { ring, size, rot: (panel.map(|p| p.1).unwrap_or(0) + o) % 360, display: panel.map(|(id, r)| (id, (r + o) % 360)), main_rot: o }
}

/// An RGB24 picture
pub struct Rgb {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// The output size for a frame `fw` x `fh` (framebuffer) turned by `rot`, at most `max_w` wide (and never larger than the
/// frame), both even (4:2:0)
pub fn out_size(fw: u32, fh: u32, rot: u32, max_w: u32) -> (u32, u32) {
    let (uw, uh) = if rot % 180 == 90 { (fh, fw) } else { (fw, fh) };
    let w = max_w.clamp(16, uw.max(16));
    let h = ((uh as u64 * w as u64) / uw.max(1) as u64) as u32;
    (w & !1, (h & !1).max(2))
}

/// Where an area filter of the frame upright at `ow` x `oh` samples it: up to `kx` x `ky` samples an output pixel, as
/// byte offsets in the framebuffer of each output column's samples (`col`) and each row's (`row`)
struct Samples {
    kx: usize,
    ky: usize,
    col: Vec<usize>,
    row: Vec<usize>,
}

impl Samples {
    fn of(f: &Frame, rot: u32, ow: u32, oh: u32) -> Samples {
        let (fw, fh, stride) = (f.w as usize, f.h as usize, f.stride as usize);
        let (ow, oh) = (ow as usize, oh as usize);
        // upright width / height in framebuffer pixels
        let (uw, uh) = if rot % 180 == 90 { (fh, fw) } else { (fw, fh) };
        let kx = uw.div_ceil(ow).clamp(1, 4);
        let ky = uh.div_ceil(oh).clamp(1, 4);
        // the upright sample positions along each axis (pixel indices in the upright picture)
        let axis = |n_out: usize, n_up: usize, k: usize| -> Vec<usize> {
            let mut v = Vec::with_capacity(n_out * k);
            for o in 0..n_out {
                for s in 0..k {
                    let p = ((o as f64 + (s as f64 + 0.5) / k as f64) * n_up as f64 / n_out as f64) as usize;
                    v.push(p.min(n_up - 1));
                }
            }
            v
        };
        let (ux, uy) = (axis(ow, uw, kx), axis(oh, uh, ky));
        // byte offsets: an upright x / y becomes a framebuffer column or row depending on the turn (Frame::png's mapping)
        let (col, row) = match rot % 360 {
            270 => (ux.iter().map(|&x| (fh - 1 - x) * stride).collect(), uy.iter().map(|&y| y * 4).collect()),
            90 => (ux.iter().map(|&x| x * stride).collect(), uy.iter().map(|&y| (fw - 1 - y) * 4).collect()),
            180 => (ux.iter().map(|&x| (fw - 1 - x) * 4).collect(), uy.iter().map(|&y| (fh - 1 - y) * stride).collect()),
            _ => (ux.iter().map(|&x| x * 4).collect(), uy.iter().map(|&y| y * stride).collect()),
        };
        Samples { kx, ky, col, row }
    }
}

/// The frame upright, scaled to `ow` x `oh` with an area filter (up to 4 x 4 samples a pixel: small text stays legible)
pub fn scale(f: &Frame, px: &[u8], rot: u32, ow: u32, oh: u32) -> Rgb {
    let (ow_, oh_) = (ow as usize, oh as usize);
    let Samples { kx, ky, col, row } = Samples::of(f, rot, ow, oh);
    let n = (kx * ky) as u32;
    let mut out = vec![0u8; ow_ * oh_ * 3];
    let sample = |rows: &[usize], cols: &[usize], dst: &mut [u8]| {
        let (mut b, mut g, mut r) = (0u32, 0u32, 0u32);
        for &ro in rows {
            for &co in cols {
                let o = ro + co;
                b += px[o] as u32;
                g += px[o + 1] as u32;
                r += px[o + 2] as u32;
            }
        }
        dst[0] = ((r + n / 2) / n) as u8;
        dst[1] = ((g + n / 2) / n) as u8;
        dst[2] = ((b + n / 2) / n) as u8;
    };
    if rot % 180 == 90 {
        // Adjacent output rows sample adjacent framebuffer columns on a turned panel.
        // Tiling keeps writes local while visiting the source in framebuffer row order.
        const TILE_ROWS: usize = 16;
        for first_y in (0..oh_).step_by(TILE_ROWS) {
            let last_y = (first_y + TILE_ROWS).min(oh_);
            for (xo, source_rows) in col.chunks_exact(kx).enumerate() {
                for yo in first_y..last_y {
                    let source_cols = &row[yo * ky..(yo + 1) * ky];
                    let d = (yo * ow_ + xo) * 3;
                    sample(source_rows, source_cols, &mut out[d..d + 3]);
                }
            }
        }
    } else {
        for (yo, rows) in row.chunks_exact(ky).enumerate() {
            let line = &mut out[yo * ow_ * 3..(yo + 1) * ow_ * 3];
            for (cols, dst) in col.chunks_exact(kx).zip(line.chunks_exact_mut(3)) {
                sample(rows, cols, dst);
            }
        }
    }
    Rgb { w: ow, h: oh, px: out }
}

impl Rgb {
    pub fn jpeg(&self, quality: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let e = jpeg_encoder::Encoder::new(&mut out, quality);
        let _ = e.encode(&self.px, self.w as u16, self.h as u16, jpeg_encoder::ColorType::Rgb);
        out
    }

    /// BT.601 limited range 4:2:0 planes (what a decoder assumes for a stream without colour info)
    pub fn i420(&self) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let (w, h) = (self.w as usize, self.h as usize);
        let mut y = vec![0u8; w * h];
        let mut u = vec![0u8; w / 2 * (h / 2)];
        let mut v = vec![0u8; w / 2 * (h / 2)];
        let p = &self.px;
        for (i, yy) in y.iter_mut().enumerate() {
            let (r, g, b) = (p[i * 3] as i32, p[i * 3 + 1] as i32, p[i * 3 + 2] as i32);
            *yy = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
        }
        for cy in 0..h / 2 {
            for cx in 0..w / 2 {
                let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let o = ((cy * 2 + dy) * w + cx * 2 + dx) * 3;
                    r += p[o] as i32;
                    g += p[o + 1] as i32;
                    b += p[o + 2] as i32;
                }
                let (r, g, b) = (r / 4, g / 4, b / 4);
                u[cy * (w / 2) + cx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                v[cy * (w / 2) + cx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            }
        }
        (y, u, v)
    }
}

/// Reusable BGRA -> I420 scaler with cached sample LUTs and parallel row-band conversion.
/// Avoids allocating an intermediate RGB24 frame and fresh Y/U/V planes on every encoded frame,
/// while producing byte-for-byte identical output to `scale(...).i420()`.
struct I420Scaler {
    key: (u32, u32, u32, u32, u32, u32),
    kx: usize,
    ky: usize,
    col: Vec<usize>,
    row: Vec<usize>,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl Default for I420Scaler {
    fn default() -> Self {
        Self { key: (0, 0, 0, 0, 0, 0), kx: 0, ky: 0, col: Vec::new(), row: Vec::new(), y: Vec::new(), u: Vec::new(), v: Vec::new() }
    }
}

impl I420Scaler {
    fn prepare(&mut self, f: &Frame, rot: u32, ow: u32, oh: u32) {
        let key = (f.w, f.h, f.stride, rot % 360, ow, oh);
        if self.key == key {
            return;
        }
        let (ow_, oh_) = (ow as usize, oh as usize);
        let Samples { kx, ky, col, row } = Samples::of(f, rot, ow, oh);
        self.key = key;
        self.kx = kx;
        self.ky = ky;
        self.col = col;
        self.row = row;
        self.y.resize(ow_ * oh_, 0);
        self.u.resize((ow_ / 2) * (oh_ / 2), 0);
        self.v.resize((ow_ / 2) * (oh_ / 2), 0);
    }

    #[inline(always)]
    fn sample_rgb(px: &[u8], rows: &[usize], cols: &[usize], n: u32) -> (i32, i32, i32) {
        if rows.len() == 2 && cols.len() == 2 {
            let (r0, r1, c0, c1) = (rows[0], rows[1], cols[0], cols[1]);
            let (o00, o01, o10, o11) = (r0 + c0, r0 + c1, r1 + c0, r1 + c1);
            let b = px[o00] as u32 + px[o01] as u32 + px[o10] as u32 + px[o11] as u32;
            let g = px[o00 + 1] as u32 + px[o01 + 1] as u32 + px[o10 + 1] as u32 + px[o11 + 1] as u32;
            let r = px[o00 + 2] as u32 + px[o01 + 2] as u32 + px[o10 + 2] as u32 + px[o11 + 2] as u32;
            (((r + 2) >> 2) as i32, ((g + 2) >> 2) as i32, ((b + 2) >> 2) as i32)
        } else if rows.len() == 1 && cols.len() == 1 {
            let o = rows[0] + cols[0];
            (px[o + 2] as i32, px[o + 1] as i32, px[o] as i32)
        } else {
            let (mut b, mut g, mut r) = (0u32, 0u32, 0u32);
            for &ro in rows {
                for &co in cols {
                    let o = ro + co;
                    b += px[o] as u32;
                    g += px[o + 1] as u32;
                    r += px[o + 2] as u32;
                }
            }
            let half = n / 2;
            (((r + half) / n) as i32, ((g + half) / n) as i32, ((b + half) / n) as i32)
        }
    }

    fn convert(&mut self, f: &Frame, px: &[u8], rot: u32, ow: u32, oh: u32) {
        self.prepare(f, rot, ow, oh);
        let (ow_, oh_) = (ow as usize, oh as usize);
        let (kx, ky) = (self.kx, self.ky);
        let n = (kx * ky) as u32;
        let col = &self.col;
        let row = &self.row;
        let ch = oh_ / 2;
        let cw = ow_ / 2;
        let threads = if ow_ * oh_ >= 256 * 256 {
            std::thread::available_parallelism().map(|p| p.get()).unwrap_or(1).clamp(1, 4)
        } else {
            1
        };
        let band_ch = ch.div_ceil(threads).max(1);
        let run_band = |cy0: usize, y_band: &mut [u8], u_band: &mut [u8], v_band: &mut [u8]| {
            let rows_in_band = u_band.len() / cw;
            for lcy in 0..rows_in_band {
                let cy = cy0 + lcy;
                let y0 = cy * 2;
                let y1 = y0 + 1;
                let rows0 = &row[y0 * ky..(y0 + 1) * ky];
                let rows1 = &row[y1 * ky..(y1 + 1) * ky];
                let (y_row0, y_row1) = y_band[lcy * 2 * ow_..(lcy * 2 + 2) * ow_].split_at_mut(ow_);
                let u_row = &mut u_band[lcy * cw..(lcy + 1) * cw];
                let v_row = &mut v_band[lcy * cw..(lcy + 1) * cw];
                for cx in 0..cw {
                    let x0 = cx * 2;
                    let x1 = x0 + 1;
                    let cols0 = &col[x0 * kx..(x0 + 1) * kx];
                    let cols1 = &col[x1 * kx..(x1 + 1) * kx];
                    let (r00, g00, b00) = Self::sample_rgb(px, rows0, cols0, n);
                    let (r10, g10, b10) = Self::sample_rgb(px, rows0, cols1, n);
                    let (r01, g01, b01) = Self::sample_rgb(px, rows1, cols0, n);
                    let (r11, g11, b11) = Self::sample_rgb(px, rows1, cols1, n);
                    y_row0[x0] = (((66 * r00 + 129 * g00 + 25 * b00 + 128) >> 8) + 16) as u8;
                    y_row0[x1] = (((66 * r10 + 129 * g10 + 25 * b10 + 128) >> 8) + 16) as u8;
                    y_row1[x0] = (((66 * r01 + 129 * g01 + 25 * b01 + 128) >> 8) + 16) as u8;
                    y_row1[x1] = (((66 * r11 + 129 * g11 + 25 * b11 + 128) >> 8) + 16) as u8;
                    let r = (r00 + r10 + r01 + r11) >> 2;
                    let g = (g00 + g10 + g01 + g11) >> 2;
                    let b = (b00 + b10 + b01 + b11) >> 2;
                    u_row[cx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                    v_row[cx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                }
            }
        };
        if threads <= 1 {
            run_band(0, &mut self.y, &mut self.u, &mut self.v);
        } else {
            std::thread::scope(|s| {
                let mut y_rest = self.y.as_mut_slice();
                let mut u_rest = self.u.as_mut_slice();
                let mut v_rest = self.v.as_mut_slice();
                let mut cy0 = 0;
                while cy0 < ch {
                    let take = band_ch.min(ch - cy0);
                    let (yb, yr) = y_rest.split_at_mut(take * 2 * ow_);
                    let (ub, ur) = u_rest.split_at_mut(take * cw);
                    let (vb, vr) = v_rest.split_at_mut(take * cw);
                    y_rest = yr;
                    u_rest = ur;
                    v_rest = vr;
                    let start = cy0;
                    cy0 += take;
                    if cy0 >= ch {
                        run_band(start, yb, ub, vb);
                    } else {
                        s.spawn(move || run_band(start, yb, ub, vb));
                    }
                }
            });
        }
    }

    fn yuv_slices(&self, ow: u32, oh: u32) -> openh264::formats::YUVSlices<'_> {
        let (w, h) = (ow as usize, oh as usize);
        openh264::formats::YUVSlices::new((&self.y, &self.u, &self.v), (w, h), (w, w / 2, w / 2))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    Jpeg,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StreamKey {
    pub phone: String,
    pub codec: Codec,
    /// the largest width wanted (rounded to 16)
    pub width: u32,
    /// 0 low, 1 medium, 2 high
    pub quality: u8,
    pub fps: u32,
    pub screen: Screen,
}

/// A message to a viewer's socket writer
pub enum Out {
    /// a binary video packet (header + payload); `key`: a viewer can start here
    Video(Arc<Vec<u8>>, bool),
    Text(String),
    Bin(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

/// The binary header of a video packet: kind (1 H.264 Annex B access unit, 2 JPEG; audio.rs: 3 Opus, 4 PCM; a
/// two-screen phone's outer screen beside the inner one: OUTER + 1 / 2), flags (1 key frame), width, height
/// (u16 LE each), the capture time (u64 LE microseconds, unix), then the payload
pub const HDR_LEN: usize = 14;
/// added to a video packet's kind for the outer screen of a both-screens socket
pub const OUTER: u8 = 16;
pub fn packet(kind: u8, key: bool, w: u32, h: u32, t_us: u64, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HDR_LEN + payload.len());
    v.push(kind);
    v.push(key as u8);
    v.extend_from_slice(&(w as u16).to_le_bytes());
    v.extend_from_slice(&(h as u16).to_le_bytes());
    v.extend_from_slice(&t_us.to_le_bytes());
    v.extend_from_slice(payload);
    v
}

struct Sub {
    id: u64,
    tx: SyncSender<Out>,
    /// dropped a packet: skips to the next key frame
    waiting_key: bool,
}

pub struct Streamer {
    key: StreamKey,
    subs: Mutex<Vec<Sub>>,
    want_key: AtomicBool,
    /// frames sent / encoded (for the status page)
    pub stats: Mutex<StreamStats>,
}

#[derive(Default, Clone, serde::Serialize)]
pub struct StreamStats {
    pub frames: u64,
    pub bytes: u64,
    pub last_encode_ms: f64,
    pub viewers: usize,
    pub size: (u32, u32),
}

fn hub() -> &'static Mutex<HashMap<StreamKey, Arc<Streamer>>> {
    static H: OnceLock<Mutex<HashMap<StreamKey, Arc<Streamer>>>> = OnceLock::new();
    H.get_or_init(Default::default)
}

/// Every running stream's key and stats (status page / MCP)
pub fn streams() -> Vec<(StreamKey, StreamStats)> {
    hub().lock().unwrap().iter().map(|(k, s)| (k.clone(), s.stats.lock().unwrap().clone())).collect()
}

/// Subscribes `tx` to the stream `key` of `inst`, starting its encoder thread if needed. Returns an id for `leave`.
pub fn join(inst: &Instance, key: StreamKey, tx: SyncSender<Out>) -> (Arc<Streamer>, u64) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut h = hub().lock().unwrap();
    let s = h
        .entry(key.clone())
        .or_insert_with(|| {
            let s = Arc::new(Streamer { key: key.clone(), subs: Mutex::new(vec![]), want_key: AtomicBool::new(true), stats: Default::default() });
            let (s2, inst2) = (s.clone(), inst.clone());
            std::thread::Builder::new().name(format!("stream-{}", key.phone)).spawn(move || s2.run(inst2)).ok();
            s
        })
        .clone();
    s.subs.lock().unwrap().push(Sub { id, tx, waiting_key: true });
    s.want_key.store(true, Ordering::Relaxed);
    (s, id)
}

impl Streamer {
    pub fn leave(&self, id: u64) {
        self.subs.lock().unwrap().retain(|s| s.id != id);
    }

    /// A viewer asks for a key frame (its decoder lost its place)
    pub fn request_key(&self) {
        self.want_key.store(true, Ordering::Relaxed);
    }

    fn broadcast(&self, pkt: Vec<u8>, key: bool) {
        let pkt = Arc::new(pkt);
        let mut subs = self.subs.lock().unwrap();
        let mut lost = false;
        subs.retain_mut(|s| {
            if s.waiting_key && !key {
                return true;
            }
            match s.tx.try_send(Out::Video(pkt.clone(), key)) {
                Ok(()) => {
                    s.waiting_key = false;
                    true
                }
                Err(TrySendError::Full(_)) => {
                    // H.264 frames depend on the ones before: this viewer waits for the next key frame
                    s.waiting_key = self.key.codec == Codec::H264;
                    lost = true;
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
        if lost {
            self.want_key.store(true, Ordering::Relaxed);
        }
    }

    fn run(self: Arc<Self>, inst: Instance) {
        let mut orient = 0u32;
        let which = self.key.screen;
        let kind_add = if which == Screen::Outer { OUTER } else { 0 };
        let mut tgt = target_of(&inst, which, &mut orient);
        let mut ring = Ring::new(&tgt.ring);
        let mut scaler = I420Scaler::default();
        // a picture that is encoded as it is in the ring
        let (mut own, mut as_is) = (Vec::new(), false);
        let mut enc: Option<(H264, (u32, u32))> = None;
        let mut bs_buf: Vec<u8> = Vec::new();
        let mut sent_seq = 0u64;
        let mut next_enc = Instant::now();
        let mut last_check = Instant::now();
        let mut idle_since: Option<Instant> = None;
        let mut refines = 0u32;
        let mut empty_since: Option<Instant> = None;
        let t0 = Instant::now();
        let min_gap = Duration::from_micros(1_000_000 / self.key.fps.clamp(1, 60) as u64);
        loop {
            // no viewer for a while: the stream ends (a new viewer starts a new one)
            {
                let mut h = hub().lock().unwrap();
                let n = self.subs.lock().unwrap().len();
                self.stats.lock().unwrap().viewers = n;
                if n == 0 {
                    let since = *empty_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_secs(5) {
                        h.remove(&self.key);
                        return;
                    }
                } else {
                    empty_since = None;
                }
            }
            if last_check.elapsed() > Duration::from_millis(400) {
                last_check = Instant::now();
                let t = target_of(&inst, which, &mut orient);
                if t != tgt {
                    if t.ring != tgt.ring {
                        ring = Ring::new(&t.ring);
                    }
                    tgt = t;
                    sent_seq = 0;
                    self.want_key.store(true, Ordering::Relaxed);
                }
            }
            let want_key = self.want_key.load(Ordering::Relaxed);
            let seq = ring.seq();
            let pending = seq != 0 && (seq != sent_seq || want_key);
            if !pending {
                // a still screen: after a motion burst, the last picture is encoded again (an H.264 P frame of the
                // same input sharpens what the bit budget blurred), then nothing runs until the next frame
                if self.key.codec == Codec::H264 && refines < 2 && idle_since.is_some_and(|t| t.elapsed() > Duration::from_millis(250)) && sent_seq != 0 {
                    refines += 1;
                    idle_since = Some(Instant::now());
                } else {
                    if seq != 0 {
                        idle_since.get_or_insert_with(Instant::now);
                    }
                    ring.wait(seq, Duration::from_millis(100));
                    continue;
                }
            } else {
                if let Some(wait) = next_enc.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
                refines = 0;
                idle_since = Some(Instant::now());
            }
            let codec = self.key.codec;
            let (max_w, rot) = (self.key.width, tgt.rot);
            let started = Instant::now();
            let (ow, oh, fseq, t_ns, jpeg_rgb) = match codec {
                Codec::H264 => {
                    let Some((ow, oh, fseq, t_ns)) = ring.latest_with(|f, px| {
                        let (ow, oh) = out_size(f.w, f.h, rot, max_w);
                        // upright and at its own size: the GPU converts it
                        as_is = rot == 0 && (ow, oh) == (f.w, f.h) && gpu_encodes();
                        if as_is {
                            own.clear();
                            own.extend_from_slice(px);
                        } else {
                            scaler.convert(f, px, rot, ow, oh);
                        }
                        (ow, oh, f.seq, f.t_ns)
                    }) else {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    (ow, oh, fseq, t_ns, None)
                }
                Codec::Jpeg => {
                    let Some((rgb, fseq, t_ns)) = ring.latest_with(|f, px| {
                        let (ow, oh) = out_size(f.w, f.h, rot, max_w);
                        (scale(f, px, rot, ow, oh), f.seq, f.t_ns)
                    }) else {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    (rgb.w, rgb.h, fseq, t_ns, Some(rgb))
                }
            };
            // Carry the deadline across normal wake-up jitter and scaling time. After a
            // stall, cap the catch-up so consecutive encodes cannot begin back-to-back.
            next_enc = (next_enc + min_gap).max(started + min_gap / 2);
            let t_us = if t_ns > 0 { t_ns / 1000 } else { t0.elapsed().as_micros() as u64 };
            let (pkt, key) = match codec {
                Codec::Jpeg => {
                    let rgb = jpeg_rgb.unwrap();
                    let q = [55, 72, 88][self.key.quality.min(2) as usize];
                    (packet(2 + kind_add, true, rgb.w, rgb.h, t_us, &rgb.jpeg(q)), true)
                }
                Codec::H264 => {
                    if enc.as_ref().is_none_or(|(e, size)| *size != (ow, oh) || matches!(e, H264::Gpu(_, own) if *own != as_is)) {
                        enc = H264::new(ow, oh, self.key.quality, self.key.fps, as_is).map(|e| (e, (ow, oh)));
                        self.want_key.store(true, Ordering::Relaxed);
                    }
                    let Some((e, _)) = enc.as_mut() else {
                        std::thread::sleep(Duration::from_millis(200));
                        continue;
                    };
                    bs_buf.clear();
                    let want_key = self.want_key.swap(false, Ordering::Relaxed);
                    let done = match e {
                        H264::Gpu(e, _) => {
                            let picture = if as_is { Picture::Bgr0(&own, own.len() / oh as usize) } else { Picture::I420([&scaler.y, &scaler.u, &scaler.v]) };
                            e.encode(picture, want_key, &mut bs_buf).map(Some)
                        }
                        H264::Cpu(e) => cpu_encode(e, &scaler.yuv_slices(ow, oh), want_key, t0.elapsed(), &mut bs_buf),
                    };
                    match done {
                        Ok(Some(key)) => (packet(1 + kind_add, key, ow, oh, t_us, &bs_buf), key),
                        // left out by the rate control
                        Ok(None) => {
                            sent_seq = fseq;
                            continue;
                        }
                        Err(e) => {
                            // a GPU that stopped encoding (its driver, its limit of sessions): the CPU does from here on
                            if matches!(enc, Some((H264::Gpu(..), _))) {
                                warn!("the stream's encoder: {e:#}; encoding on the CPU");
                                GPU_ENCODES.store(false, Ordering::Relaxed);
                            }
                            enc = None;
                            continue;
                        }
                    }
                }
            };
            if codec == Codec::Jpeg {
                self.want_key.store(false, Ordering::Relaxed);
            }
            sent_seq = fseq;
            let len = pkt.len();
            self.broadcast(pkt, key);
            let mut st = self.stats.lock().unwrap();
            st.frames += 1;
            st.bytes += len as u64;
            st.last_encode_ms = started.elapsed().as_secs_f64() * 1000.0;
            st.size = (ow, oh);
        }
    }
}

static GPU_ENCODES: AtomicBool = AtomicBool::new(false);

/// Whether H.264 streams are encoded on a GPU here: found once, by encoding a picture (X86SIM_SHARE_ENCODER=cpu: never)
pub fn gpu_encodes() -> bool {
    static FOUND: OnceLock<()> = OnceLock::new();
    FOUND.get_or_init(|| {
        let works = || Encoder::new((256, 256), true, 1_000_000, 60)?.encode(Picture::Bgr0(&[0; 256 * 256 * 4], 256 * 4), true, &mut Vec::new());
        if std::env::var("X86SIM_SHARE_ENCODER").as_deref() != Ok("cpu") {
            match works() {
                Ok(_) => GPU_ENCODES.store(true, Ordering::Relaxed),
                Err(e) => debug!("streams are encoded on the CPU: {e:#}"),
            }
        }
    });
    GPU_ENCODES.load(Ordering::Relaxed)
}

enum H264 {
    /// and whether it takes the ring's pictures as they are (else I420)
    Gpu(Encoder, bool),
    Cpu(openh264::encoder::Encoder),
}

impl H264 {
    fn new(w: u32, h: u32, quality: u8, fps: u32, as_is: bool) -> Option<H264> {
        if gpu_encodes() {
            match Encoder::new((w, h), as_is, bits(w, h, quality), fps) {
                Ok(e) => return Some(H264::Gpu(e, as_is)),
                Err(e) => warn!("a stream of {w}x{h}: {e:#}; encoding on the CPU"),
            }
        }
        // a picture kept as it is has no I420 planes: the next one does, without the GPU
        if as_is {
            GPU_ENCODES.store(false, Ordering::Relaxed);
            return None;
        }
        cpu_encoder(w, h, quality, fps).map(H264::Cpu)
    }
}

/// Bits per second, scaled to the picture: a phone UI at 720 x 1560 gets ~1.5 / 3.5 / 8 Mbit/s
fn bits(w: u32, h: u32, quality: u8) -> u32 {
    let bpp = [1.4f64, 3.2, 7.0][quality.min(2) as usize];
    ((w as f64 * h as f64) / (720.0 * 1560.0) * bpp * 1e6).clamp(400e3, 20e6) as u32
}

/// One picture through OpenH264, appended to `out`: a key frame or not, None if the encoder left it out
fn cpu_encode(e: &mut openh264::encoder::Encoder, yuv: &openh264::formats::YUVSlices, key: bool, t: Duration, out: &mut Vec<u8>) -> anyhow::Result<Option<bool>> {
    use openh264::encoder::FrameType;
    if key {
        e.force_intra_frame();
    }
    let bs = e.encode_at(yuv, openh264::Timestamp::from_millis(t.as_millis() as u64))?;
    let key = match bs.frame_type() {
        FrameType::Skip | FrameType::Invalid => return Ok(None),
        t => matches!(t, FrameType::IDR | FrameType::I),
    };
    bs.write_vec(out);
    Ok(Some(key))
}

fn cpu_encoder(w: u32, h: u32, quality: u8, fps: u32) -> Option<openh264::encoder::Encoder> {
    use openh264::encoder::*;
    let threads = std::thread::available_parallelism().map(|p| p.get()).unwrap_or(1).clamp(1, 4) as u16;
    // ScreenContentRealTime runs an expensive intra-block-copy hash search that doubles CPU encode
    // time on animated/scrolling frames; use CameraVideoRealTime when targeting >30 fps so 60 fps
    // streams stay well inside the 16.67 ms budget.
    let usage = if fps > 30 { UsageType::CameraVideoRealTime } else { UsageType::ScreenContentRealTime };
    let mut cfg = EncoderConfig::new()
        .usage_type(usage)
        .bitrate(BitRate::from_bps(bits(w, h, quality)))
        .max_frame_rate(FrameRate::from_hz(fps as f32))
        .rate_control_mode(RateControlMode::Bitrate)
        .skip_frames(false)
        .intra_frame_period(IntraFramePeriod::from_num_frames(0))
        .complexity(Complexity::Low)
        // What the planes are (I420Scaler: BT.601 limited range, of sRGB). A stream that says nothing leaves it to the
        // decoder's guess: Chrome shows such a stream as BT.709, and pure green (0, 255, 0) comes out (0, 215, 0)
        .vui(VuiConfig::bt709().matrix_coefficients(MatrixCoefficients::Smpte170M))
        .num_threads(threads);
    // OpenH264 only parallelizes across slices; enable multi-slice when multiple threads are available
    // and the frame is large enough to benefit (keeps tiny streams single-slice).
    if threads > 1 && w * h >= 256 * 256 {
        cfg = cfg.max_slice_len(8192);
    }
    Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg).ok()
}

/// A still JPEG of a phone's newest frame, upright, at most `max_w` wide (dashboard thumbnails)
pub fn snapshot_jpeg(inst: &Instance, max_w: u32, quality: u8) -> Option<Vec<u8>> {
    let mut o = 0;
    let t = target(inst, &mut o);
    let mut ring = Ring::new(&t.ring);
    ring.latest_with(|f, px| {
        let (ow, oh) = out_size(f.w, f.h, t.rot, max_w);
        scale(f, px, t.rot, ow, oh).jpeg(quality)
    })
}

/// A full-size PNG of a frame, upright, with the frame's seq and publish time (CLOCK_REALTIME ns)
pub struct Snapshot {
    pub png: Vec<u8>,
    pub seq: u64,
    pub t_ns: u64,
    /// with `fresh` asked: whether the frame was published after the request
    pub fresh: Option<bool>,
}

/// The newest frame as a full-size PNG, upright. `fresh`: if no frame was published since this call, waits up to
/// that long for one (Ring::latest_since)
pub fn snapshot_png(inst: &Instance, fresh: Option<std::time::Duration>) -> Option<Snapshot> {
    let mut o = 0;
    let t = target(inst, &mut o);
    let mut ring = Ring::new(&t.ring);
    let (f, fresh) = match fresh {
        Some(d) => {
            let s0 = ring.seq();
            let f = ring.latest_since(s0, d)?;
            let after = f.seq > s0;
            (f, Some(after))
        }
        None => (ring.latest()?, None),
    };
    Some(Snapshot { png: f.png(t.rot).ok()?, seq: f.seq, t_ns: f.t_ns, fresh })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_turns_like_png() {
        // 2x1 BGRA: left red, right blue; 270 shows framebuffer x running down the picture (Frame::png)
        let f = Frame { w: 2, h: 1, stride: 8, seq: 1, t_ns: 0, bgra: vec![] };
        let px = vec![0, 0, 255, 255, 255, 0, 0, 255];
        let r = scale(&f, &px, 0, 2, 1);
        assert_eq!(r.px, vec![255, 0, 0, 0, 0, 255]);
        let r = scale(&f, &px, 270, 1, 2);
        assert_eq!(r.px, vec![255, 0, 0, 0, 0, 255]);
        let r = scale(&f, &px, 90, 1, 2);
        assert_eq!(r.px, vec![0, 0, 255, 255, 0, 0]);
        let r = scale(&f, &px, 180, 2, 1);
        assert_eq!(r.px, vec![0, 0, 255, 255, 0, 0]);
    }

    #[test]
    fn scale_turned_panels_across_tiles_with_padding() {
        let (w, h, stride) = (40u32, 12u32, 172u32);
        let f = Frame { w, h, stride, seq: 1, t_ns: 0, bgra: vec![] };
        let mut px = vec![0u8; (stride * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let offset = (y * stride + x * 4) as usize;
                px[offset..offset + 3].copy_from_slice(&[x as u8, y as u8, (x + y) as u8]);
            }
        }
        let plain = scale(&f, &px, 0, 20, 6);
        for rot in [90, 270] {
            let turned = scale(&f, &px, rot, 6, 20);
            for y in 0..20 {
                for x in 0..6 {
                    let (source_x, source_y) = if rot == 90 { (19 - y, x) } else { (y, 5 - x) };
                    let source = (source_y * 20 + source_x) * 3;
                    let dest = (y * 6 + x) * 3;
                    assert_eq!(&turned.px[dest..dest + 3], &plain.px[source..source + 3]);
                }
            }
        }
    }

    #[test]
    fn scale_averages_and_sizes() {
        let f = Frame { w: 4, h: 2, stride: 16, seq: 1, t_ns: 0, bgra: vec![] };
        // checkerboard black / white: halved, every pixel is grey
        let mut px = vec![0u8; 32];
        for y in 0..2 {
            for x in 0..4 {
                let v = if (x + y) % 2 == 0 { 0 } else { 255 };
                px[y * 16 + x * 4..y * 16 + x * 4 + 3].copy_from_slice(&[v, v, v]);
            }
        }
        let r = scale(&f, &px, 0, 2, 1);
        assert!(r.px.iter().all(|&v| v == 128), "{:?}", r.px);
        assert_eq!(out_size(1206, 2622, 0, 720), (720, 1564));
        assert_eq!(out_size(1206, 2622, 90, 720), (720, 330));
        assert_eq!(out_size(100, 200, 0, 720), (100, 200));
    }

    #[test]
    fn i420_scaler_matches_scale_and_i420_all_rotations() {
        let (fw, fh, stride) = (66u32, 42u32, 272u32);
        let f = Frame { w: fw, h: fh, stride, seq: 1, t_ns: 0, bgra: vec![] };
        let mut px = vec![0u8; (stride * fh) as usize];
        for y in 0..fh {
            for x in 0..fw {
                let o = (y * stride + x * 4) as usize;
                px[o] = ((x * 7 + y * 3) & 0xff) as u8;
                px[o + 1] = ((x * 5 + y * 11) & 0xff) as u8;
                px[o + 2] = ((x * 13 + y * 2) & 0xff) as u8;
                px[o + 3] = 255;
            }
        }
        let mut scaler = I420Scaler::default();
        for rot in [0, 90, 180, 270] {
            for max_w in [20, 32, 66] {
                let (ow, oh) = out_size(fw, fh, rot, max_w);
                let (ey, eu, ev) = scale(&f, &px, rot, ow, oh).i420();
                scaler.convert(&f, &px, rot, ow, oh);
                assert_eq!(scaler.y, ey, "Y mismatch rot={rot} {ow}x{oh}");
                assert_eq!(scaler.u, eu, "U mismatch rot={rot} {ow}x{oh}");
                assert_eq!(scaler.v, ev, "V mismatch rot={rot} {ow}x{oh}");
            }
        }
    }

    #[test]
    fn i420_scaler_threaded_odd_sizes_and_padding() {
        // big enough for the banded (threaded) path; odd framebuffer sizes and a padded stride; a band count that does not
        // divide the chroma rows; a frame smaller than the 16 px minimum (sampled up)
        for (fw, fh, pad) in [(601u32, 1303u32, 68u32), (1206, 2622, 0), (777, 501, 4), (10, 7, 12)] {
            let stride = fw * 4 + pad;
            let f = Frame { w: fw, h: fh, stride, seq: 1, t_ns: 0, bgra: vec![] };
            let px: Vec<u8> = (0..(stride * fh) as usize).map(|i| ((i * 2654435761usize) >> 13) as u8).collect();
            let mut scaler = I420Scaler::default();
            for rot in [0, 90, 180, 270] {
                for max_w in [16, 300, 392, 784, 4000] {
                    let (ow, oh) = out_size(fw, fh, rot, max_w);
                    let (ey, eu, ev) = scale(&f, &px, rot, ow, oh).i420();
                    scaler.convert(&f, &px, rot, ow, oh);
                    assert!(scaler.y == ey && scaler.u == eu && scaler.v == ev, "mismatch {fw}x{fh}+{pad} rot={rot} -> {ow}x{oh}");
                }
            }
        }
    }

    #[test]
    fn h264_encodes_a_key_frame() {
        let rgb = Rgb { w: 64, h: 128, px: (0..64 * 128 * 3).map(|i| (i % 251) as u8).collect() };
        let mut e = cpu_encoder(64, 128, 1, 30).unwrap();
        e.force_intra_frame();
        let (y, u, v) = rgb.i420();
        let yuv = openh264::formats::YUVSlices::new((&y, &u, &v), (64, 128), (64, 32, 32));
        let bs = e.encode(&yuv).unwrap();
        assert_eq!(bs.frame_type(), openh264::encoder::FrameType::IDR);
        let b = bs.to_vec();
        // Annex B with an SPS first (what the page reads the codec string from)
        assert_eq!(&b[..4], &[0, 0, 0, 1]);
        assert_eq!(b[4] & 0x1f, 7);

        // 60 fps high-res path (multi-threaded multi-slice + CameraVideoRealTime) also emits a valid Annex B IDR.
        let f60 = Frame { w: 512, h: 512, stride: 512 * 4, seq: 1, t_ns: 0, bgra: vec![] };
        let px60: Vec<u8> = (0..512 * 512 * 4).map(|i| ((i * 17) & 0xff) as u8).collect();
        let mut scaler = I420Scaler::default();
        scaler.convert(&f60, &px60, 0, 320, 320);
        let mut e60 = cpu_encoder(320, 320, 2, 60).unwrap();
        e60.force_intra_frame();
        let bs60 = e60.encode(&scaler.yuv_slices(320, 320)).unwrap();
        assert_eq!(bs60.frame_type(), openh264::encoder::FrameType::IDR);
        let b60 = bs60.to_vec();
        assert_eq!(&b60[..4], &[0, 0, 0, 1]);
        assert_eq!(b60[4] & 0x1f, 7);
    }
}
