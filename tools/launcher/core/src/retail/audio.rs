//! A retail device's sound in x86Sim's own audio path: ikernel's speaker link (`--audio-socket`, external/idroid
//! kernel/hostlink.h: 16 bytes 'IDAU', rate, channels, bits per sample, then interleaved PCM as the guest's HAL driver
//! writes it: 32 bits float or 16 bits signed) becomes an output stream of the device's simaudio service
//! (services/simaudio.rs, run in the boot as a simulator device's boot runs it), whose tap the hub's sound, `x86sim
//! audio record` and the host's playback (X86SIM_AUDIO=1) read.
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const IDAU: u32 = u32::from_le_bytes(*b"IDAU");

/// PCM of `bits` per sample as float32 samples (little endian bytes)
pub fn to_f32(bits: u32, pcm: &[u8], out: &mut Vec<u8>) {
    out.clear();
    match bits {
        16 => {
            for s in pcm.chunks_exact(2) {
                let v = i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0;
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        _ => out.extend_from_slice(&pcm[..pcm.len() / 4 * 4]),
    }
}

/// One connection to the speaker link, as long as it lasts: its PCM into a simaudio stream
fn relay(speaker: UnixStream, simaudio: &std::path::Path) -> std::io::Result<()> {
    let mut speaker = speaker;
    let mut hdr = [0u8; 16];
    speaker.read_exact(&mut hdr)?;
    let w = |i: usize| u32::from_le_bytes(hdr[i * 4..i * 4 + 4].try_into().unwrap());
    if w(0) != IDAU || !(8000..=192000).contains(&w(1)) || !(1..=8).contains(&w(2)) || !matches!(w(3), 16 | 32) {
        return Err(std::io::Error::other("not ikernel's speaker link"));
    }
    let (rate, channels, bits) = (w(1), w(2), w(3));
    let mut out = UnixStream::connect(simaudio)?;
    let mut h = Vec::with_capacity(16);
    for v in [u32::from_le_bytes(*b"x86A"), 0, rate, channels] {
        h.extend_from_slice(&v.to_le_bytes());
    }
    out.write_all(&h)?;
    let frame = (channels * bits / 8) as usize;
    let (mut buf, mut f32s, mut held) = (vec![0u8; 1 << 16], Vec::new(), Vec::<u8>::new());
    loop {
        let n = speaker.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        held.extend_from_slice(&buf[..n]);
        let whole = held.len() / frame * frame;
        to_f32(bits, &held[..whole], &mut f32s);
        held.drain(..whole);
        out.write_all(&f32s)?;
    }
}

/// While `alive`: simaudio's service for the device, and the speaker link (served once the guest's audio server opens
/// the speaker) relayed into it, again after each drop
pub fn serve(speaker: PathBuf, sockets: PathBuf, alive: Arc<AtomicBool>) {
    let sock = sockets.join("simaudio.sock");
    {
        let sock = sock.clone();
        std::thread::spawn(move || {
            if let Err(e) = crate::services::simaudio::run(&sock) {
                eprintln!("retail: simaudio {}: {e}", sock.display());
            }
        });
    }
    while alive.load(Ordering::SeqCst) {
        match UnixStream::connect(&speaker) {
            Ok(s) => {
                if let Err(e) = relay(s, &sock) {
                    if alive.load(Ordering::SeqCst) && e.kind() != std::io::ErrorKind::UnexpectedEof {
                        eprintln!("retail: the speaker: {e}");
                    }
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(500)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s16_to_f32() {
        let mut out = vec![];
        to_f32(16, &[0x00, 0x40, 0x00, 0xc0, 0x01], &mut out);
        let v: Vec<f32> = out.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(v, vec![0.5, -0.5]);
        to_f32(32, &1.25f32.to_le_bytes(), &mut out);
        assert_eq!(out, 1.25f32.to_le_bytes());
    }
}
