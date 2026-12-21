//! Binary property lists laid out byte for byte as Foundation writes the ones ibtool's WatchKit compiler makes
//! (CFBinaryPlistWrite over NSMutableDictionaries), and NSKeyedArchiver's archives (mapc).
//!
//! Key order: each dictionary iterates in its hash table's order. The table is CFBasicHash's (CFStringHash % size,
//! linear probing, sizes 3, 7, 13, 23, ... with capacities 3, 6, 11, 19, ...); a table that grows is rebuilt from the
//! old one's slots in order, so the keys' insertion order matters where they collide.
//!
//! Sharing: the writer uniques objects by pointer. Equal strings are one object only when they are one pointer: the
//! same constant, or tagged-pointer strings (short ASCII, see `tagged`); every other string a compile makes is its
//! own object, and a constant is never the tagged string with its contents. Integers and integral doubles made at
//! run time are tagged NSNumbers (shared by value); constant numbers are one object each; other doubles are their
//! own. Booleans and the empty array (singletons the writer doesn't unique) append an object every time they come
//! up, and every reference points at the first; so do a keyed archive's UIDs, per value.
use crate::dev::ib::keyorder::cf_str_hash;

/// Which object a string or double is, for the writer's uniquing
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Who {
    /// a constant: one object per value
    Const,
    /// made by the compile: its own object unless it is a tagged pointer
    New,
    /// object N of a property list read back (`read`), unless it is a tagged pointer
    Obj(usize),
}

/// A value; strings and doubles carry which object they are
#[derive(Clone, Debug)]
pub enum V {
    Str(String, Who),
    Int(i64),
    Real(f64, Who),
    Bool(bool),
    Array(Vec<V>),
    /// entries in insertion order; `true` = an immutable dictionary made at its full size (a property list read
    /// back), else a mutable one grown as entries came. The writer orders the keys as the hash table does.
    Dict(Vec<(V, V)>, bool),
    /// a dictionary entry's value when the key was removed right after it was set (written nowhere)
    Gone,
    Data(Vec<u8>),
    /// a keyed archive's object number (CFKeyedArchiverUID)
    Uid(u64),
    /// an integer of a keyed archive, with its CFNumber's width: one object per width and value
    Num(i64, u8),
    /// a dictionary written in the order given (NSKeyedArchiver's top level)
    Fixed(Vec<(V, V)>),
}

impl V {
    /// A constant string (a literal in ibtool)
    pub fn c(s: &str) -> V {
        V::Str(s.into(), Who::Const)
    }

    /// A string the compile made (from the document or a format)
    pub fn s(s: &str) -> V {
        V::Str(s.into(), Who::New)
    }

    pub fn real(f: f64) -> V {
        V::Real(f, Who::New)
    }

    pub fn dict(entries: Vec<(V, V)>) -> V {
        V::Dict(entries, false)
    }

