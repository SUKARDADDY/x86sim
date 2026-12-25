//! `x86sim install` on a retail device: the app goes to the guest's installer daemon, idroid-installd (iDroid's
//! guest/installer: it makes the app's containers, signs its unsigned code ad hoc and has LaunchServices register it;
//! App Store apps, FairPlay-encrypted, are refused), the way iDroid's Android app hands it over
//! (app/src/.../Installer.java): the IPA's Payload/ into the inbox `/private/var/mobile/Media/iDroidInbox/<job>`
//! (written as `<job>.part`, renamed when whole), a job record in `/private/var/idroid/install-jobs`, a byte into the
//! inbox's FIFO `.wake`; the daemon's receipt comes back in the inbox's `.results/<job>` ("installed", or why not).
//! The device's root is reached through its ikernel's /proc root: only the boot's mount namespace has the overlay.
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The running device's ikernel (pid 1 of its PID namespace, launchd's parent): the boot's middle process' child
pub fn ikernel_pid(inst: &crate::instance::Instance) -> Option<u32> {
    let boot = super::boot_pid(&inst.state_dir, &inst.dir)?;
    let kids = |p: u32| -> Vec<u32> {
        std::fs::read_dir(format!("/proc/{p}/task")).into_iter().flatten().flatten().flat_map(|t| std::fs::read_to_string(t.path().join("children")).unwrap_or_default().split_whitespace().filter_map(|s| s.parse().ok()).collect::<Vec<u32>>()).collect()
    };
    // the boot's middle process (comm x86sim-retail, as the boot's), then ikernel
    let middle = kids(boot).into_iter().find(|&p| crate::boot::proc::Proc(p).comm() == super::COMM)?;
    kids(middle).into_iter().next()
}

/// The device's root as its running system sees it (/proc/<ikernel>/root/<device>/root), None when it does not run
pub fn root_view(inst: &crate::instance::Instance) -> Option<PathBuf> {
    let ik = ikernel_pid(inst)?;
    let dir = crate::devlife::realpath(&inst.dir);
    let r = PathBuf::from(format!("/proc/{ik}/root")).join(dir.strip_prefix("/").ok()?).join("root");
    r.join("private/var").is_dir().then_some(r)
}

/// Payload/ of an .ipa (a zip) into `to` (Payload/X.app/...), or an .app folder as Payload/X.app
fn stage(src: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to.join("Payload"))?;
    if src.is_dir() {
        let name = src.file_name().context("an .app folder")?;
        let ok = std::process::Command::new("cp").arg("-a").arg(src).arg(to.join("Payload").join(name)).status()?.success();
        anyhow::ensure!(ok, "copying {}", src.display());
        return Ok(());
    }
    let mut z = zip::ZipArchive::new(std::fs::File::open(src)?).with_context(|| format!("{}: not an .ipa (zip)", src.display()))?;
    let mut apps = 0;
    for i in 0..z.len() {
        let mut e = z.by_index(i)?;
        let Some(rel) = e.enclosed_name() else { continue };
        let rel = rel.to_path_buf();
        let s = rel.to_string_lossy();
        // only Payload/, without the Mac's sidecars
        if !s.starts_with("Payload/") || s.contains("__MACOSX") || rel.file_name().is_some_and(|n| n.to_string_lossy().starts_with("._")) {
            continue;
        }
        if rel.components().count() == 2 && s.ends_with(".app/") {
            apps += 1;
        }
        let out = to.join(&rel);
        let mode = e.unix_mode();
        if e.is_dir() {
            std::fs::create_dir_all(&out)?;
        } else if mode.is_some_and(|m| m & 0o170000 == 0o120000) {
            let mut target = String::new();
            std::io::Read::read_to_string(&mut e, &mut target)?;
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let _ = std::fs::remove_file(&out);
            std::os::unix::fs::symlink(target, &out)?;
        } else {
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut f = std::fs::File::create(&out)?;
            std::io::copy(&mut e, &mut f)?;
            if let Some(m) = mode {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&out, std::fs::Permissions::from_mode(m & 0o777 | 0o600))?;
            }
        }
    }
    let _ = apps;
    Ok(())
}

/// Installs `src` (.ipa or .app) on the running retail device; its bundle id and the installer's word
pub fn install(inst: &crate::instance::Instance, src: &Path) -> Result<(String, String)> {
    let root = root_view(inst).with_context(|| format!("{} is not running", inst.name))?;
    let inbox = root.join("private/var/mobile/Media/iDroidInbox");
    let jobs = root.join("private/var/idroid/install-jobs");
    anyhow::ensure!(inbox.is_dir(), "{}: no installer inbox (the guest's idroid-installd: make retail, then restart the device)", inst.name);
    std::fs::create_dir_all(&jobs)?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let job = format!("x86sim-{nanos}");
    let part = inbox.join(format!("{job}.part"));
    let r = stage(src, &part);
    if let Err(e) = r {
        let _ = std::fs::remove_dir_all(&part);
        return Err(e);
    }
    let app = std::fs::read_dir(part.join("Payload"))?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "app"));
    let Some(app) = app else {
        let _ = std::fs::remove_dir_all(&part);
        bail!("{}: no Payload/*.app in it", src.display());
    };
    let bundle_id = crate::apps::bundle_id(&app).unwrap_or_default();
    std::fs::write(jobs.join(&job), format!("{}\n", src.display()))?;
    std::fs::rename(&part, inbox.join(&job))?;
    // the daemon's FIFO: a byte wakes it (O_NONBLOCK: no reader is no wait; it also looks at the inbox when it starts)
    {
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut w) = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(inbox.join(".wake")) {
            let _ = w.write_all(b"1");
        }
    }
    let receipt = inbox.join(".results").join(&job);
    let t0 = Instant::now();
    let mut last = String::new();
    loop {
        if let Ok(t) = std::fs::read_to_string(&receipt) {
            let (stage, detail) = t.split_once('\n').unwrap_or((t.as_str(), ""));
            match stage.trim() {
                "installed" => {
                    let mut answer = format!("install {} ({bundle_id}): ok {}", src.display(), detail.trim()).trim_end().to_string();
                    // answered once FrontBoard can open it, as a simulator's install (host/openurl own.m ownCanOpen)
                    let dev = crate::simctl::Dev::new(&inst.dir);
                    if let Err(e) = crate::simctl::request(&dev, "canopen", serde_json::json!({"bundle": bundle_id, "wait": 30}), 40).and_then(|r| crate::simctl::check(r, "canopen")) {
                        answer += &format!(" ({e:#})");
                    }
                    return Ok((bundle_id, answer));
                }
                "invalid" | "failed" | "error" => bail!("{}: {}", src.display(), detail.trim()),
                s => last = s.to_string(),
            }
        }
        if t0.elapsed() > Duration::from_secs(180) {
            bail!("{}: the installer did not finish in 3 min (last: {last:?})", src.display());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
