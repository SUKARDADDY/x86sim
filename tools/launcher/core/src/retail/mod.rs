//! Retail devices (experimental): Apple's unmodified device firmware (iPhone, iPad, Apple Watch, Apple TV, HomeView,
//! Mac; not the Simulator runtime) on x86Sim, beside the simulator devices. iDroid's `ikernel` (external/idroid,
//! x86sim's fork) stands in for XNU and runs the firmware's own processes as Linux processes; their arm64 code runs
//! under dynarmic (external/dynarmic). docs/RETAIL.md has the whole picture.
//!
//! - **Firmware** (`x86sim firmware fetch`): the members of Apple's restore IPSW a boot needs (the System volume, the
//!   OS cryptex, the device tree), fetched by HTTP range from Apple's CDN ([`ipsw`]), then prepared once by iDroid's
//!   `fwprep install` into `runtimes/retail/<firmware>/root`: the System volume with a Data volume template. Shared
//!   by every device of that firmware and never written after.
//! - **A device** is a folder `var/device-a64-<name>` like a simulator device's, with `retail.json` naming its
//!   firmware. Its Data volume (and whatever else it writes) is an overlay over the shared root: `volume/upper`,
//!   mounted at `root/` in the boot's own user and mount namespace ([`run`]). `sim.env` carries the screen and the
//!   ring, as for a simulator device, so the hub, screenshots and the stream read it the same way.
//! - **A boot** (`x86sim ctl retail run DIR`, named [`COMM`]) is one process: it mounts the overlay, starts ikernel
//!   as pid 1 of a PID namespace of its own (stopping the boot ends every process of the device), and bridges
//!   ikernel's panel link to x86Sim's surfaces ([`panel`]): frames into the device's frame ring, the simhid text
//!   commands from `data/simhid.sock` into touches and buttons.
pub mod audio;
pub mod guest;
pub mod install;
pub mod ipsw;
pub(crate) mod libav;
pub mod net;
pub mod panel;
pub mod run;
pub mod video;

use crate::aot::repo_root;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The comm of a retail boot ([`run`]): the process the launcher finds a running retail device by (with the device
/// folder in its command line), as it finds a simulator device by its launchd_sim
pub const COMM: &str = "x86sim-retail";

/// A device's marker file: it is a retail device, of this firmware
pub const MARKER: &str = "retail.json";

/// The guest's Metal driver a firmware takes, of build/retail.sh's gpu/ (reims-graphics.bundle built for each platform)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Driver {
    /// iOS and iPadOS
    Phone,
    Watch,
    Mac,
    /// the watch's, made tvOS's by `fwprep tv-graphics` (Apple TV, HomeView)
    Tv,
    /// the watch's, made visionOS's the same way
    Vision,
}

impl Driver {
    /// Its folder under [`gpu_dir`]
    pub fn folder(self) -> &'static str {
        match self {
            Driver::Phone => "reims-graphics.bundle",
            Driver::Watch => "watch/reims-graphics.bundle",
            Driver::Mac => "mac/reims-graphics.bundle",
            Driver::Tv => "tv/reims-graphics.bundle",
            Driver::Vision => "vision/reims-graphics.bundle",
        }
    }
}

/// A firmware x86Sim knows how to fetch and boot
#[derive(Debug, Clone, Copy)]
pub struct Firmware {
    /// "iPhone14,7"
    pub model_id: &'static str,
    /// "iPhone 14"
    pub model: &'static str,
    /// "iOS"
    pub system: &'static str,
    pub version: &'static str,
    pub build: &'static str,
    /// Apple's restore IPSW, or the full update of a device Apple publishes none for (Apple TV: an `.aea`, fetched whole)
    pub url: &'static str,
    /// the members a boot needs: path in the IPSW, compressed size (checked against the IPSW's directory); of a full
    /// update, the update itself and its size
    pub members: &'static [(&'static str, u64)],
    /// what it takes on disk once prepared, in GB (measured with fwprep install, 2026-12-22)
    pub disk_gb: u32,
    /// the panel: pixels, scale
    pub screen: (u32, u32),
    pub scale: f32,
    pub driver: Driver,
    /// its home screen program, whose translations of the shared cache are saved for the next boots (ikernel --jit-cache)
    pub trainer: &'static str,
}

