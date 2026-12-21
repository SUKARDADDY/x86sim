//! A reader of the USD that devicemodel.rs needs: a .usdz package (a zip whose first file is the root layer) of binary
//! "crate" layers (.usdc), composed as far as Xcode's device models use it (a payload to another layer of the package,
//! variant selections) into prims with their type, children, attribute values (default and time-sampled), metadata,
//! connections and relationship targets. The crate format is Pixar's (pxr/usd/sdf/crateFile.cpp); its decoding is
//! adapted from openusd 0.9 (https://github.com/mxpv/openusd, MIT, see NOTICE), which x86Sim used before.
//!
//! The package comes from the user's Xcode download, so it is untrusted input: every offset, count and index is checked
//! before it is used, sizes and counts are capped (`MAX_*`), and a malformed file is an error, never a panic. A value
//! that can't be decoded reads as absent. Not supported: text layers (.usda), references, inherits, specializes and
//! sublayers (an error); relocates, `primOrder`, value clips (ignored); interpolation between time samples (a time
//! between two samples gets the earlier one; the model's animation has a sample at every frame).
//!
//! The crate decoding adapted from openusd is under its MIT license: Copyright (c) the openusd authors. Permission is
//! hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files
//! (the "Software"), to deal in the Software without restriction, including without limitation the rights to use,
//! copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to
//! whom the Software is furnished to do so, subject to the following conditions: The above copyright notice and this
//! permission notice shall be included in all copies or substantial portions of the Software. THE SOFTWARE IS PROVIDED
//! "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT
//! HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
//! ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::Path;

/// The largest package, and the largest file in it
const MAX_PACKAGE: u64 = 256 << 20;
const MAX_FILE: u64 = 64 << 20;
/// The largest decompressed block, and the most elements in one table or array
const MAX_BLOCK: usize = 64 << 20;
const MAX_COUNT: usize = 1 << 24;
/// The most paths in a layer, and their total length
const MAX_PATHS: usize = 1 << 20;
const MAX_PATH_BYTES: usize = 64 << 20;
/// Composition: layers, opinions per prim, prims, namespace depth, items in a list op
const MAX_LAYERS: usize = 8;
const MAX_SITES: usize = 32;
const MAX_PRIMS: usize = 1 << 20;
const MAX_DEPTH: usize = 256;
const MAX_LIST: usize = 4096;

/// A value as devicemodel reads it. Numbers are widened to f64 (exactly, from half and float); vectors are flattened.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i32),
    /// float, double
    Num(f64),
    /// token, string
    Text(String),
    /// an asset path as authored, and the file of the package it names (resolved against its layer) when there is one
    Asset(String, Option<String>),
    /// a vec2, vec3 or vec4 of half, float or double
    Vec(Vec<f64>),
    Matrix([f64; 16]),
    Ints(Vec<i32>),
    /// float[], double[]
    Nums(Vec<f64>),
    /// token[], string[]
    Texts(Vec<String>),
    /// an array of vectors of n components (half, float or double), flattened
    Vecs(usize, Vec<f64>),
    Matrices(Vec<[f64; 16]>),
    /// quaternions as (w, x, y, z)
    Quats(Vec<[f64; 4]>),
}

/// The package's files
pub struct Package(zip::ZipArchive<Cursor<Vec<u8>>>);

impl Package {
    pub fn open(path: &Path) -> Result<Package> {
        let len = std::fs::metadata(path)?.len();
        ensure!(len <= MAX_PACKAGE, "{len} bytes: too large for a device model");
        Ok(Package(zip::ZipArchive::new(Cursor::new(std::fs::read(path)?)).context("not a usdz (zip) package")?))
    }
    fn names(&self) -> Vec<String> {
        self.0.file_names().filter_map(|n| n.ok()).map(|n| n.into_owned()).collect()
    }
    /// the package's file whose path ends with `tail`
    pub fn find(&self, tail: &str) -> Option<String> {
        self.names().into_iter().find(|n| n.ends_with(&format!("/{tail}")) || n == tail)
    }
    pub fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        let f = self.0.by_name(name).ok()?;
        let mut b = vec![];
        f.take(MAX_FILE + 1).read_to_end(&mut b).ok()?;
        (b.len() as u64 <= MAX_FILE).then_some(b)
    }
}

