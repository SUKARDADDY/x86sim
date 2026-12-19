//! The members of a restore IPSW, fetched by HTTP range from Apple's CDN (an IPSW is a zip of 10+ GB, a boot needs
//! three of its members): the zip's directory from its end (zip64 too), each member's local header for where its data
//! starts, then the data, resumed where an earlier try stopped, and checked against the directory's CRC-32 and size.
//! HTTP is curl's, as runtimefetch's.
use anyhow::{bail, Context, Result};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// A member as the zip's central directory gives it
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub name: String,
    pub method: u16,
    pub crc: u32,
    pub csize: u64,
    pub usize: u64,
    pub header: u64,
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Bytes [start, end] of `url`
fn range(url: &str, start: u64, end: u64) -> Result<Vec<u8>> {
    let out = Command::new("curl").args(["-fsSL", "--connect-timeout", "30", "-r", &format!("{start}-{end}"), url]).stdin(Stdio::null()).output().context("curl")?;
    if !out.status.success() {
        bail!("curl {url} ({start}-{end}): {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    anyhow::ensure!(out.stdout.len() as u64 == end - start + 1, "{url}: {} bytes for range {start}-{end} (the server ignores ranges?)", out.stdout.len());
    Ok(out.stdout)
}

/// The archive's size (a HEAD request's Content-Length)
fn length(url: &str) -> Result<u64> {
    let out = Command::new("curl").args(["-fsSLI", "--connect-timeout", "30", url]).stdin(Stdio::null()).output().context("curl")?;
    anyhow::ensure!(out.status.success(), "curl -I {url}: {}", String::from_utf8_lossy(&out.stderr).trim());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse().ok()))
        .last()
        .context("no Content-Length")
}

/// Where the central directory is, from the archive's last bytes `tail` (which end at `total`): (offset, size), and
/// the zip64 end record's offset to read when the plain record says the values are in it
pub fn eocd(tail: &[u8]) -> Result<(u64, u64, Option<u64>)> {
    let at = tail.windows(4).rposition(|w| w == b"PK\x05\x06").context("not a zip archive (no end of central directory)")?;
    anyhow::ensure!(at + 22 <= tail.len(), "truncated end of central directory");
    let (size, off) = (u32_at(tail, at + 12) as u64, u32_at(tail, at + 16) as u64);
    if size == 0xffff_ffff || off == 0xffff_ffff {
        anyhow::ensure!(at >= 20 && &tail[at - 20..at - 16] == b"PK\x06\x07", "zip64 locator missing");
        return Ok((0, 0, Some(u64_at(tail, at - 20 + 8))));
    }
    Ok((off, size, None))
}

/// The zip64 end record's (central directory offset, size)
pub fn eocd64(rec: &[u8]) -> Result<(u64, u64)> {
    anyhow::ensure!(rec.len() >= 56 && &rec[..4] == b"PK\x06\x06", "bad zip64 end record");
    Ok((u64_at(rec, 48), u64_at(rec, 40)))
}

/// The central directory's entries
pub fn directory(cd: &[u8]) -> Vec<Member> {
    let mut v = vec![];
    let mut p = 0;
    while p + 46 <= cd.len() && &cd[p..p + 4] == b"PK\x01\x02" {
        let method = u16_at(cd, p + 10);
        let crc = u32_at(cd, p + 16);
        let (mut csize, mut usize) = (u32_at(cd, p + 20) as u64, u32_at(cd, p + 24) as u64);
        let (nlen, elen, clen) = (u16_at(cd, p + 28) as usize, u16_at(cd, p + 30) as usize, u16_at(cd, p + 32) as usize);
        let mut header = u32_at(cd, p + 42) as u64;
        if p + 46 + nlen + elen > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[p + 46..p + 46 + nlen]).into_owned();
        // zip64 extra field: the values whose 32-bit field is all ones, in this order
        let (mut e, end) = (p + 46 + nlen, p + 46 + nlen + elen);
        while e + 4 <= end {
            let (id, sz) = (u16_at(cd, e), u16_at(cd, e + 2) as usize);
            if id == 1 {
                let mut f = e + 4;
                for v in [&mut usize, &mut csize, &mut header] {
                    if *v == 0xffff_ffff && f + 8 <= e + 4 + sz {
                        *v = u64_at(cd, f);
                        f += 8;
                    }
                }
            }
            e += 4 + sz;
        }
        v.push(Member { name, method, crc, csize, usize, header });
        p += 46 + nlen + elen + clen;
    }
    v
}