/// The firmwares x86Sim knows (iDroid's fwprep knows how to prepare these: tools/fwprep `firmwares2731`)
pub const FIRMWARES: &[Firmware] = &[
    Firmware {
        model_id: "iPhone14,7",
        model: "iPhone 14",
        system: "iOS",
        version: "27.3.1",
        build: "24C101",
        url: "https://updates.cdn-apple.com/2026FallFCS/991bb617-e029-4f55-b750-b7481b36af1e/iPhone14,7_27.3.1_24C101_Restore.ipsw",
        members: &[("Firmware/all_flash/DeviceTree.d27ap.im4p", 51588), ("141-82350-115.dmg", 9162870), ("141-81792-113.dmg.aea", 2483027968), ("141-80802-107.dmg.aea", 8455716864)],
        disk_gb: 22,
        screen: (1170, 2532),
        scale: 3.0,
        driver: Driver::Phone,
        trainer: "SpringBoard",
    },
    Firmware {
        model_id: "iPad14,1",
        model: "iPad mini (6th generation)",
        system: "iPadOS",
        version: "27.3.1",
        build: "24C101",
        url: "https://updates.cdn-apple.com/2026FallFCS/6c843025-0002-494a-8094-688dfca927a4/iPad_Fall_2021_27.3.1_24C101_Restore.ipsw",
        members: &[("Firmware/all_flash/DeviceTree.j310ap.im4p", 40095), ("141-82350-115.dmg", 9162870), ("141-80839-113.dmg.aea", 2483027968), ("141-81552-105.dmg.aea", 8120172544)],
        disk_gb: 21,
        screen: (1488, 2266),
        scale: 2.0,
        driver: Driver::Phone,
        trainer: "SpringBoard",
    },
    Firmware {
        model_id: "Watch7,1",
        model: "Apple Watch Series 9",
        system: "watchOS",
        version: "27.3.1",
        build: "24S320",
        url: "https://updates.cdn-apple.com/2026WinterFCS/fullrestores/142-82548/D1FC3C5C-02F6-4949-9365-72D7AB626A61/Watch7,1_27.3.1_24S320_Restore.ipsw",
        members: &[("Firmware/all_flash/DeviceTree.n207sap.im4p", 39629), ("141-82969-077.dmg.aea", 5033164800)],
        disk_gb: 12,
        screen: (352, 430),
        scale: 2.0,
        driver: Driver::Watch,
        trainer: "Carousel",
    },
    Firmware {
        model_id: "AppleTV14,1",
        model: "Apple TV 4K (3rd generation)",
        system: "tvOS",
        version: "27.3.1",
        build: "24K330",
        url: "https://updates.cdn-apple.com/2026FallFCS/34d43620-5439-480a-b8b6-1b97cd4690f5/com_apple_MobileAsset_SoftwareUpdate/84644fe77a035fdeb2e3631d223cffde200c96a229137a13fcbcfa386e2284ae.aea",
        members: &[("84644fe77a035fdeb2e3631d223cffde200c96a229137a13fcbcfa386e2284ae.aea", 4966055936)],
        disk_gb: 13,
        screen: (3840, 2160),
        scale: 2.0,
        driver: Driver::Tv,
        trainer: "PineBoard",
    },
    Firmware {
        model_id: "HomeAccessory17,1",
        model: "Apple HomeView",
        system: "HomeView Software",
        version: "27.3.1",
        build: "24V690",
        url: "https://updates.cdn-apple.com/2026FallFCS/139a9ff9-719c-46d2-a193-1d8fcbca0154/HomeAccessory17,1,HomeAccessory17,2_27.3.1_24V690_Restore.ipsw",
        members: &[("Firmware/all_flash/DeviceTree.j490ap.im4p", 48783), ("141-74088-085.dmg.aea", 7449083904)],
        disk_gb: 14,
        screen: (1088, 1088),
        scale: 2.0,
        driver: Driver::Tv,
        trainer: "BreadBoard",
    },
    Firmware {
        model_id: "MacBookAir10,1",
        model: "MacBook Air (M1)",
        system: "macOS",
        version: "27.3.1",
        build: "26C91",
        url: "https://updates.cdn-apple.com/2026FallFCS/b4fd2908-58c9-4027-b19b-0a631089ba22/UniversalMac_27.3.1_26C91_Restore.ipsw",
        members: &[("Firmware/all_flash/DeviceTree.j313ap.im4p", 43148), ("141-78526-093.dmg", 33372814), ("141-78703-092.dmg.aea", 2415919104), ("141-78788-090.dmg.aea", 11274289152)],
        disk_gb: 30,
        screen: (2560, 1600),
        scale: 2.0,
        driver: Driver::Mac,
        trainer: "WindowServer",
    },
    Firmware {
        model_id: "RealityDevice14,1",
        model: "Apple Vision Pro (M2)",
        system: "visionOS",
        version: "27.3.1",
        build: "24N340",
        url: "https://updates.cdn-apple.com/2026FallFCS/fe30979f-2cfd-4e84-be08-16a13cbae7a3/Apple_Vision_Pro_27.3.1_24N340_Restore.ipsw",
        members: &[("Firmware/all_flash/DeviceTree.n301ap.im4p", 47100), ("141-78498-080.dmg.aea", 12348030976)],
        disk_gb: 21,
        screen: (2732, 2048),
        scale: 2.0,
        driver: Driver::Vision,
        trainer: "SurfBoard",
    },
];

