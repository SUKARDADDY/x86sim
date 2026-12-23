//! The guest's video on the host's GPU. ikernel registers decoders of its own with the guest's VideoToolbox (H.264,
//! HEVC, and a Mac's VP9 and AV1); each decoding session is a connection to `DIR/avc.sock`
//! (external/idroid kernel/avc.cpp, spikes/avplayer/README.md "How it works"; Android's end there is
//! VideoDecoderLink.java). This is the other end on Linux:
//!
//! - [`probe`] at the boot: which codecs the GPU really decodes, by decoding one small picture of each. ikernel gets
//!   its options for those only, so without libavcodec or a decoder the guest decodes as it always did.
//! - [`serve`], a thread of the boot: holds the socket and starts the decoder process (`x86sim ctl retail video`)
//!   when a session asks for one. It ends after [`LINGER`] without a session, so a device that plays nothing keeps
//!   no GPU context; a crash costs the sessions it had, and the next one starts another.
//! - [`run`], that process: a thread a session.
//!
//! The wire, all numbers big-endian u32: the host's capability byte; the guest's header (magic, width, height, the
//! parameter sets or the configuration record) and the host's answer (0: 8 bits, 10: 10 bits); then the guest's
//! access units (size, tag, bytes; size 0 drains), each answered by the tags of the pictures that are ready, each
//! with its picture, and a 0. Where the guest offers it (`SURFACES`) it answers each tag with how it wants the
//! picture: over the socket, not at all, or in the surface it is for. The surface is in the memory gpu-host shares
//! with every process of the device, so the GPU's copy out of its decoder is the only one.
use super::libav::{Codec, Decoder, Gpu, Pictures, Planes};
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Capability bits (kernel/avc_guest.h)
const AVC: u8 = 1;
const HEVC: u8 = 2;
const VP9: u8 = 8;
const AV1: u8 = 16;
const SURFACES: u8 = 64;
/// marks this version of the protocol
const VERSION: u8 = 0x80;
/// ikernel's options, by codec
const OPTIONS: [(u8, &str); 4] = [(AVC, "--avc-decoder"), (HEVC, "--hevc-decoder"), (VP9, "--vp9-decoder"), (AV1, "--av1-decoder")];

const MAX_UNIT: u32 = 4 << 20;
const MAX_SESSIONS: usize = 16;
/// How long the decoder process stays after its last session: a seek, or the next video of a page, finds it there
const LINGER: Duration = Duration::from_secs(30);
/// A picture this many access units late will not come (a decoder reorders at most 16)
const LOST: u32 = 32;

/// The codecs ikernel has decoders for in this system's guest
fn guest_codecs(driver: super::Driver) -> u8 {
    match driver {
        super::Driver::Mac => AVC | HEVC | VP9 | AV1,
        super::Driver::Phone => AVC | HEVC,
        _ => 0,
    }
}

pub fn takes(driver: super::Driver) -> bool {
    guest_codecs(driver) != 0
}

/// ikernel's options for the codecs of `mask` that this system's guest takes
pub fn options(mask: u8, driver: super::Driver) -> Vec<String> {
    let mask = mask & guest_codecs(driver);
    OPTIONS.iter().filter(|(c, _)| mask & c != 0).map(|(_, o)| o.to_string()).collect()
}

/// `x86sim ctl retail video` on a GPU, by its id
fn program(gpu: &str) -> Result<Command> {
    let mut c = Command::new(std::env::current_exe()?);
    c.args(["ctl", "retail", "video", gpu]);
    // SAFETY: prctl in the child before exec: it ends with the boot
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    Ok(c)
}

/// The codecs a GPU decodes, asked in a process of its own (a driver's crash is an answer too)
pub fn probe(gpu: &str, log: &Path) -> Result<u8> {
    let out = program(gpu)?.stdin(Stdio::null()).stderr(std::fs::File::create(log)?).output()?;
    ensure!(out.status.success(), "{} ({})", out.status, log.display());
    Ok(String::from_utf8_lossy(&out.stdout).trim().parse()?)
}

/// Binds `sock` and serves it until `alive` is false: a decoder process whenever there is a session to decode
pub fn serve(sock: PathBuf, gpu: String, mask: u8, log: PathBuf, alive: Arc<AtomicBool>) -> Result<()> {
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).with_context(|| sock.display().to_string())?;
    std::thread::spawn(move || {
        while alive.load(Ordering::SeqCst) {
            if !waiting(&listener, Duration::from_millis(500)) {
                continue;
            }
            let run = || -> Result<()> {
                let log = std::fs::OpenOptions::new().create(true).append(true).open(&log)?;
                let st = program(&gpu)?.arg(mask.to_string()).stdin(OwnedFd::from(listener.try_clone()?)).stdout(Stdio::null()).stderr(log).status()?;
                ensure!(st.success(), "{st}");
                Ok(())
            };
            if let Err(e) = run() {
                eprintln!("retail: video decoder: {e:#}");
                // a session it did not take (it may not even start) is refused: the guest decodes that one
                if waiting(&listener, Duration::ZERO) {
                    drop(listener.accept());
                }
            }
        }
        let _ = std::fs::remove_file(&sock);
    });
    Ok(())
}