/// A cursor over a layer's bytes: every read is checked against its end
struct Rd<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Rd<'a> {
    fn at(b: &'a [u8], at: u64) -> Result<Rd<'a>> {
        let at = usize::try_from(at).ok().filter(|&a| a <= b.len()).context("an offset past the end of the layer")?;
        Ok(Rd { b, at })
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.b.len()).context("a read past the end of the layer")?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn arr<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut a = [0; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.arr::<1>()?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    /// a count of elements (u64), at most MAX_COUNT
    fn count(&mut self) -> Result<usize> {
        let n = self.u64()?;
        usize::try_from(n).ok().filter(|&n| n <= MAX_COUNT).with_context(|| format!("a count of {n}"))
    }
    /// `n` elements of `size` bytes, checked against the layer before anything is allocated
    fn items(&mut self, n: usize, size: usize) -> Result<std::slice::ChunksExact<'a, u8>> {
        Ok(self.take(n.checked_mul(size).context("a count too large")?)?.chunks_exact(size))
    }
    fn u32s(&mut self, n: usize) -> Result<Vec<u32>> {
        Ok(self.items(n, 4)?.map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
    }
    /// A forward jump the file stores as an i64 relative to its own position
    fn jump(&mut self) -> Result<()> {
        let from = self.at as i64;
        let to = from.checked_add(i64::from_le_bytes(self.arr()?)).context("a jump out of range")?;
        self.at = usize::try_from(to).ok().filter(|&t| t <= self.b.len()).context("a jump past the end of the layer")?;
        Ok(())
    }
    /// A compressed block (TfFastCompression): its size, then one LZ4 block (chunked ones are only written past 2 GB),
    /// decompressed to at most `most` bytes
    fn lz4(&mut self, most: usize) -> Result<Vec<u8>> {
        let n = usize::try_from(self.u64()?)?;
        let (&chunks, src) = self.take(n)?.split_first().context("an empty compressed block")?;
        ensure!(chunks == 0, "a chunked compressed block");
        let mut out = vec![0; most.min(n.saturating_mul(255).saturating_add(64)).min(MAX_BLOCK)];
        let len = lz4_flex::block::decompress_into(src, &mut out).map_err(|e| anyhow!("lz4: {e}"))?;
        out.truncate(len);
        Ok(out)
    }
    /// `n` 32-bit integers in USD's integer compression (Usd_IntegerCompression) inside a compressed block: a common
    /// delta, 2-bit codes (common, i8, i16 or i32 delta), then the deltas
    fn ints(&mut self, n: usize) -> Result<Vec<i32>> {
        ensure!(n <= MAX_COUNT, "a count of {n}");
        if n == 0 {
            return Ok(vec![]);
        }
        let buf = self.lz4(4 + (2 * n).div_ceil(8) + 4 * n)?;
        let mut r = Rd { b: &buf, at: 0 };
        let common = i32::from_le_bytes(r.arr()?);
        let codes = r.take((2 * n).div_ceil(8))?;
        let mut out = Vec::with_capacity(n);
        let mut prev = 0i32;
        for i in 0..n {
            let delta = match (codes[i / 4] >> (2 * (i % 4))) & 3 {
                0 => common,
                1 => i8::from_le_bytes(r.arr()?) as i32,
                2 => i16::from_le_bytes(r.arr()?) as i32,
                _ => i32::from_le_bytes(r.arr()?),
            };
            prev = prev.wrapping_add(delta);
            out.push(prev);
        }
        Ok(out)
    }
}

/// A half's value, exactly
fn half(b: u16) -> f64 {
    let sign = if b & 0x8000 != 0 { -1.0 } else { 1.0 };
    let frac = (b & 0x3ff) as f64;
    sign * match (b >> 10) & 0x1f {
        0 => frac * 2f64.powi(-24),
        31 if frac == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        e => (1.0 + frac / 1024.0) * 2f64.powi(e as i32 - 15),
    }
}

/// An element of `size` bytes (2 half, 4 float, 8 double) as f64
fn num(c: &[u8]) -> f64 {
    match *c {
        [a, b] => half(u16::from_le_bytes([a, b])),
        [a, b, c, d] => f32::from_le_bytes([a, b, c, d]) as f64,
        [a, b, c, d, e, f, g, h] => f64::from_le_bytes([a, b, c, d, e, f, g, h]),
        _ => f64::NAN,
    }
}

/// A list edit (SdfListOp): explicit items, or items added, prepended, appended and deleted
struct ListOp<T> {
    explicit: bool,
    /// explicit, added, prepended, appended, deleted, ordered (the order a crate file stores them)
    items: [Vec<T>; 6],
}

impl<T: Clone + PartialEq> ListOp<T> {
    fn apply(self, list: &mut Vec<T>) {
        let [explicit, added, prepended, appended, deleted, _ordered] = self.items;
        if self.explicit {
            *list = explicit;
            return;
        }
        list.retain(|x| !deleted.contains(x));
        for x in added {
            if !list.contains(&x) {
                list.push(x);
            }
        }
        list.retain(|x| !prepended.contains(x) && !appended.contains(x));
        list.splice(0..0, prepended);
        list.extend(appended);
    }
}

const ARRAY: u64 = 1 << 63;
const INLINE: u64 = 1 << 62;
const COMPRESSED: u64 = 1 << 61;
const PAYLOAD: u64 = (1 << 48) - 1;

/// One crate layer: its tables, and its specs by path (each a run of fields in `sets`)
struct Layer {
    /// its folder in the package ("" at the top)
    dir: String,
    bytes: Vec<u8>,
    /// the file's version, 0.minor
    minor: u8,
    tokens: Vec<String>,
    strings: Vec<u32>,
    fields: Vec<(u32, u64)>,
    sets: Vec<u32>,
    paths: Vec<String>,
    specs: HashMap<String, usize>,
}

impl Layer {
    fn read(name: &str, bytes: Vec<u8>) -> Result<Layer> {
        let mut r = Rd { b: &bytes, at: 0 };
        ensure!(r.take(8)? == b"PXR-USDC", "{name}: not a binary USD layer");
        let v = r.arr::<8>()?;
        ensure!(v[0] == 0 && (4..=12).contains(&v[1]), "{name}: USD crate version {}.{}", v[0], v[1]);
        let minor = v[1];
        let mut toc = Rd::at(&bytes, r.u64()?)?;
        let n = toc.count()?;
        ensure!(n < 64, "{n} sections");
        let mut sections = HashMap::new();
        for _ in 0..n {
            let name = toc.take(16)?;
            let name = name.split(|&c| c == 0).next().unwrap_or_default();
            sections.insert(String::from_utf8_lossy(name).into_owned(), toc.u64()?);
            toc.u64()?;
        }
        fn section<'a>(bytes: &'a [u8], sections: &HashMap<String, u64>, s: &str) -> Result<Rd<'a>> {
            Rd::at(bytes, *sections.get(s).with_context(|| format!("no {s} section"))?)
        }
        let section = |s: &str| section(&bytes, &sections, s);

        let mut r = section("TOKENS")?;
        let n = r.count()?;
        let size = usize::try_from(r.u64()?).ok().filter(|&s| s <= MAX_BLOCK).context("tokens too large")?;
        let buf = r.lz4(size)?;
        ensure!(buf.len() == size, "tokens: {} of {size} bytes", buf.len());
        let tokens: Vec<String> = match buf.split_last() {
            None => vec![],
            Some((&0, body)) => body.split(|&c| c == 0).map(|t| String::from_utf8_lossy(t).into_owned()).collect(),
            Some(_) => bail!("tokens: not null-terminated"),
        };
        ensure!(tokens.len() == n, "{} tokens, {n} expected", tokens.len());

        let mut r = section("STRINGS")?;
        let n = r.count()?;
        let strings = r.u32s(n)?;

        let mut r = section("FIELDS")?;
        let n = r.count()?;
        let toks = r.ints(n)?;
        let reps = r.lz4(n * 8)?;
        ensure!(reps.len() == n * 8, "fields: {} of {} bytes", reps.len(), n * 8);
        let fields = toks.into_iter().zip(reps.chunks_exact(8)).map(|(t, c)| (t as u32, u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))).collect();

        let mut r = section("FIELDSETS")?;
        let n = r.count()?;
        let sets = r.ints(n)?.into_iter().map(|i| i as u32).collect();

        let mut r = section("PATHS")?;
        let slots = r.count()?;
        let n = r.count()?;
        ensure!(slots <= MAX_PATHS && n <= slots && slots - n <= 1, "{slots} paths, {n} encoded");
        let (idx, elem, jumps) = (r.ints(n)?, r.ints(n)?, r.ints(n)?);
        let paths = build_paths(slots, &tokens, &idx, &elem, &jumps)?;

        let mut r = section("SPECS")?;
        let n = r.count()?;
        let (at, set) = (r.ints(n)?, r.ints(n)?);
        let mut specs = HashMap::with_capacity(n);
        for (p, s) in at.into_iter().zip(set) {
            specs.insert(paths.get(p as u32 as usize).context("a spec's path")?.clone(), s as u32 as usize);
        }
        let dir = name.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
        Ok(Layer { dir, bytes, minor, tokens, strings, fields, sets, paths, specs })
    }

    fn has(&self, path: &str) -> bool {
        self.specs.contains_key(path)
    }
    /// The value rep of a spec's field
    fn rep(&self, path: &str, field: &str) -> Option<u64> {
        let mut i = *self.specs.get(path)?;
        loop {
            let f = *self.sets.get(i)?;
            let (tok, rep) = *self.fields.get(usize::try_from(f).ok()?)?;
            if self.tokens.get(tok as usize)? == field {
                return Some(rep);
            }
            i += 1;
        }
    }
    fn token(&self, i: u32) -> Result<String> {
        self.tokens.get(i as usize).cloned().context("a token index")
    }
    fn string(&self, i: u32) -> Result<String> {
        self.token(*self.strings.get(i as usize).context("a string index")?)
    }
    fn path(&self, i: u32) -> Result<String> {
        self.paths.get(i as usize).cloned().context("a path index")
    }

    /// A scalar's bytes: the low four of the rep when it is inlined, else at its offset
    fn scalar(&self, rep: u64, n: usize) -> Result<Vec<u8>> {
        if rep & INLINE != 0 {
            Ok((rep as u32).to_le_bytes().get(..n).context("an inlined value too large")?.to_vec())
        } else {
            Ok(Rd::at(&self.bytes, rep & PAYLOAD)?.take(n)?.to_vec())
        }
    }
    fn u32_of(&self, rep: u64) -> Result<u32> {
        let b = self.scalar(rep, 4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    /// An array's elements: a cursor at them, their count, and whether they are compressed (int arrays from 0.5, float
    /// arrays from 0.6, when the rep says so and there are at least 16)
    fn array(&self, rep: u64, compressible_from: Option<u8>) -> Result<(Rd<'_>, usize, bool)> {
        if rep & PAYLOAD == 0 {
            return Ok((Rd { b: &[], at: 0 }, 0, false));
        }
        let mut r = Rd::at(&self.bytes, rep & PAYLOAD)?;
        if self.minor < 5 {
            r.u32()?;
        }
        let n = if self.minor < 7 { r.u32()? as usize } else { r.count()? };
        ensure!(n <= MAX_COUNT, "an array of {n}");
        let compressed = compressible_from.is_some_and(|m| self.minor >= m) && rep & COMPRESSED != 0 && n >= 16;
        Ok((r, n, compressed))
    }
    fn ints(&self, rep: u64) -> Result<Vec<i32>> {
        let (mut r, n, compressed) = self.array(rep, Some(5))?;
        if compressed {
            r.ints(n)
        } else {
            Ok(r.items(n, 4)?.map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
        }
    }
    /// A float or double array (`size` 4 or 8): plain, or compressed as integers ('i') or a lookup table ('t')
    fn nums(&self, rep: u64, size: usize) -> Result<Vec<f64>> {
        let (mut r, n, compressed) = self.array(rep, Some(6))?;
        if !compressed {
            return Ok(r.items(n, size)?.map(num).collect());
        }
        let as_float = |x: f64| if size == 4 { x as f32 as f64 } else { x };
        match r.u8()? {
            b'i' => Ok(r.ints(n)?.into_iter().map(|i| as_float(i as f64)).collect()),
            b't' => {
                let k = r.u32()? as usize;
                ensure!(k <= MAX_COUNT, "a table of {k}");
                let lut: Vec<f64> = r.items(k, size)?.map(num).collect();
                r.ints(n)?.into_iter().map(|i| lut.get(i as u32 as usize).copied().context("a table index")).collect()
            }
            c => bail!("float array code {c}"),
        }
    }
    /// A count, then that many u32 indices, each looked up
    fn indexed<T>(r: &mut Rd, get: impl Fn(u32) -> Result<T>) -> Result<Vec<T>> {
        let n = r.count()?;
        r.u32s(n)?.into_iter().map(get).collect()
    }

    /// A field's value (None: a blocked value)
    fn value(&self, rep: u64) -> Result<Option<Value>> {
        let ty = (rep >> 48) & 0xff;
        let array = rep & ARRAY != 0;
        let inline = rep & INLINE != 0;
        let at = rep & PAYLOAD;
        // vectors: (components, element size) of Vec2d/f/h (19-21), Vec3d/f/h (23-25), Vec4d/f/h (27-29)
        let vec = |t: u64| match t {
            19..=21 | 23..=25 | 27..=29 => Some((2 + ((t - 19) / 4) as usize, [8, 4, 2][((t - 19) % 4) as usize])),
            _ => None,
        };
        Ok(Some(match (ty, array) {
            (1, false) => Value::Bool(self.u32_of(rep)? != 0),
            (3, false) => Value::Int(self.u32_of(rep)? as i32),
            (3, true) => Value::Ints(self.ints(rep)?),
            (8, false) => Value::Num(f32::from_bits(self.u32_of(rep)?) as f64),
            // an inlined double is stored as a float
            (9, false) if inline => Value::Num(f32::from_bits(self.u32_of(rep)?) as f64),
            (9, false) => Value::Num(num(&self.scalar(rep, 8)?)),
            (8, true) => Value::Nums(self.nums(rep, 4)?),
            (9, true) | (48, _) => Value::Nums(self.nums(rep, 8)?),
            (10, false) => Value::Text(self.string(self.u32_of(rep)?)?),
            (11, false) => Value::Text(self.token(self.u32_of(rep)?)?),
            // inlined: a token, else a string
            (12, false) => {
                let i = self.u32_of(rep)?;
                Value::Asset(if inline { self.token(i)? } else { self.string(i)? }, None)
            }
            (10 | 11, true) => {
                let (r, n, _) = self.array(rep, None)?;
                let mut r = r;
                let ix = r.u32s(n)?;
                Value::Texts(ix.into_iter().map(|i| if ty == 10 { self.string(i) } else { self.token(i) }).collect::<Result<_>>()?)
            }
            // token and string vectors (not arrays): a count, then indices
            (41 | 50, _) => {
                let mut r = Rd::at(&self.bytes, at)?;
                Value::Texts(Self::indexed(&mut r, |i| if ty == 50 { self.string(i) } else { self.token(i) })?)
            }
            (t, false) if vec(t).is_some() => {
                let (n, size) = vec(t).unwrap_or_default();
                Value::Vec(if inline && t == 21 {
                    // a Vec2h fits as itself, the others as i8 components
                    self.scalar(rep, 4)?.chunks_exact(2).map(num).collect()
                } else if inline {
                    self.scalar(rep, n)?.into_iter().map(|b| b as i8 as f64).collect()
                } else {
                    self.scalar(rep, n * size)?.chunks_exact(size).map(num).collect()
                })
            }
            (t, true) if vec(t).is_some() => {
                let (n, size) = vec(t).unwrap_or_default();
                let (mut r, k, _) = self.array(rep, None)?;
                Value::Vecs(n, r.items(k.checked_mul(n).context("an array too large")?, size)?.map(num).collect())
            }
            // an inlined matrix is its diagonal, as i8
            (15, false) if inline => {
                let mut m = [0.0; 16];
                for (i, b) in self.scalar(rep, 4)?.into_iter().enumerate() {
                    m[i * 5] = b as i8 as f64;
                }
                Value::Matrix(m)
            }
            (15, false) => Value::Matrix(mat(&self.scalar(rep, 128)?)),
            (15, true) => {
                let (mut r, n, _) = self.array(rep, None)?;
                Value::Matrices(r.items(n, 128)?.map(mat).collect())
            }
            // quaternions are stored (x, y, z, w): Quatd, Quatf, Quath
            (16..=18, true) => {
                let size = [8, 4, 2][(ty - 16) as usize];
                let (mut r, n, _) = self.array(rep, None)?;
                let v: Vec<f64> = r.items(n.checked_mul(4).context("an array too large")?, size)?.map(num).collect();
                Value::Quats(v.chunks_exact(4).map(|q| [q[3], q[0], q[1], q[2]]).collect())
            }
            (51, _) => return Ok(None),
            _ => bail!("value type {ty}{}", if array { "[]" } else { "" }),
        }))
    }

    /// A list op whose items `item` reads
    fn list_op<T>(&self, rep: u64, item: impl Fn(&mut Rd) -> Result<Vec<T>>) -> Result<ListOp<T>> {
        let mut r = Rd::at(&self.bytes, rep & PAYLOAD)?;
        let h = r.u8()?;
        let mut op = ListOp { explicit: h & 1 != 0, items: Default::default() };
        for (k, bit) in [2, 4, 32, 64, 8, 16].into_iter().enumerate() {
            if h & bit != 0 {
                op.items[k] = item(&mut r)?;
                ensure!(op.items[k].len() <= MAX_LIST, "a list of {}", op.items[k].len());
            }
        }
        Ok(op)
    }
    fn paths_op(&self, rep: u64) -> Result<ListOp<String>> {
        ensure!((rep >> 48) & 0xff == 34, "not a path list");
        self.list_op(rep, |r| Self::indexed(r, |i| self.path(i)))
    }
    fn strings_op(&self, rep: u64) -> Result<ListOp<String>> {
        ensure!((rep >> 48) & 0xff == 33, "not a string list");
        self.list_op(rep, |r| Self::indexed(r, |i| self.string(i)))
    }
    /// payloads: (asset path, prim path), each followed by a layer offset from 0.8
    fn payloads_op(&self, rep: u64) -> Result<ListOp<(String, String)>> {
        ensure!((rep >> 48) & 0xff == 55, "not a payload list");
        self.list_op(rep, |r| {
            let n = r.count()?;
            ensure!(n <= MAX_LIST, "{n} payloads");
            (0..n)
                .map(|_| {
                    let p = (self.string(r.u32()?)?, self.path(r.u32()?)?);
                    if self.minor >= 8 {
                        r.take(16)?;
                    }
                    Ok(p)
                })
                .collect()
        })
    }
    /// a variant selection map's entry
    fn selection(&self, rep: u64, set: &str) -> Result<Option<String>> {
        ensure!((rep >> 48) & 0xff == 45, "not a variant selection");
        let mut r = Rd::at(&self.bytes, rep & PAYLOAD)?;
        for _ in 0..r.count()? {
            let (k, v) = (self.string(r.u32()?)?, self.string(r.u32()?)?);
            if k == set {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }
    /// time samples: (time, value rep), by time
    fn samples(&self, rep: u64) -> Result<Vec<(f64, u64)>> {
        ensure!((rep >> 48) & 0xff == 46, "not time samples");
        let mut r = Rd::at(&self.bytes, rep & PAYLOAD)?;
        r.jump()?;
        let times_rep = r.u64()?;
        ensure!(matches!((times_rep >> 48) & 0xff, 48 | 9), "time samples' times");
        let Some(Value::Nums(times)) = self.value(times_rep)? else { bail!("time samples' times") };
        r.jump()?;
        let n = r.count()?;
        ensure!(n == times.len(), "{n} time samples for {} times", times.len());
        let mut s: Vec<(f64, u64)> = times.into_iter().zip(r.items(n, 8)?.map(|c| u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))).collect();
        s.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(s)
    }
}

fn mat(c: &[u8]) -> [f64; 16] {
    let mut m = [0.0; 16];
    for (x, b) in m.iter_mut().zip(c.chunks_exact(8)) {
        *x = num(b);
    }
    m
}

/// A prim's child path: no separator after a variant selection ("/a{v=x}b")
fn child(parent: &str, name: &str) -> String {
    if parent == "/" {
        format!("/{name}")
    } else if parent.ends_with('}') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// The PATHS table from its three encoded columns (crateFile.cpp `_BuildDecompressedPathsImpl`): per entry, its slot,
/// its element's token (negative: a property) and a jump (> 0: a child follows and a sibling is that far on; -1: only a
/// child; 0: only a sibling, next; -2: neither)
fn build_paths(slots: usize, tokens: &[String], idx: &[i32], elem: &[i32], jumps: &[i32]) -> Result<Vec<String>> {
    let mut paths = vec![String::new(); slots];
    if idx.is_empty() {
        return Ok(paths);
    }
    let (mut steps, mut bytes) = (0usize, 0usize);
    let mut pending: Vec<(usize, Option<String>)> = vec![(0, None)];
    while let Some((mut i, mut parent)) = pending.pop() {
        loop {
            // a valid table visits each entry once
            steps += 1;
            ensure!(steps <= idx.len(), "paths: a cycle");
            let slot = *idx.get(i).context("paths: an entry")? as u32 as usize;
            let path = match &parent {
                None => "/".to_string(),
                Some(p) => {
                    let e = *elem.get(i).context("paths: an element")?;
                    let tok = tokens.get(e.unsigned_abs() as usize).context("paths: a token")?;
                    if e < 0 {
                        format!("{p}.{tok}")
                    } else if tok.starts_with('{') {
                        format!("{p}{tok}")
                    } else {
                        child(p, tok)
                    }
                }
            };
            bytes += path.len();
            ensure!(bytes <= MAX_PATH_BYTES, "paths too long");
            *paths.get_mut(slot).context("paths: a slot")? = path.clone();
            let jump = *jumps.get(i).context("paths: a jump")?;
            let (has_child, has_sibling) = (jump > 0 || jump == -1, jump >= 0);
            if has_child {
                if has_sibling {
                    pending.push((i + jump as usize, parent.clone()));
                }
                parent = Some(path);
            }
            if !has_child && !has_sibling {
                break;
            }
            i += 1;
        }
    }
    Ok(paths)
}

/// "/a{v=x}b/c.d" -> "/a/b/c.d"
fn strip_variants(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    let (mut depth, mut after) = (0usize, false);
    for c in p.chars() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                after = depth == 0;
            }
            _ if depth > 0 => {}
            c => {
                if after && c != '.' && c != '/' {
                    out.push('/');
                }
                after = false;
                out.push(c);
            }
        }
    }
    out
}

/// One opinion about a prim: a layer and the spec path in it, and how that layer's namespace maps to the stage's (the
/// prefix `from`, variant selections dropped, is the stage's `to`)
#[derive(Clone)]
struct Site {
    layer: usize,
    path: String,
    from: String,
    to: String,
}

impl Site {
    fn map(&self, p: &str) -> String {
        let p = strip_variants(p);
        match p.strip_prefix(self.from.trim_end_matches('/')) {
            Some(rest) if self.from == "/" || rest.is_empty() || rest.starts_with(['/', '.']) => {
                let to = self.to.trim_end_matches('/');
                if to.is_empty() && rest.is_empty() {
                    "/".into()
                } else {
                    format!("{to}{rest}")
                }
            }
            _ => p,
        }
    }
}

struct PrimData {
    /// strongest first
    sites: Vec<Site>,
    children: Vec<usize>,
}

/// The composed prims, in depth-first order (prims[0] is the pseudo-root)
pub struct Stage {
    layers: Vec<(String, Layer)>,
    files: HashSet<String>,
    prims: Vec<PrimData>,
    index: HashMap<String, usize>,
}

impl Stage {
    pub fn open(pkg: &mut Package) -> Result<Stage> {
        let names = pkg.names();
        let root = names.first().context("an empty package")?.clone();
        let mut st = Stage { layers: vec![], files: names.into_iter().collect(), prims: vec![], index: HashMap::new() };
        let l = st.layer(pkg, &root)?;
        ensure!(st.layers[l].1.rep("/", "subLayers").is_none(), "sublayers are not supported");
        let top = vec![Site { layer: l, path: "/".into(), from: "/".into(), to: "/".into() }];
        let mut stack: Vec<(Option<usize>, String, Vec<Site>, usize)> = vec![(None, "/".to_string(), top, 0)];
        while let Some((parent, path, sites, depth)) = stack.pop() {
            ensure!(depth <= MAX_DEPTH && st.prims.len() < MAX_PRIMS, "too many prims");
            let me = st.prims.len();
            if let Some(p) = parent {
                st.prims[p].children.push(me);
            }
            // the children's names, the weakest opinion first, each name where it first appears
            let mut names = vec![];
            let mut seen = HashSet::new();
            for s in sites.iter().rev() {
                let layer = &st.layers[s.layer].1;
                if let Some(Ok(Some(Value::Texts(n)))) = layer.rep(&s.path, "primChildren").map(|r| layer.value(r)) {
                    names.extend(n.into_iter().filter(|n| seen.insert(n.clone())));
                }
            }
            let mut kids = vec![];
            for name in names {
                let p = child(&path, &name);
                let s = st.sites(pkg, &sites, &name, &p)?;
                if !s.is_empty() {
                    kids.push((Some(me), p, s, depth + 1));
                }
            }
            st.index.insert(path, me);
            st.prims.push(PrimData { sites, children: vec![] });
            stack.extend(kids.into_iter().rev());
        }
        Ok(st)
    }

    /// A package file as a layer, read once
    fn layer(&mut self, pkg: &mut Package, name: &str) -> Result<usize> {
        if let Some(i) = self.layers.iter().position(|(n, _)| n == name) {
            return Ok(i);
        }
        ensure!(self.layers.len() < MAX_LAYERS, "too many layers");
        let bytes = pkg.read(name).with_context(|| format!("{name}: not in the package"))?;
        self.layers.push((name.to_string(), Layer::read(name, bytes)?));
        Ok(self.layers.len() - 1)
    }

    /// The opinions about the child `name` (at `path` on the stage) of a prim with `parent` opinions: each parent opinion's
    /// child spec, then the arcs those name, strongest first: a variant selection right after the opinion that names
    /// its set, payloads last
    fn sites(&mut self, pkg: &mut Package, parent: &[Site], name: &str, path: &str) -> Result<Vec<Site>> {
        let mut sites: Vec<Site> = parent
            .iter()
            .map(|s| Site { path: child(&s.path, name), ..s.clone() })
            .filter(|s| self.layers[s.layer].1.has(&s.path))
            .collect();
        let mut payloads = vec![];
        let mut i = 0;
        while i < sites.len() {
            ensure!(sites.len() + payloads.len() <= MAX_SITES, "{path}: too many composition arcs");
            let s = sites[i].clone();
            let layer = &self.layers[s.layer].1;
            for arc in ["references", "inheritPaths", "specializes"] {
                ensure!(layer.rep(&s.path, arc).is_none(), "{path}: {arc} are not supported");
            }
            let mut at = i + 1;
            if let Some(rep) = layer.rep(&s.path, "variantSetNames") {
                let mut sets = vec![];
                layer.strings_op(rep)?.apply(&mut sets);
                for set in sets {
                    let Some(sel) = self.selection(&sites, &set)? else { continue };
                    let v = Site { path: format!("{}{{{set}={sel}}}", s.path), ..s.clone() };
                    if self.layers[s.layer].1.has(&v.path) {
                        sites.insert(at, v);
                        at += 1;
                    }
                }
            }
            let mut items = vec![];
            if let Some(rep) = self.layers[s.layer].1.rep(&s.path, "payload") {
                self.layers[s.layer].1.payloads_op(rep)?.apply(&mut items);
            }
            for (asset, prim) in items {
                let l = if asset.is_empty() { s.layer } else { self.layer(pkg, &resolve(&self.layers[s.layer].1.dir, &asset))? };
                let target = if prim.is_empty() {
                    match self.layers[l].1.rep("/", "defaultPrim").map(|r| self.layers[l].1.value(r)) {
                        Some(Ok(Some(Value::Text(t)))) => child("/", &t),
                        _ => bail!("{path}: a payload with no prim"),
                    }
                } else {
                    prim
                };
                if self.layers[l].1.has(&target) {
                    payloads.push(Site { layer: l, path: target.clone(), from: target, to: path.to_string() });
                }
            }
            i += 1;
            // payloads are the weakest; their own arcs are read after them
            if i == sites.len() {
                sites.append(&mut payloads);
            }
        }
        Ok(sites)
    }

    /// The strongest selection of a variant set among `sites`
    fn selection(&self, sites: &[Site], set: &str) -> Result<Option<String>> {
        for s in sites {
            let layer = &self.layers[s.layer].1;
            if let Some(rep) = layer.rep(&s.path, "variantSelection") {
                if let Some(v) = layer.selection(rep, set)?.filter(|v| !v.is_empty()) {
                    return Ok(Some(v));
                }
            }
        }
        Ok(None)
    }

    /// Every prim, depth first, children in order
    pub fn prims(&self) -> impl Iterator<Item = Prim<'_>> {
        (1..self.prims.len()).map(|i| Prim { st: self, i })
    }
    pub fn prim(&self, path: &str) -> Option<Prim<'_>> {
        self.index.get(path).filter(|&&i| i > 0).map(|&i| Prim { st: self, i })
    }
}