impl Firmware {
    /// Its folder name under runtimes/retail ("iPhone14-7_27.2.1_24B156"): no comma (overlayfs's options are
    /// comma-separated) and no colon (lowerdir's separator)
    pub fn id(&self) -> String {
        format!("{}_{}_{}", self.model_id.replace(',', "-"), self.version, self.build)
    }

    pub fn dir(&self) -> PathBuf {
        firmware_root().join(self.id())
    }

    /// The prepared System volume (with its Data volume template) every device of it boots on
    pub fn root(&self) -> PathBuf {
        self.dir().join("root")
    }

    /// The downloaded IPSW members (removed once prepared)
    pub fn download_dir(&self) -> PathBuf {
        self.dir().join("download")
    }

    /// Apple publishes no restore IPSW for it, only the full update, which is fetched whole (Apple TV)
    pub fn whole_update(&self) -> bool {
        self.url.ends_with(".aea")
    }

    /// What `fetch` downloads from Apple, in bytes
    pub fn download_bytes(&self) -> u64 {
        self.members.iter().map(|m| m.1).sum()
    }

    /// Free space a fetch needs: the download and the prepared system side by side, until the download goes
    pub fn needs_bytes(&self) -> u64 {
        self.download_bytes() + u64::from(self.disk_gb) * 1_000_000_000
    }

    /// Offered for new devices where the whole retail build is ([`offered`]). A Vision Pro does not reach its home
    /// screen yet (it waits for the headset's motors and cameras: docs/RETAIL.md), so it is kept, but not offered
    pub fn offerable(&self) -> bool {
        self.driver != Driver::Vision
    }

    /// What is said before a download starts (the hub's Add device, `x86sim firmware fetch`): experimental, and how much
    pub fn notice(&self) -> String {
        format!(
            "Experimental: Apple's own {} firmware, run by iDroid's ikernel. It downloads {:.1} GB from Apple and takes about {} GB on disk ({:.0} GB free while it is prepared).",
            self.system,
            self.download_bytes() as f64 / 1e9,
            self.disk_gb,
            self.needs_bytes() as f64 / 1e9
        )
    }

    /// Prepared: fwprep install finished (its own markers) and x86Sim's `.ready` after it
    pub fn ready(&self) -> bool {
        self.dir().join(".ready").is_file() && self.root().join(".system-volume").is_file()
    }

    /// Driven by a mouse, not fingers: a Mac (panel.rs)
    pub fn mouse(&self) -> bool {
        self.driver == Driver::Mac
    }

    /// "iOS 27.3.1"
    pub fn os(&self) -> String {
        format!("{} {}", self.system, self.version)
    }
}

/// runtimes/retail: the prepared firmwares (beside the simulator runtimes; never committed)
pub fn firmware_root() -> PathBuf {
    repo_root().join("runtimes/retail")
}

/// A firmware by its id, model ("iPhone 14", "iPhone14,7", any case), version or build
pub fn firmware(key: &str) -> Option<&'static Firmware> {
    // (also as `device models` lists it: "iPhone 14 (retail)")
    let k = key.trim().trim_end_matches("(retail)").trim();
    FIRMWARES.iter().find(|f| f.id() == k || f.model_id.eq_ignore_ascii_case(k) || f.model.eq_ignore_ascii_case(k) || f.build.eq_ignore_ascii_case(k) || f.version == k)
}

/// What `retail.json` holds
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Marker {
    /// the firmware's id (`Firmware::id`)
    pub firmware: String,
}

/// The firmware of a retail device (its `retail.json`), None for a simulator device
pub fn of_dir(dir: &Path) -> Option<&'static Firmware> {
    let m: Marker = serde_json::from_str(&std::fs::read_to_string(dir.join(MARKER)).ok()?).ok()?;
    FIRMWARES.iter().find(|f| f.id() == m.firmware)
}

/// `dir` is a retail device (whether or not x86Sim still knows its firmware)
pub fn is_retail(dir: &Path) -> bool {
    dir.join(MARKER).is_file()
}

/// A program of the retail build (build/retail.sh): `$X86SIM_<NAME>`, else the checkout's build/retail/target, else
/// the installed one
pub fn bin(name: &str) -> PathBuf {
    if let Some(p) = std::env::var_os(format!("X86SIM_{}", name.to_uppercase())) {
        return PathBuf::from(p);
    }
    let built = repo_root().join("build/retail/target").join(name);
    if built.is_file() {
        return built;
    }
    installed(&crate::aot::bin(), name).unwrap_or(built)
}

