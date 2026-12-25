//! The iOS simulator's arm64 dyld shared cache: the main file plus its subcaches (`.01`, ...), each with its own
//! mappings. Images (dylibs) are listed in the main file's header (imagesOffset / imagesCount at 0x1C0).
use crate::macho::{u32le, u64le, AddrSpace, Header};
use anyhow::{bail, Context, Result};
use memmap2::Mmap;
use std::fs::File;
use std::path::{Path, PathBuf};

pub const CACHE_NAME: &str = "dyld_sim_shared_cache_arm64";
/// a real device's (a retail firmware's: dev setup sdks --firmware)
pub const DEVICE_CACHE_NAME: &str = "dyld_shared_cache_arm64e";

struct Mapping {
    addr: u64,
    size: u64,
    file: usize,
    fileoff: u64,
}

pub struct Cache {
    pub uuid: [u8; 16],
    files: Vec<Mmap>,
    maps: Vec<Mapping>,
    pub images: Vec<CacheImage>,
}

#[derive(Debug, Clone)]
pub struct CacheImage {
    pub path: String,
    pub addr: u64,
    /// dyld_cache_image_info.modTime / inode: what the file had when the cache was built; 0 in caches whose dylibs
    /// are not expected on disk (Apple's iOS 27 caches, `-dylibs_removed_in_mastering`)
    pub mtime: u64,
    pub inode: u64,
}

/// Numeric subcaches (e.g. .01), excluding the map and atlas sidecars.
pub(crate) fn is_subcache(name: &str) -> bool {
    is_subcache_of(CACHE_NAME, name)
}

/// (a device's cache also has subcaches named for their mappings: .25.dylddata, .26.dyldreadonly, .NN.dyldlinkedit,
/// where the images' LINKEDIT is)
fn is_subcache_of(main: &str, name: &str) -> bool {
    let Some(rest) = name.strip_prefix(main).and_then(|s| s.strip_prefix('.')) else { return false };
    let (n, kind) = rest.split_once('.').unwrap_or((rest, "dyld"));
    !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) && kind.starts_with("dyld")
}

impl Cache {
    pub fn cache_dir(runtime_root: &Path) -> PathBuf {
        runtime_root.join("System/Library/Caches/com.apple.dyld")
    }

    pub fn open(runtime_root: &Path) -> Result<Cache> {
        Self::open_dir(&Self::cache_dir(runtime_root))
    }

    /// The cache in `dir` (its main file and subcaches)
    pub fn open_dir(dir: &Path) -> Result<Cache> {
        Self::open_named(dir, CACHE_NAME)
    }

    /// The cache in `dir` whose main file is `main`
    pub fn open_named(dir: &Path, main: &str) -> Result<Cache> {
        let mut paths = vec![dir.join(main)];
        let mut subs: Vec<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| is_subcache_of(main, n)))
            .collect();
        subs.sort();
        paths.extend(subs);
        let mut files = Vec::new();
        let mut maps = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            let f = File::open(p).with_context(|| format!("opening {}", p.display()))?;
            // SAFETY: read-only mapping of an immutable runtime file
            let m = unsafe { Mmap::map(&f)? };
            if m.len() < 0x200 || &m[..7] != b"dyld_v1" {
                bail!("{} is not a dyld cache", p.display());
            }
            let mo = u32le(&m, 0x10) as usize;
            let mc = u32le(&m, 0x14) as usize;
            for k in 0..mc {
                let e = mo + k * 32;
                maps.push(Mapping { addr: u64le(&m, e), size: u64le(&m, e + 8), fileoff: u64le(&m, e + 16), file: i });
            }
            files.push(m);
        }
        let m0 = &files[0];
        let uuid: [u8; 16] = m0[0x58..0x68].try_into().unwrap();
        let io = u32le(m0, 0x1c0) as usize;
        let ic = u32le(m0, 0x1c4) as usize;
        let images = (0..ic)
            .map(|k| {
                let e = io + k * 32;
                let po = u32le(m0, e + 24) as usize;
                let end = m0[po..].iter().position(|&c| c == 0).unwrap_or(0);
                CacheImage { path: String::from_utf8_lossy(&m0[po..po + end]).into_owned(), addr: u64le(m0, e), mtime: u64le(m0, e + 8), inode: u64le(m0, e + 16) }
            })
            .collect();
        Ok(Cache { uuid, files, maps, images })
    }

    pub fn uuid_hex(&self) -> String {
        crate::hex(&self.uuid)
    }

    /// The image table only lists canonical paths. The dylibs trie also contains install-name
    /// aliases. It uses the export trie encoding, with an image index in place of the flags.
    pub(crate) fn has_dylib_alias(&self, path: &str, target: &str) -> Option<bool> {
        let main = &self.files[0];
        let addr = u64le(main, 0x108); // dyld_cache_header.dylibsTrieAddr
        let size = u64le(main, 0x110);
        addr.checked_add(size)?;
        let trie = self.read(addr, size.try_into().ok()?)?;
        let paths = crate::macho::exports(trie)?;
        let Some((_, index)) = paths.iter().find(|(name, _)| name == path) else { return Some(false) };
        Some(self.images.get(usize::try_from(*index).ok()?)?.path == target)
    }

    /// Each image's __TEXT, which holds its code: (install path, start, end). A dylib's code keeps its offset from the
    /// image's start in every cache built from it, where the cache's UUID and its images' addresses need not (iOS 26.x
    /// caches are built on each machine): shipped training names blocks by image and offset (aot::shipped_texts).
    pub fn texts(&self) -> Vec<(String, u64, u64)> {
        self.images
            .iter()
            .filter_map(|i| {
                let t = self.header(i)?.segments.into_iter().find(|s| s.name == "__TEXT")?;
                Some((i.path.clone(), t.vmaddr, t.vmaddr + t.vmsize))
            })
            .collect()
    }

    pub fn header(&self, img: &CacheImage) -> Option<Header> {
        Header::parse(self.read(img.addr, 0x8000).or_else(|| self.read(img.addr, 0x1000))?)
    }
}

impl AddrSpace for Cache {
    fn read(&self, addr: u64, len: usize) -> Option<&[u8]> {
        let m = self.maps.iter().find(|m| addr >= m.addr && addr + len as u64 <= m.addr + m.size)?;
        let o = (m.fileoff + addr - m.addr) as usize;
        self.files[m.file].get(o..o + len)
    }
}

