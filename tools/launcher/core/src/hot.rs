//! The training hot set: block descriptors recorded by training boots (`<uuid>-<build>.<exe>.bin` files, any build),
//! ranked by the number of programs that ran each block (see `rank`). The ranks are cached in `<aot>/hot.bin`, rebuilt
//! when the training files or resident.txt's programs change. Speed 31: also `<uuid>-<build>.<exe>.live` (descriptors
//! only here: what a program on the image ran in its last sessions, image blocks and its own translations alike;
//! libarm64jit, on unless X86SIM_A64_AOT_LIVE=0).
use anyhow::Result;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub struct Hot {
    /// (descriptor, rank) sorted by descriptor; rank: see `rank` (higher = more worth a place in the shared image)
    pub blocks: Vec<(u64, u32)>,
    pub files: usize,
    /// blocks.len() at load (plan() frees `blocks` / `live` once the chunks hold their parts)
    pub total: usize,
    /// Speed 31: descriptors from `.live` files (sorted): blocks programs on the image ran lately (see `rank`).
    pub live: Vec<u64>,
}

/// RAM 2 (JIT): a block's rank packs, from high to low bits: the number of distinct executables that ran it (bits
/// 24-31: a .bin and a .live of the same program count once, so repeated boots no longer inflate it), a flag for
/// blocks in some program's .live (bit 23: it ran them on the image lately; RAM 2 made a .live hold the image blocks a
/// program ran as well as its own translations) and sampled execution hits (bits 0-22,
/// X86SIM_A64_COUNT). Sharing decides first: a block in the image is one clean page-cache copy for every process
/// that runs it, a block left out is translated (time) and kept (private code + JIT metadata) by each of them.
/// Before, the flag was worth more than any sharing (LIVE_RANK = 1 << 20 added per block) and a full build that did
/// not fit left out whole libraries by summed rank per byte: the 2026-11-03 image had Foundation, libobjc,
/// libdispatch, CFNetwork and libsqlite3 out (every daemon translated them live) and UIKitCore, WebCore, VectorKit in.
pub const LIVE_RANK: u32 = 1 << 23;
const SAMPLE_MAX: u32 = LIVE_RANK - 1;
pub const fn rank(exes: u32, live: bool, samples: u32) -> u32 {
    (if exes > 255 { 255 } else { exes }) << 24 | if live { LIVE_RANK } else { 0 } | if samples > SAMPLE_MAX { SAMPLE_MAX } else { samples }
}
pub const fn is_live(r: u32) -> bool {
    r & LIVE_RANK != 0
}
pub const fn exes(r: u32) -> u32 {
    r >> 24
}

const PC_MASK: u64 = (1 << 56) - 1;

/// The files `<uuid>*<ext>` of `dirs`, in directory order
fn files<'a>(dirs: &'a [PathBuf], uuid: &'a str, ext: &'a str) -> impl Iterator<Item = std::fs::DirEntry> + 'a {
    dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().filter(move |e| {
        let n = e.file_name();
        let n = n.to_string_lossy();
        n.starts_with(uuid) && n.ends_with(ext)
    })
}

fn training_files(dirs: &[PathBuf], uuid: &str, until: Option<u64>) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let mut v: Vec<PathBuf> = files(dirs, uuid, ".bin").filter(|e| !until.is_some_and(|u| e.metadata().is_ok_and(|m| m.mtime() as u64 > u))).map(|e| e.path()).collect();
    v.sort();
    v
}