fn waiting(l: &UnixListener, time: Duration) -> bool {
    let mut p = libc::pollfd { fd: l.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one pollfd
    unsafe { libc::poll(&mut p, 1, time.as_millis() as i32) > 0 }
}

/// The decoder process: with `mask`, sessions from the listener that is its stdin; without, prints the codecs the GPU
/// decodes
pub fn run(gpu: &str, mask: Option<u8>) -> Result<()> {
    let gpu = Gpu::open(gpu)?;
    let Some(mask) = mask else {
        println!("{}", decodes(&gpu));
        return Ok(());
    };
    // SAFETY: stdin is the listener serve() passed; nothing else here uses it
    let listener = UnixListener::from(unsafe { OwnedFd::from_raw_fd(0) });
    let sessions = AtomicUsize::new(0);
    std::thread::scope(|s| {
        let mut last = Instant::now();
        while last.elapsed() < LINGER {
            if sessions.load(Ordering::SeqCst) > 0 {
                last = Instant::now();
            }
            if !waiting(&listener, Duration::from_millis(500)) {
                continue;
            }
            let (guest, _) = listener.accept()?;
            last = Instant::now();
            if sessions.load(Ordering::SeqCst) >= MAX_SESSIONS {
                continue;
            }
            sessions.fetch_add(1, Ordering::SeqCst);
            let (gpu, sessions) = (&gpu, &sessions);
            s.spawn(move || {
                if let Err(e) = admit(guest, gpu, mask) {
                    eprintln!("video: session ended: {e:#}");
                }
                sessions.fetch_sub(1, Ordering::SeqCst);
            });
        }
        Ok(())
    })
}

/// One picture of each codec, 256x256, one colour (ffmpeg with x264, x265, libvpx and SVT-AV1)
fn decodes(gpu: &Gpu) -> u8 {
    let one = |codec, unit: &[u8], ten_bit| {
        let mut nv12 = vec![0u8; 256 * 256 * 3];
        let (y, uv) = nv12.split_at_mut(256 * 256 * 2);
        let to = Planes { y: y.as_mut_ptr(), uv: uv.as_mut_ptr(), pitch: if ten_bit { 512 } else { 256 }, width: 256, height: 256, ten_bit };
        let test = || -> Result<()> {
            let mut d = Decoder::new(gpu, codec)?;
            d.send(unit, 1)?;
            d.send(&[], 0)?;
            d.receive()?.context("no picture")?;
            d.copy(&to)
        };
        test().inspect_err(|e| eprintln!("video: {codec:?}{}: {e:#}", if ten_bit { " 10-bit" } else { "" })).is_ok()
    };
    let mut mask = 0;
    if one(Codec::Avc, include_bytes!("probe/avc.h264"), false) {
        mask |= AVC;
    }
    // (the guest asks for HEVC before it knows the depth)
    if one(Codec::Hevc, include_bytes!("probe/hevc8.hevc"), false) && one(Codec::Hevc, include_bytes!("probe/hevc10.hevc"), true) {
        mask |= HEVC;
    }
    if one(Codec::Vp9, include_bytes!("probe/vp9.bin"), false) {
        mask |= VP9;
    }
    if one(Codec::Av1, include_bytes!("probe/av1.obu"), false) {
        mask |= AV1;
    }
    mask
}

/// A session's stream, from the guest's header
#[derive(Debug, PartialEq)]
struct Stream {
    codec: Codec,
    width: u32,
    height: u32,
    ten_bit: bool,
    surfaces: bool,
    /// goes before the first access unit: parameter sets with start codes, or AV1's configuration OBUs
    prefix: Vec<u8>,
}

fn u32_of(r: &mut impl Read) -> Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn bytes_of(r: &mut impl Read, len: u32, most: u32) -> Result<Vec<u8>> {
    ensure!(len <= most, "{len} bytes");
    let mut v = vec![0; len as usize];
    r.read_exact(&mut v)?;
    Ok(v)
}

impl Stream {
    fn read(magic: u32, r: &mut impl Read) -> Result<Stream> {
        let codec = match &(magic & 0x7fff_ffff).to_be_bytes() {
            b"IAV1" => Codec::Avc,
            b"IHV1" => Codec::Hevc,
            b"IVP9" => Codec::Vp9,
            b"IAO1" => Codec::Av1,
            m => bail!("header {m:02x?}"),
        };
        let (width, height) = (u32_of(r)?, u32_of(r)?);
        let sizes = 2..=4096;
        ensure!(sizes.contains(&width) && sizes.contains(&height) && (width | height) & 1 == 0 && width * height <= 4096 * 2304, "{width}x{height}");
        let mut prefix = vec![];
        let mut set = |kind: u8| -> Result<Vec<u8>> {
            let len = u32_of(r)?;
            let nal = bytes_of(r, len, 65535)?;
            let first = *nal.first().context("an empty parameter set")?;
            ensure!(if codec == Codec::Avc { first & 0x9f } else { first >> 1 } == kind, "parameter set {first:#x}, not of type {kind}");
            prefix.extend([0, 0, 0, 1]);
            prefix.extend(&nal);
            Ok(nal)
        };
        let ten_bit = match codec {
            Codec::Avc => {
                let sps = set(7)?;
                set(8)?;
                avc_depth(&sps)?
            }
            Codec::Hevc => {
                set(32)?;
                let sps = set(33)?;
                set(34)?;
                let (ten_bit, at_once) = hevc_sps(&sps)?;
                let at = prefix.windows(sps.len()).position(|w| w == sps).context("the SPS")?;
                prefix.splice(at..at + sps.len(), at_once);
                ten_bit
            }
            Codec::Vp9 | Codec::Av1 => {
                let len = u32_of(r)?;
                let record = bytes_of(r, len, 65535)?;
                match (codec, record.as_slice()) {
                    (_, []) => false,
                    // vpcC: version and flags, profile, level, depth and chroma
                    (Codec::Vp9, [1, 0, 0, 0, profile, _, format, ..]) => match (profile, format >> 4, format >> 1 & 7) {
                        (0, 8, 0 | 1) => false,
                        (2, 10, 0 | 1) => true,
                        _ => bail!("VP9 profile {profile}, format {format:#x}"),
                    },
                    // av1C: marker, profile and level, tier, depth and chroma, delay, then the OBUs
                    (Codec::Av1, [0x81, _, format, _, obus @ ..]) if format & 0x3c == 0x0c => {
                        prefix.extend(obus);
                        format & 0x40 != 0
                    }
                    _ => bail!("configuration {record:02x?}"),
                }
            }
        };
        Ok(Stream { codec, width, height, ten_bit, surfaces: magic >> 31 != 0, prefix })
    }

    /// bytes a row
    fn pitch(&self) -> usize {
        self.width as usize * if self.ten_bit { 2 } else { 1 }
    }
}

/// A NAL unit's bits, without its emulation prevention bytes
struct Bits(Vec<u8>, usize);

impl Bits {
    fn of(nal: &[u8]) -> Bits {
        let mut v: Vec<u8> = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &b in nal {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            v.push(b);
        }
        Bits(v, 0)
    }
    fn bit(&self, at: usize) -> Option<bool> {
        self.0.get(at / 8).map(|b| b >> (7 - at % 8) & 1 == 1)
    }
    fn u(&mut self, n: usize) -> Result<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = v << 1 | u32::from(self.bit(self.1).context("a short SPS")?);
            self.1 += 1;
        }
        Ok(v)
    }
    fn ue(&mut self) -> Result<u32> {
        let mut n = 0;
        while self.u(1)? == 0 {
            n += 1;
            ensure!(n < 32, "an SPS field");
        }
        Ok((1u32 << n) - 1 + self.u(n)?)
    }
}