/// A program beside `x86sim`, or in the bin/ of the AppImage payload it belongs to
/// (`<payload>/tools/launcher/target/release/x86sim`: build/release/appimage.sh)
fn installed(x86sim: &Path, name: &str) -> Option<PathBuf> {
    let payload = x86sim.ancestors().nth(5).map(|root| root.join("bin"));
    [x86sim.parent().map(Path::to_path_buf), payload].into_iter().flatten().map(|d| d.join(name)).find(|p| p.is_file())
}

/// The whole retail build is here (build/retail.sh, and the AppImage's bin/ beside x86sim): also the guest's helpers
/// (guest/), without which a device has no DNS, no installer and no sound. Where they are missing no retail device is
/// offered and no firmware fetched; a device that exists goes on working.
pub fn complete() -> bool {
    has_helpers(&bin("ikernel"))
}

fn has_helpers(ikernel: &Path) -> bool {
    ikernel.is_file() && ikernel.with_file_name("guest").is_dir()
}

/// The firmwares offered for new devices ([`Firmware::offerable`])
pub fn offered() -> impl Iterator<Item = &'static Firmware> {
    FIRMWARES.iter().filter(|f| f.offerable() && complete())
}

/// Where a firmware's saved translations go (ikernel --jit-cache): the scratch, as a runtime's JIT cache
/// (`sim::jc_for`); shared by every device of the firmware. One per rendering: ikernel patches the shared cache's code
/// differently for the GPU than for software rendering
pub fn jit_cache_dir(fw: &Firmware, gpu: bool) -> PathBuf {
    crate::aot::scratch().join(format!("retail-jc-{}-{}", fw.id(), if gpu { "gpu" } else { "cpu" }))
}

/// The GPU part of the retail build (build/retail.sh): bin/gpu-host, lib/libreims_vgpu.so, reims-graphics.bundle
pub fn gpu_dir() -> PathBuf {
    bin("ikernel").parent().map(|d| d.join("gpu")).unwrap_or_default()
}

/// The host GPU a retail device draws on, None for software rendering: X86SIM_RETAIL_GPU=0 (never) or 1 (whatever
/// the device's setting finds), else the device's GPU setting (`x86sim gpu`, as its simulator phones'), where the
/// GPU build is there and the setting finds a GPU (not `cpu`: on lavapipe ikernel's own software rendering is faster)
pub fn gpu_for(inst: &crate::instance::Instance) -> Option<crate::gpu::Gpu> {
    let env = std::env::var("X86SIM_RETAIL_GPU").unwrap_or_default();
    if env == "0" || !gpu_dir().join("bin/gpu-host").is_file() || !of_dir(&inst.dir).is_some_and(|f| gpu_dir().join(f.driver.folder()).is_dir()) {
        return None;
    }
    let want = crate::instance::load_settings(&inst.dir).gpu;
    // (no list, e.g. no mtlvk to ask: said, as the boot then draws on the CPU)
    let list = crate::gpu::list().map_err(|e| eprintln!("retail: no GPU list ({e:#}): software rendering")).ok()?;
    let g = crate::gpu::resolve(&want, &list)?.clone();
    (g.kind != "cpu" || env == "1").then_some(g)
}

/// A device's paths
pub struct Paths {
    /// where the device sees its file system: the overlay's mount point (empty outside the boot's namespace)
    pub root: PathBuf,
    pub upper: PathBuf,
    pub work: PathBuf,
    /// ikernel's panel link (a Unix socket it serves; in the run dir: a socket path must be short)
    pub panel: PathBuf,
    pub audio: PathBuf,
    /// the boot's record: "pid:start" of the [`COMM`] process
    pub pidfile: PathBuf,
    pub log: PathBuf,
}

pub fn paths(inst_dir: &Path, id: &str, state_dir: &Path) -> Paths {
    let run = crate::rundir::run_dir();
    Paths {
        root: inst_dir.join("root"),
        upper: inst_dir.join("volume/upper"),
        work: inst_dir.join("volume/work"),
        panel: run.join(format!("x86sim-{id}-panel.sock")),
        audio: run.join(format!("x86sim-{id}-audio.sock")),
        pidfile: state_dir.join("retail.pid"),
        log: state_dir.join("ikernel.log"),
    }
}

