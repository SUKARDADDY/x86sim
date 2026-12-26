//! Instances: every var/device-a64* dir is a phone with its own Darling prefix, state dir and frame ring, so several
//! can run side by side. The default phone (var/device-a64) keeps the default dirs (a64prefix, var/run-a64, the
//! default ring: the round scripts keep working); device-a64<sfx> gets a64prefix-<sfx>,
//! run-a64<sfx> and its own ring. A running instance is found by facts, never by patterns: its launchd_sim's
//! command line names the device dir; its tree, darlingserver ancestor and mtlvk make up the instance's processes.
use crate::aot::{repo_root, scratch};
use crate::boot::proc::ProcId;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Serialize)]
pub struct Instance {
    /// folder name (device-a64-ios272)
    pub id: String,
    pub dir: PathBuf,
    /// the name given at creation (else the folder)
    pub name: String,
    /// "iPhone 17 Pro"
    pub model: String,
    pub model_id: String,
    /// runtimes/ dir name
    pub runtime_dir: String,
    pub runtime_root: PathBuf,
    /// the runtime's dyld cache is on disk (a 0-byte RuntimeRoot after a data loss is not)
    pub runtime_present: bool,
    /// why the device can't run on its runtime (the runtime's profile refuses its model, sim::device_unavailable), as
    /// CoreSimulator lists such a device "unavailable" and won't boot it; None when it can
    pub unavailable: Option<String>,
    /// "iOS 27.2" (Platforms 1: "tvOS 27.2", "watchOS 27.2")
    pub ios: String,
    /// Platforms 1: "ios", "tvos" or "watchos" (the runtime's, else the model's)
    pub platform: String,
    pub build: String,
    pub screen: (u32, u32),
    pub scale: f32,
    /// the main screen's corner radius as a fraction of its width (`corner_of`)
    pub corner: f32,
    pub ring: PathBuf,
    /// Models 2: a second integrated screen (iPhone Duo's inner one), else None
    pub inner: Option<InnerDisplay>,
    pub sock: PathBuf,
    pub state_dir: PathBuf,
    pub prefix: PathBuf,
    pub log_dir: PathBuf,
    pub is_default: bool,
    pub udid: String,
    /// when the phone's folder was made (unix seconds; 0 if the file system doesn't record it)
    pub created: u64,
    /// a retail device's firmware (crate::retail: Apple's iPhone firmware under iDroid's ikernel, not the Simulator
    /// runtime); None for a simulator device
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retail: Option<String>,
}

/// Models 2: the second integrated display of a two-screen model (iPhone Duo: "LCD-1", screenID 3, 2007x2853,
/// nativeRotation 270), as host/simfb publishes it: its own frame ring (<ring>-<id>.ring) and touchscreen (simhid
/// "@<id> touch ..."). SpringBoard shows it when the hinge is open (host/indigohid "hinge"/"fold"/"unfold").
#[derive(Clone, Debug, Serialize)]
pub struct InnerDisplay {
    pub id: u32,
    /// framebuffer size (the panel's native orientation)
    pub size: (u32, u32),
    /// degrees the panel is mounted at (270: its framebuffer is shown turned a quarter clockwise)
    pub rotation: u32,
    pub ring: PathBuf,
}

impl InnerDisplay {
    /// the size as the user sees it (upright)
    pub fn upright(&self) -> (u32, u32) {
        if self.rotation % 180 == 90 {
            (self.size.1, self.size.0)
        } else {
            self.size
        }
    }
}

/// The main screen's corner radius as a fraction of its width, as the device type gives it (DeviceCornerRadius in
/// points of cli/lib/devicetype-<model>.json's first display: an iPad's 18..30 pt are 0.02..0.04 of its width, an
/// iPhone's 47..62 pt 0.12..0.15, a TV's and an iPhone SE's 0); without the file, a guess by platform
pub fn corner_of(model_id: &str, platform: &str) -> f32 {
    let from_json = || -> Option<f32> {
        let txt = std::fs::read_to_string(repo_root().join("cli/lib").join(format!("devicetype-{}.json", model_id.to_lowercase()))).ok()?;
        let v: serde_json::Value = serde_json::from_str(&txt).ok()?;
        let d = &v["capabilities"]["displays"][0];
        let r = d["cornerRadiusUL"].as_f64().or_else(|| v["capabilities"]["DeviceCornerRadius"].as_f64())?;
        let (w, h, k) = (d["width"].as_f64()?, d["height"].as_f64()?, d["scale"].as_f64().unwrap_or(1.0));
        // the width as drawn upright: a TV's or a Vision Pro's landscape panel is its own width
        let w = if platform == "tvos" || platform == "xros" { w.max(h) } else { w.min(h) };
        (w > 0.0).then(|| (r * k / w) as f32)
    };
    from_json().unwrap_or(match platform {
        "tvos" | "xros" => 0.0,
        "watchos" => 0.22,
        _ => 0.12,
    })
}

/// The second "integrated" display of the model's device type (cli/lib/devicetype-<model>.json), if any
pub fn inner_display(model_id: &str, ring: &Path) -> Option<InnerDisplay> {
    let txt = std::fs::read_to_string(repo_root().join("cli/lib").join(format!("devicetype-{}.json", model_id.to_lowercase()))).ok()?;
    let v: serde_json::Value = serde_json::from_str(&txt).ok()?;
    let d = v["capabilities"]["displays"].as_array()?.iter().filter(|d| d["displayType"] == "integrated").nth(1)?.clone();
    let id = d["screenID"].as_u64()? as u32;
    let r = ring.to_string_lossy();
    Some(InnerDisplay {
        id,
        size: (d["width"].as_u64()? as u32, d["height"].as_u64()? as u32),
        rotation: d["nativeRotation"].as_u64().unwrap_or(0) as u32,
        ring: PathBuf::from(format!("{}-{id}.ring", r.strip_suffix(".ring").unwrap_or(&r))),
    })
}

impl Instance {
    /// The device dir as the launcher has it and as the kernel resolves it: the boot uses the real path
    /// (`realpath`), which differs where a parent is a symlink (Fedora Atomic / Bazzite: /home -> /var/home), and
    /// the processes, state files and environment carry that form
    pub fn dir_forms(&self) -> Vec<String> {
        let mut v = vec![self.dir.to_string_lossy().into_owned()];
        if let Ok(c) = std::fs::canonicalize(&self.dir) {
            let c = c.to_string_lossy().into_owned();
            if c != v[0] {
                v.push(c);
            }
        }
        v
    }

    /// `s` names this device's dir (either form)
    pub fn is_dir(&self, s: &str) -> bool {
        self.dir_forms().iter().any(|f| f == s)
    }

    /// The hinge angle host/indigohid last set (<device>/data/hinge: degrees, 0 folded .. 180 flat); None for a
    /// one-screen phone or before simhid wrote it (the phone boots folded)
    pub fn hinge(&self) -> Option<f64> {
        self.inner.as_ref()?;
        Some(std::fs::read_to_string(self.dir.join("data/hinge")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0.0))
    }

    /// Whether the inner screen is the one in use: SpringBoard swaps displays at its 85 degree swap boundary
    pub fn inner_active(&self) -> bool {
        self.hinge().is_some_and(|a| a >= 85.0)
    }

    /// Inputs 2: the device orientation host/indigohid last reported (<device>/data/orientation: portrait,
    /// landscapeLeft, ...; written at each "orientation" / "rotate"); None before any
    pub fn orientation(&self) -> Option<String> {
        std::fs::read_to_string(self.dir.join("data/orientation")).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    /// Inputs 2: Simulate Memory Warning, as Apple's SimDevice: the simulator's libdispatch watches
    /// $SIMULATOR_MEMORY_WARNINGS (NOTE_ATTRIB) and reports memory pressure to every process
    pub fn memory_warning(&self) -> std::io::Result<()> {
        let f = std::fs::OpenOptions::new().write(true).open(self.dir.join("data/var/run/memory_warning_simulation"))?;
        f.set_modified(std::time::SystemTime::now())
    }
}

fn env_of(dir: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(dir.join("sim.env")).unwrap_or_default().lines().filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))).collect()
}

/// The ring path a phone started from here publishes frames to (unique per phone, in rundir::run_dir()); a booted
/// phone's actual ring is its Instance::ring (sim.env)
pub fn ring_for(id: &str) -> PathBuf {
    crate::rundir::run_dir().join(crate::rundir::ring_name(id))
}

/// A name for a phone made without one: "" -> "Main device", "-probe" -> "Probe", "b" -> "Device B"
fn default_name(sfx: &str) -> String {
    let t = sfx.trim_start_matches('-').replace(['-', '_'], " ");
    let t = t.trim();
    if t.is_empty() {
        return "Main device".into();
    }
    if t.len() <= 2 {
        return format!("Device {}", t.to_uppercase());
    }
    let mut c = t.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// The Darling prefix of the phone in folder `id`: a64prefix for the default one (device-a64), a64prefix-<sfx> for
/// device-a64[-]<sfx>
pub fn own_prefix(id: &str) -> PathBuf {
    let sfx = id.strip_prefix("device-a64").unwrap_or("");
    let sep = if sfx.is_empty() || sfx.starts_with('-') { "" } else { "-" };
    scratch().join(format!("a64prefix{sep}{sfx}"))
}

/// Removes a folder of this user's, also one holding folders the user may not write: a Darling prefix's var/mobile,
/// which the boot leaves read-only (#264), or overlayfs's mode-000 work folders of the userns mode (#296). What a plain
/// removal leaves is opened up (u+rwx) on the way down, then removed. Links are not followed (a link's target is never
/// opened up); a folder of another user's in there fails it.
pub(crate) fn remove_own_tree(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    fn open_up(p: &Path, uid: u32) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        if !p.symlink_metadata()?.is_dir() {
            return Ok(());
        }
        // Pinned (O_PATH, not through a link) before the check: a folder swapped for a link meanwhile never has the
        // link's target opened up. The mode is changed through the pinned descriptor's /proc link.
        let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_DIRECTORY).open(p)?;
        let m = f.metadata()?;
        if m.uid() != uid {
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        }
        if m.mode() & 0o700 != 0o700 {
            use std::os::fd::AsRawFd;
            std::fs::set_permissions(format!("/proc/self/fd/{}", f.as_raw_fd()), std::fs::Permissions::from_mode((m.mode() | 0o700) & 0o7777))?;
        }
        for e in std::fs::read_dir(p)? {
            open_up(&e?.path(), uid)?;
        }
        Ok(())
    }
    if std::fs::remove_dir_all(p).is_ok() || p.symlink_metadata().is_err() {
        return Ok(());
    }
    // SAFETY: getuid has no preconditions
    open_up(p, unsafe { libc::getuid() })?;
    std::fs::remove_dir_all(p)
}

/// Has the Darling prefix of the phone in folder `id` set up anew at its next boot: its own prefix (never the default
/// phone's, nor one a container runs in) is moved aside and removed; Darling makes a missing prefix at the next start
/// (darling.c setupPrefix) and reuses the overlay's work folder beside it. A prefix whose first setup was cut short
/// (#293: no var/tmp, no shellspawn.sock) kept every boot of its phone from starting, and a fresh clone of a pool
/// member in the same folder kept the old phone's prefix. Ok(Some(folder)): moved aside, but not all of it could be
/// removed.
pub fn reset_prefix(id: &str) -> Result<Option<PathBuf>> {
    anyhow::ensure!(id.starts_with("device-a64") && id != "device-a64" && !id.contains('/') && !id.contains(".."), "{id}: not a device folder with a prefix of its own");
    let p = own_prefix(id);
    if p.symlink_metadata().is_err() {
        return Ok(None);
    }
    anyhow::ensure!(!darlingserver_uses(&p), "{} is in use: its container runs (x86sim stop {id})", p.display());
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let aside = p.with_file_name(format!(".{name}.stale-{}-{nanos}", std::process::id()));
    std::fs::rename(&p, &aside).with_context(|| format!("moving {} aside", p.display()))?;
    Ok(remove_own_tree(&aside).err().map(|_| aside))
}

/// Something of the phone in folder `dir` runs: a boot of it, its launchd_sim, or its own prefix's darlingserver
/// (found by the folder's path and name: the folder need not be a device any more)
pub fn runs_anything(dir: &Path) -> bool {
    let id = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    crate::devlife::running(dir) || crate::boot::booting(dir) || (id.starts_with("device-a64") && darlingserver_uses(&own_prefix(&id)))
}