pub fn read_descs(p: &Path) -> Option<Vec<u64>> {
    let mut f = std::fs::File::open(p).ok()?;
    let mut h = [0u8; 160];
    f.read_exact(&mut h).ok()?;
    let start = match &h[..8] {
        b"A64JC06\0" => 160,
        b"A64JC05\0" => 152,
        b"A64CK01\0" => 168, // chunk: u64 code_off after the header
        _ => return None,
    };
    let n = u64::from_le_bytes(h[40..48].try_into().unwrap()) as usize;
    if n > 1 << 26 {
        return None;
    }
    f.seek(SeekFrom::Start(start)).ok()?;
    if f.metadata().ok()?.len() < start + n as u64 * 24 {
        return None;
    }
    let mut descs = Vec::with_capacity(n);
    let mut buf = vec![0; n.min(4096) * 24];
    while descs.len() < n {
        let size = buf.len().min((n - descs.len()) * 24);
        f.read_exact(&mut buf[..size]).ok()?;
        descs.extend(buf[..size].chunks_exact(24).map(|r| u64::from_le_bytes(r[..8].try_into().unwrap())));
    }
    Some(descs)
}

fn signature(texts: &[(String, u64, u64)], files: &[PathBuf], resident: &std::collections::HashSet<String>) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut h = crate::key::Fnv64::new();
    // a shipped file's blocks are placed by these files: a rebuilt cache (iOS 26.x) or a new placement maps them again
    for (name, start, end) in texts {
        h.str(name);
        h.u64(*start);
        h.u64(*end);
    }
    for f in files {
        h.str(&f.to_string_lossy());
        if let Ok(m) = std::fs::metadata(f) {
            h.u64(m.len());
            h.u64(m.mtime() as u64);
            h.u64(m.mtime_nsec() as u64);
            h.u64(m.ino());
        }
    }
    // Boot maintenance can rewrite resident.txt without changing a single
    // program. Only the set that contributes to the rank matters.
    let mut names: Vec<_> = resident.iter().collect();
    names.sort_unstable();
    h.u64(RESIDENT_WEIGHT.into());
    for name in names {
        h.str(name);
    }
    h.finish()
}

/// Speed 33: sampled execution counts (libarm64jit X86SIM_A64_COUNT=1: `<uuid>-<build>.<exe>.cnt`, "A64CNT1\0",
/// u64 n, n x {u64 pc, u32 hits, u32 0}), summed by guest PC over every file.
fn sample_counts(dirs: &[PathBuf], uuid: &str) -> HashMap<u64, u64> {
    let mut m: HashMap<u64, u64> = HashMap::new();
    for e in files(dirs, uuid, ".cnt") {
        let Ok(b) = std::fs::read(e.path()) else { continue };
        if b.len() < 16 || &b[..8] != b"A64CNT1\0" {
            continue;
        }
        for r in b[16..].as_chunks::<16>().0 {
            let pc = u64::from_le_bytes(r[..8].try_into().unwrap());
            *m.entry(pc).or_default() += u32::from_le_bytes(r[8..12].try_into().unwrap()) as u64;
        }
    }
    m
}

/// Weight of one sampled hit (in rank's sample bits).
pub const SAMPLE_W: u32 = 1 << 10;

/// `<uuid>-<build>.<exe>.<ext>` -> exe (the key part has no dot)
fn exe_of(name: &str) -> Option<&str> {
    let i = name.find('.')?;
    let j = name.rfind('.')?;
    (j > i).then(|| &name[i + 1..j])
}

/// RAM 14: a program that runs at idle on every boot (aot/resident.txt, written by the boot's upkeep) counts as this many
/// programs. Its private live translations cost RAM all the time (code + block metadata in every boot: SpringBoard ~40 MB),
/// where a block a few test apps ran costs only while they run; with one vote each, an iPad's SpringBoard-only code lost
/// the slab to blocks three sdkcov apps shared.
pub const RESIDENT_WEIGHT: u32 = 4;

