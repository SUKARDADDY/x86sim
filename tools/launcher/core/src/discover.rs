//! Static discovery: every chunk source (one per dyld-cache dylib and per placed non-cache Mach-O) with its code
//! ranges at run-time addresses, its identity (Mach-O UUID, or size+mtime) and its function entries.
use crate::dyldcache::Cache;
use crate::hex;
use crate::macho::{function_entries, FileImage};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum Kind {
    /// a dylib of the dyld shared cache (system tier)
    Cache,
    /// a placed Mach-O of the runtime (system tier)
    Placed,
    /// a placed app executable from a device's Containers/ (app tier)
    App,
}

#[derive(Debug, Clone)]
pub struct Source {
    /// unique chunk name: the install name (cache) or the placement key (placed files)
    pub name: String,
    pub kind: Kind,
    /// identity of the library's bytes: Mach-O UUID, else size:mtime
    pub ident: String,
    /// run-time load address (cache address or placement slot)
    pub addr: u64,
    /// code ranges at run-time addresses
    pub ranges: Vec<(u64, u64)>,
    pub code_bytes: u64,
}

/// One line of placement.txt: "addr slot fsize mtime key".
#[derive(Debug, Clone)]
pub struct Placement {
    pub addr: u64,
    pub slot: u64,
    pub fsize: u64,
    pub mtime: u64,
    pub key: String,
}

pub fn read_placement(path: &Path) -> Vec<Placement> {
    let Ok(s) = std::fs::read_to_string(path) else { return vec![] };
    s.lines()
        .filter_map(|l| {
            let mut it = l.splitn(5, ' ');
            let addr = u64::from_str_radix(it.next()?, 16).ok()?;
            let slot = u64::from_str_radix(it.next()?, 16).ok()?;
            let fsize = it.next()?.parse().ok()?;
            let mtime = it.next()?.parse().ok()?;
            let key = it.next()?.trim().to_string();
            (!key.is_empty()).then_some(Placement { addr, slot, fsize, mtime, key })
        })
        .collect()
}

pub fn cache_sources(cache: &Cache) -> Vec<Source> {
    cache
        .images
        .iter()
        .filter_map(|img| {
            let h = cache.header(img)?;
            let ranges = h.code_ranges();
            let code_bytes = ranges.iter().map(|r| r.1 - r.0).sum();
            let mut ident = h.uuid.map(|u| hex(&u)).unwrap_or_else(|| format!("addr:{:x}", img.addr));
            // the translator reads some of their entries as calls of its own: libobjc's _headerForAddress (objc.cpp),
            // CoreAudio's HAL functions (audio.cpp)
            const READ_DIFFERENTLY: [&str; 2] = ["/usr/lib/libobjc.A.dylib", "/System/Library/Frameworks/CoreAudio.framework/CoreAudio"];
            if let (true, Some(rev)) = (READ_DIFFERENTLY.contains(&img.path.as_str()), crate::key::translator_facts().dyld_patches) {
                ident = format!("{ident}.p{rev}");
            }
            Some(Source {
                name: img.path.clone(),
                kind: Kind::Cache,
                ident,
                addr: img.addr,
                ranges,
                code_bytes,
            })
        })
        .collect()
}

/// Entries of a cache source (function starts, symbols, unwind info), run-time addresses.
pub fn cache_entries(cache: &Cache, src: &Source) -> Vec<u64> {
    cache.images.iter().find(|i| i.path == src.name).and_then(|i| cache.header(i)).map(|h| function_entries(&h, cache)).unwrap_or_default()
}

/// Resolve a placement key to the file: runtime keys under RuntimeRoot/, app keys ("Containers/...") under the
/// device's data dir.
pub fn placed_path(p: &Placement, runtime_root: &Path, device: Option<&Path>) -> Option<PathBuf> {
    if p.key.starts_with("Containers/") {
        device.map(|d| d.join("data").join(&p.key))
    } else {
        Some(runtime_root.join(&p.key))
    }
}

