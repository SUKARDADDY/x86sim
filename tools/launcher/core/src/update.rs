//! Self-update for the AppImage: the newest GitHub release of x86sim/x86sim (pre-releases included while there are
//! only pre-releases), downloaded next to the running AppImage, checked against the release's SHA256SUMS and swapped in
//! with a rename (the running copy keeps working: its file stays open). The next start runs the new version; AppRun
//! copies its payload into the data dir once per version, so phones and data carry over.
//! Uses curl (a required program, see setup::checks) so the launcher needs no HTTP or TLS crates.
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub const REPO: &str = "x86sim/x86sim";

#[derive(Debug, Clone, serde::Serialize)]
pub struct Release {
    /// "v0.1.0-pre4"
    pub tag: String,
    pub url: String,
    pub prerelease: bool,
    /// the x86_64 AppImage asset
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub sums_url: Option<String>,
}

/// The running AppImage file ($APPIMAGE, set by the AppImage runtime); None in a checkout.
pub fn running_appimage() -> Option<PathBuf> {
    crate::setup::appimage()?;
    std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file())
}

/// "0.1.0-pre4" / "v0.1.0" -> sortable: (major, minor, patch, pre) with a final release after all its pre-releases.
/// git-describe suffixes ("-3-gabc1234") count as that version.
pub fn version_key(v: &str) -> Option<(u32, u32, u32, u32)> {
    // a checkout's ("0.12.9-24-ga0a94e08 (checkout)"): not a release, never compared
    if v.contains("(checkout)") {
        return None;
    }
    let v = v.trim().trim_start_matches('v');
    let (core, rest) = v.split_once('-').map(|(a, b)| (a, Some(b))).unwrap_or((v, None));
    let n: Vec<u32> = core.split('.').map(|x| x.parse::<u32>().ok()).collect::<Option<_>>()?;
    let (a, b, c) = match n[..] {
        [a, b] => (a, b, 0),
        [a, b, c] => (a, b, c),
        _ => return None,
    };
    let pre = match rest {
        Some(r) if r.starts_with("pre") => r[3..].split(|ch: char| !ch.is_ascii_digit()).next()?.parse().ok()?,
        _ => u32::MAX,
    };
    Some((a, b, c, pre))
}

fn curl_json(url: &str) -> Result<serde_json::Value> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "20", "-H", "Accept: application/vnd.github+json", "-H", "User-Agent: x86sim-launcher", url])
        .stdin(Stdio::null())
        .output()
        .context("running curl")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Release channels: "stable" (full releases only) or "pre" (pre-releases too). "" or "auto": the channel of the running
/// version (a pre-release build follows pre-releases).
pub fn effective_channel(ch: &str) -> &'static str {
    match ch {
        "stable" => "stable",
        "pre" => "pre",
        _ if version_key(&crate::setup::version()).is_some_and(|k| k.3 != u32::MAX) => "pre",
        _ => "stable",
    }
}

/// The newest published release with an AppImage on a channel (drafts skipped; "stable" skips pre-releases).
pub fn latest(channel: &str) -> Result<Option<Release>> {
    let stable_only = effective_channel(channel) == "stable";
    let v = curl_json(&format!("https://api.github.com/repos/{REPO}/releases?per_page=20"))?;
    let mut best: Option<(Release, (u32, u32, u32, u32))> = None;
    for r in v.as_array().into_iter().flatten() {
        if r["draft"].as_bool().unwrap_or(false) || (stable_only && r["prerelease"].as_bool().unwrap_or(false)) {
            continue;
        }
        let tag = r["tag_name"].as_str().unwrap_or("").to_string();
        let Some(k) = version_key(&tag) else { continue };
        let assets = r["assets"].as_array().map(Vec::as_slice).unwrap_or_default();
        let Some(a) = assets.iter().find(|a| a["name"].as_str().is_some_and(|n| n.ends_with("-x86_64.AppImage"))) else { continue };
        let sums = assets.iter().find(|a| a["name"] == "SHA256SUMS").and_then(|a| a["browser_download_url"].as_str()).map(String::from);
        let rel = Release {
            tag,
            url: r["html_url"].as_str().unwrap_or("").into(),
            prerelease: r["prerelease"].as_bool().unwrap_or(false),
            asset_name: a["name"].as_str().unwrap_or("").into(),
            asset_url: a["browser_download_url"].as_str().unwrap_or("").into(),
            asset_size: a["size"].as_u64().unwrap_or(0),
            sums_url: sums,
        };
        if best.as_ref().is_none_or(|b| k > b.1) {
            best = Some((rel, k));
        }
    }
    Ok(best.map(|b| b.0))
}