/// The programs listed in `<aot>/resident.txt` (one executable name per line).
pub fn resident(aot: &Path) -> std::collections::HashSet<String> {
    std::fs::read_to_string(aot.join("resident.txt")).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

#[derive(Default)]
struct Count {
    programs: u32,
    live: bool,
}

/// Descriptor -> number of executables that ran it, over .bin / .live files (each executable counted once; a resident
/// one RESIDENT_WEIGHT times), and whether one of them has it in a .live.
fn merge_counts(files: &[PathBuf], resident: &std::collections::HashSet<String>) -> HashMap<u64, Count> {
    // one program's profiles at a time (its files read, its blocks deduplicated and counted, then dropped): holding
    // every program's descriptors at once before counting took ~1 GB more at the boot-time `status` check
    let mut per_exe: HashMap<String, Vec<&PathBuf>> = HashMap::new();
    for f in files {
        let n = f.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        per_exe.entry(exe_of(&n).unwrap_or("?").to_string()).or_default().push(f);
    }
    let mut m: HashMap<u64, Count> = HashMap::new();
    for (exe, fs) in per_exe {
        let w = if resident.contains(&exe) { RESIDENT_WEIGHT } else { 1 };
        let (mut live, mut bins) = (Vec::new(), Vec::new());
        for f in fs {
            let Some(d) = read_descs(f) else { continue };
            let v = if f.extension().is_some_and(|e| e == "live") { &mut live } else { &mut bins };
            if v.is_empty() {
                *v = d;
            } else {
                v.extend(d);
            }
        }
        for v in [&mut live, &mut bins] {
            if !v.is_sorted() {
                v.sort_unstable();
            }
            v.dedup();
        }
        // Keep .live membership during this pass. A block in both files of
        // one executable gets its vote only once, with the live flag set.
        for &d in &live {
            let entry = m.entry(d).or_default();
            entry.programs += w;
            entry.live = true;
        }
        let mut it = live.into_iter().peekable();
        for d in bins {
            while it.peek().is_some_and(|&x| x < d) {
                it.next();
            }
            if it.peek() != Some(&d) {
                m.entry(d).or_default().programs += w;
            }
        }
    }
    m
}

// Shipped training (cli/libexec/arm64/training-<build>.x86t): the blocks programs ran on the machines that made the
// release, so a new install's first image already holds what apps run instead of learning it one launch at a time
// (Settings, with its own profile held out of this machine's 68: 72% of what it ran was in the image; with the
// shipped profiles, 97%). Addresses only: no code or content.
// Format 1 (read only): "X86TRN01", the dyld cache UUID (32 hex chars), u64 count, then per block: varint descriptor
// delta, varint number of programs that ran it. Good only for that cache: Apple's (iOS 27), the same on every machine.
const TRN_MAGIC: &[u8; 8] = b"X86TRN01";
// Format 2: iOS 26.x caches are built on each machine, and their UUID differs per install and Darling build (it hashes
// recorded inodes and the libsystem placeholders made from Darling's exports), while each dylib's code keeps its offset
// from the image's start (Cache::texts), as does a placed Mach-O's from its slot. So blocks are kept per file
// (aot::shipped_texts): "X86TRN02", varint file count, then per file: varint name length, its name (a cache image's
// install path, a placement key; "": blocks at fixed addresses, such as libarm64jit's libsystem stubs), varint block
// count, then per block: varint delta of the descriptor less the file's start, varint number of programs.
const TRN2_MAGIC: &[u8; 8] = b"X86TRN02";

/// The file of `texts` (aot::shipped_texts) that holds `pc`
fn image_of(texts: &[(String, u64, u64)], pc: u64) -> Option<&(String, u64, u64)> {
    texts[..texts.partition_point(|t| t.1 <= pc)].last().filter(|t| pc < t.2)
}

fn varint(out: &mut Vec<u8>, mut x: u64) {
    loop {
        let b = (x & 0x7f) as u8;
        x >>= 7;
        if x == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

/// Writes the shipped training file from the profiles (.bin, .live) in `dirs`; returns the number of blocks.
/// Only .live files: each is what one program ran in its last sessions. Old .bin files include whole-slab dumps (every
/// image block a process had registered), which made the set 6.7M blocks: past the budget, whole libraries went lazy
/// (Settings 94% covered against 97% from .live alone).
/// `merge`: earlier training files folded in (a block keeps the higher of the two program counts), so blocks
/// programs ran on other machines or in older sessions stay in. `texts`: the files that place blocks (aot::shipped_texts);
/// a block in the placement window but in no placed file (its row since gone) is left out.
pub fn write_shipped(dirs: &[PathBuf], uuid: &str, texts: &[(String, u64, u64)], out: &Path, merge: &[PathBuf]) -> Result<usize> {
    // each program's newest .live in each dir: a cache dir keeps one per translator build it ran under, and the old
    // ones describe sessions long gone (all 22 builds of the dev cache: 6.3M blocks, against 3.6M for the current
    // ones). Several dirs (machines, installs) each add their newest: merge_counts unions a program's blocks, counted once.
    let mtime = |f: &PathBuf| std::fs::metadata(f).and_then(|m| m.modified()).ok();
    let mut files: Vec<PathBuf> = vec![];
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        // Platforms 1: a dir with no .live at all (a runtime that has no AOT image yet, so no process ran on one: tvOS /
        // watchOS's first training) gives each program's newest training .bin instead (a dir that has .live files
        // keeps leaving its .bins out: they describe sessions under older translator builds)
        let (mut newest, mut newest_bin): (HashMap<String, PathBuf>, HashMap<String, PathBuf>) = Default::default();
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let m = if n.ends_with(".live") {
                &mut newest
            } else if n.ends_with(".bin") {
                &mut newest_bin
            } else {
                continue;
            };
            if n.starts_with(uuid) {
                let (f, exe) = (e.path(), exe_of(&n).unwrap_or("?").to_string());
                if m.get(&exe).is_none_or(|g| mtime(&f) > mtime(g)) {
                    m.insert(exe, f);
                }
            }
        }
        if newest.is_empty() {
            newest = newest_bin;
        }
        files.extend(newest.into_values());
    }
    let mut m = merge_counts(&files, &Default::default());
    for f in merge {
        let old = read_shipped(f, uuid, texts);
        anyhow::ensure!(!old.is_empty(), "{}: no training for dyld cache {uuid}", f.display());
        for (d, c) in old {
            let e = m.entry(d).or_default();
            e.programs = e.programs.max(c);
        }
    }
    let mut images: std::collections::BTreeMap<&str, Vec<(u64, u32)>> = Default::default();
    for (d, c) in m {
        let (path, start) = match image_of(texts, d & PC_MASK) {
            Some(t) => (t.0.as_str(), t.1),
            None if (crate::placement::LO..crate::placement::HI).contains(&(d & PC_MASK)) => continue,
            None => ("", 0),
        };
        images.entry(path).or_default().push((d - start, c.programs));
    }
    let n = images.values().map(Vec::len).sum();
    let mut b = Vec::with_capacity(16 + n * 3);
    b.extend_from_slice(TRN2_MAGIC);
    varint(&mut b, images.len() as u64);
    for (path, mut v) in images {
        v.sort_unstable();
        varint(&mut b, path.len() as u64);
        b.extend_from_slice(path.as_bytes());
        varint(&mut b, v.len() as u64);
        let mut prev = 0u64;
        for (d, c) in v {
            varint(&mut b, d - prev);
            varint(&mut b, c as u64);
            prev = d;
        }
    }
    std::fs::write(out, b)?;
    Ok(n)
}

/// The shipped training file's blocks at this cache's addresses (empty when missing or, format 1, for another cache).
pub fn read_shipped(p: &Path, uuid: &str, texts: &[(String, u64, u64)]) -> Vec<(u64, u32)> {
    let Some((n, records)) = shipped_records(p, uuid, texts) else { return vec![] };
    let mut blocks = Vec::with_capacity(n);
    blocks.extend(records);
    blocks
}

fn read_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut x = 0u64;
    for sh in (0..64).step_by(7) {
        let c = *b.get(*i)?;
        *i += 1;
        x |= ((c & 0x7f) as u64) << sh;
        if c & 0x80 == 0 {
            return Some(x);
        }
    }
    None
}