/// The boot of a retail device that runs now: its [`COMM`] process, checked by its start time and command line
pub fn boot_pid(state_dir: &Path, dir: &Path) -> Option<u32> {
    let id: crate::boot::proc::ProcId = std::fs::read_to_string(state_dir.join("retail.pid")).ok()?.trim().parse().ok()?;
    if !id.alive() {
        return None;
    }
    let p = crate::boot::proc::Proc(id.pid);
    let forms = dir_forms(dir);
    (p.comm() == COMM && p.argv().iter().any(|a| forms.contains(a))).then_some(id.pid)
}

fn dir_forms(dir: &Path) -> Vec<String> {
    let mut v = vec![dir.display().to_string()];
    let c = crate::devlife::realpath(dir).display().to_string();
    if c != v[0] {
        v.push(c);
    }
    v
}

/// A process row is the boot of one of these device folders (`instance::launchd_in`'s test for a retail device)
pub fn is_boot(comm: &str, cmdline: &str, dirs: &[String]) -> bool {
    comm == COMM && cmdline.split_whitespace().any(|a| dirs.iter().any(|d| d == a))
}

/// A new retail device: var/device-a64-<name>, of `fw`. Its Data volume starts as the firmware's (copied on write),
/// with a disk image of its own and, at its first boot, a device identity of its own (ikernel makes one).
pub fn create(fw: &Firmware, name: Option<&str>) -> Result<PathBuf> {
    if !fw.ready() {
        bail!("{} ({}) is not downloaded: x86sim firmware fetch {}", fw.model, fw.os(), fw.model_id);
    }
    let name = name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(fw.model);
    let var = repo_root().join("var");
    let slug = crate::devlife::slug(name);
    anyhow::ensure!(!slug.is_empty(), "{name:?}: no letters or digits to name a folder by");
    let dev = var.join(format!("device-a64-{slug}"));
    if dev.exists() {
        bail!("{} exists", dev.display());
    }
    std::fs::create_dir_all(dev.join("data"))?;
    let r = (|| -> Result<()> {
        std::fs::write(dev.join(MARKER), serde_json::to_string_pretty(&Marker { firmware: fw.id() })? + "\n")?;
        for (f, v) in [("model", fw.model), ("name", name)] {
            std::fs::write(dev.join(f), format!("{v}\n"))?;
        }
        for d in ["root", "volume/upper", "volume/work", "disks"] {
            std::fs::create_dir_all(dev.join(d))?;
        }
        // the disk the Data volume's APFS container is on (fwprep's makeDisk formatted the firmware's with the
        // firmware's own newfs_apfs); sparse, 128 GB
        let disk = fw.dir().join("disks/disk0s1");
        if disk.is_file() {
            let ok = std::process::Command::new("cp").args(["--sparse=always"]).arg(&disk).arg(dev.join("disks/disk0s1")).status()?.success();
            anyhow::ensure!(ok, "copying {} failed", disk.display());
        }
        let id = dev.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let ring = crate::instance::ring_for(&id);
        let udid = new_udid();
        let env = [
            ("SIMULATOR_MODEL_IDENTIFIER", fw.model_id.to_string()),
            ("SIMULATOR_MAINSCREEN_WIDTH", fw.screen.0.to_string()),
            ("SIMULATOR_MAINSCREEN_HEIGHT", fw.screen.1.to_string()),
            ("SIMULATOR_MAINSCREEN_SCALE", fw.scale.to_string()),
            ("SIMULATOR_UDID", udid),
            ("SIMFB_RING", format!("{}{}", crate::rundir::DARLING_VIEW, ring.display())),
        ];
        let text: String = env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        std::fs::write(dev.join("sim.env"), text)?;
        Ok(())
    })();
    if let Err(e) = r {
        let _ = std::fs::remove_dir_all(&dev);
        return Err(e);
    }
    Ok(dev)
}

/// A UDID as CoreSimulator writes them (uppercase UUID v4)
fn new_udid() -> String {
    let mut b = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut f, &mut b);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = crate::hex(&b).to_uppercase();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// Starts a retail device's boot (`x86sim ctl retail run DIR`, detached); its pid