    #[cfg(test)]
    pub fn get(&self, key: &str) -> Option<&V> {
        match self {
            V::Dict(d, _) => d.iter().find(|(k, _)| matches!(k, V::Str(s, _) if s == key)).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// Whether an NSString with these contents is a tagged pointer on arm64 macOS: up to 7 ASCII characters, 8-9 from
/// a 64-character set, 10-11 from a 32-character set (measured on the Mac: stringWithUTF8String for every character
/// at each length)
pub fn tagged(s: &str) -> bool {
    const SIX: &str = " -./0123456789ABCDEFGHIJKLMNOPRSTUVWXY_abcdefghijklmnoprstuvwxyz";
    const FIVE: &str = " .0134CIMRSTacdefghijklmnoprstux";
    let n = s.chars().count();
    match n {
        1..=7 => s.is_ascii(),
        8 | 9 => s.chars().all(|c| SIX.contains(c)),
        10 | 11 => s.chars().all(|c| FIVE.contains(c)),
        _ => false,
    }
}

const SIZES: [usize; 13] = [3, 7, 13, 23, 41, 71, 127, 191, 251, 383, 631, 1087, 1723];
const CAPS: [usize; 13] = [3, 6, 11, 19, 32, 52, 85, 118, 155, 237, 390, 672, 1065];

/// A dictionary's iteration order for keys inserted in this order: grown as they came, or made at its full size.
/// A `gone` key was removed right after it went in: its bucket stays a deleted marker that probes pass over and the
/// next insert probing through it reuses (CFBasicHash), until the table grows.
pub fn hash_order(keys: &[&str], full: bool, gone: &[bool]) -> Vec<usize> {
    #[derive(Clone, Copy, PartialEq)]
    enum B {
        Empty,
        Gone,
        Key(usize),
    }
    let hashes: Vec<u64> = keys.iter().map(|k| cf_str_hash(k)).collect();
    let cap = |size: usize| CAPS[SIZES.iter().position(|&s| s == size).unwrap()];
    // the bucket a new key goes to: the first deleted one on its probe path, else the empty one ending it
    let probe = |t: &[B], h: u64| {
        let n = t.len();
        let (mut p, mut deleted) = ((h % n as u64) as usize, None);
        for _ in 0..n {
            match t[p] {
                B::Empty => return Some(deleted.unwrap_or(p)),
                B::Gone if deleted.is_none() => deleted = Some(p),
                _ => {}
            }
            p = (p + 1) % n;
        }
        deleted
    };
    let live = |t: &[B]| t.iter().filter_map(|b| if let B::Key(i) = b { Some(*i) } else { None }).collect::<Vec<_>>();
    if full {
        let size = SIZES.iter().copied().find(|&s| keys.len() <= cap(s)).unwrap();
        let mut table = vec![B::Empty; size];
        for (i, h) in hashes.iter().enumerate() {
            let p = probe(&table, *h).unwrap();
            table[p] = B::Key(i);
        }
        return live(&table);
    }
    let mut table = vec![B::Empty; 3];
    let mut count = 0;
    for i in 0..keys.len() {
        count += 1;
        let pos = probe(&table, hashes[i]);
        let at = match (pos, count <= cap(table.len())) {
            (Some(p), true) => p,
            _ => {
                // grow: the old buckets in order, the new key spliced where probing the old table put it
                let items: Vec<usize> = match pos {
                    Some(pos) => table.iter().enumerate().flat_map(|(j, b)| (j == pos).then_some(i).into_iter().chain(if let B::Key(k) = b { Some(*k) } else { None })).collect(),
                    None => live(&table).into_iter().chain([i]).collect(),
                };
                let size = SIZES.iter().copied().find(|&s| count <= cap(s)).unwrap();
                table = vec![B::Empty; size];
                for idx in items {
                    let p = probe(&table, hashes[idx]).unwrap();
                    table[p] = B::Key(idx);
                }
                table.iter().position(|b| *b == B::Key(i)).unwrap()
            }
        };
        table[at] = B::Key(i);
        if gone.get(i) == Some(&true) {
            table[at] = B::Gone;
            count -= 1;
        }
    }
    live(&table)
}

/// What the writer uniques an object by
#[derive(PartialEq, Eq, Hash, Clone, Copy)]
enum Id<'a> {
    Str(&'a str),
    Const(&'a str),
    Num(u64),
    ConstNum(u64),
    Int(i64),
    Bool(bool),
    EmptyArray,
    Obj(usize),
    Uid(u64),
    Width(u8, i64),
}

struct Walk<'a> {
    objs: Vec<&'a V>,
    /// the object number of each value, by its address (refs to it), filled as it is flattened
    refs: std::collections::HashMap<*const V, usize>,
    shared: std::collections::HashMap<Id<'a>, usize>,
    /// dictionary orders, by the dictionary's address
    orders: std::collections::HashMap<*const V, Vec<usize>>,
}

impl<'a> Walk<'a> {
    fn id(v: &'a V) -> Option<Id<'a>> {
        match v {
            V::Str(s, Who::Const) => Some(Id::Const(s)),
            V::Str(s, _) if tagged(s) => Some(Id::Str(s)),
            V::Int(i) => Some(Id::Int(*i)),
            V::Real(f, Who::Const) => Some(Id::ConstNum(f.to_bits())),
            // integral doubles are tagged NSNumbers
            V::Real(f, _) if f.fract() == 0.0 && f.abs() < (1u64 << 55) as f64 => Some(Id::Num(f.to_bits())),
            V::Str(_, Who::Obj(n)) | V::Real(_, Who::Obj(n)) => Some(Id::Obj(*n)),
            V::Bool(b) => Some(Id::Bool(*b)),
            V::Uid(u) => Some(Id::Uid(*u)),
            V::Num(i, w) => Some(Id::Width(*w, *i)),
            V::Array(a) if a.is_empty() => Some(Id::EmptyArray),
            _ => None,
        }
    }

    fn flatten(&mut self, v: &'a V) {
        let n = self.objs.len();
        match Self::id(v) {
            // singletons are appended every time; references go to the first
            Some(id @ (Id::Bool(_) | Id::EmptyArray | Id::Uid(_))) => {
                let first = *self.shared.entry(id).or_insert(n);
                self.refs.insert(v, first);
                self.objs.push(v);
                return;
            }
            Some(id) => {
                if let Some(&first) = self.shared.get(&id) {
                    self.refs.insert(v, first);
                    return;
                }
                self.shared.insert(id, n);
            }
            None => {}
        }
        self.refs.insert(v, n);
        self.objs.push(v);
        match v {
            V::Array(a) => a.iter().for_each(|x| self.flatten(x)),
            V::Dict(d, full) => {
                let keys: Vec<&str> = d.iter().map(|(k, _)| if let V::Str(s, _) = k { s.as_str() } else { "" }).collect();
                let order = hash_order(&keys, *full, &d.iter().map(|(_, v)| matches!(v, V::Gone)).collect::<Vec<_>>());
                order.iter().for_each(|&i| self.flatten(&d[i].0));
                order.iter().for_each(|&i| self.flatten(&d[i].1));
                self.orders.insert(v, order);
            }
            V::Fixed(d) => {
                d.iter().for_each(|(k, _)| self.flatten(k));
                d.iter().for_each(|(_, x)| self.flatten(x));
            }
            _ => {}
        }
    }
}

/// The bplist00 bytes of `v`
pub fn binary(v: &V) -> Vec<u8> {
    use crate::dev::bplist::{self as bp, be, width};
    let mut w = Walk { objs: vec![], refs: Default::default(), shared: Default::default(), orders: Default::default() };
    w.flatten(v);
    let rs = width(w.objs.len() as u64);
    let r = |x: &V| be(w.refs[&(x as *const V)] as u64, rs);
    let mut out = b"bplist00".to_vec();
    let mut offsets = vec![];
    for obj in &w.objs {
        offsets.push(out.len() as u64);
        let o = &mut out;
        match obj {
            V::Str(s, _) => bp::string(o, s),
            V::Bool(b) => o.push(if *b { 9 } else { 8 }),
            V::Int(i) | V::Num(i, _) => bp::int(o, *i),
            V::Real(f, _) => bp::real(o, *f),
            V::Array(a) => {
                bp::marker(o, 0xA0, a.len());
                a.iter().for_each(|x| o.extend(r(x)));
            }
            // removed entries are left out of the order, so never flattened
            V::Gone => unreachable!(),
            V::Data(b) => bp::data(o, b),
            V::Uid(u) => bp::uid(o, *u),
            V::Fixed(d) => {
                bp::marker(o, 0xD0, d.len());
                d.iter().for_each(|(k, _)| o.extend(r(k)));
                d.iter().for_each(|(_, x)| o.extend(r(x)));
            }
            V::Dict(d, _) => {
                let order = &w.orders[&(*obj as *const V)];
                bp::marker(o, 0xD0, order.len());
                order.iter().for_each(|&i| o.extend(r(&d[i].0)));
                order.iter().for_each(|&i| o.extend(r(&d[i].1)));
            }
        }
    }
    bp::finish(&mut out, &offsets, rs);
    out
}

/// A binary property list read back as Foundation does: dictionaries immutable at their full size, every string
/// and double the object it was in the file (object N is `Who::Obj(base + N)`)
pub fn read(data: &[u8], base: usize) -> Option<V> {
    let t = data.len().checked_sub(32)?;
    let tr = &data[t..];
    let (os, rs) = (tr[6] as usize, tr[7] as usize);
    let num = |b: &[u8]| b.iter().fold(0u64, |a, &x| a << 8 | x as u64) as usize;
    let (n, top, table) = (num(&tr[8..16]), num(&tr[16..24]), num(&tr[24..32]));
    let off = |i: usize| data.get(table + i * os..table + (i + 1) * os).map(num);
    fn obj(data: &[u8], i: usize, off: &dyn Fn(usize) -> Option<usize>, rs: usize, base: usize, depth: usize) -> Option<V> {
        let num = |b: &[u8]| b.iter().fold(0u64, |a, &x| a << 8 | x as u64) as usize;
        let o = off(i)?;
        let m = *data.get(o)?;
        let len = |p: usize| -> Option<(usize, usize)> {
            if m & 0xF != 0xF {
                return Some(((m & 0xF) as usize, p + 1));
            }
            let s = 1usize << (data.get(p + 1)? & 0xF);
            Some((num(data.get(p + 2..p + 2 + s)?), p + 2 + s))
        };
        if depth > 512 {
            return None;
        }
        Some(match m >> 4 {
            0 if m == 8 || m == 9 => V::Bool(m == 9),
            1 => {
                let s = 1usize << (m & 0xF);
                let b = data.get(o + 1..o + 1 + s)?;
                V::Int(if s == 8 { i64::from_be_bytes(b.try_into().ok()?) } else { num(b) as i64 })
            }
            2 if m == 0x23 => V::Real(f64::from_be_bytes(data.get(o + 1..o + 9)?.try_into().ok()?), Who::Obj(base + i)),
            5 => {
                let (l, p) = len(o)?;
                V::Str(String::from_utf8(data.get(p..p + l)?.to_vec()).ok()?, Who::Obj(base + i))
            }
            6 => {
                let (l, p) = len(o)?;
                let u: Vec<u16> = data.get(p..p + 2 * l)?.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                V::Str(String::from_utf16(&u).ok()?, Who::Obj(base + i))
            }
            0xA => {
                let (l, p) = len(o)?;
                V::Array((0..l).map(|k| obj(data, num(data.get(p + k * rs..p + (k + 1) * rs)?), off, rs, base, depth + 1)).collect::<Option<_>>()?)
            }
            0xD => {
                let (l, p) = len(o)?;
                let r = |k: usize| -> Option<V> { obj(data, num(data.get(p + k * rs..p + (k + 1) * rs)?), off, rs, base, depth + 1) };
                V::Dict((0..l).map(|k| Some((r(k)?, r(l + k)?))).collect::<Option<_>>()?, true)
            }
            _ => return None,
        })
    }
    if !data.starts_with(b"bplist00") || top >= n {
        return None;
    }
    obj(data, top, &off, rs, base, 0)
}