/// A release on the channel newer than the running version, if any. (Moving from a pre-release to the stable channel
/// waits for a full release newer than it: no downgrades.)
pub fn check(channel: &str) -> Result<Option<Release>> {
    let cur = crate::setup::version();
    let Some(ck) = version_key(&cur) else { return Ok(None) };
    Ok(latest(channel)?.filter(|r| version_key(&r.tag).is_some_and(|k| k > ck)))
}

/// Downloads the release's AppImage next to `target`, checks its sha256 and renames it over `target`. `done` gets the
/// bytes written so far (for progress). Returns the installed path.
pub fn install(rel: &Release, target: &Path, done: Arc<AtomicU64>) -> Result<PathBuf> {
    let dir = target.parent().context("AppImage path has no folder")?;
    let part = dir.join(format!(".{}.part", rel.asset_name));
    let _ = std::fs::remove_file(&part);
    let mut child = Command::new("curl")
        .args(["-fsSL", "--retry", "3", "-H", "User-Agent: x86sim-launcher", "-o"])
        .arg(&part)
        .arg(&rel.asset_url)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("running curl")?;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        done.store(std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0), Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(250));
    };
    if !status.success() {
        let mut e = String::new();
        if let Some(mut s) = child.stderr.take() {
            use std::io::Read;
            let _ = s.read_to_string(&mut e);
        }
        let _ = std::fs::remove_file(&part);
        bail!("download failed: {}", e.trim());
    }
    done.store(std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0), Ordering::Relaxed);
    // checksum (the release's SHA256SUMS); refuse an AppImage that doesn't match or can't be checked
    let check = (|| -> Result<String> {
        let url = rel.sums_url.as_deref().context("the release has no SHA256SUMS")?;
        let out = Command::new("curl").args(["-fsSL", "--max-time", "30", url]).stdin(Stdio::null()).output()?;
        anyhow::ensure!(out.status.success(), "couldn't fetch SHA256SUMS");
        let sums = String::from_utf8_lossy(&out.stdout);
        let want = sums.lines().find_map(|l| l.split_once("  ").filter(|(_, n)| n.trim() == rel.asset_name).map(|(h, _)| h.to_string())).context("SHA256SUMS doesn't list the AppImage")?;
        let got = crate::ocr::sha256_file(&part)?;
        anyhow::ensure!(got == want, "checksum mismatch (got {got}, expected {want})");
        Ok(sums.into_owned())
    })();
    let sums = match check {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))?;
    // the file keeps its name when it is version-less ("x86sim.AppImage"); a versioned name follows the release
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let dest = if version_key(name.trim_start_matches("x86sim-").trim_end_matches("-x86_64.AppImage")).is_some() { dir.join(&rel.asset_name) } else { target.to_path_buf() };
    std::fs::rename(&part, &dest).with_context(|| format!("replacing {}", dest.display()))?;
    // the stable name (<data>/x86sim.AppImage, which the app menu's entry runs) follows the new file (desktop.rs)
    crate::desktop::follow(&dest);
    if dest != target {
        // links to the old name (~/.local/bin/x86sim made by hand) go to the stable name, or the new file: left
        // pointing at the old name, every CLI call failed (#296). The old file can go: whoever runs it has it open.
        let stable = crate::desktop::link_path();
        let to = if std::fs::canonicalize(&stable).ok() == std::fs::canonicalize(&dest).ok() { stable } else { dest.clone() };
        for l in links_to(target, &link_dirs()) {
            let _ = relink(&l, &to);
        }
        let _ = std::fs::remove_file(target);
    }
    // a SHA256SUMS downloaded with the old AppImage, next to it: the new release's
    let sums_file = dir.join("SHA256SUMS");
    let old_name = target.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if std::fs::read_to_string(&sums_file).is_ok_and(|t| lists(&t, old_name) || lists(&t, &rel.asset_name)) && lists(&sums, &rel.asset_name) {
        let tmp = dir.join(".SHA256SUMS.new");
        if std::fs::write(&tmp, &sums).is_ok() {
            let _ = std::fs::rename(&tmp, &sums_file);
        }
    }
    Ok(dest)
}