/// H.264 7.3.2.1.1, as far as the depth: 8-bit 4:2:0 is what GPUs decode
fn avc_depth(sps: &[u8]) -> Result<bool> {
    let mut b = Bits::of(sps);
    b.u(8)?;
    let profile = b.u(8)?;
    b.u(16)?;
    b.ue()?;
    // the profiles without these fields are 8-bit 4:2:0
    if ![66, 77, 88].contains(&profile) {
        let format = (b.ue()?, b.ue()?, b.ue()?);
        ensure!(format == (1, 0, 0), "H.264 profile {profile}: chroma format and extra bits {format:?}");
    }
    Ok(false)
}

/// H.265 7.3.2.2: whether the pictures have 10 bits, and the SPS with no reordering in it. A decoder then gives each
/// picture with its own access unit, in decoding order, instead of holding pictures back to show them in order: the
/// guest sorts them by their tags, and some of its players (the Mac's Aerial wallpaper) send nothing more until they
/// have the picture of what they sent.
fn hevc_sps(sps: &[u8]) -> Result<(bool, Vec<u8>)> {
    let mut b = Bits::of(sps);
    b.u(16)?;
    let layers = b.u(8)? as usize >> 1 & 7;
    b.1 += 96; // general profile, tier and level
    if layers > 0 {
        let present: usize = (0..layers).map(|_| Ok(b.u(1)? as usize * 88 + b.u(1)? as usize * 8)).sum::<Result<_>>()?;
        b.1 += 2 * (8 - layers) + present;
    }
    b.ue()?;
    let chroma = b.ue()?;
    (b.ue()?, b.ue()?);
    if b.u(1)? == 1 {
        for _ in 0..4 {
            b.ue()?;
        }
    }
    let ten_bit = match (chroma, b.ue()?, b.ue()?) {
        (1, 0, 0) => false,
        (1, 2, 2) => true,
        format => bail!("HEVC chroma format and extra bits {format:?}"),
    };
    b.ue()?;
    let every_layer = b.u(1)? == 1;
    let mut out: Vec<bool> = (0..b.1).map(|i| b.bit(i)).collect::<Option<_>>().context("a short SPS")?;
    for _ in 0..if every_layer { layers + 1 } else { 1 } {
        // the pictures kept stay; none is reordered, and no latency is given (each a 0: one set bit)
        let from = b.1;
        b.ue()?;
        out.extend((from..b.1).filter_map(|i| b.bit(i)));
        (b.ue()?, b.ue()?);
        out.extend([true, true]);
    }
    out.extend((b.1..b.0.len() * 8).filter_map(|i| b.bit(i)));
    // (the last set bit ends it)
    while out.pop_if(|bit| !*bit).is_some() {}
    let mut nal: Vec<u8> = vec![];
    for byte in out.chunks(8) {
        let byte = byte.iter().enumerate().fold(0, |v, (i, bit)| v | u8::from(*bit) << (7 - i));
        if byte <= 3 && nal.ends_with(&[0, 0]) {
            nal.push(3);
        }
        nal.push(byte);
    }
    Ok((ten_bit, nal))
}

