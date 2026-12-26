//! A retail device's screen and input in x86Sim's own surfaces: the bridge between ikernel's panel link
//! (external/idroid kernel/hostlink.h, a Unix socket ikernel serves once backboardd runs) and what the launcher, the
//! hub and the CLI read and write for every device:
//!
//! - frames: ikernel writes them into the device's frame ring (--panel-ring), in host/simfb's layout
//!   (docs/protocols/SIMFB.md, version 2: a futex wake on every publish), so `ring.rs` (screenshots, the stream,
//!   `x86sim wait`) reads them unchanged. The ring is made here, when it asks for one of a size ('IDFN'), and it says
//!   each frame ('IDFR'); the panel switched off ('IDPW' 0) publishes a black frame, as the screen goes dark;
//! - the simhid text commands (core hid.rs) on `data/simhid.sock` become touches ('IDTC'), buttons ('IDKY'), a
//!   hardware keyboard ('IDKB' attach, 'IDKK' keys) and the orientation sensor's samples ('IDSN');
//! - a Mac has a mouse instead of a touchscreen: "pointer" and "wheel" become its pointer ('IDPT', absolute) and wheel
//!   ('IDCR'), a finger presses its left button. macOS draws the cursor on a layer of its own, which the frames leave
//!   out: its picture ('IDCB') and place ('IDCP') become `cursor_file`, for the viewer's own pointer to look like it.
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const fn magic(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}
const FRAME: u32 = magic(b"IDFR");
const RING: u32 = magic(b"IDFN");
const POWER: u32 = magic(b"IDPW");
const CURSOR: u32 = magic(b"IDCB");
const CURSOR_AT: u32 = magic(b"IDCP");
const CURSOR_ON: u32 = magic(b"IDCU");
const TOUCH: u32 = magic(b"IDTC");
const TRACKPAD: u32 = magic(b"IDTP");
const BUTTON: u32 = magic(b"IDKY");
const KEYBOARD: u32 = magic(b"IDKB");
const KEY: u32 = magic(b"IDKK");
const WHEEL: u32 = magic(b"IDCR");
const POINTER: u32 = magic(b"IDPT");
const SENSOR: u32 = magic(b"IDSN");
/// (hostlink.h `Sensor`)
const ORIENTATION: u32 = 5;

// ---- the frame ring (writer side of ring.rs) ----

const HDR: usize = 4096;
const SLOTS: usize = 3;

pub struct RingWriter {
    path: PathBuf,
    mm: Option<memmap2::MmapMut>,
    size: (u32, u32),
}

impl RingWriter {
    pub fn new(path: &Path) -> RingWriter {
        RingWriter { path: path.to_path_buf(), mm: None, size: (0, 0) }
    }