type Records = Box<dyn Iterator<Item = (u64, u32)>>;

/// Shipped descriptors in increasing order. Format 1's are decoded on demand so the planner needs neither another full
/// vector nor a hash entry for every block in the release; format 2's are placed by this install's files (`texts`,
/// aot::shipped_texts: a file it lacks, or an offset past the file's end, drops the block) and sorted.
fn shipped_records(p: &Path, uuid: &str, texts: &[(String, u64, u64)]) -> Option<(usize, Records)> {
    let b = std::fs::read(p).ok()?;
    if b.get(..8)? == TRN2_MAGIC {
        let at: HashMap<&str, (u64, u64)> = texts.iter().map(|t| (t.0.as_str(), (t.1, t.2 - t.1))).collect();
        let (mut i, mut v) = (8usize, vec![]);
        for _ in 0..read_varint(&b, &mut i)? {
            let len = read_varint(&b, &mut i)? as usize;
            let path = std::str::from_utf8(b.get(i..i.checked_add(len)?)?).ok()?;
            i += len;
            let image = if path.is_empty() { Some((0, u64::MAX)) } else { at.get(path).copied() };
            let mut d = 0u64;
            for _ in 0..read_varint(&b, &mut i)? {
                d = d.checked_add(read_varint(&b, &mut i)?)?;
                let c = read_varint(&b, &mut i)? as u32;
                if let Some((start, _)) = image.filter(|&(_, size)| d & PC_MASK < size) {
                    v.push((d + start, c));
                }
            }
        }
        v.sort_unstable();
        return Some((v.len(), Box::new(v.into_iter())));
    }
    if b.len() < 48 || &b[..8] != TRN_MAGIC || &b[8..40] != uuid.as_bytes() {
        return None;
    }
    let n = (u64::from_le_bytes(b[40..48].try_into().unwrap()) as usize).min((b.len() - 48) / 2);
    let (mut i, mut prev) = (48usize, 0u64);
    let records = (0..n).map_while(move |_| {
        let dd = read_varint(&b, &mut i)?;
        let c = read_varint(&b, &mut i)?;
        prev = prev.checked_add(dd)?;
        Some((prev, c as u32))
    });
    Some((n, Box::new(records)))
}