pub fn start(inst: &crate::instance::Instance) -> Result<u32> {
    let fw = of_dir(&inst.dir).with_context(|| format!("{}: its firmware is not one x86Sim knows", inst.dir.display()))?;
    anyhow::ensure!(fw.ready(), "{} ({}) is not downloaded: x86sim firmware fetch {}", fw.model, fw.os(), fw.model_id);
    anyhow::ensure!(bin("ikernel").is_file(), "{} is missing: make retail (build/retail.sh)", bin("ikernel").display());
    if boot_pid(&inst.state_dir, &inst.dir).is_some() {
        bail!("{} is running", inst.name);
    }
    // about 9 GB once at its Home Screen (docs/RETAIL.md)
    let avail = crate::limits::mem_available_mb();
    if avail > 0.0 && avail < RAM_MB as f64 && std::env::var("X86SIM_LIMITS").as_deref() != Ok("0") {
        bail!("not starting {}: {avail:.0} MB of memory available, a retail device takes about {RAM_MB} MB (X86SIM_LIMITS=0 starts it anyway)", inst.name);
    }
    std::fs::create_dir_all(&inst.state_dir)?;
    std::fs::write(inst.state_dir.join("device"), inst.dir.display().to_string())?;
    let log = std::fs::File::create(crate::instance::boot_log(inst))?;
    let mut cmd = std::process::Command::new(crate::aot::bin());
    cmd.args(["ctl", "retail", "run"]).arg(&inst.dir).current_dir(&inst.dir).stdin(std::process::Stdio::null()).stdout(log.try_clone()?).stderr(log);
    let pid = crate::boot::proc::spawn_detached(&mut cmd, true, true)?;
    tracing::debug!(device = %inst.name, pid, "retail boot started");
    Ok(pid)
}

/// What a retail device takes at its Home Screen, MB (the spike: 9.4 GB)
pub const RAM_MB: u64 = 9500;

/// Stops a retail device: its boot ends ikernel's PID namespace, every process of the device with it
pub fn stop(inst: &crate::instance::Instance) -> Result<()> {
    let Some(pid) = boot_pid(&inst.state_dir, &inst.dir) else { return Ok(()) };
    crate::boot::proc::end_if(&crate::boot::proc::Proc(pid), |p| p.comm() == COMM);
    let t0 = std::time::Instant::now();
    while boot_pid(&inst.state_dir, &inst.dir).is_some() {
        if t0.elapsed() > std::time::Duration::from_secs(15) {
            crate::boot::proc::kill(pid, libc::SIGKILL);
        }
        anyhow::ensure!(t0.elapsed() < std::time::Duration::from_secs(30), "{} did not stop", inst.name);
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(())
}

/// `x86sim firmware list --json`: the firmwares x86Sim can fetch, and which are here
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct FirmwareList {
    pub schema: crate::json::Schema<1>,
    pub firmwares: Vec<FirmwareRow>,
}

#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct FirmwareRow {
    /// its id: the folder under runtimes/retail, what `device create --retail --firmware` takes
    pub id: String,
    /// the model's identifier ("iPhone14,7")
    pub model_id: String,
    /// the model's name ("iPhone 14")
    pub model: String,
    /// "iOS 27.2.1"
    pub os: String,
    pub build: String,
    /// downloaded and prepared
    pub installed: bool,
    /// bytes on disk (0 when not installed)
    pub size_bytes: u64,
    /// the retail devices made of it
    pub devices: Vec<String>,
    /// Apple's restore IPSW it comes from
    pub url: String,
    /// what a fetch downloads from Apple, and what it takes on disk once prepared (GB)
    pub download_bytes: u64,
    pub disk_gb: u32,
    /// offered for new devices (a Vision Pro is not: it does not reach its home screen)
    pub offered: bool,
}

pub fn list() -> FirmwareList {
    let devs: Vec<crate::instance::Instance> = crate::instance::list();
    FirmwareList {
        firmwares: FIRMWARES
            .iter()
            .map(|f| FirmwareRow {
                id: f.id(),
                model_id: f.model_id.into(),
                model: f.model.into(),
                os: f.os(),
                build: f.build.into(),
                installed: f.ready(),
                size_bytes: if f.dir().exists() { crate::host::dir_size(&f.dir()) } else { 0 },
                devices: devs.iter().filter(|i| i.retail.as_deref() == Some(f.id().as_str())).map(|i| i.name.clone()).collect(),
                url: f.url.into(),
                download_bytes: f.download_bytes(),
                disk_gb: f.disk_gb,
                offered: f.offerable() && complete(),
            })
            .collect(),
        ..Default::default()
    }
}