    /// A new ring file of this size, no frame in it yet, renamed into place (readers of an older one see its inode go)
    fn make(&mut self, w: u32, h: u32) -> std::io::Result<()> {
        let slot_bytes = ((w as usize * h as usize * 4) + 4095) & !4095;
        let tmp = self.path.with_extension(format!("ring.{}", std::process::id()));
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&tmp)?;
        f.set_len((HDR + SLOTS * slot_bytes) as u64)?;
        // SAFETY: a file of ours, mapped shared; readers only read it (and the want word, which this writer ignores)
        let mut mm = unsafe { memmap2::MmapMut::map_mut(&f)? };
        let put = |mm: &mut memmap2::MmapMut, o: usize, v: u32| mm[o..o + 4].copy_from_slice(&v.to_le_bytes());
        mm[..4].copy_from_slice(b"SFBR");
        put(&mut mm, 4, 2);
        put(&mut mm, 8, SLOTS as u32);
        put(&mut mm, 12, slot_bytes as u32);
        put(&mut mm, 16, w);
        put(&mut mm, 20, h);
        put(&mut mm, 24, w * 4);
        put(&mut mm, 40, SLOTS as u32 - 1);
        put(&mut mm, 192 + 8 * 9, std::process::id());
        std::fs::rename(&tmp, &self.path)?;
        self.mm = Some(mm);
        self.size = (w, h);
        Ok(())
    }

    fn atomic64(&mut self, o: usize) -> &std::sync::atomic::AtomicU64 {
        let mm = self.mm.as_mut().unwrap();
        assert!(o.is_multiple_of(8) && o + 8 <= mm.len());
        // SAFETY: an aligned u64 inside the mapping, shared with readers that read it atomically
        unsafe { &*(mm.as_mut_ptr().add(o) as *const std::sync::atomic::AtomicU64) }
    }

    /// The panel went dark: a black frame after the newest one (ikernel writes the others)
    pub fn black(&mut self) {
        let Some(mm) = self.mm.as_ref() else { return };
        let word = |o: usize| u32::from_le_bytes(mm[o..o + 4].try_into().unwrap()) as usize;
        let slot = (word(40) + 1) % SLOTS;
        let (rec, base, (w, h)) = (64 + 32 * slot, HDR + slot * word(12), self.size);
        let seq = self.atomic64(32).load(Ordering::Acquire) + 1;
        self.atomic64(rec).store(0, Ordering::Release);
        let mm = self.mm.as_mut().unwrap();
        mm[base..base + w as usize * h as usize * 4].chunks_exact_mut(4).for_each(|px| px.copy_from_slice(&[0, 0, 0, 255]));
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        mm[rec + 8..rec + 16].copy_from_slice(&now.to_le_bytes());
        for (i, v) in [w, h, w * 4, 0].into_iter().enumerate() {
            mm[rec + 16 + 4 * i..rec + 20 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        self.atomic64(rec).store(seq, Ordering::Release);
        // SAFETY: the header's latest word (offset 40), aligned, in the mapping
        unsafe { (*(self.mm.as_mut().unwrap().as_mut_ptr().add(40) as *const std::sync::atomic::AtomicU32)).store(slot as u32, Ordering::Release) };
        self.atomic64(32).store(seq, Ordering::Release);
        // SAFETY: FUTEX_WAKE (shared) on the low word of the header's seq: readers in Ring::wait sleep there
        unsafe { libc::syscall(libc::SYS_futex, self.mm.as_mut().unwrap().as_mut_ptr().add(32), 1 /* FUTEX_WAKE */, i32::MAX, 0, 0, 0) };
    }
}

// ---- the panel link ----

/// The client end of the panel link, shared by the frame reader and the input side
#[derive(Clone, Default)]
pub struct Link {
    w: Arc<Mutex<Option<UnixStream>>>,
    /// the hardware keyboard is attached (slot 0)
    kb: Arc<AtomicBool>,
    /// where the keyboard's connection is kept across boots, as host/indigohid keeps a simulator's (<data>/hwkeyboard,
    /// crate::hid::Hid::hw_keyboard_connected): connected unless it says disconnected
    kb_state: PathBuf,
    /// an Apple TV or a Mac: keys go on the buttons' record (the remote's, the built-in keyboard's), as from iDroid's
    /// app; neither takes those of an attached keyboard
    builtin: bool,
    /// a Mac: its screen in points
    mouse: Option<(f32, f32)>,
    pointer: Arc<Mutex<Pointer>>,
    /// the input socket's client this clone is for (1..)
    client: u64,
    pub frames: Arc<AtomicU64>,
}

/// A Mac's pointer as last sent, one for every client
#[derive(Clone, Copy)]
struct Pointer {
    /// 0..1 of the screen
    x: f32,
    y: f32,
    /// 1 left, 2 right, 4 middle (as a browser's `MouseEvent.buttons`)
    buttons: u32,
    /// the client that holds the buttons: nobody else moves the pointer meanwhile. 0: a client that is gone (a press
    /// and its release may come from two runs of the CLI)
    holder: u64,
    sent: Instant,
    /// the wheel's turn (x, y) not sent yet
    turn: (f32, f32),
}

impl Default for Pointer {
    fn default() -> Pointer {
        Pointer { x: 0.5, y: 0.5, buttons: 0, holder: 0, sent: Instant::now(), turn: (0.0, 0.0) }
    }
}

/// Points a Mac's page moves for one unit of the wheel (ikernel's kWheelPerPixel)
const WHEEL_PT: f32 = 40.0;
/// The least the wheel turns at once: macOS makes a smaller turn this one
const WHEEL_LEAST: f32 = 0.1;
/// Units of a mouse wheel's notch (iDroid's app: PanelView.handleMouseEvent)
const WHEEL_NOTCH: f32 = 3.0;

impl Link {
    pub fn new(builtin: bool, mouse: Option<(f32, f32)>, kb_state: PathBuf) -> Link {
        Link { builtin, mouse, kb_state, ..Default::default() }
    }

    /// Connect Hardware Keyboard (`hwkb`): attached or not now, and kept for the next boot
    fn hw_keyboard(&self, on: bool) {
        let _ = std::fs::write(&self.kb_state, if on { "connected\n" } else { "disconnected\n" });
        self.keyboard(on);
    }

    fn send(&self, b: &[u8]) {
        let mut g = self.w.lock().unwrap();
        if let Some(s) = g.as_mut() {
            if s.write_all(b).is_err() {
                *g = None;
            }
        }
    }

    /// Input reaches the device: the panel link to ikernel is open and its display has sent frames (ikernel hands the
    /// link's touches, keys and buttons to the guest's HID services as they come)
    fn up(&self) -> bool {
        self.w.lock().unwrap().is_some() && self.frames.load(Ordering::Relaxed) > 0
    }

    fn words(&self, w: &[u32]) {
        let b: Vec<u8> = w.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.send(&b);
    }

    /// A finger on the screen; on a Mac, on its trackpad
    pub fn touch(&self, finger: u32, phase: u32, x: f32, y: f32) {
        self.words(&[if self.mouse.is_some() { TRACKPAD } else { TOUCH }, finger, phase, x.clamp(0.0, 1.0).to_bits(), y.clamp(0.0, 1.0).to_bits()]);
    }

    /// Changes a Mac's pointer and sends it where that changed something; false: another client holds a button
    fn point(&self, change: impl FnOnce(&mut Pointer)) -> bool {
        let mut p = self.pointer.lock().unwrap();
        if p.buttons != 0 && p.holder != 0 && p.holder != self.client {
            return false;
        }
        let old = *p;
        change(&mut p);
        (p.x, p.y) = (p.x.clamp(0.0, 1.0), p.y.clamp(0.0, 1.0));
        p.holder = self.client;
        if (p.x, p.y, p.buttons) != (old.x, old.y, old.buttons) {
            p.sent = Instant::now();
            self.words(&[POINTER, p.buttons, 1 /* absolute */, p.x.to_bits(), p.y.to_bits()]);
        }
        true
    }

    /// A Mac's wheel, in its units: positive scrolls the page down / right. A touchpad's small turns add up to one macOS
    /// takes as it is
    fn wheel(&self, dx: f32, dy: f32) {
        let mut p = self.pointer.lock().unwrap();
        let due = |rest: &mut f32, d: f32| {
            *rest += d;
            if rest.abs() < WHEEL_LEAST { 0.0 } else { std::mem::take(rest) }
        };
        let (x, y) = (due(&mut p.turn.0, dx), due(&mut p.turn.1, dy));
        if (x, y) != (0.0, 0.0) {
            self.words(&[WHEEL, y.to_bits(), x.to_bits(), 0, 0]);
        }
    }

    pub fn button(&self, page: u32, usage: u32, down: bool) {
        self.words(&[BUTTON, page, usage, down as u32, 0]);
    }

    /// The hardware keyboard on slot 0: attached (a USB keyboard, as a Mac's in Apple's simulator) or gone
    pub fn keyboard(&self, on: bool) {
        let mut b = Vec::with_capacity(188);
        for w in [KEYBOARD, 0] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        let mut info = [0u8; 180];
        if on {
            // vendor Apple, product Magic Keyboard (USB), flags present | USB
            info[..4].copy_from_slice(&0x05acu32.to_le_bytes());
            info[4..8].copy_from_slice(&0x029cu32.to_le_bytes());
            info[8..12].copy_from_slice(&(1u32 | 8).to_le_bytes());
            let uuid = b"8f5d2f2e-0000-4000-8000-78383673696d";
            info[12..12 + uuid.len()].copy_from_slice(uuid);
            let name = b"x86Sim Keyboard";
            info[52..52 + name.len()].copy_from_slice(name);
        }
        b.extend_from_slice(&info);
        self.send(&b);
        self.kb.store(on, Ordering::SeqCst);
    }

    pub fn key(&self, page: u32, usage: u32, down: bool) {
        if self.builtin {
            return self.button(page, usage, down);
        }
        if !self.kb.load(Ordering::SeqCst) {
            self.keyboard(true);
        }
        self.words(&[KEY, 0, page, usage, down as u32]);
    }
}

/// Where a Mac's cursor is written, beside its frame ring: the hub's "cursor" message (share/server.rs), as JSON
pub fn cursor_file(ring: &Path) -> PathBuf {
    ring.with_extension("cursor")
}

/// How long the pointer rests before the cursor's place is its own (a sample takes a frame or two to be drawn)
const CURSOR_REST: Duration = Duration::from_millis(60);

/// A Mac's cursor. The link gives its picture and where that picture is, not which point of it points: that is where the
/// pointer was put, once it rests, and is remembered for each picture.
#[derive(Default)]
struct Cursor {
    size: (u32, u32),
    rgba: Vec<u8>,
    /// hashes of the pictures seen, with their pointing dots (in the panel's pixels from the top left)
    dots: HashMap<u64, (i32, i32)>,
    hash: u64,
    /// the last 'IDCP': left, top, width, height, the panel's width and height, shown
    at: (i32, i32, u32, u32, u32, u32, bool),
    /// the picture or its place changed since the last look at the resting pointer
    moved: bool,
    written: Option<(u64, (i32, i32), bool)>,
}

impl Cursor {
    fn picture(&mut self, w: u32, h: u32, rgba: &[u8]) {
        let mut s = std::hash::DefaultHasher::new();
        (w, h, rgba).hash(&mut s);
        (self.hash, self.size, self.moved) = (s.finish(), (w, h), true);
        self.rgba = rgba.to_vec();
    }

    fn place(&mut self, xy: u32, wh: u32, panel: u32) {
        let (x, y) = (xy as u16 as i16 as i32, (xy >> 16) as u16 as i16 as i32);
        self.at = (x, y, wh & 0xffff, wh >> 16, panel & 0xffff, panel >> 16 & 0x7fff, panel >> 31 != 0);
        self.moved = true;
    }

    /// The pointer rests at (x, y), 0..1: the picture's dot is there
    fn rest(&mut self, x: f32, y: f32) {
        let (left, top, w, h, pw, ph, shown) = self.at;
        let dot = ((x * pw as f32).round() as i32 - left, (y * ph as f32).round() as i32 - top);
        // (at the screen's edges macOS cuts the layer to the screen, so its corner is not the picture's)
        let whole = left > 0 && top > 0 && left + (w as i32) < pw as i32 && top + (h as i32) < ph as i32;
        if shown && whole && (0..=w as i32).contains(&dot.0) && (0..=h as i32).contains(&dot.1) {
            self.dots.insert(self.hash, dot);
        }
        self.moved = false;
    }

    /// The message for the viewers when what they should show changed (sizes in parts of the screen's width)
    fn message(&mut self) -> Option<serde_json::Value> {
        let (_, _, w, _, pw, _, shown) = self.at;
        let dot = *self.dots.get(&self.hash)?;
        let now = (self.hash, dot, shown);
        if self.written == Some(now) {
            return None;
        }
        self.written = Some(now);
        if !shown {
            return Some(serde_json::json!({"t": "cursor"}));
        }
        let mut png = vec![];
        let mut e = png::Encoder::new(&mut png, self.size.0, self.size.1);
        e.set_color(png::ColorType::Rgba);
        e.write_header().ok()?.write_image_data(&self.rgba).ok()?;
        let part = |v: f64| v / pw as f64;
        Some(serde_json::json!({"t": "cursor", "png": crate::ax::base64(&png), "px": self.size.0, "w": part(w.into()), "x": part(dot.0.into()), "y": part(dot.1.into())}))
    }
}

/// Reads the panel link's messages until it closes: frames into `ring`
fn read_frames(mut s: UnixStream, ring: &mut RingWriter, link: &Link) -> std::io::Result<()> {
    let mut hdr = [0u8; 16];
    let mut px = vec![];
    let mut cursor = Cursor::default();
    let file = cursor_file(&ring.path);
    loop {
        if cursor.moved {
            let mut p = libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one pollfd of ours
            let more = unsafe { libc::poll(&mut p, 1, CURSOR_REST.as_millis() as i32) } != 0;
            let at = *link.pointer.lock().unwrap();
            if at.sent.elapsed() >= CURSOR_REST {
                cursor.rest(at.x, at.y);
            }
            if let Some(m) = cursor.message() {
                let tmp = file.with_extension("cursor.new");
                std::fs::write(&tmp, m.to_string()).and_then(|()| std::fs::rename(&tmp, &file))?;
            }
            if !more {
                continue;
            }
        }
        s.read_exact(&mut hdr)?;
        let w = |i: usize| u32::from_le_bytes(hdr[i * 4..i * 4 + 4].try_into().unwrap());
        match w(0) {
            FRAME => {
                link.frames.fetch_add(1, Ordering::Relaxed);
            }
            RING => ring.make(w(1), w(2))?,
            CURSOR => {
                let n = w(1) as usize * w(2) as usize * 4;
                if n > 16 << 20 {
                    return Err(std::io::Error::other(format!("a {}x{} cursor", w(1), w(2))));
                }
                px.resize(n, 0);
                s.read_exact(&mut px)?;
                cursor.picture(w(1), w(2), &px);
            }
            CURSOR_AT => cursor.place(w(1), w(2), w(3)),
            POWER if w(1) == 0 => ring.black(),
            _ => {}
        }
    }
}

/// Keeps the device's panel link up while `alive`: connects (the socket appears once backboardd runs), reads frames,
/// connects again after the link drops (a respring)
pub fn serve_frames(sock: PathBuf, ring: PathBuf, link: Link, alive: Arc<AtomicBool>) {
    let _ = std::fs::remove_file(&ring);
    let _ = std::fs::remove_file(cursor_file(&ring));
    let mut writer = RingWriter::new(&ring);
    let mut said = false;
    while alive.load(Ordering::SeqCst) {
        let Ok(s) = UnixStream::connect(&sock) else {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        };
        if !said {
            eprintln!("retail: panel link up ({})", sock.display());
            said = true;
        }
        *link.w.lock().unwrap() = s.try_clone().ok();
        // a hardware keyboard is connected from the start, as in a simulator (a software keyboard shows only when
        // disconnected); otherwise the next key attaches one
        link.kb.store(false, Ordering::SeqCst);
        if !link.builtin && std::fs::read_to_string(&link.kb_state).map_or(true, |s| s.trim() != "disconnected") {
            link.keyboard(true);
        }
        *link.pointer.lock().unwrap() = Pointer::default();
        if link.mouse.is_some() {
            link.words(&[CURSOR_ON, 1, 0, 0, 0]);
        }
        if let Err(e) = read_frames(s, &mut writer, &link) {
            if alive.load(Ordering::SeqCst) {
                eprintln!("retail: panel link: {e}");
            }
        }
        *link.w.lock().unwrap() = None;
        std::thread::sleep(Duration::from_millis(250));
    }
}

// ---- simhid's text commands ----

/// A hardware button by simhid's name: (HID page, usage). An iPhone 14's buttons: side (Consumer Power), volume up /
/// down; home is Consumer Menu, which SpringBoard takes as the home button (Apple's simulator sends the same)
pub fn button_usage(name: &str) -> Option<(u32, u32)> {
    Some(match name {
        "home" | "crown" => (0x0c, 0x40),
        "lock" | "side" | "power" => (0x0c, 0x30),
        "volup" => (0x0c, 0xe9),
        "voldown" => (0x0c, 0xea),
        "mute" => (0x0c, 0xe2),
        "siri" => (0x0c, 0xcf),
        "playpause" => (0x0c, 0xcd),
        // an Apple TV's Siri Remote (host/indigohid's usages): the TV button, select, and Back as its Menu (Generic
        // Desktop's System Menu): tvOS on the panel link takes no Consumer AC Back (0x224)
        "tv" => (0x0c, 0x60),
        "select" => (0x0c, 0x80),
        "back" | "menu" => (0x01, 0x86),
        _ => return None,
    })
}

fn num(s: Option<&str>) -> Option<u32> {
    let s = s?;
    s.strip_prefix("0x").map_or_else(|| s.parse().ok(), |h| u32::from_str_radix(h, 16).ok())
}

fn phase(s: Option<&str>) -> Option<u32> {
    Some(match s? {
        "down" | "began" => 0,
        "move" | "moved" => 1,
        "up" | "ended" => 2,
        "cancel" | "cancelled" => 3,
        _ => return None,
    })
}

/// A mouse button by name (left when none is given) as `Pointer::buttons` has it
fn mouse_button(name: Option<&str>) -> Result<u32, String> {
    Ok(match name.unwrap_or("left") {
        "left" => 1,
        "right" => 2,
        "middle" => 4,
        b => return Err(format!("pointer: button {b:?}: left, right or middle")),
    })
}

/// A Mac's "pointer ..." and "wheel ..." (docs/protocols/SIMHID.md), on a screen of `points`
fn mouse_command(link: &Link, points: (f32, f32), line: &str) -> Result<(), String> {
    let w: Vec<&str> = line.split_whitespace().collect();
    let n = |i: usize| w.get(i).and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).ok_or_else(|| format!("{}: a number is missing", w[..w.len().min(2)].join(" ")));
    match (w[0], w.get(1).copied().unwrap_or("")) {
        ("pointer", "at") => {
            let (x, y, held) = (n(2)?, n(3)?, num(w.get(4).copied()));
            link.point(|p| (p.x, p.y, p.buttons) = (x, y, held.unwrap_or(p.buttons)));
        }
        ("pointer", "move") => {
            let (dx, dy) = (n(2)? / points.0, n(3)? / points.1);
            link.point(|p| (p.x, p.y) = (p.x + dx, p.y + dy));
        }
        ("pointer", "button") => {
            let (up, b) = (w.get(2) == Some(&"up"), mouse_button(w.get(3).copied())?);
            link.point(|p| p.buttons = if up { p.buttons & !b } else { p.buttons | b });
        }
        ("pointer", "click") => {
            let b = mouse_button(w.get(2).copied())?;
            link.point(|p| p.buttons |= b);
            std::thread::sleep(Duration::from_millis(60));
            link.point(|p| p.buttons &= !b);
        }
        ("pointer", "scroll") => link.wheel(n(2)? / WHEEL_PT, n(3)? / WHEEL_PT),
        // the viewer went away: nothing stays pressed
        ("pointer", "remove") => {
            link.point(|p| p.buttons = 0);
        }
        ("wheel", "notch" | "px") => {
            let (dx, dy, x, y) = (n(2)?, n(3)?, n(4)?, n(5)?);
            let (kx, ky) = if w[1] == "px" { (points.0 / n(6)?.max(1.0) / WHEEL_PT, points.1 / n(7)?.max(1.0) / WHEEL_PT) } else { (WHEEL_NOTCH, WHEEL_NOTCH) };
            if link.point(|p| (p.x, p.y) = (x, y)) {
                link.wheel(dx * kx, dy * ky);
            }
        }
        // nothing to lift: a wheel has no finger
        ("wheel", "end" | "lift") => {}
        _ => return Err(format!("{line}: not a mouse command")),
    }
    Ok(())
}