/// Tells an HEVC leading picture whose random access picture never came: after an IDR or CRA the leading pictures
/// come first, so one after a trailing picture belongs to another that the player left out (the Aerial movies end
/// with an IDR in a layer that a 30 Hz player does not ask for)
#[derive(Default)]
struct Leading {
    trailed: bool,
}

impl Leading {
    fn orphan(&mut self, unit: &[u8]) -> bool {
        let slice = unit.windows(4).filter(|w| w[..3] == [0, 0, 1]).map(|w| w[3] >> 1 & 63).find(|kind| *kind < 32);
        match slice {
            Some(0..=5) => self.trailed = true,
            Some(16..=23) => self.trailed = false,
            Some(6..=9) => return self.trailed,
            _ => {}
        }
        false
    }
}

fn admit(mut guest: UnixStream, gpu: &Gpu, mask: u8) -> Result<()> {
    // SAFETY: plain libc calls on our own socket
    unsafe {
        let mut peer: libc::ucred = std::mem::zeroed();
        let mut len = size_of::<libc::ucred>() as libc::socklen_t;
        let r = libc::getsockopt(guest.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut peer).cast(), &mut len);
        ensure!(r == 0 && peer.uid == libc::getuid(), "another user");
        // a 4K picture fits (where net.core.wmem_max lets it)
        let bytes: libc::c_int = 4 << 20;
        libc::setsockopt(guest.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, (&raw const bytes).cast(), 4);
    }
    guest.write_all(&[VERSION | SURFACES | mask])?;
    // VideoToolbox makes some decoders only to ask about them, and closes those without a word
    let Ok(magic) = u32_of(&mut guest) else {
        return Ok(());
    };
    let stream = Stream::read(magic, &mut guest)?;
    let mut session = Session { guest, pictures: Decoder::new(gpu, stream.codec)?, stream, ram: None, pixels: vec![], waiting: BTreeSet::new(), leading: Leading::default(), sent: 0, shown: 0, direct: 0, lost: 0 };
    let t = Instant::now();
    let r = session.run();
    let s = &session.stream;
    eprintln!(
        "video: {:?} {}x{}{}: {} access units, {} pictures ({} into surfaces), {} lost, {:.1} s",
        s.codec, s.width, s.height, if s.ten_bit { " 10-bit" } else { "" }, session.sent, session.shown, session.direct, session.lost, t.elapsed().as_secs_f32()
    );
    r
}

struct Session<P> {
    guest: UnixStream,
    stream: Stream,
    pictures: P,
    /// the surfaces' memory, once the guest has shown it
    ram: Option<Ram>,
    /// a picture on its way over the socket
    pixels: Vec<u8>,
    /// the tags the guest waits for
    waiting: BTreeSet<u32>,
    leading: Leading,
    sent: u32,
    shown: u32,
    /// of those, copied into their surface by the GPU
    direct: u32,
    lost: u32,
}