/// Downloads and prepares a firmware (`x86sim firmware fetch`): the IPSW's members by range ([`ipsw::fetch`]),
/// then `fwprep install`. Progress lines go to `out`. Already prepared: nothing to do.
pub fn fetch(fw: &Firmware, out: &mut dyn std::io::Write) -> Result<()> {
    if fw.ready() {
        writeln!(out, "{} ({}) is already prepared: {}", fw.model, fw.os(), fw.root().display())?;
        return Ok(());
    }
    writeln!(out, "{}", fw.notice())?;
    can_fetch(fw)?;
    let (fwprep, ikernel, dl) = (bin("fwprep"), bin("ikernel"), fw.download_dir());
    writeln!(out, "downloading {} ({}, {}) from Apple: {:.1} GB", fw.model, fw.os(), fw.build, fw.download_bytes() as f64 / 1e9)?;
    if fw.whole_update() {
        let &[(name, size)] = fw.members else { bail!("{}: a full update is one file", fw.model) };
        fetch_whole(fw.url, &dl.join(name), size, out)?;
    } else {
        ipsw::fetch(fw.url, fw.members, &dl, out)?;
    }
    writeln!(out, "preparing {} (fwprep install)", fw.root().display())?;
    // fwprep install removes the root it makes first: a half-prepared one from an earlier try goes
    let st = std::process::Command::new(&fwprep)
        .args(["install", "-firmware"])
        .arg(&dl)
        .arg("-root")
        .arg(fw.root())
        .arg("-ikernel")
        .arg(&ikernel)
        .args(["-device", fw.model_id])
        .current_dir(fw.dir())
        .status()
        .context("fwprep install")?;
    anyhow::ensure!(st.success(), "fwprep install failed ({st})");
    std::fs::write(fw.dir().join(".ready"), format!("{}\n", fw.id()))?;
    // the members are not needed once prepared (fwprep removes the big images; the device tree stays small)
    let _ = std::fs::remove_dir_all(&dl);
    writeln!(out, "ready: {}", fw.root().display())?;
    Ok(())
}

/// Whether [`fetch`] can go ahead: the whole retail build is here, and room for the download and the prepared system
/// (less what an earlier try downloaded already)
pub fn can_fetch(fw: &Firmware) -> Result<()> {
    if !complete() {
        bail!("retail devices need the whole retail build (ikernel, fwprep and the guest's helpers), which this x86Sim does not have: `make retail` in a checkout (docs/RETAIL.md)");
    }
    for b in [bin("fwprep"), bin("ikernel")] {
        anyhow::ensure!(b.is_file(), "{} is missing: make retail (build/retail.sh)", b.display());
    }
    let dl = fw.download_dir();
    std::fs::create_dir_all(&dl)?;
    let want = fw.needs_bytes().saturating_sub(crate::host::dir_size(&dl));
    if let Some(free) = free_bytes(&dl).filter(|&f| f < want) {
        bail!("{} needs {:.0} GB free in {}, which has {:.0} GB", fw.model, want as f64 / 1e9, firmware_root().display(), free as f64 / 1e9);
    }
    Ok(())
}

/// Free bytes of the file system `p` is on, for an unprivileged user
fn free_bytes(p: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs on a NUL-terminated path into a zeroed struct of its own
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
}

/// A full update (one `.aea`, no IPSW): fetched whole into `to`, resumed where an earlier try stopped, its size checked
/// (fwprep install checks it again, and reads the device tree from it)
fn fetch_whole(url: &str, to: &Path, size: u64, out: &mut dyn std::io::Write) -> Result<()> {
    if to.metadata().is_ok_and(|m| m.len() == size) {
        return Ok(());
    }
    let part = to.with_extension("aea.part");
    if part.metadata().is_ok_and(|m| m.len() > size) {
        std::fs::remove_file(&part)?;
    }
    writeln!(out, "  {}: {} MB", to.file_name().unwrap_or_default().to_string_lossy(), size / 1_000_000)?;
    for _ in 0..5 {
        let st = std::process::Command::new("curl")
            .args(["-fL", "--connect-timeout", "30", "--progress-bar", "-C", "-", "-o"])
            .arg(&part)
            .arg(url)
            .stdin(std::process::Stdio::null())
            .status()
            .context("curl")?;
        if st.success() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
    }
    let got = part.metadata().map(|m| m.len()).unwrap_or(0);
    anyhow::ensure!(got == size, "{}: {got} of {size} bytes downloaded", url);
    std::fs::rename(&part, to)?;
    Ok(())
}

fn fetches() -> &'static std::sync::Mutex<std::collections::HashMap<String, &'static str>> {
    static F: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, &'static str>>> = std::sync::OnceLock::new();
    F.get_or_init(Default::default)
}

/// A firmware this process is fetching ([`fetch_bg`]): its phase, "downloading" (the IPSW's members) or "unpacking"
/// (fwprep install)
pub fn fetching(fw: &Firmware) -> Option<&'static str> {
    fetches().lock().unwrap().get(&fw.id()).copied()
}