pub struct PlacedFile {
    pub source: Source,
    pub path: PathBuf,
    pub dylibs: Vec<String>,
}

/// A placed file as a chunk source (None if missing, changed since placement, or not arm64 Mach-O).
pub fn placed_source(p: &Placement, path: &Path) -> Result<Option<PlacedFile>> {
    let Ok(md) = std::fs::metadata(path) else { return Ok(None) };
    use std::os::unix::fs::MetadataExt;
    if md.len() != p.fsize || md.mtime() as u64 != p.mtime {
        return Ok(None); // libarm64jit would not place it either
    }
    // App identity needs the full file. For runtime placements all the information
    // we use, including the dependency names for loaded scope, is in the header.
    let app = p.key.starts_with("Containers/");
    let context = || format!("reading {}", path.display());
    let data = app.then(|| std::fs::read(path)).transpose().with_context(context)?;
    let header = match data.as_deref() {
        Some(bytes) => FileImage::parse(bytes).map(|img| img.header),
        None => std::fs::File::open(path).and_then(crate::macho::read_header).with_context(context)?,
    };
    let Some(header) = header else { return Ok(None) };
    // 2026-11-29: a test bundle's .dSYM DWARF file (MH_DSYM) is placed when something maps it (symbolication), and
    // its __TEXT sections keep the code flags with no bytes: every update's builder failed on it, twice. By file type,
    // not by path: no code to translate in anything dyld does not load and run
    if !header.is_loadable() {
        return Ok(None);
    }
    let base = header.base();
    let ranges: Vec<(u64, u64)> = header.code_ranges().iter().map(|&(lo, hi)| (p.addr + lo - base, p.addr + hi - base)).collect();
    let code_bytes = ranges.iter().map(|r| r.1 - r.0).sum();
    let mut ident = header.uuid.map(|u| hex(&u)).unwrap_or_else(|| format!("{}:{}", p.fsize, p.mtime));
    if let Some(data) = data {
        // Speed 31: app files are rebuilt by developers without a UUID change (debug builds): key by content too
        let mut h = crate::key::Fnv64::new();
        h.bytes(&data);
        ident = format!("{ident}.{:016x}", h.finish());
    }
    // the translator runs dyld_sim with changes of its own (dyldsim.cpp)
    if let ("usr/lib/dyld_sim", Some(rev)) = (p.key.as_str(), crate::key::translator_facts().dyld_patches) {
        ident = format!("{ident}.p{rev}");
    }
    Ok(Some(PlacedFile {
        source: Source {
            name: p.key.clone(),
            kind: if app { Kind::App } else { Kind::Placed },
            ident,
            addr: p.addr,
            ranges,
            code_bytes,
        },
        path: path.to_path_buf(),
        dylibs: header.dylibs,
    }))
}