/// The members `want` (name, compressed size) of the archive at `url`, with the offset of each one's data
pub fn plan(url: &str, want: &[(&str, u64)]) -> Result<Vec<(Member, u64)>> {
    let total = length(url)?;
    let tail_len = total.min(65536);
    let tail = range(url, total - tail_len, total - 1)?;
    let (mut off, mut size, z64) = eocd(&tail)?;
    if let Some(z) = z64 {
        (off, size) = eocd64(&range(url, z, z + 55)?)?;
    }
    anyhow::ensure!(size > 0 && size < 16 << 20, "central directory of {size} bytes");
    let all = directory(&range(url, off, off + size - 1)?);
    let mut out = vec![];
    for (name, csize) in want {
        let m = all.iter().find(|m| m.name == *name).with_context(|| format!("{url} has no {name}"))?;
        anyhow::ensure!(m.csize == *csize && (m.method == 0 || m.method == 8), "{name}: {} bytes, method {} (expected {csize}, stored or deflated)", m.csize, m.method);
        let lh = range(url, m.header, m.header + 29)?;
        anyhow::ensure!(&lh[..4] == b"PK\x03\x04", "{name}: bad local header");
        let data = m.header + 30 + u16_at(&lh, 26) as u64 + u16_at(&lh, 28) as u64;
        out.push((m.clone(), data));
    }
    Ok(out)
}

/// CRC-32 (zip's) of a file
fn crc_of(p: &Path) -> Result<u32> {
    let mut h = flate2::Crc::new();
    let mut f = std::fs::File::open(p)?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.sum())
}

/// Fetches the members into `dir` (each under its base name, as fwprep install reads them), resuming partial ones;
/// one already there whole is kept
pub fn fetch(url: &str, want: &[(&str, u64)], dir: &Path, out: &mut dyn Write) -> Result<()> {
    let plan = plan(url, want)?;
    for (m, data) in plan {
        let base = m.name.rsplit('/').next().unwrap_or(&m.name).to_string();
        let whole = dir.join(&base);
        if whole.metadata().is_ok_and(|md| md.len() == m.usize) {
            writeln!(out, "  {base}: here")?;
            continue;
        }
        let part = dir.join(format!("{base}.part"));
        if part.metadata().is_ok_and(|md| md.len() > m.csize) {
            std::fs::remove_file(&part)?;
        }
        writeln!(out, "  {base}: {} MB", m.csize / 1_000_000)?;
        let mut tries = 0;
        loop {
            let have = part.metadata().map(|md| md.len()).unwrap_or(0);
            if have >= m.csize {
                break;
            }
            let st = Command::new("curl")
                .args(["-fL", "--connect-timeout", "30", "--progress-bar", "-r", &format!("{}-{}", data + have, data + m.csize - 1), "-o", "-"])
                .arg(url)
                .stdin(Stdio::null())
                .stdout(std::fs::OpenOptions::new().create(true).append(true).open(&part)?)
                .status()
                .context("curl")?;
            if st.success() {
                continue;
            }
            tries += 1;
            anyhow::ensure!(tries <= 10, "{base}: the download keeps failing ({st})");
            writeln!(out, "  {base}: interrupted ({st}), again in {} s", 2 * tries)?;
            std::thread::sleep(std::time::Duration::from_secs(2 * tries));
        }
        if m.method == 8 {
            let mut z = flate2::read::DeflateDecoder::new(std::io::BufReader::new(std::fs::File::open(&part)?));
            let inflated = dir.join(format!("{base}.inflate"));
            std::io::copy(&mut z, &mut std::fs::File::create(&inflated)?)?;
            std::fs::rename(&inflated, &part)?;
        }
        let crc = crc_of(&part)?;
        if crc != m.crc || part.metadata()?.len() != m.usize {
            std::fs::remove_file(&part)?;
            bail!("{base}: CRC {crc:#x} / size do not match the archive's ({:#x}); removed, fetch again", m.crc);
        }
        std::fs::rename(&part, &whole)?;
        writeln!(out, "  {base}: ok")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// A zip as `zip` writes it, read back by the parser: names, offsets, sizes, CRCs, with zip64 forced
    #[test]
    fn reads_a_zip64_directory() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).large_file(true);
            z.start_file("Firmware/all_flash/DeviceTree.x.im4p", stored).unwrap();
            z.write_all(b"device tree").unwrap();
            z.start_file("big.dmg.aea", stored).unwrap();
            z.write_all(&[7u8; 1000]).unwrap();
            z.finish().unwrap();
        }
        let b = buf.into_inner();
        let tail = &b[b.len().saturating_sub(65536)..];
        let (mut off, mut size, z64) = eocd(tail).unwrap();
        if let Some(z) = z64 {
            (off, size) = eocd64(&b[z as usize..z as usize + 56]).unwrap();
        }
        let d = directory(&b[off as usize..(off + size) as usize]);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].name, "Firmware/all_flash/DeviceTree.x.im4p");
        assert_eq!((d[1].csize, d[1].usize, d[1].method), (1000, 1000, 0));
        let mut c = flate2::Crc::new();
        c.update(&[7u8; 1000]);
        assert_eq!(d[1].crc, c.sum());
        // the local header's data offset lands on the member's bytes
        let h = d[1].header as usize;
        assert_eq!(&b[h..h + 4], b"PK\x03\x04");
        let data = h + 30 + u16_at(&b, h + 26) as usize + u16_at(&b, h + 28) as usize;
        assert_eq!(&b[data..data + 1000], &[7u8; 1000][..]);
    }

    #[test]
    fn not_a_zip() {
        assert!(eocd(b"hello world, no zip here").is_err());
    }
}