/// [`fetch`] on a thread of its own (the hub's Download), once at a time per firmware
pub fn fetch_bg(fw: &'static Firmware) {
    if fw.ready() || fetches().lock().unwrap().insert(fw.id(), "downloading").is_some() {
        return;
    }
    std::thread::spawn(move || {
        struct Phase(&'static Firmware);
        impl std::io::Write for Phase {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                if String::from_utf8_lossy(b).contains("preparing") {
                    fetches().lock().unwrap().insert(self.0.id(), "unpacking");
                }
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        failures().lock().unwrap().remove(&fw.id());
        if let Err(e) = fetch(fw, &mut Phase(fw)) {
            tracing::warn!("firmware {}: {e:#}", fw.id());
            failures().lock().unwrap().insert(fw.id(), format!("{e:#}"));
        }
        fetches().lock().unwrap().remove(&fw.id());
    });
}

fn failures() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static F: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> = std::sync::OnceLock::new();
    F.get_or_init(Default::default)
}

/// Why this process's last [`fetch_bg`] of a firmware failed (the hub's Add device says it)
pub fn fetch_error(fw: &Firmware) -> Option<String> {
    failures().lock().unwrap().get(&fw.id()).cloned()
}

/// Removes a prepared firmware (`x86sim firmware delete`); refused while a device uses it
pub fn delete(fw: &Firmware) -> Result<()> {
    let users: Vec<String> = crate::instance::list().into_iter().filter(|i| i.retail.as_deref() == Some(fw.id().as_str())).map(|i| i.name).collect();
    anyhow::ensure!(users.is_empty(), "{} is used by {}: delete those devices first", fw.id(), users.join(", "));
    let d = fw.dir();
    if d.exists() {
        crate::instance::remove_own_tree(&d).with_context(|| format!("removing {}", d.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retail_is_complete_with_the_guest_helpers_only() {
        let t = crate::dev::testutil::tmp("retail-complete");
        let ikernel = t.join("ikernel");
        assert!(!has_helpers(&ikernel));
        std::fs::write(&ikernel, "").unwrap();
        assert!(!has_helpers(&ikernel));
        std::fs::create_dir(t.join("guest")).unwrap();
        assert!(has_helpers(&ikernel));
        std::fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn programs_of_an_appimage_payload() {
        let t = crate::dev::tempdir(&crate::aot::scratch(), "retail-bin-test").unwrap();
        let x = t.0.join("app/tools/launcher/target/release/x86sim");
        std::fs::create_dir_all(x.parent().unwrap()).unwrap();
        std::fs::create_dir_all(t.0.join("app/bin")).unwrap();
        assert_eq!(super::installed(&x, "fwprep"), None);
        std::fs::write(t.0.join("app/bin/fwprep"), "").unwrap();
        assert_eq!(super::installed(&x, "fwprep"), Some(t.0.join("app/bin/fwprep")));
        // a build in place: beside the binary
        std::fs::write(x.with_file_name("fwprep"), "").unwrap();
        assert_eq!(super::installed(&x, "fwprep"), Some(x.with_file_name("fwprep")));
    }

    #[test]
    fn firmware_ids_fit_overlay_options() {
        for f in FIRMWARES {
            let id = f.id();
            assert!(!id.contains(',') && !id.contains(':') && !id.contains(' '), "{id}");
            assert_eq!(firmware(&id).map(|x| x.id()), Some(id.clone()));
            assert_eq!(firmware(f.model_id).map(|x| x.id()), Some(id.clone()));
            assert_eq!(firmware(&f.model.to_lowercase()).map(|x| x.id()), Some(id));
        }
        assert!(firmware("iPhone 99").is_none());
        assert_eq!(firmware("iPhone 14 (retail)").map(|f| f.model_id), Some("iPhone14,7"));
    }

    #[test]
    fn every_firmware_can_be_fetched_and_says_its_size() {
        for f in FIRMWARES {
            assert!(f.download_bytes() > 1_000_000_000 && f.disk_gb > 0, "{}", f.id());
            // fetch takes a full update as one file named as in its URL
            assert!(!f.whole_update() || matches!(f.members, [(name, _)] if f.url.ends_with(name)), "{}", f.id());
        }
        assert!(!firmware("RealityDevice14,1").unwrap().offerable());
        assert!(firmware("iPhone14,7").unwrap().notice().contains("10.9 GB from Apple and takes about 22 GB on disk (33 GB free"));
    }

    #[test]
    fn boot_rows_match_only_their_folder() {
        let dirs = vec!["/x/var/device-a64-r1".to_string()];
        assert!(is_boot(COMM, "/x/x86sim ctl retail run /x/var/device-a64-r1", &dirs));
        assert!(!is_boot(COMM, "/x/x86sim ctl retail run /x/var/device-a64-r10", &dirs));
        assert!(!is_boot("SpringBoard", "/x/x86sim ctl retail run /x/var/device-a64-r1", &dirs));
    }

    #[test]
    fn udids_are_v4() {
        let u = new_udid();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(u.chars().all(|c| c == '-' || c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
    }
}
