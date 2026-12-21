//! The bplist00 encoding every binary property list writer here shares: object markers, scalars, references, the
//! offset table and trailer. Which objects a writer shares and in what order it lays them out stay the writer's own:
//! Python's plistlib (`pyplist`), Foundation's (`ib::wk::plist`), CoreFoundation's in a storyboardc
//! (`ib::gen::storyboard`)

/// The bytes a number needs: 1, 2, 4 or 8
pub fn width(n: u64) -> usize {
    match n {
        n if n < 1 << 8 => 1,
        n if n < 1 << 16 => 2,
        n if n < 1 << 32 => 4,
        _ => 8,
    }
}

/// `n` big-endian in `size` bytes (a reference or an offset)
pub fn be(n: u64, size: usize) -> impl Iterator<Item = u8> {
    n.to_be_bytes().into_iter().skip(8 - size)
}

/// An integer: 1, 2 or 4 bytes when it fits, else 8 (negative ones always)
pub fn int(out: &mut Vec<u8>, i: i64) {
    let s = if i < 0 { 8 } else { width(i as u64) };
    out.push(0x10 | s.trailing_zeros() as u8);
    out.extend(be(i as u64, s));
}

/// A marker with a count (string, data, array, dictionary): in its low nibble, or 0xF and an integer after it
pub fn marker(out: &mut Vec<u8>, token: u8, n: usize) {
    if n < 15 {
        out.push(token | n as u8);
    } else {
        out.push(token | 0xF);
        int(out, n as i64);
    }
}

/// A string: ASCII as it is, else UTF-16 big-endian
pub fn string(out: &mut Vec<u8>, s: &str) {
    if s.is_ascii() {
        marker(out, 0x50, s.len());
        out.extend(s.as_bytes());
    } else {
        let u: Vec<u16> = s.encode_utf16().collect();
        marker(out, 0x60, u.len());
        u.iter().for_each(|c| out.extend(c.to_be_bytes()));
    }
}

pub fn real(out: &mut Vec<u8>, f: f64) {
    out.push(0x23);
    out.extend(f.to_be_bytes());
}

pub fn data(out: &mut Vec<u8>, d: &[u8]) {
    marker(out, 0x40, d.len());
    out.extend(d);
}

/// A keyed archive's UID
pub fn uid(out: &mut Vec<u8>, u: u64) {
    let s = width(u);
    out.push(0x80 | (s - 1) as u8);
    out.extend(be(u, s));
}

/// The offset table and trailer after the objects, which start at `offsets`; references are `refs` bytes wide and
/// the top object is the first
pub fn finish(out: &mut Vec<u8>, offsets: &[u64], refs: usize) {
    let table = out.len() as u64;
    let os = width(table);
    offsets.iter().for_each(|o| out.extend(be(*o, os)));
    out.extend([0, 0, 0, 0, 0, 0, os as u8, refs as u8]);
    out.extend((offsets.len() as u64).to_be_bytes());
    out.extend(0u64.to_be_bytes());
    out.extend(table.to_be_bytes());
}