pub fn placed_entries(p: &Placement, path: &Path) -> Vec<u64> {
    let Ok(data) = std::fs::read(path) else { return vec![] };
    let Some(img) = FileImage::parse(&data) else { return vec![] };
    let base = img.header.base();
    function_entries(&img.header, &img).into_iter().map(|a| p.addr + a - base).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thin arm64 Mach-O of `filetype`: one __TEXT segment with a __text section flagged as code (a .dSYM keeps
    /// these from its image, with no code bytes in the file).
    fn macho(filetype: u32) -> Vec<u8> {
        let mut b = vec![0u8; 0x1000];
        let w32 = |b: &mut Vec<u8>, o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let w64 = |b: &mut Vec<u8>, o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        w32(&mut b, 0, crate::macho::MH_MAGIC_64);
        w32(&mut b, 4, crate::macho::CPU_TYPE_ARM64);
        w32(&mut b, 12, filetype);
        w32(&mut b, 16, 1); // ncmds
        w32(&mut b, 20, 72 + 80);
        let c = 32;
        w32(&mut b, c, 0x19); // LC_SEGMENT_64
        w32(&mut b, c + 4, 72 + 80);
        b[c + 8..c + 14].copy_from_slice(b"__TEXT");
        w64(&mut b, c + 24, 0); // vmaddr
        w64(&mut b, c + 32, 0x1000); // vmsize
        w64(&mut b, c + 48, 0x1000); // filesize
        w32(&mut b, c + 64, 1); // nsects
        let s = c + 72;
        b[s..s + 6].copy_from_slice(b"__text");
        b[s + 16..s + 22].copy_from_slice(b"__TEXT");
        w64(&mut b, s + 32, 0x800); // addr
        w64(&mut b, s + 40, 0x100); // size
        w32(&mut b, s + 64, 0x8000_0400); // S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS
        b
    }

    #[test]
    fn placement_keeps_dependencies_and_hashes_the_app_payload() {
        use std::os::unix::fs::MetadataExt;
        let file = std::env::temp_dir().join(format!("discover-deps-{}", std::process::id()));
        let mut bytes = macho(crate::macho::MH_EXECUTE);
        let off = 32 + 72 + 80;
        bytes[16..20].copy_from_slice(&2u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&(72u32 + 80 + 32).to_le_bytes());
        bytes[off..off + 4].copy_from_slice(&0xcu32.to_le_bytes());
        bytes[off + 4..off + 8].copy_from_slice(&32u32.to_le_bytes());
        bytes[off + 8..off + 12].copy_from_slice(&24u32.to_le_bytes());
        bytes[off + 24..off + 28].copy_from_slice(b"/lib");
        std::fs::write(&file, &bytes).unwrap();
        let md = std::fs::metadata(&file).unwrap();
        let mut pl = Placement { addr: 0x2_0000_0000, slot: 0x10000, fsize: md.len(), mtime: md.mtime() as u64, key: "Applications/T.app/T".into() };
        let runtime = placed_source(&pl, &file).unwrap().unwrap();
        assert_eq!(runtime.dylibs, ["/lib"]);
        pl.key = "Containers/Bundle/Application/X/T.app/T".into();
        let app = placed_source(&pl, &file).unwrap().unwrap();
        assert_eq!(app.dylibs, runtime.dylibs);
        assert_eq!(app.source.ranges, runtime.source.ranges);
        let mut h = crate::key::Fnv64::new();
        h.bytes(&bytes);
        assert_eq!(app.source.ident, format!("{}.{:016x}", runtime.source.ident, h.finish()));
        std::fs::remove_file(file).unwrap();
    }

    // 2026-11-29: XCTestDemo's .dSYM DWARF files (MH_DSYM) were placed and became chunks that failed every update
    #[test]
    fn dsym_and_other_non_loadable_files_are_no_chunk() {
        let d = std::env::temp_dir().join(format!("discover-dsym-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        use std::os::unix::fs::MetadataExt;
        for (ft, loadable) in [(crate::macho::MH_DSYM, false), (0x1, false), (0xb, false), (crate::macho::MH_EXECUTE, true), (crate::macho::MH_BUNDLE, true)] {
            let f = d.join(format!("t{ft}"));
            std::fs::write(&f, macho(ft)).unwrap();
            let md = std::fs::metadata(&f).unwrap();
            let key = format!("Containers/Bundle/Application/X/T.app/PlugIns/T.xctest.dSYM/Contents/Resources/DWARF/t{ft}");
            let pl = Placement { addr: 0x2_0000_0000, slot: 0x10000, fsize: md.len(), mtime: md.mtime() as u64, key };
            let got = placed_source(&pl, &f).unwrap();
            assert_eq!(got.is_some(), loadable, "file type {ft:#x}");
            if let Some(pf) = got {
                assert_eq!(pf.source.ranges, vec![(0x2_0000_0800, 0x2_0000_0900)]);
            }
        }
        std::fs::remove_dir_all(&d).ok();
    }
}