impl<P: Pictures> Session<P> {
    fn run(&mut self) -> Result<()> {
        self.guest.write_all(&if self.stream.ten_bit { 10u32 } else { 0 }.to_be_bytes())?;
        loop {
            // the guest ends a session by closing it, at a seek or with the page
            let size = match u32_of(&mut self.guest) {
                Ok(n) => n,
                Err(_) => return Ok(()),
            };
            if size > 0 {
                let tag = u32_of(&mut self.guest)?;
                ensure!(tag == self.sent.wrapping_add(1), "tag {tag} after {}", self.sent);
                let unit = bytes_of(&mut self.guest, size, MAX_UNIT)?;
                self.sent = tag;
                self.waiting.insert(tag);
                let mut first = std::mem::take(&mut self.stream.prefix);
                let unit = if first.is_empty() {
                    unit
                } else {
                    first.extend(unit);
                    first
                };
                let sent = if self.stream.codec == Codec::Hevc && self.leading.orphan(&unit) {
                    Err(anyhow::anyhow!("a leading picture without its IDR"))
                } else {
                    self.pictures.send(&unit, tag.into())
                };
                if let Err(e) = sent {
                    eprintln!("video: access unit {tag}: {e:#}");
                    self.lose(tag)?;
                }
            } else {
                self.pictures.send(&[], 0)?;
            }
            while let Some(tag) = self.pictures.receive()? {
                // (a second picture of one access unit has nobody waiting for it)
                if self.waiting.remove(&(tag as u32)) {
                    self.show(tag as u32)?;
                }
            }
            while let Some(&tag) = self.waiting.first().filter(|t| size == 0 || self.sent - **t >= LOST) {
                self.lose(tag)?;
            }
            self.guest.write_all(&[0; 4])?;
            if size == 0 {
                return Ok(());
            }
        }
    }

    /// The guest counts on every picture: one that will not come is the one before it again
    fn lose(&mut self, tag: u32) -> Result<()> {
        self.waiting.remove(&tag);
        self.lost += 1;
        self.show(tag)
    }

    /// Hands the guest the last picture, as `tag`'s
    fn show(&mut self, tag: u32) -> Result<()> {
        self.guest.write_all(&tag.to_be_bytes())?;
        self.shown += 1;
        let (mode, fds) = if self.stream.surfaces { mode(&self.guest)? } else { (0, vec![]) };
        let (pitch, height) = (self.stream.pitch(), self.stream.height as usize);
        let luma = pitch * height;
        match mode {
            0 => {
                let mut pixels = std::mem::take(&mut self.pixels);
                pixels.resize(luma * 3 / 2, 0);
                let (y, uv) = pixels.split_at_mut(luma);
                self.copy(y, uv)?;
                self.guest.write_all(&pixels)?;
                self.pixels = pixels;
            }
            1 => {
                let start = u32_of(&mut self.guest)? as usize;
                let offset = u32_of(&mut self.guest)? as usize;
                let [fence, ram]: [OwnedFd; 2] = fds.try_into().map_err(|_| anyhow::anyhow!("a surface without its memory"))?;
                let mut ram_of_guest = match self.ram.take() {
                    Some(r) => r,
                    None => Ram::map(ram)?,
                };
                ensure!((luma..=luma + 65536).contains(&offset), "a surface's planes {offset} bytes apart");
                let surface = ram_of_guest.0.get_mut(start..start + offset + luma / 2).context("a surface outside its memory")?;
                // One byte is in the pipe, for whoever takes it: we, and the surface is ours until `fence` is closed
                // (however this ends), or the kernel, which gave up on us and may use the surface again
                let mut fence = std::fs::File::from(fence);
                let mut claim = [0];
                ensure!(fence.read(&mut claim)? == 1 && claim[0] == 1, "the guest took its surface back");
                let (y, uv) = surface.split_at_mut(offset);
                self.copy(&mut y[..luma], uv)?;
                drop(fence);
                self.ram = Some(ram_of_guest);
                self.direct += 1;
                self.guest.write_all(&1u32.to_be_bytes())?;
            }
            2 => {}
            _ => bail!("mode {mode}"),
        }
        Ok(())
    }

    /// The last picture, in the video range the guest's pixel formats have
    fn copy(&mut self, y: &mut [u8], uv: &mut [u8]) -> Result<()> {
        let s = &self.stream;
        self.pictures.copy(&Planes { y: y.as_mut_ptr(), uv: uv.as_mut_ptr(), pitch: s.pitch(), width: s.width, height: s.height, ten_bit: s.ten_bit })?;
        if self.pictures.full_range() {
            for (plane, span) in [(y, 219), (uv, 224)] {
                to_video_range(plane, span, s.ten_bit);
            }
        }
        Ok(())
    }
}