/// An asset path against its layer's folder in the package
fn resolve(dir: &str, asset: &str) -> String {
    let mut parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in asset.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// "/a/b.c:d" -> ("/a/b", "c:d")
pub fn split_property(p: &str) -> Option<(&str, &str)> {
    let dot = p.rfind('/').unwrap_or(0) + p[p.rfind('/').unwrap_or(0)..].find('.')?;
    Some((&p[..dot], &p[dot + 1..]))
}

#[derive(Clone, Copy)]
pub struct Prim<'a> {
    st: &'a Stage,
    i: usize,
}

impl<'a> Prim<'a> {
    fn data(&self) -> &'a PrimData {
        &self.st.prims[self.i]
    }
    pub fn children(&self) -> impl Iterator<Item = Prim<'a>> {
        let st = self.st;
        self.data().children.iter().map(move |&i| Prim { st, i })
    }
    /// The strongest opinion of a field of the prim (`prop` None) or one of its properties, with its layer
    fn field(&self, prop: Option<&str>, key: &str) -> Option<(usize, u64)> {
        self.data().sites.iter().find_map(|s| {
            let p = match prop {
                Some(n) => format!("{}.{n}", s.path),
                None => s.path.clone(),
            };
            self.st.layers[s.layer].1.rep(&p, key).map(|r| (s.layer, r))
        })
    }
    fn value(&self, (l, rep): (usize, u64)) -> Option<Value> {
        let layer = &self.st.layers[l].1;
        match layer.value(rep).ok()?? {
            Value::Asset(a, _) => {
                let r = resolve(&layer.dir, &a);
                let found = self.st.files.contains(&r).then_some(r);
                Some(Value::Asset(a, found))
            }
            v => Some(v),
        }
    }
    pub fn type_name(&self) -> String {
        match self.field(None, "typeName").and_then(|f| self.value(f)) {
            Some(Value::Text(t)) => t,
            _ => String::new(),
        }
    }
    /// An attribute's default value
    pub fn get(&self, attr: &str) -> Option<Value> {
        self.field(Some(attr), "default").and_then(|f| self.value(f))
    }
    /// An attribute's value at time `t`: from the strongest opinion with time samples (the sample at or before `t`) or
    /// a default
    pub fn get_at(&self, attr: &str, t: f64) -> Option<Value> {
        for s in &self.data().sites {
            let layer = &self.st.layers[s.layer].1;
            let p = format!("{}.{attr}", s.path);
            if let Some(rep) = layer.rep(&p, "timeSamples") {
                let samples = layer.samples(rep).ok()?;
                let (_, r) = samples.iter().rev().find(|(time, _)| *time <= t).or(samples.first())?;
                return self.value((s.layer, *r));
            }
            if let Some(rep) = layer.rep(&p, "default") {
                return self.value((s.layer, rep));
            }
        }
        None
    }
    /// A property's metadata field (interpolation, elementSize, ...)
    pub fn meta(&self, prop: &str, key: &str) -> Option<Value> {
        self.field(Some(prop), key).and_then(|f| self.value(f))
    }
    /// A property's composed path list (`targetPaths` of a relationship, `connectionPaths` of an attribute), in the
    /// stage's namespace
    fn path_list(&self, prop: &str, key: &str) -> Vec<String> {
        let mut out = vec![];
        for s in self.data().sites.iter().rev() {
            let layer = &self.st.layers[s.layer].1;
            if let Some(Ok(op)) = layer.rep(&format!("{}.{prop}", s.path), key).map(|r| layer.paths_op(r)) {
                let ListOp { explicit, items } = op;
                ListOp { explicit, items: items.map(|v| v.iter().map(|p| s.map(p)).collect()) }.apply(&mut out);
            }
        }
        out
    }
    pub fn targets(&self, rel: &str) -> Vec<String> {
        self.path_list(rel, "targetPaths")
    }
    pub fn connections(&self, attr: &str) -> Vec<String> {
        self.path_list(attr, "connectionPaths")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_decoding() {
        // a common delta of 1, then codes: common, i8 (-3), i16 (300), common
        let mut raw = 1i32.to_le_bytes().to_vec();
        raw.push(0b00_10_01_00);
        raw.push(-3i8 as u8);
        raw.extend_from_slice(&300i16.to_le_bytes());
        // one chunk (0), then an LZ4 block of only literals: a token of 8 literals, then them
        let mut block = vec![0u8, 0x80];
        block.extend(&raw);
        let mut file = (block.len() as u64).to_le_bytes().to_vec();
        file.extend(block);
        assert_eq!(Rd { b: &file, at: 0 }.ints(4).unwrap(), [1, -2, 298, 299]);
        // a count the block doesn't hold, a truncated file: errors, not panics
        assert!(Rd { b: &file, at: 0 }.ints(64).is_err());
        assert!(Rd { b: &file[..file.len() - 1], at: 0 }.ints(4).is_err());
    }

    #[test]
    fn paths_and_namespaces() {
        let tokens: Vec<String> = ["", "root", "{color=Light}", "a", "x"].map(String::from).to_vec();
        // / -> /root -> /root{color=Light} -> /root{color=Light}a -> .x ; /root's sibling chain ends
        let p = build_paths(5, &tokens, &[0, 1, 2, 3, 4], &[0, 1, 2, 3, -4], &[-1, -1, -1, -1, -2]).unwrap();
        assert_eq!(p, ["/", "/root", "/root{color=Light}", "/root{color=Light}a", "/root{color=Light}a.x"]);
        // a jump back to an entry already read: refused
        assert!(build_paths(2, &tokens, &[0, 1], &[0, 1], &[1, 0]).is_err());
        assert_eq!(strip_variants("/root{color=Light}a/b.c"), "/root/a/b.c");
        assert_eq!(split_property("/a/b.outputs:rgb"), Some(("/a/b", "outputs:rgb")));
        assert_eq!(resolve("dir", "./tex/../img/a.png"), "dir/img/a.png");
        let s = Site { layer: 0, path: String::new(), from: "/root".into(), to: "/stage".into() };
        assert_eq!(s.map("/root/a.b"), "/stage/a.b");
        assert_eq!(s.map("/other"), "/other");
    }

    /// Xcode's model (when this machine has it) with bits flipped or cut short: errors at worst, never a panic or a
    /// runaway allocation, since the file is untrusted input
    #[test]
    fn damaged_model_is_an_error_not_a_panic() {
        let Ok(mut pkg) = Package::open(&super::super::dir().join(super::super::DUO)) else {
            eprintln!("no model: skipped");
            return;
        };
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        let (mut read, mut failed) = (0, 0);
        for name in pkg.names().into_iter().filter(|n| n.ends_with(".usdc")) {
            let good = pkg.read(&name).unwrap();
            // the tables are at the end of the file, the values before them
            let tables = good.len().saturating_sub(32 << 10);
            for k in 0..10 {
                let mut b = good.clone();
                if k % 10 == 0 {
                    b.truncate(tables + next() % (b.len() - tables));
                } else {
                    for _ in 0..1 + k % 3 {
                        let i = if k % 2 == 0 { tables + next() % (b.len() - tables) } else { next() % b.len() };
                        b[i] ^= 1 << (next() % 8);
                    }
                }
                let Ok(l) = Layer::read(&name, b) else {
                    failed += 1;
                    continue;
                };
                read += 1;
                for &start in l.specs.values() {
                    for &f in l.sets.iter().skip(start).take_while(|&&f| f != u32::MAX) {
                        if let Some(&(_, rep)) = l.fields.get(f as usize) {
                            let _ = (l.value(rep), l.samples(rep), l.paths_op(rep), l.strings_op(rep), l.payloads_op(rep), l.selection(rep, "color"));
                        }
                    }
                }
            }
        }
        eprintln!("{read} damaged layers read, {failed} refused");
        assert!(read + failed == 20);
    }

    #[test]
    fn halves() {
        assert_eq!(half(0x3c00), 1.0);
        assert_eq!(half(0xc000), -2.0);
        assert_eq!(half(0x0001), 2f64.powi(-24));
        assert!(half(0x7c00).is_infinite());
    }
}