/// One simhid command line, sent on `link`; Err: what it could not do (answered on the socket, as indigohid answers)
pub fn command(link: &Link, line: &str) -> Result<(), String> {
    let mut w = line.split_whitespace();
    let f = |s: Option<&str>| s.and_then(|v| v.parse::<f32>().ok());
    match w.next().unwrap_or("") {
        "touch" => {
            let p = phase(w.next()).ok_or("touch: down|move|up|cancel X Y")?;
            let (x, y) = (f(w.next()).ok_or("touch: X")?, f(w.next()).ok_or("touch: Y")?);
            if link.mouse.is_some() {
                link.point(|m| (m.x, m.y, m.buttons) = (x, y, if p < 2 { m.buttons | 1 } else { m.buttons & !1 }));
            } else {
                link.touch(0, p, x, y);
            }
        }
        "touch2" => {
            let p = phase(w.next()).ok_or("touch2: down|move|up X1 Y1 X2 Y2")?;
            let v: Vec<f32> = w.take(4).filter_map(|s| s.parse().ok()).collect();
            if v.len() != 4 {
                return Err("touch2: X1 Y1 X2 Y2".into());
            }
            // (two fingers on a trackpad: a scroll or a right click, where the pointer is)
            if p == 0 && link.mouse.is_some() {
                link.point(|m| (m.x, m.y) = ((v[0] + v[2]) / 2.0, (v[1] + v[3]) / 2.0));
            }
            link.touch(0, p, v[0], v[1]);
            link.touch(1, p, v[2], v[3]);
        }
        "button" => {
            let name = w.next().ok_or("button NAME down|up")?;
            let down = w.next() != Some("up");
            let (page, usage) = match (name, link.builtin) {
                ("home", true) => (0x0c, 0x60), // the remote's TV button (Consumer Data On Screen)
                _ => button_usage(name).ok_or_else(|| format!("button {name}: a retail device has no such button"))?,
            };
            link.button(page, usage, down);
        }
        "usage" => {
            let (page, usage) = (num(w.next()).ok_or("usage PAGE USAGE down|up")?, num(w.next()).ok_or("usage PAGE USAGE")?);
            link.button(page, usage, w.next() != Some("up"));
        }
        "key" => {
            let down = w.next() == Some("down");
            let usage = num(w.next()).ok_or("key down|up USAGE [PAGE]")?;
            let page = num(w.next()).unwrap_or(7);
            if page == 0x0c {
                link.button(page, usage, down);
            } else {
                link.key(page, usage, down);
            }
        }
        "hwkb" => link.hw_keyboard(w.next() != Some("disconnect")),
        // the Digital Crown: positive towards the bottom, on the link up
        "crown" => link.words(&[WHEEL, (-f(w.next()).ok_or("crown: DELTA")?).to_bits(), 0, 0, 0]),
        c @ ("pointer" | "wheel") => match link.mouse {
            Some(points) => mouse_command(link, points, line)?,
            None => return Err(format!("{c}: not supported on a retail device")),
        },
        // the device orientation, as host/indigohid's: a name or 1..6, Rotate Left / Right from the current one (the same
        // tables), printed by `orientation` from <data>/orientation, which this writes as indigohid does. The link's
        // orientation sensor: the phone held that way
        c @ ("orientation" | "rotate") => {
            let file = link.kb_state.with_file_name("orientation");
            let cur = std::fs::read_to_string(&file).ok().and_then(|s| crate::hid::orientation_name(&s)).map_or(1, |n| 1 + crate::hid::ORIENTATIONS.iter().position(|o| *o == n).unwrap_or(0));
            let o = match (c, w.next()) {
                ("rotate", Some("left")) => [3, 3, 4, 2, 1, 3, 3][cur],
                ("rotate", Some("right")) => [4, 4, 3, 1, 2, 4, 4][cur],
                ("rotate", _) => return Err("rotate: left or right".into()),
                (_, None) => cur,
                (_, Some(n)) => crate::hid::orientation_name(n).map(|n| 1 + crate::hid::ORIENTATIONS.iter().position(|o| *o == n).unwrap_or(0)).ok_or_else(|| format!("orientation: {n:?} is not one of {}", crate::hid::ORIENTATIONS.join(", ")))?,
            };
            link.words(&[SENSOR, ORIENTATION, (o as f32).to_bits(), 0, 0]);
            let _ = std::fs::write(&file, format!("{}\n", crate::hid::ORIENTATIONS[o - 1]));
        }
        // the App Switcher, as host/indigohid's: the home button pressed twice in quick succession
        "appswitcher" => {
            for i in 0..2 {
                link.button(0x0c, 0x40, true);
                std::thread::sleep(Duration::from_millis(60));
                link.button(0x0c, 0x40, false);
                if i == 0 {
                    std::thread::sleep(Duration::from_millis(80));
                }
            }
        }
        // the rest of simhid's (shake, biometric, gamepad, hinge, ...): not on this link yet (caps.rs refuses those commands)
        "" => {}
        c => return Err(format!("{c}: not supported on a retail device")),
    }
    Ok(())
}