fn ranked_blocks(local: HashMap<u64, Count>, shipped: Option<&Path>, uuid: &str, texts: &[(String, u64, u64)]) -> Vec<(u64, u32)> {
    let mut blocks: Vec<_> = local.into_iter().map(|(d, c)| (d, rank(c.programs, c.live, 0))).collect();
    blocks.sort_unstable_by_key(|b| b.0);
    let Some((n, records)) = shipped.and_then(|p| shipped_records(p, uuid, texts)) else { return blocks };
    let mut result = Vec::with_capacity(n + blocks.len());
    let mut local = blocks.into_iter().peekable();
    let mut shipped = records.peekable();
    while let Some((d, mut count)) = shipped.next() {
        while let Some((_, c)) = shipped.next_if(|&(key, _)| key == d) {
            count = count.saturating_add(c);
        }
        while let Some(b) = local.next_if(|&(key, _)| key < d) {
            result.push(b);
        }
        let r = local.next_if(|&(key, _)| key == d).map_or(0, |(_, r)| r);
        result.push((d, rank(exes(r).saturating_add(count), is_live(r), 0)));
    }
    result.extend(local);
    result
}

/// Another boot can read this cache at any point. Publish a complete file
/// and keep only a bounded output buffer in memory while building it.
fn cache_ranks(file: &Path, sig: u64, blocks: &[(u64, u32)]) -> Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension(format!("tmp.{}.{}", std::process::id(), crate::simctl::rand_hex(8)));
    let f = std::fs::File::create_new(&tmp)?;
    let result = (|| -> std::io::Result<()> {
        let mut out = std::io::BufWriter::with_capacity(1 << 20, f);
        out.write_all(&sig.to_le_bytes())?;
        out.write_all(&(blocks.len() as u64).to_le_bytes())?;
        for (d, r) in blocks {
            out.write_all(&d.to_le_bytes())?;
            out.write_all(&r.to_le_bytes())?;
        }
        out.flush()?;
        std::fs::rename(&tmp, file)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(result?)
}

/// `shipped`: the release's training file (see read_shipped), counted like the local profiles; `texts`: the files that
/// place its blocks (aot::shipped_texts).
pub fn load(dirs: &[PathBuf], uuid: &str, texts: &[(String, u64, u64)], cache_file: &Path, until: Option<u64>, shipped: Option<&Path>) -> Result<Hot> {
    let bins = training_files(dirs, uuid, until);
    let mut lives: Vec<PathBuf> = files(dirs, uuid, ".live").map(|e| e.path()).collect();
    lives.sort();
    let mut all = bins.clone();
    all.extend(lives);
    let mut sig_files = all.clone();
    sig_files.extend(shipped.map(Path::to_path_buf));
    let res = cache_file.parent().map(resident).unwrap_or_default();
    // R2J2 caches the rank before sampled hits, including the live bit.
    // An older hot.bin has plain counts here and must be rebuilt once.
    let sig = signature(texts, &sig_files, &res) ^ 0x5232_4a32_0000_0001;
    // RAM 14: streamed (the whole 160 MB file and the vector built from it were both resident at once)
    let cached = (|| -> Option<Vec<(u64, u32)>> {
        let mut f = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(cache_file).ok()?);
        let mut h = [0u8; 16];
        f.read_exact(&mut h).ok()?;
        if u64::from_le_bytes(h[..8].try_into().unwrap()) != sig {
            return None;
        }
        let n = u64::from_le_bytes(h[8..16].try_into().unwrap()) as usize;
        if f.get_ref().metadata().ok()?.len() != (n as u64).checked_mul(12)?.checked_add(16)? {
            return None;
        }
        let mut v = Vec::with_capacity(n);
        let mut r = [0u8; 12];
        for _ in 0..n {
            f.read_exact(&mut r).ok()?;
            v.push((u64::from_le_bytes(r[..8].try_into().unwrap()), u32::from_le_bytes(r[8..].try_into().unwrap())));
        }
        Some(v)
    })();
    let mut blocks = match cached {
        Some(b) => b,
        None => {
            // descriptors per executable (its .bin files and its .live), then one count per executable
            let blocks = ranked_blocks(merge_counts(&all, &res), shipped, uuid, texts);
            cache_ranks(cache_file, sig, &blocks)?;
            blocks
        }
    };
    // Samples can change independently of the descriptor profiles.
    let cnt = sample_counts(dirs, uuid);
    if !cnt.is_empty() {
        for (d, r) in &mut blocks {
            if let Some(&h) = cnt.get(&(*d & PC_MASK)) {
                *r |= h.min((SAMPLE_MAX / SAMPLE_W) as u64) as u32 * SAMPLE_W;
            }
        }
    }
    let live = blocks.iter().filter_map(|&(d, r)| is_live(r).then_some(d)).collect();
    Ok(Hot { total: blocks.len(), blocks, files: bins.len(), live })
}