/// Full-range samples of a plane to `span` steps above 16 (8 bits), or four times both (10 bits, in the high bits)
fn to_video_range(plane: &mut [u8], span: u32, ten_bit: bool) {
    if ten_bit {
        for s in plane.chunks_exact_mut(2) {
            let v = u32::from(u16::from_le_bytes([s[0], s[1]]) >> 6);
            s.copy_from_slice(&(((64 + (v * span * 4 + 511) / 1023) << 6) as u16).to_le_bytes());
        }
    } else {
        for s in plane {
            *s = (16 + (u32::from(*s) * span + 127) / 255) as u8;
        }
    }
}

/// How the guest wants a picture, and the descriptors that came with it
fn mode(guest: &UnixStream) -> Result<(u8, Vec<OwnedFd>)> {
    let mut mode = 0u8;
    let mut fds = vec![];
    // SAFETY: recvmsg into locals of the sizes given; each descriptor received becomes an OwnedFd once
    unsafe {
        let mut io = libc::iovec { iov_base: (&raw mut mode).cast(), iov_len: 1 };
        let mut control = [0u64; 8];
        let mut m: libc::msghdr = std::mem::zeroed();
        m.msg_iov = &mut io;
        m.msg_iovlen = 1;
        m.msg_control = control.as_mut_ptr().cast();
        m.msg_controllen = size_of_val(&control) as _;
        let n = libc::recvmsg(guest.as_raw_fd(), &mut m, libc::MSG_CMSG_CLOEXEC);
        let mut c = libc::CMSG_FIRSTHDR(&m);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / 4;
                let data = libc::CMSG_DATA(c).cast::<i32>();
                fds.extend((0..count).map(|i| OwnedFd::from_raw_fd(data.add(i).read_unaligned())));
            }
            c = libc::CMSG_NXTHDR(&m, c);
        }
        ensure!(n == 1, "the guest left");
    }
    Ok((mode, fds))
}

/// The memory gpu-host keeps the device's surfaces in
struct Ram(memmap2::MmapMut);

