//! Deleting a device from the CLI and the MCP server (`x86sim device delete NAME [--stop]`, `sim_delete`): what
//! instance::delete removes (the device folder, its own Darling prefix, state dir, frame ring, boot log) plus the
//! prefix's overlay work folder next to it (`a64prefix-<name>.workdir`). The kernel's overlayfs leaves a root-owned
//! `private/work` folder in there that the user cannot remove: the setuid launcher removes it (`darling
//! remove-workdir`, which refuses while the prefix's container runs). A Darling installed before that command goes
//! through pkexec, the privileged helper the launcher's setup uses, only when asked (`privileged`: a password
//! dialog on the user's desktop), else it is reported with the command that removes it.
//! Without root (the AppImage's userns mode) the overlay ran in the user's own namespace: its work folder is the
//! user's, only without permissions (mode 000), so it goes as the user once opened up, else through the same
//! `darling remove-workdir` run inside that namespace (darling-userns.sh). Neither asks for a password (#296).
use crate::aot::scratch;
use crate::instance::{self, Instance, Phase};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `x86sim device delete --json`, MCP sim_delete
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct Deleted {
    pub schema: crate::json::Schema<1>,
    /// the device deleted
    pub phone: String,
    /// it ran and was stopped first
    pub stopped: bool,
    pub removed: Vec<PathBuf>,
    pub freed_bytes: u64,
    /// what could not go (the root-owned overlay work folder without `privileged`), with how to remove it
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<String>,
}

/// The prefix's overlay work folder (darling.c setupWorkdir: `<prefix>.workdir`), when the prefix is this phone's own
pub fn workdir(inst: &Instance) -> Option<PathBuf> {
    let plan = instance::delete_plan(inst);
    let pre = plan.iter().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("a64prefix")))?;
    let w = PathBuf::from(format!("{}.workdir", pre.display()));
    w.symlink_metadata().is_ok().then_some(w)
}

/// What `delete` would remove
pub fn plan(inst: &Instance) -> Vec<PathBuf> {
    let mut v = instance::delete_plan(inst);
    if inst.is_default {
        return v;
    }
    // the prefix may be gone already (a delete that stopped at the work folder): its work folder alone
    let own = PathBuf::from(format!("{}.workdir", instance::own_prefix(&inst.id).display()));
    match workdir(inst) {
        Some(w) => v.push(w),
        None if !inst.id.strip_prefix("device-a64").unwrap_or("").is_empty() && own.symlink_metadata().is_ok() => v.push(own),
        None => {}
    }
    v
}

fn size(p: &Path) -> u64 {
    match p.symlink_metadata() {
        Ok(m) if m.is_dir() => crate::host::dir_size(p),
        Ok(m) => crate::host::on_disk(&m),
        Err(_) => 0,
    }
}

/// A work folder this module may remove as root: `<scratch>/a64prefix-<name>.workdir`, a real folder (no symlink)
fn safe_workdir(p: &Path) -> bool {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    p.parent() == Some(scratch().as_path())
        && name.starts_with("a64prefix-")
        && name.ends_with(".workdir")
        && !name.contains('/')
        && p.symlink_metadata().is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Whether the installed launcher can remove a work folder as root and has `darling remove-workdir`: its usage text
/// (printed for no arguments, before it looks at any prefix) names it. An older launcher would take the word for a
/// program to run. Root: setuid root (system mode), or the user namespace's root (userns mode: bin/darling is
/// darling-userns.sh, a script that runs Darling's launcher in there; it was taken for a launcher without the command,
/// #296).
fn launcher_removes_workdirs() -> bool {
    use std::os::unix::fs::MetadataExt;
    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| {
        let bin = crate::setup::darling_bin();
        let root = crate::setup::userns() || std::fs::metadata(&bin).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o4000 != 0);
        root && Command::new(&bin).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output().is_ok_and(|o| String::from_utf8_lossy(&o.stderr).contains("remove-workdir"))
    })
}

