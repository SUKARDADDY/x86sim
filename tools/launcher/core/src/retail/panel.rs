//! A retail device's screen and input in x86Sim's own surfaces: the bridge between ikernel's panel link
//! (external/idroid kernel/hostlink.h, a Unix socket ikernel serves once backboardd runs) and what the launcher, the
//! hub and the CLI read and write for every device:
//!
//! - frames ('IDFB', RGBA) go into the device's frame ring, in host/simfb's layout (docs/protocols/SIMFB.md, version
//!   2: a futex wake on every publish), so `ring.rs` (screenshots, the stream, `x86sim wait`) reads them unchanged;
//!   the panel switched off ('IDPW' 0) publishes a black frame, as the screen goes dark;
//! - the simhid text commands (core hid.rs) on `data/simhid.sock` become touches ('IDTC'), buttons ('IDKY') and a
//!   hardware keyboard ('IDKB' attach, 'IDKK' keys).
use std::io::{BufRead, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const fn magic(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}
const FRAME: u32 = magic(b"IDFB");
const POWER: u32 = magic(b"IDPW");
const CURSOR: u32 = magic(b"IDCB");
const TOUCH: u32 = magic(b"IDTC");
const BUTTON: u32 = magic(b"IDKY");
const KEYBOARD: u32 = magic(b"IDKB");
const KEY: u32 = magic(b"IDKK");
const WHEEL: u32 = magic(b"IDCR");

// ---- the frame ring (writer side of ring.rs) ----

const HDR: usize = 4096;
const SLOTS: usize = 3;

pub struct RingWriter {
    path: PathBuf,
    mm: Option<memmap2::MmapMut>,
    size: (u32, u32),
    seq: u64,
    latest: usize,
}

impl RingWriter {
    pub fn new(path: &Path) -> RingWriter {
        RingWriter { path: path.to_path_buf(), mm: None, size: (0, 0), seq: 0, latest: SLOTS - 1 }
    }

    /// A new ring file of this size, renamed into place (readers of an older one see its inode go)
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
        put(&mut mm, 192 + 8 * 9, std::process::id());
        std::fs::rename(&tmp, &self.path)?;
        self.mm = Some(mm);
        self.size = (w, h);
        self.seq = 0;
        self.latest = SLOTS - 1;
        Ok(())
    }

    fn atomic64(&mut self, o: usize) -> &std::sync::atomic::AtomicU64 {
        let mm = self.mm.as_mut().unwrap();
        assert!(o.is_multiple_of(8) && o + 8 <= mm.len());
        // SAFETY: an aligned u64 inside the mapping, shared with readers that read it atomically
        unsafe { &*(mm.as_mut_ptr().add(o) as *const std::sync::atomic::AtomicU64) }
    }

    /// Publishes an RGBA frame (w x h, rows of w*4 bytes) as BGRA
    pub fn publish(&mut self, w: u32, h: u32, rgba: &[u8]) -> std::io::Result<()> {
        if self.mm.is_none() || self.size != (w, h) {
            self.make(w, h)?;
        }
        let slot = (self.latest + 1) % SLOTS;
        let rec = 64 + 32 * slot;
        self.atomic64(rec).store(0, Ordering::Release);
        let mm = self.mm.as_mut().unwrap();
        let slot_bytes = u32::from_le_bytes(mm[12..16].try_into().unwrap()) as usize;
        let base = HDR + slot * slot_bytes;
        let n = (w as usize * h as usize * 4).min(rgba.len()).min(slot_bytes);
        let dst = &mut mm[base..base + n];
        for (d, s) in dst.chunks_exact_mut(4).zip(rgba[..n].chunks_exact(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        mm[rec + 8..rec + 16].copy_from_slice(&now.to_le_bytes());
        mm[rec + 16..rec + 20].copy_from_slice(&w.to_le_bytes());
        mm[rec + 20..rec + 24].copy_from_slice(&h.to_le_bytes());
        mm[rec + 24..rec + 28].copy_from_slice(&(w * 4).to_le_bytes());
        mm[rec + 28..rec + 32].copy_from_slice(&0u32.to_le_bytes());
        self.seq += 1;
        let seq = self.seq;
        self.atomic64(rec).store(seq, Ordering::Release);
        {
            let mm = self.mm.as_mut().unwrap();
            // SAFETY: the header's latest word (offset 40), aligned
            unsafe { (*(mm.as_mut_ptr().add(40) as *const std::sync::atomic::AtomicU32)).store(slot as u32, Ordering::Release) };
            // statistics: submits and copied (offsets 192 and 216)
            for o in [192usize, 216] {
                let v = u64::from_le_bytes(mm[o..o + 8].try_into().unwrap()) + 1;
                mm[o..o + 8].copy_from_slice(&v.to_le_bytes());
            }
        }
        self.atomic64(32).store(seq, Ordering::Release);
        self.latest = slot;
        let mm = self.mm.as_mut().unwrap();
        // SAFETY: FUTEX_WAKE (shared) on the low word of the header's seq: readers in Ring::wait sleep there
        unsafe { libc::syscall(libc::SYS_futex, mm.as_mut_ptr().add(32), 1 /* FUTEX_WAKE */, i32::MAX, 0, 0, 0) };
        Ok(())
    }

    /// The panel went dark: a black frame of the current size
    pub fn black(&mut self) -> std::io::Result<()> {
        let (w, h) = self.size;
        if w == 0 {
            return Ok(());
        }
        let px = vec![0u8; w as usize * h as usize * 4];
        self.publish(w, h, &px)
    }
}

// ---- the panel link ----

/// The client end of the panel link, shared by the frame reader and the input side
#[derive(Clone, Default)]
pub struct Link {
    w: Arc<Mutex<Option<UnixStream>>>,
    /// the hardware keyboard is attached (slot 0)
    kb: Arc<AtomicBool>,
    /// an Apple TV or a Mac: keys go on the buttons' record (the remote's, the built-in keyboard's), as from iDroid's
    /// app; neither takes those of an attached keyboard
    builtin: bool,
    pub frames: Arc<AtomicU64>,
}

impl Link {
    pub fn new(builtin: bool) -> Link {
        Link { builtin, ..Default::default() }
    }

    fn send(&self, b: &[u8]) {
        let mut g = self.w.lock().unwrap();
        if let Some(s) = g.as_mut() {
            if s.write_all(b).is_err() {
                *g = None;
            }
        }
    }

    fn words(&self, w: &[u32]) {
        let b: Vec<u8> = w.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.send(&b);
    }

    pub fn touch(&self, finger: u32, phase: u32, x: f32, y: f32) {
        self.words(&[TOUCH, finger, phase, x.clamp(0.0, 1.0).to_bits(), y.clamp(0.0, 1.0).to_bits()]);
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

/// Reads the panel link's messages until it closes: frames into `ring`
fn read_frames(mut s: UnixStream, ring: &mut RingWriter, link: &Link) -> std::io::Result<()> {
    let mut hdr = [0u8; 16];
    let mut px = vec![];
    loop {
        s.read_exact(&mut hdr)?;
        let w = |i: usize| u32::from_le_bytes(hdr[i * 4..i * 4 + 4].try_into().unwrap());
        match w(0) {
            FRAME | CURSOR => {
                let n = w(1) as usize * w(2) as usize * 4;
                if n > 64 << 20 {
                    return Err(std::io::Error::other(format!("a {}x{} picture", w(1), w(2))));
                }
                px.resize(n, 0);
                s.read_exact(&mut px)?;
                if w(0) == FRAME {
                    ring.publish(w(1), w(2), &px)?;
                    link.frames.fetch_add(1, Ordering::Relaxed);
                }
            }
            POWER if w(1) == 0 => ring.black()?,
            _ => {}
        }
    }
}

/// Keeps the device's panel link up while `alive`: connects (the socket appears once backboardd runs), reads frames,
/// connects again after the link drops (a respring)
pub fn serve_frames(sock: PathBuf, ring: PathBuf, link: Link, alive: Arc<AtomicBool>) {
    let _ = std::fs::remove_file(&ring);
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
        // a keyboard attached before a respring is attached again by the next key
        link.kb.store(false, Ordering::SeqCst);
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

/// One simhid command line, sent on `link`; Err: what it could not do (answered on the socket, as indigohid answers)
pub fn command(link: &Link, line: &str) -> Result<(), String> {
    let mut w = line.split_whitespace();
    let f = |s: Option<&str>| s.and_then(|v| v.parse::<f32>().ok());
    match w.next().unwrap_or("") {
        "touch" => {
            let p = phase(w.next()).ok_or("touch: down|move|up|cancel X Y")?;
            let (x, y) = (f(w.next()).ok_or("touch: X")?, f(w.next()).ok_or("touch: Y")?);
            link.touch(0, p, x, y);
        }
        "touch2" => {
            let p = phase(w.next()).ok_or("touch2: down|move|up X1 Y1 X2 Y2")?;
            let v: Vec<f32> = w.take(4).filter_map(|s| s.parse().ok()).collect();
            if v.len() != 4 {
                return Err("touch2: X1 Y1 X2 Y2".into());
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
        "hwkb" => link.keyboard(w.next() != Some("disconnect")),
        // the Digital Crown: positive towards the bottom, on the link up
        "crown" => link.words(&[WHEEL, (-f(w.next()).ok_or("crown: DELTA")?).to_bits(), 0, 0, 0]),
        // the rest of simhid's (wheel, orientation, shake, biometric, gamepad, hinge): not on this link yet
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
    while alive.load(Ordering::SeqCst) {
        match l.accept() {
            Ok((c, _)) => {
                let (link, touched) = (link.clone(), touched.clone());
                std::thread::spawn(move || {
                    let _ = c.set_nonblocking(false);
                    let mut out = c.try_clone().ok();
                    for line in std::io::BufReader::new(c).lines() {
                        let Ok(line) = line else { break };
                        if let Some(t) = &touched {
                            let _ = std::fs::write(t, b"");
                        }
                        if let Err(e) = command(&link, line.trim()) {
                            if let Some(o) = out.as_mut() {
                                let _ = writeln!(o, "error {e}");
                            }
                        }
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

    /// A frame published here reads back through ring.rs as the same picture, BGRA, with its seq
    #[test]
    fn ring_round_trip() {
        let d = std::env::temp_dir().join(format!("x86sim-retail-ring-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("t.ring");
        let mut w = RingWriter::new(&p);
        let mut px = vec![0u8; 4 * 3 * 2];
        px[..4].copy_from_slice(&[10, 20, 30, 255]);
        w.publish(3, 2, &px).unwrap();
        px[..4].copy_from_slice(&[40, 50, 60, 255]);
        w.publish(3, 2, &px).unwrap();
        let mut r = crate::ring::Ring::new(&p);
        assert_eq!(r.seq(), 2);
        assert_eq!(r.size(), Some((3, 2)));
        let f = r.latest().unwrap();
        assert_eq!((f.w, f.h, f.seq), (3, 2, 2));
        assert_eq!(&f.bgra[..4], &[60, 50, 40, 255]);
        // a new size makes a new ring
        w.publish(4, 4, &vec![0u8; 64]).unwrap();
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
        assert!(command(&link, "shake").is_err());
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
    }
}
