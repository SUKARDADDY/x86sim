//! Raw BGRA frames with their times for ffmpeg's stdin, as a Matroska stream (RFC 9559): `-f rawvideo` has no timestamps,
//! so ffmpeg gives its frames a constant rate. One uncompressed video track, one cluster a frame.
use std::io::{Result, Write};

/// An element: its id (with its length marker) and its content behind an 8-byte size
fn el(id: u32, body: &[u8]) -> Vec<u8> {
    let mut v = open(id, body.len() as u64);
    v.extend_from_slice(body);
    v
}

/// An element's id and size, for a content written after it
fn open(id: u32, len: u64) -> Vec<u8> {
    let mut v: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
    v.extend((len | 1 << 56).to_be_bytes());
    v
}

fn num(id: u32, n: u64) -> Vec<u8> {
    el(id, &n.to_be_bytes())
}

/// How long a frame usually lasts: the rate ffmpeg's encoder is told, not the frames' times
pub const FRAME_US: u64 = 16_667;

/// The stream's start: a `w` x `h` BGRA track, times in microseconds
pub fn header(o: &mut impl Write, w: u32, h: u32) -> Result<()> {
    let video = [num(0xB0, w.into()), num(0xBA, h.into()), el(0x2E_B524, b"BGRA")].concat();
    let track = [num(0xD7, 1), num(0x73C5, 1), num(0x83, 1), num(0x23_E383, FRAME_US * 1000), el(0x86, b"V_UNCOMPRESSED"), el(0xE0, &video)].concat();
    o.write_all(&el(0x1A45_DFA3, &[el(0x4282, b"matroska"), num(0x4287, 4), num(0x4285, 2)].concat()))?;
    o.write_all(&open(0x1853_8067, (1 << 56) - 1))?; // the segment: its size is not known
    o.write_all(&el(0x1549_A966, &[num(0x2A_D7B1, 1000), el(0x4D80, b"x86sim"), el(0x5741, b"x86sim")].concat()))?;
    o.write_all(&el(0x1654_AE6B, &el(0xAE, &track)))
}

/// One frame (its rows, w * 4 bytes each), shown from `t_us`
pub fn frame(o: &mut impl Write, t_us: u64, px: &[u8]) -> Result<()> {
    // the block: track 1, at the cluster's time, a key frame
    let head = [num(0xE7, t_us), open(0xA3, px.len() as u64 + 4), vec![0x81, 0, 0, 0x80]].concat();
    o.write_all(&[open(0x1F43_B675, (head.len() + px.len()) as u64), head].concat())?;
    o.write_all(px)
}