/// Serves simhid's socket for the device (`data/simhid.sock`, what hid.rs and the hub connect to): one thread per
/// client, a line per command
/// The input socket's commands; `touched` (the jetsam's input mark), when given, is rewritten at each, so its mtime says
/// when the phone was last used
pub fn serve_input(sock: PathBuf, link: Link, alive: Arc<AtomicBool>, touched: Option<PathBuf>) -> std::io::Result<()> {
    let _ = std::fs::remove_file(&sock);
    let l = UnixListener::bind(&sock)?;
    l.set_nonblocking(true)?;
    let mut clients = 0;
    while alive.load(Ordering::SeqCst) {
        match l.accept() {
            Ok((c, _)) => {
                clients += 1;
                let (link, touched) = (Link { client: clients, ..link.clone() }, touched.clone());
                std::thread::spawn(move || {
                    let _ = c.set_nonblocking(false);
                    let mut out = c.try_clone().ok();
                    for line in std::io::BufReader::new(c).lines() {
                        let Ok(line) = line else { break };
                        // the health probe's (indigohid's answer: hid=1 when touches get through)
                        if line.trim() == "ping" {
                            if let Some(o) = out.as_mut() {
                                let _ = writeln!(o, "pong hid={}", u8::from(link.up()));
                            }
                            continue;
                        }
                        if let Some(t) = &touched {
                            let _ = std::fs::write(t, b"");
                        }
                        if let Err(e) = command(&link, line.trim()) {
                            if let Some(o) = out.as_mut() {
                                let _ = writeln!(o, "error {e}");
                            }
                        }
                    }
                    let mut p = link.pointer.lock().unwrap();
                    if p.holder == link.client {
                        p.holder = 0;
                    }
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e),
        }
    }
    let _ = std::fs::remove_file(&sock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ring made here reads back through ring.rs, and so does the black frame of a panel switched off
    #[test]
    fn ring_round_trip() {
        let d = std::env::temp_dir().join(format!("x86sim-retail-ring-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("t.ring");
        let mut w = RingWriter::new(&p);
        w.black(); // no ring yet: nothing
        w.make(3, 2).unwrap();
        w.black();
        w.black();
        let mut r = crate::ring::Ring::new(&p);
        assert_eq!((r.seq(), r.size()), (2, Some((3, 2))));
        let f = r.latest().unwrap();
        assert_eq!((f.w, f.h, f.seq), (3, 2, 2));
        assert_eq!(f.bgra, [0, 0, 0, 255].repeat(6));
        // a new size makes a new ring
        w.make(4, 4).unwrap();
        assert_eq!(crate::ring::Ring::new(&p).size(), Some((4, 4)));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// simhid's commands become the panel link's records
    #[test]
    fn commands_become_panel_records() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let link = Link::default();
        *link.w.lock().unwrap() = Some(a);
        command(&link, "touch down 0.25 0.5 bottom").unwrap();
        command(&link, "button side down").unwrap();
        assert!(command(&link, "button action down").is_err());
        assert!(command(&link, "biometric match").is_err());
        let mut buf = [0u8; 40];
        b.read_exact(&mut buf).unwrap();
        let w = |i: usize| u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!((w(0), w(1), w(2)), (TOUCH, 0, 0));
        assert_eq!((f32::from_bits(w(3)), f32::from_bits(w(4))), (0.25, 0.5));
        assert_eq!((w(5), w(6), w(7), w(8)), (BUTTON, 0x0c, 0x30, 1));
        // a key attaches the keyboard first (188 bytes), then the key
        command(&link, "key down 4").unwrap();
        let mut kb = [0u8; 188 + 20];
        b.read_exact(&mut kb).unwrap();
        assert_eq!(&kb[..4], b"IDKB");
        assert_eq!(&kb[188..192], b"IDKK");
        assert_eq!(u32::from_le_bytes(kb[200..204].try_into().unwrap()), 4);
        // a TV's: the remote's, no keyboard
        let tv = Link { builtin: true, ..link };
        command(&tv, "key down 0x4f").unwrap();
        command(&tv, "button home down").unwrap();
        b.read_exact(&mut buf).unwrap();
        let w = |i: usize| u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!((w(0), w(1), w(2), w(3)), (BUTTON, 7, 0x4f, 1));
        assert_eq!((w(5), w(6), w(7)), (BUTTON, 0x0c, 0x60));
        // neither has a mouse
        assert!(command(&tv, "wheel notch 0 1 0.5 0.5").is_err());
        assert!(command(&tv, "pointer at 0.5 0.5").is_err());
    }

    /// The device orientation as the orientation sensor's samples, Rotate Left / Right from the one written last, as
    /// host/indigohid turns it
    #[test]
    fn orientation_samples() {
        let d = std::env::temp_dir().join(format!("x86sim-orient-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (a, mut b) = UnixStream::pair().unwrap();
        let link = Link::new(false, None, d.join("hwkeyboard"));
        *link.w.lock().unwrap() = Some(a);
        let mut sent = |line: &str| {
            command(&link, line).unwrap();
            let mut buf = [0u8; 20];
            b.read_exact(&mut buf).unwrap();
            let w = |i: usize| u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
            assert_eq!((w(0), w(1)), (SENSOR, ORIENTATION));
            (f32::from_bits(w(2)), std::fs::read_to_string(d.join("orientation")).unwrap())
        };
        assert_eq!(sent("rotate left"), (3.0, "landscapeLeft\n".into()));
        assert_eq!(sent("rotate left"), (2.0, "portraitUpsideDown\n".into()));
        assert_eq!(sent("orientation 5"), (5.0, "faceUp\n".into()));
        // from face up, as from portrait
        assert_eq!(sent("rotate right"), (4.0, "landscapeRight\n".into()));
        assert!(command(&link, "orientation sideways").is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A Mac's mouse: absolute samples with the buttons held, the wheel at the pointer in the page's direction, a finger
    /// as the left button; the viewer that holds a button has the pointer to itself
    #[test]
    fn a_macs_mouse() {
        let (a, mut b) = UnixStream::pair().unwrap();
        b.set_nonblocking(true).unwrap();
        let one = Link { client: 1, ..Link::new(true, Some((1280.0, 800.0)), PathBuf::new()) };
        let two = Link { client: 2, ..one.clone() };
        *one.w.lock().unwrap() = Some(a);
        let mut sent = |link: &Link, line: &str| -> Vec<(u32, u32, u32, f32, f32)> {
            command(link, line).unwrap();
            let mut buf = [0u8; 200];
            let n = b.read(&mut buf).unwrap_or(0);
            let w = |i: usize| u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
            (0..n / 20).map(|r| (w(r * 5), w(r * 5 + 1), w(r * 5 + 2), f32::from_bits(w(r * 5 + 3)), f32::from_bits(w(r * 5 + 4)))).collect()
        };
        let wheel = |dy: f32, dx: f32| (WHEEL, dy.to_bits(), dx.to_bits(), 0.0, 0.0);
        assert_eq!(sent(&one, "pointer at 0.25 0.75 0"), [(POINTER, 0, 1, 0.25, 0.75)]);
        assert_eq!(sent(&one, "pointer at 0.25 0.75 0"), [], "the same again is nothing new");
        assert_eq!(sent(&one, "pointer at 0.25 0.75 3"), [(POINTER, 3, 1, 0.25, 0.75)]);
        assert_eq!(sent(&two, "pointer at 0.9 0.9 1"), [], "the first viewer drags");
        assert_eq!(sent(&two, "wheel notch 0 1 0.9 0.9"), []);
        assert_eq!(sent(&one, "pointer remove"), [(POINTER, 0, 1, 0.25, 0.75)]);
        assert_eq!(sent(&two, "wheel notch 0 1 0.5 0.75"), [(POINTER, 0, 1, 0.5, 0.75), wheel(3.0, 0.0)]);
        // 80 px of a picture half the screen's size in points are 160 points
        assert_eq!(sent(&two, "wheel px 80 -40 0.5 0.75 640 400"), [wheel(-2.0, 4.0)]);
        // a point is too little for macOS: three wait for the next two
        assert_eq!(sent(&two, "wheel px 0 3 0.5 0.75 1280 800"), []);
        assert_eq!(sent(&two, "wheel px 0 2 0.5 0.75 1280 800"), [wheel(0.125, 0.0)]);
        assert_eq!(sent(&two, "wheel end"), []);
        assert_eq!(sent(&two, "pointer move 128 -80"), [(POINTER, 0, 1, 0.6, 0.65)]);
        assert_eq!(sent(&two, "pointer click right"), [(POINTER, 2, 1, 0.6, 0.65), (POINTER, 0, 1, 0.6, 0.65)]);
        assert_eq!(sent(&two, "touch down 0.5 0.5 top"), [(POINTER, 1, 1, 0.5, 0.5)]);
        assert_eq!(sent(&two, "touch up 0.5 0.5"), [(POINTER, 0, 1, 0.5, 0.5)]);
        assert_eq!(sent(&two, "touch2 down 0.2 0.3 0.4 0.3"), [(POINTER, 0, 1, 0.3, 0.3), (TRACKPAD, 0, 0, 0.2, 0.3), (TRACKPAD, 1, 0, 0.4, 0.3)]);
        assert!(command(&one, "pointer click thumb").is_err() && command(&one, "pointer at nan 0").is_err());
    }

    /// The cursor's dot is found where the pointer rests, kept for its picture, and a hidden cursor has none
    #[test]
    fn a_macs_cursor() {
        let mut c = Cursor::default();
        c.picture(2, 1, &[0, 0, 0, 255, 255, 255, 255, 255]);
        c.place(1276 | 796 << 16, 48 | 64 << 16, 1 << 31 | 2560 | 1600 << 16);
        assert_eq!(c.message(), None, "no dot yet");
        c.rest(0.5, 0.5);
        let m = c.message().unwrap();
        assert_eq!((m["px"].as_u64(), m["w"].as_f64()), (Some(2), Some(48.0 / 2560.0)));
        assert_eq!((m["x"].as_f64(), m["y"].as_f64()), (Some(4.0 / 2560.0), Some(4.0 / 2560.0)));
        c.place(100, 48 | 64 << 16, 1 << 31 | 2560 | 1600 << 16);
        assert_eq!(c.message(), None, "the same cursor elsewhere");
        c.place(1276 | 1536 << 16, 48 | 64 << 16, 1 << 31 | 2560 | 1600 << 16);
        c.rest(0.5, 0.99);
        assert_eq!(c.message(), None, "cut at the bottom of the screen");
        c.place(0, 0, 2560 | 1600 << 16);
        assert_eq!(c.message().unwrap(), serde_json::json!({"t": "cursor"}));
    }
}