impl Hot {
    /// Hot descriptors whose PC is in the ranges, hottest first (then by PC).
    pub fn in_ranges(&self, ranges: &[(u64, u64)]) -> Vec<(u64, u32)> {
        // descriptors sort by PC first only when the FPCR bits are zero (the usual case); scan with the PC mask
        let mut v = Vec::new();
        for &(lo, hi) in ranges {
            let i = self.blocks.partition_point(|&(d, _)| d < lo);
            for &(d, c) in &self.blocks[i..] {
                if d >= hi {
                    break;
                }
                v.push((d, c));
            }
        }
        // blocks with FPCR bits set (rare): match by PC
        for &(d, c) in self.blocks.iter().rev() {
            if d <= PC_MASK {
                break;
            }
            let pc = d & PC_MASK;
            if ranges.iter().any(|&(lo, hi)| pc >= lo && pc < hi) {
                v.push((d, c));
            }
        }
        v.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn profile(path: &Path, values: &[u64]) {
        let mut data = vec![0; 160 + 24 * values.len()];
        data[..8].copy_from_slice(b"A64JC06\0");
        data[40..48].copy_from_slice(&(values.len() as u64).to_le_bytes());
        for (slot, d) in data[160..].chunks_exact_mut(24).zip(values) {
            slot[..8].copy_from_slice(&d.to_le_bytes());
        }
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn ranks_survive_cache_hits_and_shared_bin_and_live_profiles() {
        let dir = std::env::temp_dir().join(format!("x86sim-ranks-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("hot.bin");
        let load = || load(std::slice::from_ref(&dir), "abc", &[], &file, None, None).unwrap();
        profile(&dir.join("abc-a.Host.bin"), &[10, 9, 10, 7]);
        profile(&dir.join("abc-b.Host.live"), &[10, 7, 7]);
        profile(&dir.join("abc-c.Host.live"), &[11, 10]);
        profile(&dir.join("abc-a.Other.live"), &[11, 10, 10]);
        std::fs::write(dir.join("resident.txt"), "Host\n").unwrap();
        let first = load();
        let w = RESIDENT_WEIGHT;
        assert_eq!(first.blocks, [
            (7, rank(w, true, 0)), (9, rank(w, false, 0)), (10, rank(w + 1, true, 0)), (11, rank(w + 1, true, 0)),
        ]);
        assert_eq!(first.live, [7, 10, 11]);
        let ino = || std::fs::metadata(&file).unwrap().ino();
        let old = ino();
        std::fs::write(dir.join("resident.txt"), "\nHost\nHost\n").unwrap();
        let cached = load();
        assert_eq!(cached.blocks, first.blocks);
        assert_eq!(cached.live, first.live);
        let mut hits = [0; 32];
        hits[..8].copy_from_slice(b"A64CNT1\0");
        hits[8] = 1;
        hits[16] = 9;
        hits[24] = 7;
        std::fs::write(dir.join("abc-b.Host.cnt"), hits).unwrap();
        assert_eq!(load().blocks[1], (9, rank(w, false, 7 * SAMPLE_W)));
        assert_eq!(ino(), old);
        profile(&dir.join("new"), &[12, 11, 10]);
        std::fs::rename(dir.join("new"), dir.join("abc-a.Other.live")).unwrap();
        assert_eq!(load().live, [7, 10, 11, 12]);
        assert_ne!(ino(), old);
        std::fs::write(&file, [0; 12]).unwrap();
        assert_eq!(load().blocks.len(), 5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shipped_votes_merge_in_order_with_local_ranks() {
        let path = std::env::temp_dir().join(format!("x86sim-shipped-{}", std::process::id()));
        let uuid = "a".repeat(32);
        let votes = [(1, 2), (4, 2), (4, 1), (8, 255), (9, 1)];
        let mut b = TRN_MAGIC.to_vec();
        b.extend_from_slice(uuid.as_bytes());
        b.extend_from_slice(&(votes.len() as u64).to_le_bytes());
        let mut last = 0;
        for (d, n) in votes {
            varint(&mut b, d - last);
            varint(&mut b, n as u64);
            last = d;
        }
        std::fs::write(&path, &b).unwrap();
        assert_eq!(read_shipped(&path, &uuid, &[]), votes);
        let local = || [0, 4, 5, 8, 10].map(|d| (d, Count { programs: 3, live: d == 4 || d == 8 })).into_iter().collect();
        let blocks = ranked_blocks(local(), Some(&path), &uuid, &[]);
        assert_eq!(blocks, [
            (0, rank(3, false, 0)), (1, rank(2, false, 0)), (4, rank(6, true, 0)), (5, rank(3, false, 0)),
            (8, rank(255, true, 0)), (9, rank(1, false, 0)), (10, rank(3, false, 0)),
        ]);
        assert_eq!(ranked_blocks(local(), Some(&path), "other", &[]), ranked_blocks(local(), None, &uuid, &[]));
        b[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
        std::fs::write(&path, b).unwrap();
        assert_eq!(read_shipped(&path, &uuid, &[]), votes);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn shipped_blocks_follow_their_file_to_another_install() {
        let dir = std::env::temp_dir().join(format!("x86sim-portable-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        // a cache image and a placed Mach-O (aot::shipped_texts), at their start addresses
        let texts = |a: u64, b: u64| vec![("/usr/lib/libA.dylib".to_string(), a, a + 0x1000), ("usr/libexec/b".to_string(), b, b + 0x100)];
        let here = texts(0x1_8000_0000, 0x2_ac01_0000);
        // libA's blocks (one with FPCR bits), b's, two at fixed addresses (libarm64jit's stubs)
        let blocks = [0x1_8000_0010, 0x1_8000_0ffc, 1 << 56 | 0x1_8000_0020, 0x2_ac01_0000, 0x2_ac01_00fc, 0x2_fff0_0040, 0x2_fff0_0080];
        // plus one in the placement window but in no placed file (its row gone): left out
        profile(&dir.join("abc-x.One.live"), &[&blocks[..], &[0x2_ac00_0000]].concat());
        profile(&dir.join("abc-x.Two.live"), &blocks[..2]);
        let out = dir.join("t.x86t");
        assert_eq!(write_shipped(std::slice::from_ref(&dir), "abc", &here, &out, &[]).unwrap(), blocks.len());
        let mut want: Vec<(u64, u32)> = blocks.iter().enumerate().map(|(i, &d)| (d, if i < 2 { 2 } else { 1 })).collect();
        want.sort_unstable();
        // the same install, and any cache UUID (the format names none)
        assert_eq!(read_shipped(&out, "abc", &here), want);
        assert_eq!(read_shipped(&out, "other", &here), want);
        // another install: the files at other addresses, their blocks with them; fixed ones stay
        let there = texts(0x1_9000_8000, 0x2_ad00_0000);
        let to = |pc: u64| match pc {
            0x2_fff0_0000.. => pc,
            0x2_0000_0000.. => pc - 0x2_ac01_0000 + 0x2_ad00_0000,
            _ => pc - 0x1_8000_0000 + 0x1_9000_8000,
        };
        let mut moved: Vec<(u64, u32)> = want.iter().map(|&(d, c)| (d - (d & PC_MASK) + to(d & PC_MASK), c)).collect();
        moved.sort_unstable();
        assert_eq!(read_shipped(&out, "abc", &there), moved);
        // a file this install lacks, or one too short for a block's offset: those blocks are dropped
        let fewer = vec![("usr/libexec/b".to_string(), 0x2_ad00_0000, 0x2_ad00_0080)];
        assert_eq!(read_shipped(&out, "abc", &fewer), [(0x2_ad00_0000, 1), (0x2_fff0_0040, 1), (0x2_fff0_0080, 1)]);
        // a file merged into a new export keeps its counts
        let again = dir.join("u.x86t");
        std::fs::remove_file(dir.join("abc-x.Two.live")).unwrap();
        write_shipped(std::slice::from_ref(&dir), "abc", &here, &again, &[out]).unwrap();
        assert_eq!(read_shipped(&again, "abc", &here), want);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn profile_read_crosses_buffer_boundaries_and_rejects_short_tables() {
        let file = std::env::temp_dir().join(format!("x86sim-profile-{}", std::process::id()));
        let ds: Vec<_> = (0..8201).collect();
        profile(&file, &ds);
        assert_eq!(read_descs(&file).unwrap(), ds);
        std::fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(160 + ds.len() as u64 * 24 - 1).unwrap();
        assert!(read_descs(&file).is_none());
        std::fs::remove_file(file).unwrap();
    }
}