/// Removes the work folder as root through the setuid launcher. DPREFIX names the prefix the folder belongs to
/// (gone already, or not: the launcher does not look at it).
fn launcher_remove_workdir(w: &Path) -> Result<()> {
    let pre = w.to_string_lossy();
    let pre = pre.strip_suffix(".workdir").context("not a work folder")?;
    let out = Command::new(crate::setup::darling_bin())
        .arg("remove-workdir")
        .env("DPREFIX", pre)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("darling remove-workdir")?;
    anyhow::ensure!(out.status.success(), "darling remove-workdir: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// Removes the work folder: as the user, then as root through the launcher, else (an older Darling, only
/// `privileged`) through pkexec
fn remove_workdir(w: &Path, privileged: bool) -> Result<()> {
    if std::fs::remove_dir_all(w).is_ok() || w.symlink_metadata().is_err() {
        return Ok(());
    }
    anyhow::ensure!(safe_workdir(w), "refusing to remove {} as root: not a prefix work folder in {}", w.display(), scratch().display());
    // all of it the user's (an overlay of the user's own namespace): no root needed
    if instance::remove_own_tree(w).is_ok() || w.symlink_metadata().is_err() {
        return Ok(());
    }
    if launcher_removes_workdirs() {
        return launcher_remove_workdir(w);
    }
    if crate::setup::userns() {
        bail!("{} holds folders Darling's user namespace made that could not be removed: remove it with `pkexec rm -rf --one-file-system -- {}`", w.display(), w.display());
    }
    if !privileged {
        bail!("{} holds a root-owned folder (overlayfs's work dir) and the installed Darling predates `darling remove-workdir`: reinstall Darling, or remove it with `pkexec rm -rf --one-file-system -- {}` (or pass privileged / --privileged)", w.display(), w.display());
    }
    let out = Command::new("pkexec").args(["rm", "-rf", "--one-file-system", "--"]).arg(w).stdin(Stdio::null()).output().context("pkexec")?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(126) | Some(127) => bail!("not authorized (the password dialog was cancelled or refused): {} is still there", w.display()),
        _ => bail!("pkexec rm failed: {}", String::from_utf8_lossy(&out.stderr).trim()),
    }
}

/// The phone's state, freshly polled
fn status(inst: &Instance) -> Option<instance::Status> {
    instance::Monitor::default().poll(std::slice::from_ref(inst)).into_iter().next()
}

/// Deletes a device: refuses the default device, and a running one unless `stop` (then it is stopped first and
/// waited for, up to a minute).
pub fn delete(inst: &Instance, stop: bool, privileged: bool) -> Result<Deleted> {
    anyhow::ensure!(!inst.is_default, "{} is the default device: it is never deleted", inst.name);
    let mut st = status(inst);
    let mut stopped = false;
    if st.as_ref().is_some_and(|s| s.phase != Phase::Off || s.launchd_pid.is_some()) {
        if !stop {
            bail!("{} is running: stop it first, or pass stop (--stop) to stop and delete it", inst.name);
        }
        crate::sim::stop(&inst.dir).with_context(|| format!("stopping {}", inst.name))?;
        stopped = true;
        let t0 = Instant::now();
        loop {
            st = status(inst);
            if st.as_ref().is_none_or(|s| s.phase == Phase::Off && s.launchd_pid.is_none()) {
                break;
            }
            anyhow::ensure!(t0.elapsed() < Duration::from_secs(60), "{} did not stop within 60 s", inst.name);
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    let mut all = plan(inst);
    let freed_before: u64 = all.iter().map(|p| size(p)).sum();
    let w = all.iter().find(|p| p.to_string_lossy().ends_with(".workdir")).cloned();
    // its angels in the runtime (crate::mksimdevice::angels_dir): made at each boot, left in the runtime for good
    let angels = crate::mksimdevice::angels_dir(&inst.runtime_root, &inst.dir);
    // (also for a phone that ran on after its folder went, `instance::orphan`: what it has left)
    instance::delete(inst, st.as_ref())?;
    let mut left = vec![];
    if let Some(w) = &w {
        if let Err(e) = remove_workdir(w, privileged) {
            left.push(format!("{e:#}"));
        }
    }
    if angels.is_dir() && std::fs::remove_dir_all(&angels).is_ok() {
        all.push(angels);
    }
    let removed: Vec<PathBuf> = all.into_iter().filter(|p| p.symlink_metadata().is_err()).collect();
    let freed = freed_before.saturating_sub(w.as_ref().filter(|w| w.exists()).map_or(0, |w| size(w)));
    Ok(Deleted { phone: inst.name.clone(), stopped, removed, freed_bytes: freed, left, ..Default::default() })
}

/// `x86sim device prune --json`: the LaunchAngels folders and overlay work folders of deleted devices
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct Pruned {
    pub schema: crate::json::Schema<1>,
    /// --dry-run: listed, nothing removed
    pub dry_run: bool,
    pub removed: Vec<Angels>,
    /// phones that ran with no device (their folder is gone or half made: instance::orphans), stopped (--dry-run:
    /// listed)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped: Vec<PathBuf>,
    /// prefix work folders whose prefix is gone ([`prune_workdirs`])
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workdirs: Vec<PathBuf>,
    /// phones' sockets in the run dir whose UDID is no device's ([`prune_sockets`])
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sockets: Vec<PathBuf>,
}

/// Stops the phones that run with no device (`instance::orphans`: a pool clone cut short, a folder removed under a
/// running phone; #293: one kept 48 processes and 700 MB that nothing could stop); with `dry_run` only lists them
pub fn stop_orphans(dry_run: bool) -> Result<Vec<PathBuf>> {
    let v = instance::orphans();
    if !dry_run {
        for d in &v {
            crate::sim::stop(d).with_context(|| format!("stopping the phone of {}", d.display()))?;
        }
    }
    Ok(v)
}

/// An angels folder of a runtime (crate::mksimdevice::angels_dir) and the device it was made for
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct Angels {
    pub path: PathBuf,
    /// the device folder its plists log to (None: no plist says)
    pub owner: Option<PathBuf>,
}

/// The device an angels folder belongs to: its plists' StandardOutPath is <device>/data/var/log/<label>.log as the
/// phone sees it
pub(crate) fn angels_owner(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let v = plist::Value::from_file(e.path()).ok()?;
        let out = v.as_dictionary()?.get("StandardOutPath")?.as_string()?;
        let host = out.strip_prefix(crate::rundir::DARLING_VIEW).unwrap_or(out);
        Some(PathBuf::from(&host[..host.find("/data/var/log/")?]))
    })
}

/// Angels folders in the runtimes whose device is gone: its folder (from the plists, else var/<name>) is no device
/// (crate::sim::is_device), and no process on this host boots or runs it. `.x86code-*` folders are an older name for
/// them that nothing reads.
pub fn orphan_angels() -> Vec<Angels> {
    // the devices processes name (a boot's A64_DEVICE, a tool's X86SIM_DEVICE), by folder name: never a running phone's
    let live: std::collections::HashSet<String> = crate::boot::proc::Proc::all()
        .flat_map(|p| [p.var("A64_DEVICE"), p.var("X86SIM_DEVICE")])
        .flatten()
        .filter_map(|d| Path::new(&d).file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    let var = crate::aot::repo_root().join("var");
    let mut v = vec![];
    for (_, rt) in crate::sim::runtimes() {
        let dir = crate::devlife::realpath(&rt.join("System/Library/LaunchAngels"));
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let (name, current) = match (n.strip_prefix(crate::mksimdevice::ANGELS_PREFIX), n.strip_prefix(".x86code-")) {
                (Some(x), _) => (x, true),
                (_, Some(x)) => (x, false),
                _ => continue,
            };
            // (after the device path's hash: crate::mksimdevice::angels_dir)
            let name = name.split_once('-').filter(|(h, _)| h.len() == 8 && h.bytes().all(|b| b.is_ascii_hexdigit())).map_or(name, |(_, n)| n);
            let path = e.path();
            if name.is_empty() || name.contains('/') || !path.symlink_metadata().is_ok_and(|m| m.is_dir()) || live.contains(name) {
                continue;
            }
            let owner = angels_owner(&path);
            // the plists' device, and var/<name> for a current name (another root's device of the same folder name
            // shares it); nothing reads the older name
            let kept = owner.as_deref().is_some_and(crate::sim::is_device) || (current && crate::sim::is_device(&var.join(name)));
            if !kept {
                v.push(Angels { path, owner });
            }
        }
    }
    v.sort_by(|a, b| a.path.cmp(&b.path));
    v
}

/// Removes [`orphan_angels`] (all of them, or none with `dry_run`); returns them
pub fn prune_angels(dry_run: bool) -> Result<Vec<Angels>> {
    let v = orphan_angels();
    if !dry_run {
        for a in &v {
            std::fs::remove_dir_all(&a.path).with_context(|| format!("removing {}", a.path.display()))?;
        }
    }
    Ok(v)
}

/// Removes the overlay work folders in the scratch whose prefix is gone (`<scratch>/a64prefix-<name>.workdir`, a
/// deleted device's: [`safe_workdir`]), root-owned ones through the launcher, never with a password prompt (#449); with
/// `dry_run` only lists them
pub fn prune_workdirs(dry_run: bool) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(scratch()).into_iter().flatten().flatten().map(|e| e.path()).filter(|w| safe_workdir(w) && w.with_extension("").symlink_metadata().is_err()).collect();
    v.sort();
    if !dry_run {
        v.iter().try_for_each(|w| remove_workdir(w, false))?;
    }
    Ok(v)
}