impl Ram {
    fn map(fd: OwnedFd) -> Result<Ram> {
        let f = std::fs::File::from(fd);
        let st = f.metadata()?;
        // SAFETY: plain libc call
        let me = unsafe { libc::getuid() };
        ensure!(st.is_file() && st.uid() == me, "a surface that is not the device's memory");
        // SAFETY: shared with the guest by design: the claim above says whose a surface is
        Ok(Ram(unsafe { memmap2::MmapMut::map_mut(&f)? }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::os::unix::fs::FileExt;

    /// A decoder that holds back `delay` pictures and gives them in tag order; it fails a unit that ends with "bad". A
    /// picture's samples are its tag.
    struct Fake {
        held: VecDeque<i64>,
        delay: usize,
        last: u8,
        full: bool,
    }
    impl Pictures for Fake {
        fn send(&mut self, unit: &[u8], tag: i64) -> Result<()> {
            ensure!(!unit.ends_with(b"bad"), "bad");
            if unit.is_empty() {
                self.delay = 0;
            } else {
                self.held.push_back(tag);
            }
            Ok(())
        }
        fn receive(&mut self) -> Result<Option<i64>> {
            if self.held.len() <= self.delay {
                return Ok(None);
            }
            let tag = self.held.pop_front();
            self.last = tag.unwrap() as u8;
            Ok(tag)
        }
        fn copy(&mut self, to: &Planes) -> Result<()> {
            let luma = to.pitch * to.height as usize;
            // SAFETY: the planes of the session under test
            unsafe {
                to.y.write_bytes(self.last, luma);
                to.uv.write_bytes(self.last, luma / 2);
            }
            Ok(())
        }
        fn full_range(&self) -> bool {
            self.full
        }
    }

    /// A 4x2 session whose decoder holds back `delay` pictures: the guest's end, after the status
    fn session(surfaces: bool, delay: usize, full: bool) -> (UnixStream, std::thread::JoinHandle<(Result<()>, u32)>) {
        let (mut guest, host) = UnixStream::pair().unwrap();
        guest.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let stream = Stream { codec: Codec::Vp9, width: 4, height: 2, ten_bit: false, surfaces, prefix: vec![] };
        let pictures = Fake { held: VecDeque::new(), delay, last: 0, full };
        let mut s = Session { guest: host, stream, pictures, ram: None, pixels: vec![], waiting: BTreeSet::new(), leading: Leading::default(), sent: 0, shown: 0, direct: 0, lost: 0 };
        let t = std::thread::spawn(move || (s.run(), s.lost));
        assert_eq!(u32_of(&mut guest).unwrap(), 0);
        (guest, t)
    }
    fn send(g: &mut UnixStream, tag: u32, unit: &[u8]) {
        g.write_all(&[&(unit.len() as u32).to_be_bytes(), &tag.to_be_bytes(), unit].concat()).unwrap();
    }
    /// A reply over the socket: its tags, each with its picture's last sample
    fn reply(g: &mut UnixStream) -> Vec<(u32, u8)> {
        std::iter::from_fn(|| match u32_of(g).unwrap() {
            0 => None,
            tag => Some((tag, bytes_of(g, 12, 12).unwrap()[11])),
        })
        .collect()
    }

    #[test]
    fn every_access_unit_gets_a_picture() {
        let (mut g, t) = session(false, 2, false);
        let mut seen = vec![];
        for tag in 1..=40 {
            send(&mut g, tag, if tag == 3 { b"bad" } else { b"unit" });
            seen.extend(reply(&mut g));
        }
        // (the one that failed at once: the guest may send nothing before it has it)
        assert_eq!(seen[0].0, 3, "{seen:?}");
        g.write_all(&[0; 4]).unwrap();
        seen.extend(reply(&mut g));
        let (r, lost) = t.join().unwrap();
        r.unwrap();
        assert_eq!(lost, 1);
        assert!(seen.iter().all(|(tag, sample)| u32::from(*sample) == *tag || *tag == 3), "{seen:?}");
        seen.sort();
        assert!(seen.iter().map(|s| s.0).eq(1..=40), "{seen:?}");
    }

    /// The guest wants a picture in the surface at `start`, its chroma `offset` bytes on (kernel/video_surface.h)
    fn surface(g: &UnixStream, ram: &std::fs::File, fence: OwnedFd, start: u32, offset: u32) {
        // SAFETY: sendmsg of locals
        unsafe {
            let mut mode = 1u8;
            let mut at = [start.to_be_bytes(), offset.to_be_bytes()];
            let mut io = [libc::iovec { iov_base: (&raw mut mode).cast(), iov_len: 1 }, libc::iovec { iov_base: at.as_mut_ptr().cast(), iov_len: 8 }];
            let mut control = [0u64; 4];
            let mut m: libc::msghdr = std::mem::zeroed();
            (m.msg_iov, m.msg_iovlen) = (io.as_mut_ptr(), 2);
            (m.msg_control, m.msg_controllen) = (control.as_mut_ptr().cast(), libc::CMSG_SPACE(8) as _);
            let c = libc::CMSG_FIRSTHDR(&m);
            ((*c).cmsg_level, (*c).cmsg_type, (*c).cmsg_len) = (libc::SOL_SOCKET, libc::SCM_RIGHTS, libc::CMSG_LEN(8) as _);
            libc::CMSG_DATA(c).cast::<[i32; 2]>().write_unaligned([fence.as_raw_fd(), ram.as_raw_fd()]);
            assert_eq!(libc::sendmsg(g.as_raw_fd(), &m, 0), 9);
        }
    }
    fn ram() -> std::fs::File {
        // SAFETY: a new descriptor
        let f = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(libc::memfd_create(c"surfaces".as_ptr(), 0)) });
        f.set_len(4096).unwrap();
        f
    }

    #[test]
    fn a_picture_goes_into_its_surface() {
        let ram = ram();
        let (mut g, t) = session(true, 0, true);
        // one the guest does not show, then one for the surface at 100
        send(&mut g, 1, b"unit");
        assert_eq!(u32_of(&mut g).unwrap(), 1);
        g.write_all(&[2]).unwrap();
        assert_eq!(u32_of(&mut g).unwrap(), 0);
        send(&mut g, 2, b"unit");
        assert_eq!(u32_of(&mut g).unwrap(), 2);
        let (fence, mut token) = std::io::pipe().unwrap();
        token.write_all(&[1]).unwrap();
        surface(&g, &ram, fence.into(), 100, 16);
        assert_eq!((u32_of(&mut g).unwrap(), u32_of(&mut g).unwrap()), (1, 0));
        let mut b = [0; 32];
        ram.read_exact_at(&mut b, 96).unwrap();
        // the full range's 2 is 18 in the video range, and nothing is written beside the planes
        let mut want = [0; 32];
        want[4..12].fill(18);
        want[20..24].fill(18);
        assert_eq!(b, want);
        // the surface is let go of: the kernel waits for that when it gives up on us
        assert_eq!(token.write(&[1]).unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
        drop(g);
        t.join().unwrap().0.unwrap();
    }

    #[test]
    fn a_surface_taken_back_or_out_of_bounds_is_not_written() {
        for (claimable, start) in [(false, 0), (true, 4080)] {
            let ram = ram();
            let (mut g, t) = session(true, 0, false);
            send(&mut g, 1, b"unit");
            assert_eq!(u32_of(&mut g).unwrap(), 1);
            let (fence, mut token) = std::io::pipe().unwrap();
            if claimable {
                token.write_all(&[1]).unwrap();
            }
            drop(token);
            surface(&g, &ram, fence.into(), start, 16);
            assert!(t.join().unwrap().0.is_err());
            let mut b = [0; 4096];
            ram.read_exact_at(&mut b, 0).unwrap();
            assert_eq!(b, [0; 4096]);
        }
    }

    fn header(magic: &[u8; 4], size: (u32, u32), sets: &[&[u8]]) -> Result<Stream> {
        let mut h = [size.0.to_be_bytes(), size.1.to_be_bytes()].concat();
        for s in sets {
            h.extend((s.len() as u32).to_be_bytes());
            h.extend(*s);
        }
        Stream::read(u32::from_be_bytes(*magic), &mut h.as_slice())
    }
    /// The NAL units of one of probe()'s pictures
    fn nals(annex_b: &[u8]) -> Vec<Vec<u8>> {
        let starts: Vec<usize> = (3..annex_b.len()).filter(|&i| annex_b[i - 3..i] == [0, 0, 1]).collect();
        let ends = starts.iter().skip(1).map(|s| s - 3).chain([annex_b.len()]);
        starts.iter().zip(ends).map(|(&a, b)| annex_b[a..b].strip_suffix(&[0]).unwrap_or(&annex_b[a..b]).to_vec()).collect()
    }

    #[test]
    fn headers() {
        let avc = nals(include_bytes!("probe/avc.h264"));
        let s = header(b"IAV1", (256, 256), &[&avc[0], &avc[1]]).unwrap();
        assert_eq!((s.codec, s.ten_bit, s.surfaces), (Codec::Avc, false, false));
        assert_eq!(s.prefix, [&[0, 0, 0, 1], avc[0].as_slice(), &[0, 0, 0, 1], &avc[1]].concat());
        // the parameter sets the wrong way round; a size the pixel formats do not have
        assert!(header(b"IAV1", (256, 256), &[&avc[1], &avc[0]]).is_err());
        assert!(header(b"IAV1", (255, 256), &[&avc[0], &avc[1]]).is_err());
        // High 10: 4:2:0 with two more bits
        assert!(avc_depth(&[0x67, 110, 0, 31, 0b1_010_011_0, 0b11_000000]).is_err());
        for (file, ten_bit) in [(include_bytes!("probe/hevc8.hevc").as_slice(), false), (include_bytes!("probe/hevc10.hevc"), true)] {
            let n = nals(file);
            assert_eq!(header(b"IHV1", (256, 256), &[&n[0], &n[1], &n[2]]).unwrap().ten_bit, ten_bit);
        }
        // (the top bit: surfaces)
        let s = header(&[b'I' | 0x80, b'A', b'O', b'1'], (64, 64), &[&[0x81, 0, 0x4c, 0, 10, 11]]).unwrap();
        assert_eq!((s.codec, s.ten_bit, s.surfaces, s.prefix), (Codec::Av1, true, true, vec![10, 11]));
        let vp9 = |record: &[u8]| header(b"IVP9", (64, 64), &[record]).map(|s| s.ten_bit);
        assert!(!vp9(&[]).unwrap());
        assert!(vp9(&[1, 0, 0, 0, 2, 31, 0xa2, 1, 1, 1, 0, 0]).unwrap());
        // 4:4:4
        assert!(vp9(&[1, 0, 0, 0, 1, 31, 0x86, 1, 1, 1, 0, 0]).is_err());
    }

    #[test]
    fn hevc_pictures_come_with_their_access_units() {
        for file in [include_bytes!("probe/hevc8.hevc").as_slice(), include_bytes!("probe/hevc10.hevc")] {
            let sps = nals(file).swap_remove(1);
            let (ten_bit, at_once) = hevc_sps(&sps).unwrap();
            assert_ne!(at_once, sps);
            // only the reordering is gone: done again it changes nothing
            assert_eq!(hevc_sps(&at_once).unwrap(), (ten_bit, at_once));
        }
        let mut l = Leading::default();
        let unit = |kind: u8| [0, 0, 0, 1, 40 << 1, 1, 0, 0, 1, kind << 1, 1, 0];
        // IDR, its RADL picture, a trailing one; then a RADL picture whose IDR was left out, and the next IDR's
        let orphans = [19, 7, 1, 7, 19, 7].map(|kind| l.orphan(&unit(kind)));
        assert_eq!(orphans, [false, false, false, true, false, false]);
    }

    #[test]
    fn full_range_becomes_video_range() {
        let mut y = [0, 128, 255];
        to_video_range(&mut y, 219, false);
        assert_eq!(y, [16, 126, 235]);
        let mut uv: Vec<u8> = [0u16, 512 << 6, 1023 << 6].iter().flat_map(|v| v.to_le_bytes()).collect();
        to_video_range(&mut uv, 224, true);
        let uv: Vec<u16> = uv.chunks(2).map(|b| u16::from_le_bytes([b[0], b[1]]) >> 6).collect();
        assert_eq!(uv, [64, 512, 960]);
    }
}