/// A SHA256SUMS text names `file`
fn lists(sums: &str, file: &str) -> bool {
    !file.is_empty() && sums.lines().any(|l| l.split_once(' ').is_some_and(|(_, n)| n.trim_start_matches([' ', '*']).trim() == file))
}

/// Where people link the AppImage from: ~/.local/bin, ~/bin and the folders on PATH in the home folder
fn link_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute());
    let mut v: Vec<PathBuf> = home.iter().flat_map(|h| [h.join(".local/bin"), h.join("bin")]).collect();
    if let (Some(h), Some(p)) = (&home, std::env::var_os("PATH")) {
        v.extend(std::env::split_paths(&p).filter(|d| d.starts_with(h)));
    }
    let mut out: Vec<PathBuf> = vec![];
    for d in v {
        if d.is_dir() && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// The symbolic links in `dirs` whose target is the file `old` (it may be gone already)
fn links_to(old: &Path, dirs: &[PathBuf]) -> Vec<PathBuf> {
    // a path with its folder resolved (the file itself may not exist)
    let canon = |p: &Path| -> Option<PathBuf> { Some(std::fs::canonicalize(p.parent()?).ok()?.join(p.file_name()?)) };
    let Some(want) = canon(old) else { return vec![] };
    let mut v = vec![];
    for d in dirs {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            let Ok(t) = std::fs::read_link(&p) else { continue };
            if canon(&d.join(&t)).is_some_and(|c| c == want) {
                v.push(p);
            }
        }
    }
    v
}