/// The socket names (crate::mksimdevice::socket_udid) whose UDID is not in `keep`
fn stale_sockets(names: impl IntoIterator<Item = String>, keep: &std::collections::HashSet<String>) -> Vec<String> {
    names.into_iter().filter(|n| crate::mksimdevice::socket_udid(n).is_some_and(|u| !keep.contains(u))).collect()
}

/// Removes the phones' sockets in the run dir (crate::mksimdevice::remove_sockets: stop and delete remove their own)
/// whose UDID is no device of this root's and no phone's a process boots or runs (another root's, which shares the
/// run dir); with `dry_run` only lists them
pub fn prune_sockets(dry_run: bool) -> Result<Vec<PathBuf>> {
    let live = crate::boot::proc::Proc::all().flat_map(|p| [p.var("A64_DEVICE"), p.var("X86SIM_DEVICE")]).flatten();
    let keep = instance::list().into_iter().map(|i| i.udid).chain(live.map(|d| crate::mksimdevice::udid(&crate::devlife::realpath(Path::new(&d))))).collect();
    let dir = crate::rundir::run_dir();
    let names = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    let mut v: Vec<PathBuf> = stale_sockets(names, &keep).into_iter().map(|n| dir.join(n)).collect();
    v.sort();
    if !dry_run {
        v.iter().try_for_each(|p| std::fs::remove_file(p).with_context(|| format!("removing {}", p.display())))?;
    }
    Ok(v)
}