/// A folder under var/ named as a device (device-a64-...) that is no device the list shows: no sim.env (a half-made
/// pool clone, a device removed while its phone ran). `key`: its folder name, the part after device-a64-, or its path.
/// With `running`, only one whose phone still runs (`runs_anything`); else one whose folder is there or whose phone runs.
pub fn orphan(key: &str, running: bool) -> Option<PathBuf> {
    let k = key.trim();
    if k.is_empty() || k == "device-a64" {
        return None;
    }
    let name = if k.contains('/') { Path::new(k).file_name()?.to_string_lossy().into_owned() } else { k.to_string() };
    if k.contains('/') && crate::devlife::realpath(Path::new(k).parent()?) != crate::devlife::realpath(&repo_root().join("var")) {
        return None;
    }
    let var = repo_root().join("var");
    [name.clone(), format!("device-a64-{name}")].into_iter().filter(|n| n.starts_with("device-a64") && n != "device-a64" && !n.contains("..")).map(|n| var.join(n)).find(|d| {
        !d.join("sim.env").is_file() && if running { runs_anything(d) } else { d.symlink_metadata().is_ok() || runs_anything(d) }
    })
}

/// Phones that run with no device to show them (`orphan`): the device folders named by the host's boots, launchd_sims
/// and darlingservers of a device's own prefix that are no device. `x86sim stop FOLDER`, `device delete` and `device
/// prune` reach them; the device list and MCP do not see them.
pub fn orphans() -> Vec<PathBuf> {
    let var = repo_root().join("var");
    let real_var = crate::devlife::realpath(&var);
    let sc = scratch();
    let mut names: Vec<String> = vec![];
    let in_var = |d: &Path| -> Option<String> { (crate::devlife::realpath(d.parent()?) == real_var).then(|| d.file_name().map(|n| n.to_string_lossy().into_owned())).flatten() };
    for p in crate::boot::proc::Proc::all() {
        match p.comm().as_str() {
            crate::boot::COMM => names.extend(p.var("A64_DEVICE").and_then(|d| in_var(Path::new(&d)))),
            "launchd_sim" => {
                names.extend(crate::devlife::launchd_dir(&p.argv().join(" ")).and_then(|d| in_var(Path::new(d))));
            }
            // the scratch (and its prefixes) is shared by every root: a phone of another root's devices is not ours (#446)
            "darlingserver" if p.var("X86SIM_DEVICE").is_some_and(|d| in_var(Path::new(&d)).is_none()) => {}
            "darlingserver" => {
                let pre = p.argv().get(1).map(PathBuf::from);
                if let Some(sfx) = pre.filter(|pre| pre.parent().is_some_and(|d| crate::boot::proc::same_path(d, &sc))).and_then(|pre| pre.file_name()?.to_string_lossy().strip_prefix("a64prefix-").map(String::from)) {
                    let (a, b) = (format!("device-a64-{sfx}"), format!("device-a64{sfx}"));
                    names.push(if !var.join(&a).exists() && var.join(&b).exists() { b } else { a });
                }
            }
            _ => {}
        }
    }
    names.sort();
    names.dedup();
    names.into_iter().filter(|n| n.starts_with("device-a64") && n != "device-a64").map(|n| var.join(n)).filter(|d| !d.join("sim.env").is_file()).collect()
}