/// Points `link` at `target`: a new link renamed over the old one
fn relink(link: &Path, target: &Path) -> Result<()> {
    let tmp = link.with_file_name(format!(".{}.x86sim-new", link.file_name().unwrap_or_default().to_string_lossy()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp)?;
    std::fs::rename(&tmp, link).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

/// After an update: the devices running now go on with the version that started them (its Darling, translator and
/// tools) until they are restarted, and a newer x86Sim talking to them can find them unanswering (#296). None when
/// none runs.
pub fn restart_note() -> Option<String> {
    let names: Vec<String> = crate::instance::list().into_iter().filter(|i| crate::devlife::running(&i.dir)).map(|i| i.name).collect();
    (!names.is_empty()).then(|| {
        format!(
            "{} still run{} the previous version: restart {} once the new version is running (x86sim restart NAME)",
            names.join(", "),
            if names.len() == 1 { "s" } else { "" },
            if names.len() == 1 { "it" } else { "them" }
        )
    })
}

/// Why a running device should be restarted after an update, from the program its boot (crate::boot, which lives as
/// long as the phone) runs: from a payload that is gone, or from another version's (AppRun's app/<version>). None: it
/// runs this version, or it is not known (no boot found, a checkout).
pub fn stale_phone(boots: &[crate::boot::BootProc], dev: &Path) -> Option<String> {
    let b = boots.iter().find(|b| crate::boot::proc::same_path(&b.device, dev))?;
    let exe = std::fs::read_link(format!("/proc/{}/exe", b.pid)).ok()?;
    stale_exe(&exe.to_string_lossy(), crate::setup::appimage().as_deref())
}

fn stale_exe(exe: &str, app: Option<&Path>) -> Option<String> {
    if exe.ends_with(" (deleted)") {
        // only an AppImage's payload going is news: a checkout's binary is replaced by every cargo build, and its
        // running phones are fine (they were all flagged after each build)
        return app.is_some().then(|| "its x86Sim files are gone (an update removed them): restart it".into());
    }
    let app = std::fs::canonicalize(app?).ok()?;
    let mut parts = Path::new(exe).components().map(|c| c.as_os_str().to_string_lossy().into_owned());
    // .../app/<version>/tools/launcher/target/release/x86sim
    let ver = parts.by_ref().skip_while(|c| c != "app").nth(1)?;
    (!Path::new(exe).starts_with(&app)).then(|| format!("started by x86Sim {ver}, not this {}: restart it to run this version", crate::setup::version()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_exes() {
        let d = std::env::temp_dir().join(format!("x86sim-update-stale-{}", std::process::id()));
        let app = d.join("app/0.13.0");
        std::fs::create_dir_all(&app).unwrap();
        let cur = format!("{}/tools/launcher/target/release/x86sim", std::fs::canonicalize(&app).unwrap().display());
        assert_eq!(stale_exe(&cur, Some(&app)), None);
        let old = format!("{}/app/0.12.9/tools/launcher/target/release/x86sim", std::fs::canonicalize(&d).unwrap().display());
        assert!(stale_exe(&old, Some(&app)).unwrap().contains("x86Sim 0.12.9"));
        assert!(stale_exe(&format!("{old} (deleted)"), Some(&app)).unwrap().contains("gone"));
        // a checkout's: not known, rebuilt (deleted) or not
        assert_eq!(stale_exe("/src/x86sim/tools/launcher/target/release/x86sim", None), None);
        assert_eq!(stale_exe("/src/x86sim/tools/launcher/target/release/x86sim (deleted)", None), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn sums_name_files() {
        let s = "abc  x86sim-0.13.0-x86_64.AppImage\ndef *x86sim-0.13.0-x86_64.AppImage.zsync\n";
        assert!(lists(s, "x86sim-0.13.0-x86_64.AppImage"));
        assert!(lists(s, "x86sim-0.13.0-x86_64.AppImage.zsync"));
        assert!(!lists(s, "x86sim-0.12.9-x86_64.AppImage"));
        assert!(!lists(s, ""));
    }

    #[test]
    fn links_to_the_old_name_follow() {
        let d = std::env::temp_dir().join(format!("x86sim-update-links-{}", std::process::id()));
        let (apps, bin) = (d.join("apps"), d.join("bin"));
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let old = apps.join("x86sim-0.12.9-x86_64.AppImage");
        let new = apps.join("x86sim-0.13.0-x86_64.AppImage");
        std::fs::write(&new, "").unwrap();
        // absolute, relative, and one to something else; the old file is gone already
        std::os::unix::fs::symlink(&old, bin.join("x86sim")).unwrap();
        std::os::unix::fs::symlink("../apps/x86sim-0.12.9-x86_64.AppImage", bin.join("x86sim-rel")).unwrap();
        std::os::unix::fs::symlink(&new, bin.join("other")).unwrap();
        let mut got = links_to(&old, std::slice::from_ref(&bin));
        got.sort();
        assert_eq!(got, vec![bin.join("x86sim"), bin.join("x86sim-rel")]);
        for l in &got {
            relink(l, &new).unwrap();
        }
        assert_eq!(std::fs::read_link(bin.join("x86sim")).unwrap(), new);
        assert!(links_to(&old, std::slice::from_ref(&bin)).is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn order() {
        assert!(version_key("v0.1.0-pre4") > version_key("0.1.0-pre2"));
        assert!(version_key("v0.1.0") > version_key("0.1.0-pre9"));
        assert!(version_key("v0.2.0-pre1") > version_key("0.1.0"));
        assert_eq!(version_key("0.1.0-pre2-3-gabc1234"), version_key("v0.1.0-pre2"));
        assert_eq!(version_key("0.1.0 (checkout)"), None);
        assert_eq!(version_key("0.12.9-24-ga0a94e08 (checkout)"), None);
        assert_eq!(version_key("0.12.9-24-ga0a94e08-dirty (checkout)"), None);
    }
}