impl Deleted {
    pub fn text(&self) -> String {
        let mut s = format!("deleted {}{}: {} path(s), {:.1} MB freed\n", self.phone, if self.stopped { " (stopped first)" } else { "" }, self.removed.len(), self.freed_bytes as f64 / 1e6);
        for p in &self.removed {
            s += &format!("  {}\n", p.display());
        }
        for l in &self.left {
            s += &format!("left: {l}\n");
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_prefix_work_folders_go_as_root() {
        let sc = scratch();
        assert!(!safe_workdir(&sc.join("a64prefix-x.workdir/..")));
        assert!(!safe_workdir(Path::new("/")));
        assert!(!safe_workdir(&sc.join("a64prefix-x")));
        assert!(!safe_workdir(&sc.join("jc-24B8117.workdir")));
        // a missing folder is not one either (nothing to run pkexec for)
        assert!(!safe_workdir(&sc.join("a64prefix-does-not-exist-zz.workdir")));
    }

    #[test]
    fn prune_keeps_the_sockets_of_devices() {
        let (a, b) = ("76E63ACC-8BC8-5A30-87CC-2B61CF49BE85", "953C23EF-0210-5B35-A80A-27FDBDB54B97");
        let names = [format!("x86sim-ax-{a}-12.sock"), format!("x86sim-ax-{a}-12.fg"), format!("x86sim-rwi-{a}.sock"), format!("x86sim-ax-{b}-7.sock"), format!("x86sim-ax-{b}-7.fg"), format!("x86sim-rwi-{b}.sock")];
        let others = ["x86sim-ax-phone-3.sock".to_string(), "x86sim-st-0123abcd".into(), format!("x86sim-ax-{a}.sock"), format!("x86sim-ax-{a}x5.sock")];
        let keep = [b.to_string()].into();
        assert_eq!(stale_sockets(names.iter().chain(&others).cloned(), &keep), names[..3]);
    }

    #[test]
    fn angels_owner_from_log_path() {
        let d = std::env::temp_dir().join(format!("x86sim-angels-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut p = plist::Dictionary::new();
        p.insert("StandardOutPath".into(), "/Volumes/SystemRoot/srv/x/var/device-a64-qa/data/var/log/com.apple.InputUI.log".into());
        plist::Value::Dictionary(p).to_file_xml(d.join("com.apple.InputUI.plist")).unwrap();
        assert_eq!(angels_owner(&d), Some(PathBuf::from("/srv/x/var/device-a64-qa")));
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(angels_owner(&d), None);
    }
}