/// After a start (`start` and its kin): waits until the phone's launchd_sim runs (Ok), or its boot `pid` ended without
/// one (Err: why, from the boot's record, crate::boot::failure, else its log). Ok also when `secs` pass with the boot
/// still at work (it may be waiting for its GPU helper or pre-translating; it ends itself when its container fails).
pub fn wait_launched(inst: &Instance, pid: u32, secs: u64) -> Result<()> {
    let t0 = std::time::Instant::now();
    let since = crate::now() - 1.0;
    loop {
        if crate::devlife::running(&inst.dir) {
            return Ok(());
        }
        if ProcId::of(pid).is_none() {
            std::thread::sleep(std::time::Duration::from_millis(300));
            if crate::devlife::running(&inst.dir) {
                return Ok(());
            }
            let blog = boot_log(inst);
            let lsim = inst.state_dir.join("lsim.out");
            let why = crate::boot::failure_summary(&inst.state_dir, &blog, since);
            let mut logs: Vec<String> = Vec::new();
            if blog.is_file() {
                logs.push(blog.display().to_string());
            }
            if lsim.is_file() {
                logs.push(lsim.display().to_string());
            }
            let log_hint = if logs.is_empty() { String::new() } else { format!(" (logs: {})", logs.join(", ")) };
            let msg = if why.is_empty() {
                format!("{} did not start: its boot ended{log_hint}", inst.name)
            } else {
                format!("{} did not start: {why}{log_hint}", inst.name)
            };
            return Err(crate::exit::fail(1, msg));
        }
        if t0.elapsed().as_secs() >= secs {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// The name a device folder's `name` file gives (`x86sim device create` / rename), None without one. What shows a
/// device's name takes [`device_name`]; only the guest's SIMULATOR_DEVICE_NAME (crate::mksimdevice) reads this alone.
pub fn name_file(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join("name")).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// A device's name, as the list, the hub, logs and test reports show it and `find` takes it: its `name` file, else one
/// made from its device-a64* folder's suffix ([`default_name`]), else (a folder of another name) the folder's name
pub fn device_name(dir: &Path) -> String {
    let id = dir.file_name().unwrap_or_default().to_string_lossy();
    name_file(dir).unwrap_or_else(|| id.strip_prefix("device-a64").map_or_else(|| id.to_string(), default_name))
}

pub fn load(dir: &Path) -> Instance {
    let id = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let sfx = id.strip_prefix("device-a64").unwrap_or("");
    let is_default = sfx.is_empty();
    let env = env_of(dir);
    let name = device_name(dir);
    let model_id = env.get("SIMULATOR_MODEL_IDENTIFIER").cloned().unwrap_or_default();
    // <device>/model names the device type (x86sim device create): models sharing an identifier (Apple TV 4K and its
    // "at 1080p" variant) are told apart by it
    let model_file = std::fs::read_to_string(dir.join("model")).map(|s| s.trim().to_string()).unwrap_or_default();
    let models = crate::sim::model_list();
    let model = models.iter().find(|m| m.0 == model_file && m.1 == model_id).or_else(|| models.iter().find(|m| m.1 == model_id)).map(|m| m.0.clone()).unwrap_or_else(|| {
        if model_id.is_empty() {
            "iPhone".into()
        } else {
            model_id.clone()
        }
    });
    let runtime_dir = std::fs::read_to_string(dir.join("runtime")).map(|s| s.trim().to_string()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ios-27.2-24B8117-arm64".into());
    let runtime_root = repo_root().join("runtimes").join(&runtime_dir).join("RuntimeRoot");
    let runtime_present = crate::dyldcache::Cache::cache_dir(&runtime_root).join(crate::dyldcache::CACHE_NAME).exists();
    let (ios, build, platform) = match crate::sim::parse_runtime_dir(&runtime_dir) {
        Some((p, v, b)) => (format!("{} {v}", crate::sim::platform_name(p)), b, p.to_string()),
        None => (runtime_dir.clone(), String::new(), crate::sim::model_platform(&model_id).to_string()),
    };
    let w = env.get("SIMULATOR_MAINSCREEN_WIDTH").and_then(|v| v.parse().ok()).unwrap_or(1206);
    let h = env.get("SIMULATOR_MAINSCREEN_HEIGHT").and_then(|v| v.parse().ok()).unwrap_or(2622);
    let scale = env.get("SIMULATOR_MAINSCREEN_SCALE").and_then(|v| v.parse().ok()).unwrap_or(3.0);
    // the ring the last boot wrote (sim.env), wherever the CLI, the MCP server or this launcher put it (rundir.rs), but
    // only this phone's own: sim.env may hold a ring copied from another phone (passing it on at start kept that phone
    // drawing into the other one's ring)
    let ring = crate::rundir::ring_from_env(&id, &env, ring_for(&id));
    let inner = inner_display(&model_id, &ring);
    let corner = corner_of(&model_id, &platform);
    Instance {
        sock: dir.join("data/simhid.sock"),
        log_dir: dir.join("data/var/log"),
        state_dir: repo_root().join("var").join(format!("run-a64{sfx}")),
        prefix: own_prefix(&id),
        udid: env.get("SIMULATOR_UDID").cloned().unwrap_or_default(),
        id,
        dir: dir.to_path_buf(),
        name,
        model,
        model_id,
        runtime_dir,
        runtime_root,
        runtime_present,
        unavailable: crate::sim::device_unavailable(dir),
        ios,
        build,
        platform,
        screen: (w, h),
        scale,
        corner,
        ring,
        inner,
        is_default,
        created: std::fs::metadata(dir).and_then(|m| m.created()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0),
        retail: None,
    }
    .with_retail()
}

impl Instance {
    /// A retail device (crate::retail) runs its firmware, not a runtime: what it is and whether it can boot come
    /// from that
    fn with_retail(mut self) -> Instance {
        if !crate::retail::is_retail(&self.dir) {
            return self;
        }
        match crate::retail::of_dir(&self.dir) {
            Some(fw) => {
                self.retail = Some(fw.id());
                self.model = format!("{} (retail)", fw.model);
                self.runtime_dir = fw.id();
                self.runtime_root = fw.root();
                self.runtime_present = fw.ready();
                self.ios = fw.os();
                self.build = fw.build.into();
                self.platform = fw.platform().into();
                // round where the device's glass is: a Mac's menu bar reaches into the corners
                self.corner = match fw.driver {
                    crate::retail::Driver::Phone => self.corner,
                    crate::retail::Driver::Watch => corner_of(fw.model_id, "watchos"),
                    _ => 0.0,
                };
                self.unavailable = None;
            }
            None => {
                let m: crate::retail::Marker = std::fs::read_to_string(self.dir.join(crate::retail::MARKER)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
                self.unavailable = Some(format!("its firmware {:?} is not one this x86Sim knows", m.firmware));
                self.runtime_present = false;
                self.retail = Some(m.firmware);
            }
        }
        self
    }
}

pub fn list() -> Vec<Instance> {
    let mut v: Vec<Instance> = crate::sim::devices().into_iter().map(|d| load(&d.1)).collect();
    v.sort_by(|a, b| b.is_default.cmp(&a.is_default).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

/// The device folder `id` (device-a64-qa) in `var`, if it is one (has sim.env); never a lookup by name
fn id_dir(var: &Path, id: &str) -> Option<PathBuf> {
    if !id.starts_with("device-a64") || id.contains('/') {
        return None;
    }
    let dir = var.join(id);
    dir.join("sim.env").exists().then_some(dir)
}

/// Even a CLI command such as `limits` first checks whether its name opens a
/// phone. Read just the names at this point. Only an ambiguous match needs
/// the full list's ordering (default first, then name and device label).
fn matching_dirs(var: &Path, k: &str) -> Vec<PathBuf> {
    if let Some(dir) = id_dir(var, k) {
        return vec![dir];
    }
    let mut names = Vec::new();
    let mut suffixes = Vec::new();
    for dir in crate::sim::device_dirs(var) {
        let id = dir.file_name().unwrap().to_string_lossy();
        let sfx = id.strip_prefix("device-a64").unwrap_or_default();
        if device_name(&dir).eq_ignore_ascii_case(k) {
            names.push(dir);
        } else if sfx.strip_prefix('-').is_some_and(|s| s.eq_ignore_ascii_case(k)) {
            suffixes.push(dir);
        }
    }
    if names.is_empty() { suffixes } else { names }
}

/// A phone by folder (device-a64-qa), name ("QA", any case) or path.
pub fn find(key: &str) -> Option<Instance> {
    let k = key.trim();
    let p = Path::new(k);
    if p.is_absolute() || k.contains('/') {
        let want = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        return list().into_iter().find(|i| std::fs::canonicalize(&i.dir).unwrap_or_else(|_| i.dir.clone()) == want);
    }
    let var = repo_root().join("var");
    match matching_dirs(&var, k).as_slice() {
        [] => None,
        [dir] => Some(load(dir)),
        dirs => list().into_iter().find(|i| dirs.contains(&i.dir)),
    }
}

/// The folders of the devices a name (any case) or folder suffix names, when more than one shares it (`find` takes
/// the first of them): for callers that must not pick one silently
pub fn ambiguous(key: &str) -> Option<Vec<PathBuf>> {
    let k = key.trim();
    let dirs = if k.contains('/') { vec![] } else { matching_dirs(&repo_root().join("var"), k) };
    (dirs.len() > 1).then_some(dirs)
}

/// An error for a name [`ambiguous`] finds shared: the folders that have it
pub fn ambiguous_error(key: &str) -> Option<String> {
    let dirs = ambiguous(key)?;
    let ids: Vec<String> = dirs.iter().map(|d| d.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
    Some(format!("{key:?} names {} devices ({}): name one by its folder", ids.len(), ids.join(", ")))
}

/// A member recorded by folder id. A different device with that name is
/// never a substitute for a missing member.
pub(crate) fn by_id(id: &str) -> Option<Instance> {
    id_dir(&repo_root().join("var"), id).map(|dir| load(&dir))
}

/// A device named on a command line (simctl's <device>): its folder or path, name (any case), the name's suffix
/// (device-a64-<suffix>) or UDID
pub fn pick(key: &str) -> Option<Instance> {
    let p = Path::new(key);
    if !key.is_empty() && p.join("sim.env").is_file() && p.join("data").is_dir() {
        return std::path::absolute(p).ok().map(|d| load(&d));
    }
    find(key).or_else(|| list().into_iter().find(|i| !i.udid.is_empty() && i.udid.eq_ignore_ascii_case(key)))
}

/// `x86sim device list --json`, MCP phones_list / sim_status, `x86sim aot sim status --json`: every device
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct Phones {
    pub schema: crate::json::Schema<1>,
    pub phones: Vec<Summary>,
    /// the host limits and their use
    pub limits: Option<crate::limits::Status>,
}

impl Phones {
    /// Every device, its CPU sampled over a second, its SpringBoard probed
    pub fn now() -> Phones {
        let insts = list();
        if insts.is_empty() {
            return Phones { limits: crate::limits::status_now().ok(), ..Default::default() };
        }
        let (st, table) = sampled(&insts, 1000);
        // the limits' use from the same walk of /proc
        let limits = crate::limits::status_with(Some(&table.1)).ok();
        Phones { phones: summarize(&insts, st, true), limits, ..Default::default() }
    }
}

/// One device for tools: what the hub shows on a card.
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct Summary {
    /// its folder (device-a64-NAME)
    pub id: String,
    /// "simulator", or "retail": Apple's iPhone firmware itself (docs/RETAIL.md)
    pub kind: String,
    pub name: String,
    pub model: String,
    /// its OS version
    pub os: String,
    pub installed: bool,
    /// "off" | "starting" | "running" | "stopping", or "unresponsive": running, but SpringBoard has not answered for
    /// a while (`hung`; sim_restart)
    pub state: String,
    pub home: bool,
    pub memory_mb: f64,
    /// the GPU helper it renders through (not in memory_mb: one helper may serve several phones)
    pub gpu_memory_mb: Option<f64>,
    /// how many running phones share that helper
    pub gpu_shared_by: Option<usize>,
    /// the GPU that helper renders on ("NVIDIA GeForce RTX 5090 · discrete", "CPU (llvmpipe)")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_name: Option<String>,
    /// its id ("<uuid>,<vendor>:<device>"), the GPU setting's form
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_id: Option<String>,
    /// how its guest buffers reach the GPU: "Shared", "Shared (udmabuf)", "Copied (why)" (None: not known)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_buffers: Option<String>,
    /// that GPU in a word or two ("RTX 5090", "Radeon", "CPU")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_short: Option<String>,
    pub cpu_pct: f64,
    pub processes: usize,
    pub uptime_ms: Option<u64>,
    pub path: PathBuf,
    /// its SpringBoard answers (crate::liveness): None while not known (booting, or the shell never answered)
    pub responsive: Option<bool>,
    /// locked: SpringBoard's Lock Screen is up (sim_system unlock); None: not known (not running, its shell does
    /// not say, or it does not answer now). From the liveness probe, at most a few seconds old
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
    /// running, but SpringBoard has not answered for a while: the phone needs a restart
    pub hung: bool,
    /// running and paused (x86sim pause / sim_pause): its processes are frozen, it keeps its memory and answers
    /// nothing until resumed
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// why the last check failed (empty when it answered)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hung_reason: String,
    /// why the device can't boot on its runtime (Instance::unavailable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// at home: its input (health.rs): "ready", or what is wrong ("down: ...", "none: ..."); None: not checked
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// at home: its backboardd runs (Apple's launchd_sim restarts it at once when it dies); None: not checked
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backboardd: Option<bool>,
    /// the kernel's OOM killer hit its boot (crate::oom): off, "lost at <time>: ..."; running, "OOM kill at ..."
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oom: Option<String>,
    /// starting, but its boot stalled and the boot watchdog left it as it is: why (crate::bootwatch::stalled)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stalled: Option<String>,
}

/// Every phone's state; samples CPU over `sample_ms` (0: memory and state only). Probes each phone's SpringBoard
/// (`responsive` / `hung`, up to [`crate::liveness`]'s probe timeout on a busy or stuck phone): callers that only want
/// the list or the state use [`summaries_unprobed`].
pub fn summaries(sample_ms: u64) -> Vec<Summary> {
    summaries_with(sample_ms, true, &|_| true)
}

/// [`summaries`] without the SpringBoard probe (`responsive` None, `hung` false): picking a phone, waiting for a
/// state. With the probe, every MCP call that named no phone waited out the probe timeout on a busy phone.
pub fn summaries_unprobed(sample_ms: u64) -> Vec<Summary> {
    summaries_with(sample_ms, false, &|_| true)
}

fn summaries_with(sample_ms: u64, probe: bool, keep: &dyn Fn(&Instance) -> bool) -> Vec<Summary> {
    let insts: Vec<Instance> = list().into_iter().filter(|i| keep(i)).collect();
    if insts.is_empty() {
        return vec![];
    }
    let st = sampled(&insts, sample_ms).0;
    summarize(&insts, st, probe)
}

/// For a lease decision only state and health matter. Keep the full memory
/// readings for anything displayed or used to size a pool.
pub(crate) fn readiness(insts: Vec<Instance>, probe: bool) -> Vec<Summary> {
    if insts.is_empty() {
        return vec![];
    }
    let st = with_monitor(|m| m.poll_inner(&insts, Poll::Readiness));
    summarize(&insts, st, probe)
}

pub(crate) fn report(insts: Vec<Instance>, snapshot: &Snapshot) -> Vec<Summary> {
    if insts.is_empty() {
        return vec![];
    }
    let st = with_monitor(|m| m.poll_inner(&insts, Poll::Report(snapshot)));
    summarize(&insts, st, true)
}

/// The devices' statuses, CPU sampled over `sample_ms`, and the /proc snapshot they came from
fn sampled(insts: &[Instance], sample_ms: u64) -> (Vec<Status>, Snapshot) {
    let mut table = report_snapshot();
    let st = with_monitor(|m| {
        let st = m.poll_inner(insts, Poll::Report(&table));
        if sample_ms == 0 {
            return st;
        }
        std::thread::sleep(std::time::Duration::from_millis(sample_ms));
        table = report_snapshot();
        m.poll_inner(insts, Poll::Report(&table))
    });
    (st, table)
}

fn with_monitor<T>(f: impl FnOnce(&mut Monitor) -> T) -> T {
    // one Monitor for the process: a fresh one forgot which phones had reached home, so a phone with a dark app open
    // (every watchOS app) was reported "starting" again by the MCP server's phones_list
    static MON: std::sync::Mutex<Option<Monitor>> = std::sync::Mutex::new(None);
    let mut guard = MON.lock().unwrap_or_else(|e| e.into_inner());
    let m = guard.get_or_insert_with(Monitor::default);
    // the shared snapshot only for what shows (a page's poll); a pool's action or decision scans afresh
    m.share = is_showing();
    f(m)
}

/// What tools show of `insts`, from their statuses `st` (one each, in that order). `probe`: asks each phone's
/// SpringBoard ([`summaries`]); no Monitor is held meanwhile, so a slow phone in one pool does not keep another pool
/// from starting its check
pub(crate) fn summarize(insts: &[Instance], st: Vec<Status>, probe: bool) -> Vec<Summary> {
    // SpringBoard liveness of the phones at their home screen, in parallel (a stuck one costs one probe timeout)
    // and their input (health.rs), probed beside it
    type Probe = (crate::liveness::Liveness, crate::health::InputState);
    // a paused phone answers nothing: not probed (it would read as hung, and the pool restarts hung phones)
    let paused: Vec<bool> = st.iter().map(|s| s.phase != Phase::Off && crate::pause::paused(&s.state_dir)).collect();
    let live: Vec<Option<Probe>> = std::thread::scope(|sc| {
        let hs: Vec<_> = insts
            .iter()
            .zip(&st)
            .zip(&paused)
            .map(|((i, s), &frozen)| {
                // (a retail device has no simulator shell to probe: SpringBoard there is Apple's own)
                let boot = s.boot_time.filter(|_| probe && s.phase == Phase::Running && s.home && !frozen && i.retail.is_none());
                boot.map(|b| sc.spawn(move || (crate::liveness::check(i, b), crate::health::input(i))))
            })
            .collect();
        hs.into_iter().map(|h| h?.join().ok()).collect()
    });
    insts
        .iter()
        .zip(st)
        .zip(live)
        .zip(paused)
        .map(|(((i, s), p), paused)| {
            let (l, input) = match p {
                Some((l, inp)) => (Some(l), Some(inp)),
                None => (None, None),
            };
            // past home, a phone without backboardd (Apple's launchd_sim starts it again at once) or whose input is
            // definitely down (no socket, nothing listening, SimulatorHID gone) can't be used: unresponsive
            let settled = s.uptime_s.is_some_and(|u| u > 60.0);
            let bbd = (probe && s.phase == Phase::Running && s.home && !paused && i.retail.is_none()).then(|| crate::health::has_backboardd(&s.procs));
            let stuck = if !settled {
                None
            } else if bbd == Some(false) {
                Some("backboardd is not running (the screen and input are dead)".to_string())
            } else if bbd == Some(true) && crate::health::backboardd_stopped(&s.procs) {
                Some("backboardd is stopped (SIGSTOP): the screen and input are dead".to_string())
            } else {
                input
                    .as_ref()
                    .filter(|st| matches!(st, crate::health::InputState::NoHid) || matches!(st, crate::health::InputState::Down(w) if !w.contains("did not answer")))
                    .map(|st| format!("input {}", st.describe()))
            };
            let hung = l.as_ref().is_some_and(|l| l.hung) || stuck.is_some();
            let hung_reason = match (&stuck, l.as_ref()) {
                (Some(w), _) => w.clone(),
                (None, Some(l)) => l.why.clone(),
                (None, None) => String::new(),
            };
            Summary {
                id: i.id.clone(),
                kind: if i.retail.is_some() { "retail" } else { "simulator" }.into(),
                name: i.name.clone(),
                model: i.model.clone(),
                os: i.ios.clone(),
                installed: i.runtime_present,
                // processes running, SpringBoard stuck (liveness): not "running", whatever the processes say
                state: if hung { "unresponsive".into() } else { format!("{:?}", s.phase).to_lowercase() },
                home: s.home,
                memory_mb: (s.pss_mb * 10.0).round() / 10.0,
                gpu_memory_mb: s.gpu.as_ref().map(|g| (g.pss_mb * 10.0).round() / 10.0),
                gpu_shared_by: s.gpu.as_ref().map(|g| g.users),
                gpu_name: s.gpu.as_ref().and_then(|g| g.device.as_ref()).map(|d| d.label()),
                gpu_short: s.gpu.as_ref().and_then(|g| g.device.as_ref()).map(|d| d.compact()),
                gpu_id: s.gpu.as_ref().and_then(|g| g.device.as_ref()).map(|d| d.setting()),
                gpu_buffers: s.gpu.as_ref().and_then(|g| g.buffers.as_ref()).map(|b| b.summary()),
                cpu_pct: s.cpu_pct.round(),
                processes: s.procs.len(),
                uptime_ms: s.uptime_s.map(|u| (u * 1000.0) as u64),
                path: i.dir.clone(),
                responsive: l.as_ref().and_then(|l| l.responsive),
                locked: l.as_ref().and_then(|l| l.locked),
                hung,
                paused,
                hung_reason,
                unavailable: i.unavailable.clone(),
                input: input.map(|st| st.describe()),
                backboardd: bbd,
                oom: if matches!(s.phase, Phase::Off | Phase::Running) { crate::oom::note(&s.state_dir, s.phase == Phase::Running) } else { None },
                stalled: if s.phase == Phase::Starting { crate::bootwatch::stalled(&s.state_dir) } else { None },
            }
        })
        .collect()
}

/// Per-phone launcher settings (<device>/launcher.json): how it boots.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BootSettings {
    /// X86SIM_METAL: all | backboardd | 0
    pub metal: String,
    /// X86SIM_MEM_MAX (systemd MemoryMax of its scope, e.g. 6G; "" = the host-wide default, limits.rs)
    pub mem_max: String,
    /// X86SIM_CPU_QUOTA (CPUQuota, e.g. 400% = four cores; "" = the host-wide default)
    pub cpu_quota: String,
    /// X86SIM_CPU_WEIGHT (CPUWeight; "" = the host-wide default, 40)
    pub cpu_weight: String,
    /// X86SIM_IO_MAX (disk read/write bytes/s, e.g. 40M; "" = the host-wide default)
    pub io_max: String,
    /// X86SIM_IO_IOPS (disk reads/s; "" = the host-wide default)
    pub io_iops: String,
    /// A64_JOBS: std | full | slim | min
    pub jobs: String,
    /// A64_ENV extra K=V for launchd_sim
    pub extra_env: String,
    /// share one mtlvk between phones when one is up (only phones that want the same GPU share one)
    pub share_mtlvk: bool,
    /// the GPU it renders on (the boot's default MTLVK_DEVICE_ID): auto | cpu | a GPU's "<deviceUUID>,<vendor>:<device>" (crate::gpu)
    pub gpu: String,
    /// the launcher's screen when drawn smaller than the phone: smooth (averaged) | sharp (every nth pixel) | full
    /// (the whole frame, scaled by the GPU). Applies at once, not at the next start.
    pub scaling: String,
}

impl Default for BootSettings {
    fn default() -> Self {
        BootSettings {
            metal: "all".into(),
            mem_max: String::new(),
            cpu_quota: String::new(),
            cpu_weight: String::new(),
            io_max: String::new(),
            io_iops: String::new(),
            jobs: "std".into(),
            extra_env: String::new(),
            share_mtlvk: true,
            gpu: "auto".into(),
            scaling: "smooth".into(),
        }
    }
}

pub fn settings_path(dir: &Path) -> PathBuf {
    dir.join("launcher.json")
}

pub fn load_settings(dir: &Path) -> BootSettings {
    std::fs::read(settings_path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_settings(dir: &Path, s: &BootSettings) -> Result<()> {
    crate::aot::write_json(&settings_path(dir), s)
}

// ---- processes ----

#[derive(Debug, Clone, Default, Serialize)]
pub struct Proc {
    pub pid: u32,
    pub comm: String,
    pub cpu_pct: f64,
    pub pss_mb: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GpuHelper {
    pub pid: u32,
    pub pss_mb: f64,
    pub cpu_pct: f64,
    /// running phones rendering through it (1: this one only)
    pub users: usize,
    /// the device it serves on (its .gpu record; None for an mtlvk older than the record)
    pub device: Option<crate::gpu::HelperGpu>,
    /// how guest buffers reach the GPU (shared or copied, and why; None for an mtlvk older than the state file)
    pub buffers: Option<crate::gpu::GpuBuffers>,
}

/// Memory of the running phones together: each phone's own processes plus every GPU helper once (a shared helper was
/// added to every phone that used it when summed per phone)
pub fn total_mb(sts: &[&Status]) -> f64 {
    let gpus: HashMap<u32, f64> = sts.iter().filter_map(|s| s.gpu.as_ref()).map(|g| (g.pid, g.pss_mb)).collect();
    sts.iter().map(|s| s.pss_mb).sum::<f64>() + gpus.values().sum::<f64>()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Phase {
    Off,
    Starting,
    Running,
    Stopping,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub id: String,
    pub phase: Phase,
    pub home: bool,
    pub procs: Vec<Proc>,
    pub cpu_pct: f64,
    pub pss_mb: f64,
    /// seconds since launchd_sim started
    pub uptime_s: Option<f64>,
    /// the boot's launchd_sim start (unix seconds): frames older than it are another session's
    pub boot_time: Option<f64>,
    /// the dirs this boot really uses (a phone booted by hand with the default dirs)
    pub state_dir: PathBuf,
    pub prefix: PathBuf,
    /// The GPU helper (mtlvk) this phone renders through, counted apart from the phone: one helper serves every phone
    /// that shares it (BootSettings::share_mtlvk), so its memory is not any one phone's. `pss_mb` / `cpu_pct` above are
    /// the phone's own processes only.
    pub gpu: Option<GpuHelper>,
    pub launchd_pid: Option<u32>,
    /// this phone has never reached its home screen (no <device>/.home-reached): a fresh device's first boot can stall
    /// on LaunchServices; the second boot works
    pub fresh: bool,
}

pub fn home_marker(dir: &Path) -> PathBuf {
    dir.join(".home-reached")
}

/// Whether the boot with this launchd, started at `boot_time` (unix seconds), reached its home screen: its marker says
/// so (which boot: launchd's pid; the file's existence: the device has booted to home once, `fresh`), or a home frame
/// is on screen now, and the marker is written. The marker also tells other processes: a home frame may be long gone
/// from the ring (an app on screen, the ring trimmed), which kept a healthy phone "starting" for every new MCP server
/// or CLI call.
pub fn reached_home(inst: &Instance, launchd: u32, boot_time: f64) -> bool {
    if std::fs::read_to_string(home_marker(&inst.dir)).is_ok_and(|t| t.trim() == launchd.to_string()) {
        return true;
    }
    // a two-screen phone opened past the screen swap draws on its inner screen only (the outer one goes dark), so a
    // launcher started then would never see a home frame on the outer ring
    let home = |ring: &Path| crate::ring::Ring::new(ring).home_frame(boot_time - 2.0, inst.platform == "tvos");
    let ok = home(&inst.ring) || inst.inner.as_ref().is_some_and(|d| home(&d.ring));
    if ok {
        let _ = std::fs::write(home_marker(&inst.dir), launchd.to_string());
    }
    ok
}

/// A fresh phone's first boot that sits idle without reaching home: restart it once. One that is waiting (a loaded
/// host, its disk: crate::bootwatch::waiting) is left to the boot watchdog, which still watches it (#451, #592).
pub fn first_boot_stalled(st: &Status) -> bool {
    st.fresh && st.phase == Phase::Starting && st.launchd_pid.is_some() && st.uptime_s.is_some_and(|u| u > 150.0) && st.cpu_pct < 30.0 && !crate::bootwatch::waiting(&st.state_dir)
}

pub(crate) struct ProcRow {
    pub(crate) comm: String,
    pub(crate) ppid: u32,
    pub(crate) pgid: u32,
    cmd: String,
    ticks: u64,
    start_ticks: u64,
}

/// #308: how long one /proc snapshot may serve the polls of sharing Monitors (`Monitor::sharing`) in this process; 0
/// (the default): every poll scans. The hub sets it (crate::share): its tick, the page's phone list, its status and the
/// pools' status each scanned every process on the host again, a few times a second with a page open.
static SCAN_SHARE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn share_scans(d: std::time::Duration) {
    SCAN_SHARE_MS.store(d.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) type Snapshot = (std::time::Instant, std::sync::Arc<HashMap<u32, ProcRow>>);

/// What a poll reads and samples: Readiness (lifecycle, a lease decision): phase and dirs only, from the phones'
/// scopes where they can tell (readiness_snapshot); Boot (bootwatch, a pool's boot wait): a fresh scan of every
/// process with CPU deltas, no PSS; Report: memory, CPU and GPU from the given table (a page's or a pool report's
/// shared one, or a scan now).
enum Poll<'a> {
    Readiness,
    Boot,
    Report(&'a Snapshot),
}

/// One pool status response reports its members, stale boots and host limits
/// from the same process walk. A subsequent call or admission scans afresh.
pub(crate) fn report_snapshot() -> Snapshot {
    snapshot(is_showing())
}

/// A /proc scan, the last one when sharing is on and it is younger than SCAN_SHARE_MS, and when it was taken
fn snapshot(share: bool) -> Snapshot {
    static LAST: std::sync::Mutex<Option<Snapshot>> = std::sync::Mutex::new(None);
    let ms = SCAN_SHARE_MS.load(std::sync::atomic::Ordering::Relaxed);
    if !share || ms == 0 {
        return (std::time::Instant::now(), std::sync::Arc::new(scan()));
    }
    let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = g.as_ref().filter(|s| s.0.elapsed().as_millis() < ms as u128) {
        return s.clone();
    }
    let s = (std::time::Instant::now(), std::sync::Arc::new(scan()));
    *g = Some(s.clone());
    s
}

thread_local! {
    static SHOWING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` as work that only shows processes (a page's poll): its scans may take the shared snapshot (`share_scans`).
/// Everything else (an action, a decision on what runs now: a pool's stop, a download's cancel) scans afresh.
pub fn showing<T>(f: impl FnOnce() -> T) -> T {
    let was = SHOWING.with(|c| c.replace(true));
    let out = f();
    SHOWING.with(|c| c.set(was));
    out
}

/// This thread runs work that only shows (`showing`)
pub fn is_showing() -> bool {
    SHOWING.with(|c| c.get())
}

/// Every process (name, parent, group): the shared snapshot inside `showing` (in the hub), else a scan now
pub(crate) fn proc_table() -> std::sync::Arc<HashMap<u32, ProcRow>> {
    snapshot(is_showing()).1
}

fn scan() -> HashMap<u32, ProcRow> {
    let pids = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok());
    scan_pids(pids)
}

fn scan_pids(pids: impl Iterator<Item = u32>) -> HashMap<u32, ProcRow> {
    let mut m = HashMap::new();
    for pid in pids {
        // a zombie has ended (only its exit status waits for its parent): not a process of any phone
        let Some(crate::boot::proc::Stat { comm, ppid, pgid, ticks, start: start_ticks, .. }) = crate::boot::proc::Proc(pid).stat().filter(|s| !s.gone()) else { continue };
        let cmd = if matches!(comm.as_str(), "launchd_sim" | "darlingserver" | "mtlvk" | crate::boot::COMM | crate::retail::COMM) { crate::fsx::read(&format!("/proc/{pid}/cmdline")).replace('\0', " ") } else { String::new() };
        m.insert(pid, ProcRow { comm, ppid, pgid, cmd, ticks, start_ticks });
    }
    m
}

/// Between fork and exec a child of launchd_sim still has its name and bootstrap path. Starting the
/// process tree at that child would reset the reported uptime and lose the rest of the phone.
fn launchd_in(rows: &HashMap<u32, ProcRow>, dirs: &[String]) -> Option<u32> {
    let markers: Vec<String> = dirs.iter().map(crate::devlife::launchd_marker).collect();
    // a retail device's boot (crate::retail::run) stands for its launchd_sim: its tree is the device's processes
    let matches = |r: &ProcRow| (r.comm == "launchd_sim" && markers.iter().any(|m| r.cmd.contains(m))) || crate::retail::is_boot(&r.comm, &r.cmd, dirs);
    rows.iter().find(|(_, r)| matches(r) && !rows.get(&r.ppid).is_some_and(matches)).map(|(&pid, _)| pid)
}

/// A scope is just a hint. A readiness check can use it only when it
/// contains this device's launchd, its backboardd and the darlingserver it
/// runs under (whose command line gives the boot's prefix, which stop uses).
/// A stale scope, a partial join (container::join_scope) or an absent process
/// must never make a healthy phone look stopped or hung, nor name another
/// prefix. Memory and GPU reporting still use the host snapshot.
fn scope_matches(rows: &HashMap<u32, ProcRow>, dirs: &[String]) -> bool {
    let Some(pid) = launchd_in(rows, dirs) else { return false };
    // the chain Monitor::poll walks up from launchd_sim, whole in the scope
    let mut p = rows[&pid].ppid;
    let mut dserver = false;
    // (bounded: a table read while pids are reused may hold a loop)
    for _ in 0..64 {
        let Some(r) = rows.get(&p) else { break };
        if r.comm == "darlingserver" {
            dserver = true;
            break;
        }
        p = r.ppid;
    }
    dserver && rows.values().any(|r| r.comm == "backboardd" && r.ppid == pid)
}

/// #402: the readiness poll's process table, decided per phone. A phone whose scope holds its whole chain
/// (scope_matches) is read from its scope's pids; a phone with no sign that anything of it runs (`may_run`) needs no
/// process at all: it is off. Any other phone (a scope still being joined, a boot not yet in its scope, a phone with no
/// scope) needs the /proc scan, which then serves every phone. Without the second case, the stopped phones every
/// `list()` holds made each lifecycle(&list()) scan.
fn readiness_snapshot(insts: &[Instance]) -> Snapshot {
    let now = std::time::Instant::now();
    let mut rows = HashMap::new();
    let mut starting = None;
    for inst in insts {
        let forms = inst.dir_forms();
        let scope = crate::oom::unit(&inst.state_dir).and_then(|u| crate::oom::cgroup_pids(&crate::oom::cgroup_dir(&u)));
        match scope.map(|pids| scan_pids(pids.into_iter())) {
            Some(local) if scope_matches(&local, &forms) => rows.extend(local),
            Some(_) => return snapshot(false),
            None if may_run(inst, &forms, starting.get_or_insert_with(crate::limits::starting)) => return snapshot(false),
            None => {}
        }
    }
    (now, std::sync::Arc::new(rows))
}

/// Something of a phone with no live scope may run, so only a /proc scan can tell: its own prefix's darlingserver
/// (.init.pid, crate::boot::container), a boot let through and still starting (its claim, crate::limits: from the
/// gate until its container runs, which is in its scope from then), or a boot by hand in the default dirs. With the
/// host limits off in this process's environment (X86SIM_LIMITS=0) its boots claim nothing: any phone may run.
fn may_run(inst: &Instance, forms: &[String], starting: &std::collections::HashSet<String>) -> bool {
    std::env::var("X86SIM_LIMITS").as_deref() == Ok("0")
        || crate::boot::container::darlingserver_recorded(&inst.prefix)
        || forms.iter().any(|f| starting.contains(f))
        || in_default_dirs(forms)
        || (inst.retail.is_some() && crate::retail::boot_pid(&inst.state_dir, &inst.dir).is_some())
}

/// The default state dir (var/run-a64) names this phone: a boot by hand with the default dirs runs it
fn in_default_dirs(forms: &[String]) -> bool {
    let dev = crate::fsx::read(&format!("{}/device", repo_root().join("var/run-a64").display()));
    forms.iter().any(|f| dev.trim() == f)
}

fn pss_mb(pid: u32) -> f64 {
    crate::procs::status_kb(&crate::fsx::read(&format!("/proc/{pid}/smaps_rollup")), "Pss:") / 1024.0
}

const PSS_EVERY: std::time::Duration = std::time::Duration::from_secs(12);
/// #308: the share of one core PSS reads may take. Every phone process's smaps_rollup every PSS_EVERY cost a hub with a
/// page open ~0.2 core with 23 phones of fake processes (more with real ones, whose page tables are larger): with many
/// processes their PSS is re-read less often (up to PSS_MAX), its last reading standing in between (a reading, never an
/// estimate: pool::measure averages them into a pool's cost per phone). A process younger than PSS_MAX (a booting
/// phone's, whose memory moves) is re-read every PSS_EVERY whatever the budget.
const PSS_BUDGET: f64 = 0.02;
const PSS_MAX: std::time::Duration = std::time::Duration::from_secs(120);

/// How long a PSS reading stands: PSS_EVERY, longer when reading all `n` processes' would take more than PSS_BUDGET of a
/// core at `cost` seconds a read
fn pss_every(cost: f64, n: usize) -> f64 {
    (cost * n as f64 / PSS_BUDGET).clamp(PSS_EVERY.as_secs_f64(), PSS_MAX.as_secs_f64())
}

/// PSS readings shared by every x86sim process of this user (#294): each CLI call (`x86sim pool status`, `check`,
/// `devices`) started with an empty Monitor and read every phone process's smaps_rollup again, and CI workers polling
/// a pool every few seconds kept several cores busy in the kernel with 27 phones up. A reading younger than PSS_EVERY
/// is taken from here instead. Lines "pid start_ticks pss_mb unix_time" in `<run dir>/x86sim-pss.txt`; the start time
/// tells a reused pid apart.
struct SharedPss {
    path: PathBuf,
    map: HashMap<(u32, u64), (f64, f64)>,
    fresh: Vec<((u32, u64), (f64, f64))>,
    /// the re-read interval of the processes in the file (its "# every S" line): their readings are good for that
    /// long here too
    every: f64,
}


impl SharedPss {
    fn parse(text: &str) -> HashMap<(u32, u64), (f64, f64)> {
        text.lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace();
                Some(((f.next()?.parse().ok()?, f.next()?.parse().ok()?), (f.next()?.parse().ok()?, f.next()?.parse().ok()?)))
            })
            .collect()
    }

    fn every_of(text: &str) -> f64 {
        text.lines().find_map(|l| l.strip_prefix("# every ")?.trim().parse::<f64>().ok()).unwrap_or(0.0).min(PSS_MAX.as_secs_f64())
    }

    fn load() -> SharedPss {
        let path = crate::rundir::run_dir().join("x86sim-pss.txt");
        let text = crate::fsx::read(&path);
        SharedPss { path, map: Self::parse(&text), fresh: vec![], every: Self::every_of(&text) }
    }

    /// A reading of `key` younger than `max` and its age
    fn get(&self, key: (u32, u64), now: f64, max: f64) -> Option<(f64, f64)> {
        self.map.get(&key).map(|&(v, t)| (v, now - t)).filter(|&(_, age)| (0.0..max).contains(&age))
    }

    /// The readings this process made (`cost` seconds each), merged into the file (another process's newer ones kept; the
    /// ones no reader takes any more dropped), with the re-read interval of all processes in it. The interval moves by
    /// the share of the readings made here: a command that read one phone's few small processes neither drops the other
    /// phones' readings nor shortens how long they stand
    fn save(self, now: f64, cost: f64) {
        if self.fresh.is_empty() {
            return;
        }
        let text = crate::fsx::read(&self.path);
        let (mut map, old, made) = (Self::parse(&text), Self::every_of(&text), self.fresh.len() as f64);
        for (k, v) in self.fresh {
            if map.get(&k).is_none_or(|o| o.1 < v.1) {
                map.insert(k, v);
            }
        }
        map.retain(|_, v| now - v.1 < PSS_MAX.as_secs_f64());
        let every = pss_every(cost, map.len());
        let every = if old > 0.0 { old + (every - old) * (made / map.len() as f64).min(1.0) } else { every };
        let text: String = std::iter::once(format!("# every {every:.1}\n")).chain(map.iter().map(|((p, s), (v, t))| format!("{p} {s} {v:.1} {t:.1}\n"))).collect();
        // its own temp name per save: two Monitors of one process (the hub's) may save at once
        static SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tmp = self.path.with_extension(format!("txt.{}.{}", std::process::id(), SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &self.path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Samples CPU between calls (keeps the last ticks per pid).
#[derive(Default)]
pub struct Monitor {
    last: HashMap<u32, (u64, std::time::Instant, f64)>,
    /// polls may take a /proc snapshot another sharing Monitor of this process took (`share_scans`)
    share: bool,
    /// PSS per pid and when it was read: smaps_rollup walks every mapping (~1-10 ms for a phone process, ~130 ms for
    /// two phones), so it is re-read every PSS_EVERY or more (PSS_BUDGET) while CPU is sampled every poll
    pss: HashMap<u32, (f64, std::time::Instant)>,
    /// seconds one smaps_rollup read takes here (a running mean): sets the re-read interval
    pss_cost: f64,
    /// what a process's /proc files said that cannot change while it runs (its exec-time environment, its command
    /// line's program name), by (pid, start): read once, not every poll (#308)
    fixed: HashMap<(u32, u64), String>,
    home_seen: HashMap<String, u32>,
    pub stopping: HashMap<String, std::time::Instant>,
    pub starting: HashMap<String, std::time::Instant>,
}

impl Monitor {
    /// (CPU %, PSS MB) of `pid`: CPU since the last poll that saw it, PSS cached for PSS_EVERY (here, and for every
    /// process of this user in `shared`)
    fn sample(&mut self, pid: u32, r: &ProcRow, now: std::time::Instant, hz: f64, bt: f64, shared: Option<&mut SharedPss>, every: f64) -> (f64, f64) {
        let ticks = r.ticks;
        let cpu = match self.last.get(&pid) {
            // the same snapshot as the last poll (a shared one): its reading stands
            Some((_, at, c)) if *at == now => *c,
            Some((t0, at, _)) if ticks >= *t0 => (ticks - t0) as f64 / hz / now.duration_since(*at).as_secs_f64().max(0.05) * 100.0,
            _ => 0.0,
        };
        self.last.insert(pid, (ticks, now, cpu));
        let Some(shared) = shared else { return (cpu, 0.0) };
        let t = crate::now();
        let young = t - (bt + r.start_ticks as f64 / hz) < PSS_MAX.as_secs_f64();
        let every = if young { PSS_EVERY.as_secs_f64() } else { every };
        let pss = match self.pss.get(&pid) {
            Some((v, at)) if now.duration_since(*at).as_secs_f64() < every => *v,
            _ => {
                let key = (pid, r.start_ticks);
                let (v, age) = shared.get(key, t, if young { every } else { every.max(shared.every) }).unwrap_or_else(|| {
                    let t0 = std::time::Instant::now();
                    let v = pss_mb(pid);
                    let took = t0.elapsed().as_secs_f64();
                    self.pss_cost = if self.pss_cost == 0.0 { took } else { self.pss_cost * 0.9 + took * 0.1 };
                    shared.fresh.push((key, (v, t)));
                    (v, 0.0)
                });
                self.pss.insert(pid, (v, now.checked_sub(std::time::Duration::from_secs_f64(age)).unwrap_or(now)));
                v
            }
        };
        (cpu, pss)
    }

    /// A value read once per process (`fixed`): `get` runs the first time this process (pid and start) is seen;
    /// an empty answer (the process gone, or not readable yet) is not kept
    fn fixed(&mut self, pid: u32, r: &ProcRow, get: impl FnOnce() -> String) -> String {
        let key = (pid, r.start_ticks);
        if let Some(v) = self.fixed.get(&key) {
            return v.clone();
        }
        let v = get();
        if !v.is_empty() {
            self.fixed.insert(key, v.clone());
        }
        v
    }

    /// A Monitor whose polls share /proc snapshots with the other sharing ones of this process (`share_scans`)
    pub fn sharing() -> Monitor {
        Monitor { share: true, ..Default::default() }
    }

    pub fn poll(&mut self, insts: &[Instance]) -> Vec<Status> {
        self.poll_inner(insts, Poll::Report(&snapshot(self.share)))
    }

    /// Start, stop and restart use the current phase, state directory and
    /// prefix. No action on one device needs to sample every guest's memory.
    pub(crate) fn lifecycle(insts: &[Instance]) -> Vec<Status> {
        Monitor::default().poll_inner(insts, Poll::Readiness)
    }

    /// A boot watchdog needs the complete process list, names and CPU
    /// deltas, including processes outside the scope. It never needs PSS.
    pub(crate) fn poll_boot(&mut self, inst: &Instance) -> Option<Status> {
        self.poll_inner(std::slice::from_ref(inst), Poll::Boot).into_iter().next()
    }

    fn poll_inner(&mut self, insts: &[Instance], poll: Poll<'_>) -> Vec<Status> {
        let measure = matches!(poll, Poll::Report(_));
        let (now, procs) = match poll {
            Poll::Boot => snapshot(false),
            Poll::Readiness => readiness_snapshot(insts),
            Poll::Report(s) => s.clone(),
        };
        let procs = &*procs;
        let mut shared = measure.then(SharedPss::load);
        let every = pss_every(self.pss_cost, self.last.len());
        let (hz, bt) = (crate::boot::proc::hz(), crate::boot::proc::boot_time());
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, r) in procs {
            children.entry(r.ppid).or_default().push(*pid);
        }
        let mut out = vec![];
        let mut seen_pids = std::collections::HashSet::new();
        let mut gpu_seen: HashMap<u32, (f64, f64)> = HashMap::new();
        for inst in insts {
            let forms = inst.dir_forms();
            let launchd = launchd_in(procs, &forms);
            let mut pids = vec![];
            let mut prefix = inst.prefix.clone();
            let mut dserver = None;
            if let Some(l) = launchd {
                let mut work = vec![l];
                while let Some(p) = work.pop() {
                    pids.push(p);
                    work.extend(children.get(&p).into_iter().flatten().copied());
                }
                // ancestors up to the darlingserver of this prefix
                let mut p = procs.get(&l).map(|r| r.ppid).unwrap_or(0);
                while p > 1 {
                    let Some(r) = procs.get(&p) else { break };
                    pids.push(p);
                    if r.comm == "darlingserver" {
                        dserver = Some(p);
                        if let Some(pre) = r.cmd.split_whitespace().nth(1) {
                            prefix = PathBuf::from(pre);
                        }
                        break;
                    }
                    p = r.ppid;
                }
            }
            // which state dir this boot uses: the one whose `device` file names this phone
            let mut state_dir = inst.state_dir.clone();
            if !forms.iter().any(|f| crate::fsx::read(&format!("{}/device", state_dir.display())).trim() == f) && in_default_dirs(&forms) {
                state_dir = repo_root().join("var/run-a64");
            }
            // the GPU helper this boot renders through: the socket its darlingserver was given (its own state dir's, or a
            // shared one from another phone's), not its own state dir's mtlvk.pid, which names no helper while sharing
            // and a stale one after the phone that started it stopped
            let gpu_pid = dserver.filter(|_| measure).and_then(|d| {
                let r = procs.get(&d)?;
                // "-": its environment has none
                let sock = self.fixed(d, r, || {
                    let env = crate::fsx::read(&format!("/proc/{d}/environ"));
                    if env.is_empty() {
                        return String::new();
                    }
                    env.split('\0').find_map(|kv| kv.strip_prefix("X86SIM_MTLVK_SOCKET=")).unwrap_or("-").to_string()
                });
                if sock.is_empty() || sock == "-" {
                    return None;
                }
                procs.iter().find(|(_, r)| r.comm == "mtlvk" && r.cmd.split_whitespace().any(|a| a == sock)).map(|(p, _)| (*p, PathBuf::from(&sock)))
            });
            let booting = procs.iter().filter(|(_, r)| r.comm == crate::boot::COMM).any(|(pid, r)| {
                // its exec-time environment's device ("-": none)
                let dev = self.fixed(*pid, r, || {
                    let env = crate::fsx::read(&format!("/proc/{pid}/environ"));
                    if env.is_empty() {
                        return String::new();
                    }
                    env.split('\0').find_map(|kv| kv.strip_prefix("A64_DEVICE=")).unwrap_or("-").to_string()
                });
                forms.iter().any(|f| *f == dev)
            });
            let mut plist = vec![];
            let (mut cpu, mut pss) = (0.0, 0.0);
            for p in &pids {
                if !seen_pids.insert(*p) {
                    continue;
                }
                let Some(r) = procs.get(p) else { continue };
                if matches!(poll, Poll::Readiness) {
                    plist.push(Proc { pid: *p, comm: r.comm.clone(), ..Default::default() });
                    continue;
                }
                let (c, m) = self.sample(*p, r, now, hz, bt, shared.as_mut(), every);
                cpu += c;
                pss += m;
                // the kernel keeps 15 characters of a name ("TVSystemUIServi"): the full one from the command line
                let comm = if r.comm.len() >= 15 {
                    let full = self.fixed(*p, r, || {
                        let cl = crate::fsx::read(&format!("/proc/{p}/cmdline"));
                        let a0 = cl.split('\0').next().unwrap_or("");
                        a0.rsplit('/').next().unwrap_or("").to_string()
                    });
                    if full.starts_with(&r.comm) {
                        full
                    } else {
                        r.comm.clone()
                    }
                } else {
                    r.comm.clone()
                };
                plist.push(Proc { pid: *p, comm, cpu_pct: c, pss_mb: m });
            }
            plist.sort_by(|a, b| b.pss_mb.total_cmp(&a.pss_mb));
            // a helper shared by several phones is sampled once a poll
            let gpu = gpu_pid.and_then(|(g, sock)| {
                let r = procs.get(&g)?;
                let readings = shared.as_mut()?;
                let (c, m) = *gpu_seen.entry(g).or_insert_with(|| self.sample(g, r, now, hz, bt, Some(readings), every));
                seen_pids.insert(g);
                Some(GpuHelper { pid: g, pss_mb: m, cpu_pct: c, users: 0, device: crate::gpu::helper_of_socket(&sock), buffers: crate::gpu::buffers_of_socket(&sock) })
            });
            let boot_time = launchd.and_then(|l| procs.get(&l)).map(|r| bt + r.start_ticks as f64 / hz);
            let uptime_s = boot_time.map(|b| (crate::now() - b).max(0.0));
            let home = match launchd {
                Some(l) if self.home_seen.get(&inst.id) == Some(&l) => true,
                Some(l) => {
                    let ok = reached_home(inst, l, boot_time.unwrap_or(0.0));
                    if ok {
                        self.home_seen.insert(inst.id.clone(), l);
                    }
                    ok
                }
                None => false,
            };
            let stopping = self.stopping.get(&inst.id).is_some_and(|t| t.elapsed().as_secs() < 60);
            let starting_hint = self.starting.get(&inst.id).is_some_and(|t| t.elapsed().as_secs() < 240);
            let phase = if stopping && (launchd.is_some() || booting) {
                Phase::Stopping
            } else if launchd.is_some() {
                self.stopping.remove(&inst.id);
                self.starting.remove(&inst.id);
                if home {
                    Phase::Running
                } else {
                    Phase::Starting
                }
            } else if booting || starting_hint {
                Phase::Starting
            } else {
                self.stopping.remove(&inst.id);
                Phase::Off
            };
            out.push(Status {
                id: inst.id.clone(),
                phase,
                home,
                procs: plist,
                cpu_pct: cpu,
                pss_mb: pss,
                uptime_s,
                boot_time,
                state_dir,
                prefix,
                gpu,
                launchd_pid: launchd,
                fresh: !home_marker(&inst.dir).exists(),
            });
        }
        // how many running phones each helper serves
        let mut users: HashMap<u32, usize> = HashMap::new();
        for s in &out {
            if let Some(g) = &s.gpu {
                *users.entry(g.pid).or_default() += 1;
            }
        }
        for s in &mut out {
            if let Some(g) = &mut s.gpu {
                g.users = users[&g.pid];
            }
        }
        if !matches!(poll, Poll::Readiness) {
            self.last.retain(|p, _| seen_pids.contains(p));
        }
        if let Some(readings) = shared {
            self.pss.retain(|p, _| seen_pids.contains(p));
            readings.save(crate::now(), self.pss_cost);
        }
        self.fixed.retain(|(p, st), _| procs.get(p).is_some_and(|r| r.start_ticks == *st));
        out
    }
}

// ---- start / stop ----

pub fn boot_log(inst: &Instance) -> PathBuf {
    scratch().join(format!("launcher-boot-{}.log", inst.id))
}

/// A live mtlvk socket to share, on the GPU this phone wants (`gpu`, BootSettings::gpu): this phone's own (a restart
/// keeps it), else a running phone's, else one an off phone left up because others still render through it (its
/// lifetime is its clients', see `stop_gpu_helpers`). Each state dir may hold one mtlvk per GPU it was booted on.
fn shared_mtlvk(inst: &Instance, others: &[Status], gpu: &str) -> Option<PathBuf> {
    let list = crate::gpu::list().ok();
    let live = |st: &Path| -> Option<PathBuf> {
        crate::gpu::helpers_in(st).into_iter().map(|(_, sock)| sock).find(|sock| crate::gpu::serves(crate::gpu::helper_of_socket(sock).as_ref(), gpu, list.as_deref()))
    };
    // the socket as its resolved path: a state dir reached through a worktree's `var` link (or any long root) gave
    // a path past sockaddr_un's 104 bytes, which metalhostd's connect cut short: Metal silently off in that phone
    // (no CoreImage in testmanagerd: XCTest's accessibility audit crashed it). One that still does not fit is not
    // shared (the phone starts its own helper).
    let fits = |sock: PathBuf| -> Option<PathBuf> {
        let sock = std::fs::canonicalize(&sock).unwrap_or(sock);
        (sock.as_os_str().len() < SOCKADDR_PATH_MAX).then_some(sock)
    };
    if let Some(s) = live(&inst.state_dir).and_then(fits) {
        return Some(s);
    }
    let others = || others.iter().filter(|s| s.id != inst.id);
    others().filter(|s| s.phase != Phase::Off).find_map(|s| live(&s.state_dir).and_then(fits)).or_else(|| others().find_map(|s| live(&s.state_dir).and_then(fits)))
}

/// sockaddr_un's sun_path on macOS / Darwin (what metalhostd connects with), with its terminating NUL
const SOCKADDR_PATH_MAX: usize = 104;

/// Boots a phone in its own prefix / state dir / ring. `others`: the current statuses (to share a running mtlvk).
/// A device of a pair set to go together (crate::pairs) also boots its partner when that one is off, sharing this
/// boot's GPU helper.
pub fn start(inst: &Instance, others: &[Status]) -> Result<u32> {
    start_wait(inst, others, 0)
}

/// `start`, waiting up to `wait_s` for room when a host limit (crate::limits) is reached; at a limit it fails with
/// the reason (after the wait)
pub fn start_wait(inst: &Instance, others: &[Status], wait_s: u64) -> Result<u32> {
    start_as(inst, others, wait_s, &crate::queue::Who::me("cli"))
}

/// `start_wait` as `who` in the queue (crate::queue): its group and priority decide its place among those waiting
pub fn start_as(inst: &Instance, others: &[Status], wait_s: u64, who: &crate::queue::Who) -> Result<u32> {
    if inst.retail.is_some() {
        anyhow::ensure!(inst.unavailable.is_none(), "{} is unavailable: {}", inst.name, inst.unavailable.as_deref().unwrap_or(""));
        return crate::retail::start(inst);
    }
    if !crate::sim::is_device(&inst.dir) {
        return Err(crate::sim::no_device(&inst.dir));
    }
    anyhow::ensure!(inst.runtime_present, "{} is not downloaded", inst.ios);
    if let Some(why) = &inst.unavailable {
        anyhow::bail!("{} is unavailable: {why}", inst.name);
    }
    let partner = crate::pairs::together_partner(inst).filter(|p| {
        let st = Monitor::lifecycle(std::slice::from_ref(p));
        st.first().is_none_or(|s| s.phase == Phase::Off) && p.runtime_present && p.unavailable.is_none() && crate::sim::is_device(&p.dir)
    });
    // the host limits: refused here with the reason (each boot checks again and takes its claim over). A pair that
    // goes together gets both slots or none.
    let devs: Vec<&Path> = std::iter::once(inst.dir.as_path()).chain(partner.as_ref().map(|p| p.dir.as_path())).collect();
    crate::limits::gate(&devs, wait_s, who).with_context(|| format!("not starting {}", inst.name))?;
    let pid = start_one(inst, others, None)?;
    if let Some(p) = partner {
        let (a, b) = (load_settings(&inst.dir), load_settings(&p.dir));
        // the same GPU wanted: the partner's boot waits for this one's helper and shares it (crate::boot
        // A64_MTLVK_WAIT), unless this boot itself shares a running one (then the partner finds that one too)
        let wait = (a.gpu == b.gpu && a.share_mtlvk && b.share_mtlvk && a.metal != "0").then(|| inst.state_dir.clone());
        if let Err(e) = start_one(&p, others, wait.as_deref()) {
            tracing::warn!(device = %inst.name, "starting {} with {}: {e:#}", p.name, inst.name);
        }
    }
    Ok(pid)
}

fn start_one(inst: &Instance, others: &[Status], mtlvk_wait: Option<&Path>) -> Result<u32> {
    let s = load_settings(&inst.dir);
    let log_path = boot_log(inst);
    crate::boot::rotate_log(&log_path);
    let log = std::fs::File::create(&log_path)?;
    let mut cmd = Command::new("setsid");
    cmd.arg(crate::aot::bin())
        .args(["ctl", "boot"])
        .current_dir(repo_root())
        .env("A64_KEEP", "1")
        .env("X86SIM_METAL", &s.metal)
        .env("A64_JOBS", &s.jobs)
        .env("SECS", "20")
        .env("A64_DEVICE", &inst.dir)
        .env("A64_STATE", &inst.state_dir)
        .env("A64_DPREFIX", &inst.prefix)
        .env_remove("A64_RUNTIME")
        .env_remove("X86SIM_A64_JITCACHE_DIR")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    if !s.extra_env.trim().is_empty() {
        cmd.env("A64_ENV", s.extra_env.trim());
    }
    // the device's own caps; unset ones: the host-wide defaults (x86sim.env / limits.env, the boot's scope)
    for (k, v) in [("X86SIM_MEM_MAX", &s.mem_max), ("X86SIM_CPU_QUOTA", &s.cpu_quota), ("X86SIM_CPU_WEIGHT", &s.cpu_weight), ("X86SIM_IO_MAX", &s.io_max), ("X86SIM_IO_IOPS", &s.io_iops)] {
        if !v.trim().is_empty() && crate::limits::valid_value(v.trim()) {
            cmd.env(k, v.trim());
        }
    }
    if !inst.is_default {
        let ring = ring_for(&inst.id);
        cmd.env("SIMFB_RING", format!("/Volumes/SystemRoot{}", ring.display()));
        cmd.env("SIMFB_RING_LINUX", format!("/dev/shm/{}", ring.file_name().unwrap_or_default().to_string_lossy()));
    }
    if s.share_mtlvk && s.metal != "0" {
        if let Some(sock) = shared_mtlvk(inst, others, &s.gpu) {
            cmd.env("A64_MTLVK_SOCKET", sock);
        } else if let Some(w) = mtlvk_wait {
            cmd.env("A64_MTLVK_WAIT", std::fs::canonicalize(w).unwrap_or_else(|_| w.to_path_buf()));
        }
    }
    let mut child = cmd.spawn().context("starting x86sim ctl boot")?;
    let pid = child.id();
    // reaped when it ends: in a process that lives on (the hub) a boot left unwaited stayed a zombie, and the Monitor
    // took it for a boot of this phone still running ("starting" after a stop)
    std::thread::spawn(move || child.wait());
    tracing::debug!(device = %inst.name, pid, log = %boot_log(inst).display(), "boot started");
    Ok(pid)
}

/// Stops a phone: its container, then every GPU helper (mtlvk) no running phone uses any more: its own, unless another
/// phone shares it, and the one it shared if it was that one's last client (an mtlvk lives as long as its clients,
/// whichever phone started it); a restart keeps it (`restart`).
/// A device of a pair set to go together (crate::pairs) stops its running partner too, side by side.
pub fn stop(inst: &Instance, st: Option<&Status>) -> Result<()> {
    if inst.retail.is_some() {
        let _ = crate::queue::stopped(&inst.dir);
        return crate::retail::stop(inst);
    }
    // stopped for good: its holder's slot goes with it (a holder that stops its own device to start it again, a
    // pool's reset, keeps it)
    let _ = crate::queue::stopped(&inst.dir);
    let partner = crate::pairs::together_partner(inst).and_then(|p| {
        let _ = crate::queue::stopped(&p.dir);
        let s = Monitor::lifecycle(std::slice::from_ref(&p)).into_iter().next();
        s.filter(|s| s.phase != Phase::Off).map(|s| (p, s))
    });
    let other = partner.map(|(p, s)| {
        std::thread::spawn(move || {
            let r = stop_container(&p, Some(&s));
            stop_gpu_helper(&s.state_dir, &s.prefix);
            r
        })
    });
    let state_dir = st.map(|s| s.state_dir.clone()).unwrap_or_else(|| inst.state_dir.clone());
    let prefix = st.map(|s| s.prefix.clone()).unwrap_or_else(|| inst.prefix.clone());
    let r = stop_container(inst, st);
    // after the partner's stop: its darlingserver, while still up, counts as a user of the helper it shares
    if let Some(t) = other {
        if let Ok(Err(e)) = t.join() {
            tracing::warn!(device = %inst.name, "stopping {}'s paired device: {e:#}", inst.name);
        }
    }
    stop_gpu_helper(&state_dir, &prefix);
    stop_gpu_helpers();
    r
}

/// Ends the mtlvks of all phones' state dirs that no phone uses (crate::boot::mtlvk::users: a booting phone counts
/// before its darlingserver names the socket, so a helper is not spared for its age). It spared every helper younger
/// than 2 min, which then outlived its phones when they stopped within 2 min of its start.
pub fn stop_gpu_helpers() {
    for i in list() {
        for (_, sock) in crate::gpu::helpers_in(&i.state_dir) {
            let base = sock.with_extension("");
            let _l = crate::boot::mtlvk::lock(&base);
            crate::boot::mtlvk::stop(&base, None);
        }
    }
}

/// Stop, then start with the same GPU helper (it stays up across the restart).
pub fn restart(inst: &Instance, st: Option<&Status>, others: &[Status]) -> Result<u32> {
    if !crate::sim::is_device(&inst.dir) {
        return Err(crate::sim::no_device(&inst.dir));
    }
    // its slot under the host limits is claimed before the stop, so no other boot takes it in between
    crate::limits::gate(&[&inst.dir], 0, &crate::queue::Who::me("cli")).with_context(|| format!("not restarting {}", inst.name))?;
    stop_container(inst, st)?;
    start(inst, others)
}

/// Ends the mtlvks a boot started in `state_dir` (one per GPU it was booted on) and the one it shared, each unless
/// another phone uses it (crate::boot::mtlvk::stop_all). `prefix`: the stopped phone's, whose boot does not count.
pub fn stop_gpu_helper(state_dir: &Path, prefix: &Path) {
    crate::boot::mtlvk::stop_all(state_dir, Some(prefix));
}

/// Stops a phone's container only (the dirs the running boot really uses, from its status).
fn stop_container(inst: &Instance, st: Option<&Status>) -> Result<()> {
    // a retail device has none: its own stop (the simulator's took its frame ring and left it running)
    if inst.retail.is_some() {
        return crate::retail::stop(inst);
    }
    let state_dir = st.map(|s| s.state_dir.clone()).unwrap_or_else(|| inst.state_dir.clone());
    let prefix = st.map(|s| s.prefix.clone()).unwrap_or_else(|| inst.prefix.clone());
    // a paused phone's darlingserver must answer darling shutdown
    crate::pause::thaw(&state_dir);
    crate::boot::stop(&inst.dir, &state_dir, &prefix, true)
}

/// Log sources of a phone: its job logs, the per-process translator logs of its prefix, the boot's state files.
pub fn log_sources(inst: &Instance, st: Option<&Status>) -> Vec<crate::logs::Src> {
    use crate::logs::Src;
    let (state_dir, prefix) = match st {
        Some(s) => (s.state_dir.clone(), s.prefix.clone()),
        None => (inst.state_dir.clone(), inst.prefix.clone()),
    };
    // one mtlvk log per GPU this state dir's boots started a helper on (mtlvk<key>.log; auto's is mtlvk.log)
    let mut gpu_logs: Vec<PathBuf> = crate::gpu::pidfiles_in(&state_dir).into_iter().map(|p| p.with_extension("log")).filter(|p| p.file_name() != Some(std::ffi::OsStr::new("mtlvk.log"))).collect();
    gpu_logs.insert(0, crate::rundir::sockets(&state_dir).join("mtlvk.log"));
    // a retail device: ikernel's and gpu-host's logs, launchd's in the device, openurl's in its data
    if inst.retail.is_some() {
        return vec![
            Src::Dir("System", crate::devlife::data(&inst.dir).join("var/log")),
            Src::File("Boot", "start", boot_log(inst)),
            Src::File("Boot", "ikernel", state_dir.join("ikernel.log")),
            Src::File("Boot", "launchd", crate::retail::guest::at_root(&inst.dir, "/private/var/log/com.apple.xpc.launchd/launchd.log")),
            Src::File("Graphics", "gpu-host", state_dir.join("gpu-host.log")),
        ];
    }
    let mut v = vec![
        Src::Dir("System", inst.log_dir.clone()),
        Src::Dir("Translator", prefix.join("private/var/tmp/x86sim-a64")),
        Src::File("Boot", "start", boot_log(inst)),
        Src::File("Boot", "launchd_sim", state_dir.join("lsim.out")),
        Src::File("Boot", "launchd", state_dir.join("launchd.log")),
        Src::File("Boot", "pre-translate", state_dir.join("aot-status.txt")),
        Src::File("Memory", "jetsam", state_dir.join("jetsam.log")),
    ];
    v.extend(gpu_logs.into_iter().map(|p| Src::File("Graphics", "mtlvk", p)));
    v
}

// ---- rename / delete ----

/// Gives a phone a new display name (<device>/name).
pub fn rename(inst: &Instance, name: &str) -> Result<()> {
    let n = name.trim();
    anyhow::ensure!(!n.is_empty(), "the name is empty");
    anyhow::ensure!(n.chars().count() <= 60, "the name is too long");
    std::fs::write(inst.dir.join("name"), format!("{n}\n"))?;
    Ok(())
}

fn darlingserver_uses(prefix: &Path) -> bool {
    crate::boot::container::darlingserver(prefix).is_some()
}

/// What `delete` removes (for the confirmation and the MCP/CLI): the device dir and, when they are this phone's own,
/// its Darling prefix, state dir, frame ring and boot log.
pub fn delete_plan(inst: &Instance) -> Vec<PathBuf> {
    let mut v = vec![inst.dir.clone()];
    let sfx = inst.id.strip_prefix("device-a64").unwrap_or("");
    if inst.is_default || sfx.is_empty() {
        return v;
    }
    if inst.prefix == own_prefix(&inst.id) && inst.prefix.exists() {
        // Keep the device discoverable for a retry if removing its prefix fails.
        v.insert(0, inst.prefix.clone());
    }
    let own_state = repo_root().join("var").join(format!("run-a64{sfx}"));
    if inst.state_dir == own_state && inst.state_dir.exists() {
        v.push(inst.state_dir.clone());
    }
    // (the GPU helper this phone started may serve others still: without its socket they could not get a new one either)
    let sockets = crate::rundir::sockets(&inst.state_dir);
    if sockets.exists() && !crate::boot::mtlvk::serves_others(&sockets, Some(&inst.prefix)) {
        v.push(sockets);
    }
    for ring in [inst.ring.clone(), ring_for(&inst.id)] {
        if ring.exists() && !v.contains(&ring) {
            v.push(ring);
        }
    }
    let link = PathBuf::from("/dev/shm").join(crate::rundir::ring_name(&inst.id));
    if link.symlink_metadata().is_ok() {
        v.push(link);
    }
    if boot_log(inst).exists() {
        v.push(boot_log(inst));
    }
    v
}

/// Removes a phone that is off. The default phone (its dirs are the scripts' defaults) is never removed, nor a dir a
/// running container uses.
pub fn delete(inst: &Instance, st: Option<&Status>) -> Result<()> {
    anyhow::ensure!(!inst.is_default, "the main device can't be removed");
    anyhow::ensure!(st.is_none_or(|s| s.phase == Phase::Off && s.launchd_pid.is_none()), "stop {} first", inst.name);
    anyhow::ensure!(inst.dir.starts_with(repo_root().join("var")) && inst.id.starts_with("device-a64") && inst.id != "device-a64", "not a device dir: {}", inst.dir.display());
    let plan = delete_plan(inst);
    for p in &plan {
        anyhow::ensure!(!(p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("a64prefix")) && darlingserver_uses(p)), "{} is in use", p.display());
    }
    // the state dir's `device` file must name this phone (another boot may have borrowed it)
    for p in &plan {
        if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("run-a64")) {
            let dev = crate::fsx::read(&format!("{}/device", p.display()));
            anyhow::ensure!(dev.trim().is_empty() || inst.is_dir(dev.trim()), "{} belongs to {}", p.display(), dev.trim());
        }
    }
    // (a folder that is gone already: a phone that ran on after its folder went, `orphan`)
    for p in plan.iter().filter(|p| p.symlink_metadata().is_ok()) {
        let r = if !p.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            std::fs::remove_file(p)
        } else if (p == &inst.prefix && *p == own_prefix(&inst.id)) || p == &inst.dir {
            // (a retail device's Data volume, and its overlay's work folder, hold folders without the owner's write permission)
            remove_own_tree(p)
        } else {
            std::fs::remove_dir_all(p)
        };
        r.with_context(|| format!("removing {}", p.display()))?;
    }
    if let Some(d) = inst.ring.parent() {
        crate::mksimdevice::remove_sockets(d, &inst.udid);
    }
    // its watch / iPhone pairs go with it (as Xcode drops a deleted simulator's pairs)
    for p in crate::pairs::list().into_iter().filter(|p| !inst.udid.is_empty() && p.peer_of(&inst.udid).is_some()) {
        if let Err(e) = crate::pairs::unpair(&p.id) {
            tracing::warn!(device = %inst.name, "removing {}'s pair {}: {e:#}", inst.name, p.id);
        }
    }
    Ok(())
}

/// Feature or boot settings changed after this boot started (by the hub, the CLI or the MCP server): a restart
/// applies them.
pub fn needs_restart(inst: &Instance, st: Option<&Status>) -> bool {
    let Some(boot) = st.filter(|s| s.phase != Phase::Off).and_then(|s| s.boot_time) else { return false };
    let mtime = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64());
    [crate::features::profile_path(&inst.dir), settings_path(&inst.dir)].into_iter().filter_map(mtime).any(|t| t > boot + 1.0)
}

#[cfg(test)]
mod orphan_tests {
    use super::*;

    #[test]
    fn a_zombie_is_no_process_of_a_phone() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        let zombie = || crate::boot::proc::Proc(pid).zombie();
        for _ in 0..500 {
            if zombie() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(zombie());
        assert!(!scan_pids(std::iter::once(pid)).contains_key(&pid));
        child.wait().unwrap();
        assert!(scan_pids(std::iter::once(std::process::id())).contains_key(&std::process::id()));
    }

    #[test]
    fn watching_a_boot_samples_cpu_without_memory() {
        let mut mon = Monitor::default();
        let t = std::time::Instant::now();
        let mut r = ProcRow { comm: "lsd".into(), ppid: 1, cmd: String::new(), pgid: 0, ticks: 500, start_ticks: 0 };
        assert_eq!(mon.sample(42, &r, t, 100.0, 0.0, None, 0.0), (0.0, 0.0));
        r.ticks += 50;
        assert_eq!(mon.sample(42, &r, t + std::time::Duration::from_secs(2), 100.0, 0.0, None, 0.0), (25.0, 0.0));
        assert!(mon.pss.is_empty());
    }

    #[test]
    fn a_fork_of_launchd_does_not_start_a_new_boot() {
        let dirs = ["/var/device-a64-qa".to_string()];
        let row = || ProcRow { comm: "launchd_sim".into(), ppid: 10, cmd: crate::devlife::launchd_marker(&dirs[0]), pgid: 0, ticks: 0, start_ticks: 0 };
        let mut rows = HashMap::from([(123, row()), (124, row())]);
        // Put the child first in this snapshot regardless of the hash seed.
        let mut order = rows.keys().copied();
        let child = order.next().unwrap();
        let parent = order.next().unwrap();
        rows.get_mut(&child).unwrap().ppid = parent;
        assert_eq!(launchd_in(&rows, &dirs), Some(parent));
        // The same process name for a different device must not rule out a match.
        rows.get_mut(&parent).unwrap().cmd = crate::devlife::launchd_marker("/var/device-a64-other");
        assert_eq!(launchd_in(&rows, &dirs), Some(child));
    }

    #[test]
    fn readiness_requires_both_the_right_device_and_its_input_process() {
        let row = |comm: &str, ppid, cmd: &str| ProcRow { comm: comm.into(), ppid, cmd: cmd.into(), pgid: 0, ticks: 0, start_ticks: 0 };
        let dirs = ["/var/device-a64-qa".to_string(), "/real/var/device-a64-qa".to_string()];
        let mut rows = HashMap::from([(123, row("launchd_sim", 10, "/Volumes/SystemRoot/real/var/device-a64-qa/data/var/run/launchd_bootstrap.plist"))]);
        assert!(!scope_matches(&rows, &dirs));
        rows.insert(124, row("backboardd", 456, ""));
        assert!(!scope_matches(&rows, &dirs));
        rows.insert(124, row("backboardd", 123, ""));
        // its darlingserver outside the scope (a partial join): the prefix would be a guess
        assert!(!scope_matches(&rows, &dirs));
        rows.insert(10, row("mldr", 9, ""));
        assert!(!scope_matches(&rows, &dirs));
        rows.insert(9, row("darlingserver", 1, ""));
        assert!(scope_matches(&rows, &dirs));
        assert!(!scope_matches(&rows, &["/real/var/device-a64-q".into()]));
        assert!(!scope_matches(&rows, &["/real/var/device-a64-other".into()]));
    }

    /// #402: a phone with no live scope is off without a /proc scan unless something of it may run: its prefix's
    /// recorded darlingserver, or a boot's claim
    #[test]
    fn readiness_scans_only_for_phones_that_may_run() {
        let dir = crate::aot::scratch().join(format!("t402-{}", std::process::id()));
        let (dev, prefix) = (dir.join("var/device-a64-t402"), dir.join("a64prefix-t402"));
        std::fs::create_dir_all(dev.join("data")).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(dev.join("sim.env"), "SIMULATOR_UDID=X\n").unwrap();
        let mut inst = load(&dev);
        (inst.prefix, inst.state_dir) = (prefix.clone(), dir.join("var/run-a64-t402"));
        let forms = inst.dir_forms();
        let limits_off = std::env::var("X86SIM_LIMITS").as_deref() == Ok("0");
        assert_eq!(may_run(&inst, &forms, &Default::default()), limits_off, "nothing of it runs");
        if !limits_off {
            let (_, rows) = readiness_snapshot(std::slice::from_ref(&inst));
            assert!(rows.is_empty(), "an off phone needs no process table");
        }
        // .init.pid naming a process that is no darlingserver of this prefix (this test)
        std::fs::write(prefix.join(".init.pid"), format!("{}\n", std::process::id())).unwrap();
        assert_eq!(may_run(&inst, &forms, &Default::default()), limits_off);
        let real = std::fs::canonicalize(&dev).unwrap().display().to_string();
        assert!(may_run(&inst, &forms, &std::collections::HashSet::from([real])), "a boot let through and starting");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// One name for a device without a `name` file, wherever it shows: made from a device-a64* folder's suffix, else
    /// the folder's own
    #[test]
    fn device_name_falls_back_alike() {
        let d = crate::aot::scratch().join(format!("tname-{}", std::process::id()));
        for (folder, want) in [("device-a64", "Main device"), ("device-a64-probe", "Probe"), ("device-a64-b", "Device B"), ("elsewhere", "elsewhere")] {
            std::fs::create_dir_all(d.join(folder)).unwrap();
            assert_eq!(device_name(&d.join(folder)), want);
        }
        std::fs::write(d.join("device-a64-probe/name"), "QA phone\n").unwrap();
        assert_eq!(device_name(&d.join("device-a64-probe")), "QA phone");
        assert_eq!(crate::xctest::device_name(&d.join("device-a64-b")), "Device B");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// #293: a member folder left half made (only data/: no sim.env) is no device the list shows, but stop / device
    /// delete find it by its folder or name; once it is a device again it is not one
    #[test]
    fn half_made_folders() {
        let id = format!("device-a64-t293o-{}", std::process::id());
        let dir = repo_root().join("var").join(&id);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        assert_eq!(orphan(&id, false), Some(dir.clone()));
        assert_eq!(orphan(id.strip_prefix("device-a64-").unwrap(), false), Some(dir.clone()));
        assert_eq!(orphan(&dir.display().to_string(), false), Some(dir.clone()));
        // nothing runs it: not one to stop
        assert_eq!(orphan(&id, true), None);
        assert!(!orphans().contains(&dir));
        // never a folder elsewhere, nor the main device's
        assert_eq!(orphan(&format!("/nonexistent-x86sim/{id}"), false), None);
        assert_eq!(orphan("device-a64", false), None);
        assert!(find(&id).is_none());
        std::fs::write(dir.join("sim.env"), "SIMULATOR_UDID=X\n").unwrap();
        assert_eq!(orphan(&id, false), None);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(orphan(&id, false), None);
    }

    #[test]
    fn prefix_reset_removes_the_read_only_mobile_directory() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let id = format!("device-a64-test-readonly-{}", std::process::id());
        let prefix = own_prefix(&id);
        std::fs::create_dir_all(prefix.parent().unwrap()).unwrap();
        std::fs::create_dir(&prefix).unwrap();
        let mobile = prefix.join("var/mobile");
        std::fs::create_dir_all(mobile.join("Library")).unwrap();
        symlink("/nonexistent", mobile.join("Media")).unwrap();
        std::fs::set_permissions(&mobile, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(reset_prefix(&id).unwrap(), None);
        assert!(!prefix.exists());
    }

    #[test]
    fn prefix_cleanup_does_not_change_link_targets() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = std::env::temp_dir().join(format!("x86sim-prefix-links-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let real = root.join("real");
        let mobile = real.join("var/mobile");
        std::fs::create_dir_all(&mobile).unwrap();
        std::fs::write(mobile.join("keep"), b"test").unwrap();
        std::fs::set_permissions(&mobile, std::fs::Permissions::from_mode(0o555)).unwrap();
        let prefix = root.join("prefix");
        for part in ["", "var", "var/mobile"] {
            let link = if part.is_empty() { prefix.clone() } else { prefix.join(part) };
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(real.join(part), link).unwrap();
            remove_own_tree(&prefix).unwrap();
            assert!(!prefix.exists());
            assert_eq!(std::fs::metadata(&mobile).unwrap().permissions().mode() & 0o777, 0o555);
            assert_eq!(std::fs::read(mobile.join("keep")).unwrap(), b"test");
        }
        std::fs::set_permissions(mobile, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// #296: overlayfs's work folder of the userns mode (<workdir>/private/work/work, mode 000, with a folder in it)
    #[test]
    fn own_tree_without_permissions_goes() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("x86sim-workdir-{}", std::process::id()));
        let w = d.join("private/work/work");
        std::fs::create_dir_all(w.join("x/y")).unwrap();
        std::os::unix::fs::symlink("/", w.join("x/root")).unwrap();
        std::fs::set_permissions(w.join("x"), std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::set_permissions(&w, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(std::fs::remove_dir_all(&d).is_err());
        remove_own_tree(&d).unwrap();
        assert!(d.symlink_metadata().is_err());
    }

    #[test]
    fn prefix_reset_only_of_own_folders() {
        assert!(reset_prefix("device-a64").is_err());
        assert!(reset_prefix("device-a64-../x").is_err());
        assert!(reset_prefix("other").is_err());
        assert_eq!(reset_prefix(&format!("device-a64-t293p-none-{}", std::process::id())).unwrap(), None);
    }
}

#[cfg(test)]
mod models2_tests {
    #[test]
    fn duo_inner_display() {
        let d = super::inner_display("iPhone19,4", std::path::Path::new("/run/user/1/x86sim-a64-d-simfb.ring")).expect("Duo has an inner screen");
        assert_eq!((d.id, d.size, d.rotation, d.upright()), (3, (2007, 2853), 270, (2853, 2007)));
        assert_eq!(d.ring, std::path::PathBuf::from("/run/user/1/x86sim-a64-d-simfb-3.ring"));
        assert!(super::inner_display("iPhone18,3", std::path::Path::new("/x.ring")).is_none());
    }

    #[test]
    fn same_path_through_a_symlinked_state_dir() {
        // a worktree's var -> the main var: one socket, two spellings (Load 1: its mtlvk was stopped as unused)
        let t = std::env::temp_dir().join(format!("x86sim-samepath-{}", std::process::id()));
        let real = t.join("main/var/run-a64-p");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(t.join("wt")).unwrap();
        std::os::unix::fs::symlink(t.join("main/var"), t.join("wt/var")).unwrap();
        std::fs::write(real.join("mtlvk.sock"), b"").unwrap();
        let (a, b) = (real.join("mtlvk.sock"), t.join("wt/var/run-a64-p/mtlvk.sock"));
        assert!(crate::boot::proc::same_path(&a, &b));
        assert!(crate::boot::proc::same_path(&real.join("gone.sock"), &t.join("wt/var/run-a64-p/gone.sock"))); // unlinked
        assert!(!crate::boot::proc::same_path(&a, &real.join("mtlvk-cpu.sock")));
        std::fs::remove_dir_all(&t).unwrap();
    }
}

#[cfg(test)]
mod shared_pss_tests {
    use super::*;

    /// #294: readings other processes made are taken while young, by pid and start time; saving merges and drops
    /// old ones
    #[test]
    fn readings_are_shared_while_young() {
        let d = std::env::temp_dir().join(format!("x86sim-pss-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("x86sim-pss.txt");
        let now = crate::now();
        std::fs::write(&path, format!("10 500 120.5 {:.1}\n11 600 50.0 {:.1}\njunk\n", now - 3.0, now - 300.0)).unwrap();
        let s = SharedPss { path: path.clone(), map: SharedPss::parse(&crate::fsx::read(&path)), fresh: vec![], every: 0.0 };
        let ttl = PSS_EVERY.as_secs_f64();
        assert!(s.get((10, 500), now, ttl).is_some_and(|(v, age)| v == 120.5 && (2.0..4.0).contains(&age)));
        // another process at that pid (a new start time), a stale reading: read again
        assert!(s.get((10, 501), now, ttl).is_none() && s.get((11, 600), now, ttl).is_none());
        let mut s = s;
        s.fresh.push(((12, 700), (8.0, now)));
        s.save(now, 0.0);
        let text = crate::fsx::read(&path);
        let back = SharedPss::parse(&text);
        assert!(back.contains_key(&(10, 500)) && back.contains_key(&(12, 700)) && !back.contains_key(&(11, 600)), "{back:?}");
        // #308: the writer's re-read interval goes with its readings (another process takes them for that long)
        assert_eq!(SharedPss::every_of(&text), 12.0);
        assert_eq!(SharedPss::every_of("# every 900\n"), PSS_MAX.as_secs_f64());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A command that polled one phone keeps the readings of all the others, and how long they stand
    #[test]
    fn one_phones_reading_keeps_the_others() {
        let d = std::env::temp_dir().join(format!("x86sim-pss-all-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("x86sim-pss.txt");
        let now = crate::now();
        let others: String = (0..1000).map(|p| format!("{p} 5 1.0 {:.1}\n", now - 100.0)).collect();
        std::fs::write(&path, format!("# every 120.0\n{others}")).unwrap();
        SharedPss { path: path.clone(), map: HashMap::new(), fresh: vec![((2000, 5), (8.0, now))], every: 120.0 }.save(now, 0.0003);
        let text = crate::fsx::read(&path);
        assert!(SharedPss::parse(&text).len() == 1001 && SharedPss::every_of(&text) > 119.0, "{}", &text[..20]);
        // one that read them all sets it
        let all = (0..1001).map(|p| ((p, 5), (8.0, now))).collect();
        SharedPss { path: path.clone(), map: HashMap::new(), fresh: all, every: 120.0 }.save(now, 0.0003);
        assert!(SharedPss::every_of(&crate::fsx::read(&path)) < 16.0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn lookup_prefers_folder_then_name_then_suffix() {
        let var = std::env::temp_dir().join(format!("x86sim-lookup-{}", std::process::id()));
        let make = |s: &str, name: &str| {
            let dir = var.join(format!("device-a64-{s}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("sim.env"), "").unwrap();
            std::fs::write(dir.join("name"), name).unwrap();
            dir
        };
        let a = make("one", " QA\n");
        let b = make("qa", "device-a64-one");
        assert_eq!(matching_dirs(&var, "device-a64-one"), [a.clone()]);
        assert_eq!(matching_dirs(&var, "qA"), [a]);
        assert_eq!(matching_dirs(&var, "ONE"), [var.join("device-a64-one")]);
        assert_eq!(matching_dirs(&var, "DEVICE-A64-ONE"), [b.clone()]);
        make("other", "qa");
        assert_eq!(matching_dirs(&var, "QA").len(), 2);
        let unnamed = make("test-phone", "");
        assert_eq!(matching_dirs(&var, "Test Phone"), [unnamed]);
        std::fs::remove_file(b.join("sim.env")).unwrap();
        assert!(matching_dirs(&var, "DEVICE-A64-ONE").is_empty());
        assert!(matching_dirs(&var, "limits").is_empty());
        // by_id's: the folder only, never a name
        assert_eq!(id_dir(&var, "device-a64-one"), Some(var.join("device-a64-one")));
        assert_eq!(id_dir(&var, "QA"), None);
        assert_eq!(id_dir(&var, "device-a64-qa"), None);
        assert_eq!(id_dir(&var, "device-a64-one/../device-a64-other"), None);
        std::fs::remove_dir_all(var).unwrap();
    }

    /// #308: a page's poll may take the hub's shared /proc snapshot; outside one (an action) every scan is fresh
    #[test]
    fn showing_is_per_call() {
        assert!(!is_showing());
        let inner = showing(|| (is_showing(), showing(is_showing), std::thread::spawn(is_showing).join().unwrap()));
        // nested keeps it, another thread does not inherit it, and it ends with the call
        assert_eq!(inner, (true, true, false));
        assert!(!is_showing());
    }
}
