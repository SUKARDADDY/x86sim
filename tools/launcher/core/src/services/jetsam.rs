//! Jetsam stand-in (`x86sim ctl jetsam`, the boot; X86SIM_JETSAM=0 off). The simulator has no memorystatus and
//! every process here carries 100-500 MB, so this reclaims what a device's jetsam would once it has been idle a while
//! (X86SIM_JETSAM_<KNOB> seconds, [`KNOBS`]):
//! - an extension suspended EXT s; WebKit's helpers go with their host app;
//! - a background app after APP s, the KEEP most recent after LAST s, on a positive background signal re-checked with
//!   a fresh openurl answer right before the kill. Never an app touched in the last INPUT s, any app while a UI test's
//!   runner lives, an app under LLDB, or an audio-mode app that streams. Going to the background touches the
//!   memory-warning file (not on --status, nor for a UI service never seen in front);
//! - UI services (Spotlight, DockFolderViewService) showing nothing, after UISVC s;
//! - while the host has memory to spare (`World::roomy`), background apps and clean daemons only after IDLE_HOT s;
//! - idle-exit daemons (tracked, clean, CPU-idle) after IDLE s, HOT ones after IDLE_HOT s while an app is in front or
//!   the phone was touched lately; DEMAND daemons and .xpc services likewise; DIRTY_OK ones even dirty after DIRTY_IDLE s.
//!
//! Each quick relaunch after a kill doubles the grace (up to MAX s); a daemon back within INSTANT s twice is kept.
//! TEST_SVC daemons are not reclaimed while an `x86sim test` run holds the device (then after IDLE s from its end), and
//! other clean daemons have IDLE_HOT's grace then, as with an app in front: a target's teardown, the uninstall and the
//! next target's install do not reclaim (and relaunch) at once every daemon that went idle during the run.
//! Inputs, from Darling's libsystem_kernel: private/var/run/x86sim-suspended/<pid> and x86sim-jetsam/<pid> ("<band>
//! <dirty flags: 1 tracked, 2 idle exit, 4 dirty> <user data> <darwin bg> <role>"). The policy runs over a [`World`]:
//! the phone ([`Live`]) or a recorded scenario (`--simulate`, tests/cli/jetsam-guards.py).
use crate::now;
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::info;

const POLL: f64 = 2.0;
const FRONT_EVERY: f64 = 10.0;
/// RBSTaskStateRunningSuspended
const RB_SUSPENDED: i64 = 3;
/// CPU s a process may use per CPU_WIN and still count as idle
const CPU_IDLE: f64 = 0.2;
const CPU_WIN: f64 = 10.0;
const RELAUNCH: f64 = 60.0;
/// a launching app has no scene yet: the scene signal counts once the process is this old
const SCENE_SETTLE: f64 = 20.0;
/// ... and FrontBoard's bootstrapping assertion counts as foreground for this long (issue #313: first scenes came up to
/// ~200 s after launch on a slow host right after its boot)
const LAUNCH_MAX: f64 = 900.0;
const NS_KEEP: f64 = 60.0;
/// #308: a sweep of every process on the host at least this often; the ones between read the container's cgroup
const FULL_EVERY: f64 = 30.0;
/// How often stale mark files left by exited guest processes are pruned
const MARK_GC_EVERY: f64 = 60.0;
const VIEW: &str = "/Volumes/SystemRoot";

/// daemons every app launch / the home screen talks to
const HOT: &str = "containermanagerd,containermanagerd_system,trustd,securityd,iconservicesagent,fontservicesd,pkd,\
appprotectiond,tccd,systemstatusd,usernotificationsd,sleepd,diagnosticd,mobilegestalt,UserEventAgent,nsurlsessiond,cloudd";
/// a retail device's daemons Settings starts at every open (measured: a Settings open after their reclaim started all
/// of them again, ~6 cores while it scrolled): HOT there too
const RETAIL_HOT: &str = "followupd,softwareupdateservicesd,mobileactivationd,FamilyIntents,fileproviderd,filecoordinationd,\
searchd,progressd,medialibraryd,deleted,findmylocated";
/// on-demand daemons only a feature in use needs (RAM 5: not mobileassetd, whose relaunch wakes ~8 Siri daemons)
const DEMAND: &str = "passd,assistant_cdmd,ContextService,STExtractionService,localspeechrecognition,com.apple.datamigrator,\
com.apple.MobileAsset.DownloadService.Builtin,siriactionsd,assetsubscriptiond,AppIntentsLiveEntityService";
/// kept although idle-exit-able: relaunched at once by a client (RAM 7, RAM 9), or losing state on a kill (axassetsd's
/// voice database), or slowing every Settings open (assistantd, Launch 1)
const RESIDENT: &str = "UserFontManager,fontservicesd,nsurlsessiond,axassetsd,assistantd";
/// RESIDENT on a retail device: its first boot really migrates, the migrator looks clean and idle for minutes meanwhile,
/// and killed it starts over (iOS 27.3.1 stayed at the Apple logo; a simulator's has nothing to do: DEMAND). The
/// location daemon waits for the next fix in the kernel, and launchd starts it again at once; x86Sim's openurl waits
/// for the host's requests (crate::retail::guest): killed, the next one would wait for launchd to start it again
const RETAIL_RESIDENT: &str = "com.apple.datamigrator,idroid-location,openurl";
/// reclaimed even while dirty (an XPC transaction nobody ends; RAM 4, RAM 10)
const DIRTY_OK: &str = "siriactionsd,corespeechd";
/// system apps and UI angels: never reclaimed, never "the app in front" (Platforms 1/2, RAM 14: visionOS shell apps,
/// watch / TV home, the iPad widget renderer). WidgetRenderer_Activities draws every Live Activity (Lock Screen, Dynamic
/// Island) in scenes SpringBoard hosts; while none shows (its app in front, or a scene not made yet) it looked like a
/// background app, was killed after 30 s, and SpringBoard never launched it again: every Live Activity after that,
/// the running ones and new ones, failed its scene ("Scene activation failed") and stayed blank until a reboot.
#[rustfmt::skip]
const NEVER: &[&str] = &[
    "SpringBoard.app/", "PosterBoard.app/", "InputUI.app/", "Campo.app/", "Carousel.app/", "ClockFace.app/",
    "PineBoard.app/", "HeadBoard.app/", "TVSystemUIService.app/", "WidgetRenderer_Default.app/", "SurfBoard.app/",
    "WidgetRenderer_Activities.app/",
    "RealityEnvironment.app/", "RealityLauncher.app/", "RealityChrome.app/", "RealityHUD.app/", "RealityKeyboard.app/",
    "RealityNotifications.app/", "RealityCoverSheet.app/", "RealityControlCenter.app/", "RealityBreakthrough.app/",
    "RealityWidgets.app/",
];
/// the wallpaper's poster extension: SpringBoard needs it at every wake and unlock
const NEVER_EXT: &[&str] = &["MercuryPosterExtension.appex/"];
/// Daemons an app waits on whose going is logged with their next start (issue #295): MTLCompilerService (the Metal
/// compiler's XPC service: a client's "Failed to check-in, peer may have been unloaded") and pkd (PlugInKit: "XPC
/// error talking to pkd: Connection interrupted"), so such lines tell a daemon that went from an app that hangs.
const WATCHED: &[&str] = &["MTLCompilerService", "pkd"];
/// UI services reclaimed like background apps once they show nothing (RAM 4, RAM 15)
const UISVC: &[&str] = &["Spotlight.app/", "DockFolderViewService.app/"];
/// The test and install services an `x86sim test` run needs between its test processes (installing, switching
/// targets): their idle clock does not run while one holds its lock (crate::xctest::active)
const TEST_SVC: &[&str] = &["testmanagerd", "installd", "installcoordinationd", "com.apple.MobileInstallationHelperService"];

#[derive(Clone, Debug)]
pub struct Proc {
    pub lpid: i64,
    pub exe: String,
    pub start: f64,
    pub cpu: f64,
}

/// Darling pid -> process, in /proc's order
pub type Procs = Vec<(i64, Proc)>;
/// pid -> (mtime, numbers) of a marks directory's files
pub type Marks = HashMap<i64, (f64, Vec<i64>)>;

/// openurl's answer (host/openurl frontmost()): SpringBoard's frontmost id, the display layout, per pid (visible,
/// task state, visible scenes) and the RunningBoard state dumps asked for
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Front {
    pub front: Option<String>,
    pub layout: Option<HashSet<String>>,
    #[serde(default)]
    pub pids: HashMap<i64, (i64, i64, i64)>,
    #[serde(default)]
    pub dumps: HashMap<i64, Vec<String>>,
}

/// What the policy sees and does
pub trait World {
    fn now(&mut self) -> f64;
    fn procs(&mut self) -> Procs;
    /// the suspended (false) or jetsam (true) marks
    fn marks(&mut self, jetsam: bool) -> Marks;
    /// periodically unlink stale mark files whose pid is not in `live`
    fn prune_marks(&mut self, _live: &HashSet<i64>, _now: f64) {}
    fn ask_front(&mut self, pids: &[i64]);
    /// openurl's last answer (None: none, or stale)
    fn front_state(&mut self) -> Option<Front>;
    /// a fresh answer right before a kill (None: none in time)
    fn wait_front(&mut self, pids: &[i64], dumps: &[(i64, String)]) -> Option<Front>;
    /// a Linux process's start (epoch s), 0 if gone
    fn start_of(&mut self, lpid: i64) -> f64;
    fn kill(&mut self, lpid: i64) -> bool;
    /// the host has memory to spare: what an app launch would start again is kept longer (a retail device: not tried)
    fn roomy(&mut self) -> bool {
        false
    }
}

/// X86SIM_JETSAM_<knob> and its default
#[rustfmt::skip]
const KNOBS: [(&str, f64); 12] = [
    ("EXT", 10.0), ("APP", 30.0), ("LAST", 90.0), ("KEEP", 1.0), ("IDLE", 30.0), ("IDLE_HOT", 600.0), ("MAX", 1800.0),
    ("DIRTY_IDLE", 300.0), ("INPUT", 60.0), ("WARN_EVERY", 10.0), ("UISVC", 60.0), ("INSTANT", 5.0),
];

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

/// X86SIM_JETSAM_<k> is not 0
fn on(k: &str) -> bool {
    env(&format!("X86SIM_JETSAM_{k}")).as_deref() != Some("0")
}

fn set_of(k: &str, d: &str) -> HashSet<String> {
    env(&format!("X86SIM_JETSAM_{k}")).as_deref().unwrap_or(d).split(',').filter(|s| !s.is_empty()).map(str::to_string).collect()
}

#[derive(Clone, Debug, Default)]
pub struct Config {
    knobs: HashMap<&'static str, f64>,
    prefix: String,
    /// the suspended and jetsam marks
    dir: PathBuf,
    jdir: PathBuf,
    /// the device's data dir
    data: PathBuf,
    daemons: bool,
    xpc_idle: bool,
    warn: bool,
    webkit_with_app: bool,
    hot: HashSet<String>,
    demand: HashSet<String>,
    resident: HashSet<String>,
    dirty_ok: HashSet<String>,
    udid: Option<String>,
    /// sim.env's X86SIM_A64_DEBUG_DIR (None: this user's run dir)
    dbg_dir: Option<String>,
    /// simaudio marks each process with an output stream open
    audio_out: PathBuf,
    /// parked executables (X86SIM_A64_SLIM_PARK) hold next to no memory
    parked: Vec<String>,
    /// a retail device's: an app counts as in the background only while RunningBoard has it suspended (no openurl
    /// there, and no per-app audio marks: an app playing in the background is backgrounded but not suspended)
    apps_need_suspension: bool,
    /// where apps are (empty: any .app bundle's executable is an app). A retail device's firmware also has daemons in
    /// .app bundles (identityservicesd.app): taken for an app that is never suspended, it kept every daemon on its
    /// longest grace, as if an app were always in front
    app_roots: Vec<String>,
}

impl Config {
    /// From the boot's environment and config.sh (X86SIM_DPREFIX, X86SIM_SCRATCH)
    pub fn from_env() -> anyhow::Result<Config> {
        let cfg = crate::config::load();
        let prefix = cfg.get("X86SIM_DPREFIX").cloned().ok_or_else(|| anyhow::anyhow!("X86SIM_DPREFIX is not set"))?;
        let knobs = knobs()?;
        let mut resident = set_of("RESIDENT", RESIDENT);
        if env("X86SIM_JETSAM_RESIDENT").is_none() {
            // asked for again at once after every kill: gamecontrollerd, the watch face's chronod and healthd, visionOS
            // pointeruid
            let rt = env("X86SIM_RUNTIME").unwrap_or_default();
            resident.insert("gamecontrollerd".into());
            resident.extend(["chronod", "healthd"].into_iter().filter(|_| rt.contains("/watchos-")).map(String::from));
            resident.extend(rt.contains("/xros-").then(|| "pointeruid".to_string()));
        }
        let device = PathBuf::from(env("X86SIM_DEVICE").unwrap_or_default());
        let simenv = |k: &str| crate::simctl::Dev::new(&device).sim_env(k).filter(|v| !v.is_empty());
        let park = env("X86SIM_A64_SLIM_PARK")
            .or_else(|| crate::simctl::Dev::new(&device).sim_env("X86SIM_A64_SLIM_PARK"))
            .unwrap_or_default();
        Ok(Config {
            knobs,
            dir: Path::new(&prefix).join("private/var/run/x86sim-suspended"),
            jdir: Path::new(&prefix).join("private/var/run/x86sim-jetsam"),
            prefix,
            data: device.join("data"),
            daemons: on("DAEMONS"),
            xpc_idle: on("XPC"),
            warn: on("WARN"),
            webkit_with_app: on("WEBKIT"),
            hot: set_of("HOT", HOT),
            demand: set_of("DEMAND", DEMAND),
            resident,
            dirty_ok: set_of("DIRTY", DIRTY_OK),
            udid: simenv("SIMULATOR_UDID"),
            dbg_dir: simenv("X86SIM_A64_DEBUG_DIR"),
            audio_out: PathBuf::from(env("X86SIM_STATE").unwrap_or_default()).join("simaudio-out"),
            parked: park.trim().split(',').filter(|k| !k.is_empty()).map(str::to_string).collect(),
            apps_need_suspension: false,
            app_roots: vec![],
        })
    }

    /// A retail device's (docs/RETAIL.md "Jetsam"): `dir` is ikernel's IDROID_JETSAM_DIR (jetsam/ and suspended/ marks
    /// in Darling's format, exe/ the guest executables), and its tmp/x86sim-input the last touch. No simulator memory
    /// warning and no openurl; apps on RunningBoard's suspension alone.
    pub fn retail(dir: &Path) -> anyhow::Result<Config> {
        Ok(Config {
            knobs: knobs()?,
            prefix: String::new(),
            dir: dir.join("suspended"),
            jdir: dir.join("jetsam"),
            data: dir.to_path_buf(),
            daemons: on("DAEMONS"),
            xpc_idle: on("XPC"),
            warn: false,
            webkit_with_app: on("WEBKIT"),
            hot: set_of("HOT", &format!("{HOT},{RETAIL_HOT}")),
            demand: set_of("DEMAND", DEMAND),
            resident: set_of("RESIDENT", &format!("{RESIDENT},{RETAIL_RESIDENT}")),
            dirty_ok: set_of("DIRTY", DIRTY_OK),
            udid: None,
            dbg_dir: None,
            audio_out: dir.join("audio-out"),
            parked: vec![],
            apps_need_suspension: true,
            app_roots: ["/Applications/", "/private/var/containers/Bundle/Application/", "/var/containers/Bundle/Application/", "/System/Library/CoreServices/"]
                .map(String::from)
                .to_vec(),
        })
    }

    fn k(&self, k: &str) -> f64 {
        self.knobs[k]
    }

    /// An app's executable (not an extension's, nor a daemon's in an .app bundle outside the app roots)
    fn is_app(&self, exe: &str) -> bool {
        exe.contains(".app/") && !exe.contains(".appex/") && (self.app_roots.is_empty() || self.app_roots.iter().any(|r| exe.starts_with(r.as_str())))
    }

    fn front(&self) -> PathBuf {
        self.data.join("tmp/x86sim-frontmost")
    }
}

/// Parse one X86SIM_JETSAM_<knob> value, rejecting NaN, infinities, and negatives.
fn parse_knob(k: &str, v: Option<&str>, default: f64) -> anyhow::Result<f64> {
    v.map_or(Ok(default), |v| v.trim().parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0).ok_or(()))
        .map_err(|_| anyhow::anyhow!("X86SIM_JETSAM_{k}={v:?}: not a non-negative finite number"))
}

/// X86SIM_JETSAM_<knob>s over their defaults
fn knobs() -> anyhow::Result<HashMap<&'static str, f64>> {
    let mut knobs = HashMap::new();
    for (k, d) in KNOBS {
        let v = env(&format!("X86SIM_JETSAM_{k}"));
        knobs.insert(k, parse_knob(k, v.as_deref(), d)?);
    }
    Ok(knobs)
}

/// Reads one regular mark file (`<d>/<pid>`), refusing symlinks and special files (FIFOs, sockets, dirs).
fn read_one_mark(p: &Path, fields: bool) -> Option<(f64, Vec<i64>)> {
    if !fields {
        let meta = std::fs::symlink_metadata(p).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        return Some((crate::secs(meta.modified().ok()?), vec![]));
    }
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() > 4096 {
        return None;
    }
    let mt = crate::secs(meta.modified().ok()?);
    let mut buf = Vec::with_capacity(128);
    f.take(4096).read_to_end(&mut buf).ok()?;
    let text = std::str::from_utf8(&buf).ok()?;
    let nums = text.split_whitespace().map(str::parse).collect::<Result<Vec<i64>, _>>().ok()?;
    Some((mt, nums))
}

/// A marks directory: pid -> (mtime, the numbers in the file when `fields`)
pub fn read_marks(d: &Path, fields: bool) -> Marks {
    let mark = |e: std::fs::DirEntry| {
        let pid = e.file_name().to_string_lossy().parse::<i64>().ok()?;
        Some((pid, read_one_mark(&e.path(), fields)?))
    };
    std::fs::read_dir(d).into_iter().flatten().flatten().filter_map(mark).collect()
}

/// Removes a marks directory's regular numeric files of pids not in `live` whose mtime is older than NS_KEEP s
/// (one written in the last NS_KEEP s may belong to a newly-spawning process; symlinks and special files are skipped).
fn prune_marks(d: &Path, live: &HashSet<i64>, now: f64) {
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i64>() else { continue };
        if live.contains(&pid) {
            continue;
        }
        let path = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.file_type().is_file() {
            continue;
        }
        let Ok(mt) = meta.modified().map(crate::secs) else { continue };
        if now - mt > NS_KEEP {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// openurl's answer file: the frontmost id on line 1, then "pid <pid> <visible> <task> [<scenes>]", "layout <n> <ids>"
/// and "dump <pid> ..." lines (a dump's continuation lines belong to it)
pub fn parse_front(text: &str) -> Front {
    let mut lines = text.split('\n');
    let first = lines.next().unwrap_or("").trim();
    let mut out = Front { front: (!first.is_empty() && first != "?").then(|| first.to_string()), ..Default::default() };
    let mut dump: Option<i64> = None;
    for l in lines {
        let f: Vec<&str> = l.split_whitespace().collect();
        match f.first() {
            Some(&"dump") if f.len() > 2 => dump = Some(f[1].parse().unwrap_or(-1)),
            Some(&"pid") | Some(&"layout") => dump = None,
            _ => {}
        }
        if let Some(k) = dump {
            out.dumps.entry(k).or_default().push(l.trim().to_string());
            continue;
        }
        let n = |i: usize| f.get(i).and_then(|x| x.parse::<i64>().ok());
        match f.first() {
            Some(&"layout") if n(1).is_some_and(|v| v >= 0) => out.layout = Some(f[2..].iter().map(|s| s.to_string()).collect()),
            Some(&"pid") => {
                let scenes = if f.len() > 4 { n(4) } else { Some(-1) };
                if let (Some(p), Some(v), Some(t), Some(s)) = (n(1), n(2), n(3), scenes) {
                    out.pids.insert(p, (v, t, s));
                }
            }
            _ => {}
        }
    }
    out
}

/// openurl's last answer, None when missing, older than 3 × FRONT_EVERY or than `newer_than`
pub fn front_state(path: &Path, newer_than: f64) -> Option<Front> {
    let mt = crate::fsx::mtime_secs(path)?;
    let text = std::fs::read(path).ok()?;
    (now() - mt <= 3.0 * FRONT_EVERY && mt >= newer_than).then(|| parse_front(&String::from_utf8_lossy(&text)))
}

/// The memory in a cgroup that only a kill or swap frees, and its cap (None: it has none), MB
fn used_of_cap(cg: &Path) -> Option<(f64, f64)> {
    let max: f64 = crate::fsx::read_small_text(cg.join("memory.max"))?.trim().parse().ok()?;
    let stat = crate::fsx::read_small_text(cg.join("memory.stat")).unwrap_or_default();
    let used: f64 = stat.lines().filter_map(|l| l.strip_prefix("anon ").or(l.strip_prefix("shmem "))?.parse::<f64>().ok()).sum();
    Some((used / 1048576.0, max / 1048576.0))
}

fn proc_pids() -> Vec<String> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|p| p.parse::<u32>().is_ok()).collect()
}

/// Whether the cgroup's list holds every container process a full /proc sweep found (one that ended since is no
/// counter-example)
fn cgroup_covers(listed: &[u32], seen: &[String]) -> bool {
    let listed: HashSet<u32> = listed.iter().copied().collect();
    seen.iter().all(|p| p.parse().is_ok_and(|p| listed.contains(&p)) || !Path::new(&format!("/proc/{p}")).exists())
}

/// Darling's .init.pid names the server, not the container's pid 1. Verify
/// the server, its prefix and its direct child in a nested pid namespace.
/// While the scope is still being joined, use the regular discovery scan.
fn scoped_init(prefix: &Path) -> Option<(String, String)> {
    use crate::boot::proc::Proc as HostProc;
    let server = HostProc(crate::boot::container::recorded_server(prefix)?);
    let cg = crate::oom::phone_scope(&server.cgroup()?)?;
    for pid in crate::oom::cgroup_pids(&cg)? {
        let child = HostProc(pid);
        if child.ppid() != server.0 || !child.status("NSpid").is_some_and(|s| is_guest_init(&s)) {
            continue;
        }
        let ns = std::fs::read_link(format!("/proc/{pid}/ns/pid")).ok()?;
        return Some((server.0.to_string(), ns.to_string_lossy().into_owned()));
    }
    None
}

fn is_guest_init(nspid: &str) -> bool {
    nspid.split_whitespace().skip(1).last() == Some("1")
}

/// The phone: /proc, the container's marks, openurl's answers, SIGKILL
pub struct Live {
    cfg: Config,
    boot: f64,
    clk: f64,
    start: f64,
    ns: Option<String>,
    ns_t: f64,
    /// #308: the container's cgroup, once a full /proc sweep found every container process in it: the sweeps between
    /// full ones (FULL_EVERY) read its few dozen pids, not every process on the host
    cg: Option<PathBuf>,
    /// the container's darlingserver (container_ns_scan), whose cgroup that is
    server: Option<String>,
    full_t: f64,
    gc_t: f64,
    /// the container was not found past the first NS_KEEP s (logged once)
    ns_missing: bool,
    /// `roomy`'s last answer and how many caps it saw (logged when either changes)
    room: Option<(bool, usize)>,
}

impl Live {
    pub fn new(cfg: Config, start: f64) -> Live {
        let up: f64 = std::fs::read_to_string("/proc/uptime").ok().and_then(|t| t.split_whitespace().next()?.parse().ok()).unwrap_or(0.0);
        let clk = crate::boot::proc::hz();
        Live { cfg, boot: now() - up, clk, start, ns: None, ns_t: 0.0, cg: None, server: None, full_t: 0.0, gc_t: 0.0, ns_missing: false, room: None }
    }

    /// The pid namespace of this prefix's container (most of its darlingserver's children are in it: several phones'
    /// Darling pids overlap). Kept NS_KEEP s once found, rescanned every sweep in the first minute (Idle 1).
    fn container_ns(&mut self) -> Option<String> {
        let t = now();
        if self.ns.is_none() || t - self.ns_t > NS_KEEP || t - self.start < NS_KEEP {
            self.ns = self.container_ns_scan();
            self.ns_t = t;
        }
        self.ns.clone()
    }

    /// openurl's request: the Darling pids to report and the (pid, bundle id) whose RunningBoard state to dump
    fn ask(&self, pids: &[i64], dumps: &[(i64, String)]) {
        let mut body: String = pids.iter().map(|p| format!("{p}\n")).collect();
        body.extend(dumps.iter().map(|(p, b)| format!("dump {p} {b}\n")));
        let (req, tmp) = (self.cfg.data.join("tmp/x86sim-frontmost.req"), self.cfg.data.join("tmp/x86sim-frontmost.req.new"));
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, req);
        }
    }

    fn container_ns_scan(&mut self) -> Option<String> {
        let prefix = Path::new(&self.cfg.prefix);
        if let Some((server, ns)) = scoped_init(prefix) {
            self.server = Some(server);
            return Some(ns);
        }
        let mut servers: Vec<String> = Vec::new();
        let mut kids: HashMap<String, Vec<String>> = HashMap::new();
        for p in proc_pids() {
            let Some(pid) = p.parse().ok().map(crate::boot::proc::Proc) else { continue };
            let Some(st) = pid.stat() else { continue };
            kids.entry(st.ppid.to_string()).or_default().push(p.clone());
            if st.comm == "darlingserver" && crate::boot::container::is_server(&pid, prefix) {
                servers.push(p);
            }
        }
        // per namespace: how many of a server's children are in it, and the server
        let mut count: IndexMap<String, (usize, String)> = IndexMap::new();
        for s in &servers {
            for k in kids.get(s).into_iter().flatten() {
                if let Ok(ns) = std::fs::read_link(format!("/proc/{k}/ns/pid")) {
                    count.entry(ns.to_string_lossy().into_owned()).or_insert((0, s.clone())).0 += 1;
                }
            }
        }
        // the first of the largest (max_by_key keeps the last)
        let best = count.into_iter().rev().max_by_key(|c| c.1 .0);
        self.server = best.as_ref().map(|c| c.1 .1.clone());
        best.map(|c| c.0)
    }

    /// The pids to look at this sweep: the container's cgroup's, or every process on the host in a full sweep (the
    /// first minute, every FULL_EVERY s, no cgroup known, or it could not be read)
    fn sweep_pids(&mut self, t: f64) -> (Vec<String>, bool) {
        if let Some(cg) = self.cg.as_deref().filter(|_| t - self.full_t < FULL_EVERY && t - self.start >= NS_KEEP) {
            if let Some(p) = crate::oom::cgroup_pids(cg).filter(|p| !p.is_empty()) {
                return (p.iter().map(u32::to_string).collect(), false);
            }
            self.cg = None;
        }
        self.full_t = t;
        (proc_pids(), true)
    }

    /// After a full sweep: the darlingserver's cgroup is used from now on only if it is a phone's scope holding every
    /// container process the sweep found (a process that escaped it, e.g. outside join_scope's first 90 s, would
    /// otherwise go unseen); one that is not drops it until the next full sweep finds it whole again.
    fn check_cgroup(&mut self, seen: &[String]) {
        let cg = self.server.as_ref().and_then(|s| crate::boot::proc::Proc(s.parse().ok()?).cgroup()).and_then(|c| crate::oom::phone_scope(&c));
        let was = self.cg.is_some();
        self.cg = cg.filter(|cg| crate::oom::cgroup_pids(cg).is_some_and(|listed| cgroup_covers(&listed, seen)));
        if was != self.cg.is_some() {
            match &self.cg {
                Some(cg) => info!("sweeps read the container's cgroup {}", cg.display()),
                None => info!("sweeps read all of /proc (the container's processes are not all in one phone scope)"),
            }
        }
    }
}

impl World for Live {
    fn now(&mut self) -> f64 {
        now()
    }

    fn procs(&mut self) -> Procs {
        let mut out: IndexMap<i64, Proc> = IndexMap::new();
        // The service starts before the container. An unknown namespace is
        // never permission to account for every other phone's processes.
        let Some(want) = self.container_ns() else {
            self.cg = None;
            if !self.ns_missing && now() - self.start > NS_KEEP {
                self.ns_missing = true;
                info!("no container of {} found (its darlingserver and pid namespace): nothing is reclaimed until there is", self.cfg.prefix);
            }
            return vec![];
        };
        if std::mem::take(&mut self.ns_missing) {
            info!("the container is found again");
        }
        let (pids, full) = self.sweep_pids(now());
        let mut seen: Vec<String> = Vec::new();
        for p in pids {
            if !std::fs::read_link(format!("/proc/{p}/ns/pid")).is_ok_and(|ns| ns.to_string_lossy() == want.as_str()) {
                continue;
            }
            if full {
                seen.push(p.clone());
            }
            let Some(status) = crate::fsx::read_small_text(format!("/proc/{p}/status")) else { continue };
            let ns: Vec<&str> = status.lines().find_map(|l| l.strip_prefix("NSpid:")).map(|l| l.split_whitespace().collect()).unwrap_or_default();
            if ns.len() < 2 {
                continue;
            }
            let Some(cmd) = crate::fsx::read_small(format!("/proc/{p}/cmdline")) else { continue };
            let exe = String::from_utf8_lossy(cmd.split(|&b| b == 0).next().unwrap_or(&[])).into_owned();
            // a zombie is not a process to reclaim (its empty cmdline once had "" killed every 2 s)
            let Some(st) = p.parse().ok().and_then(|pid| crate::boot::proc::Proc(pid).stat()).filter(|s| !s.gone()) else { continue };
            let n = |s: &str| s.parse::<i64>().ok();
            let (Some(dpid), Some(lpid)) = (n(ns[ns.len() - 1]), n(&p)) else { continue };
            out.insert(dpid, Proc { lpid, exe, start: self.boot + st.start as f64 / self.clk, cpu: st.ticks as f64 / self.clk });
        }
        if full {
            self.check_cgroup(&seen);
        }
        out.into_iter().collect()
    }

    fn marks(&mut self, jetsam: bool) -> Marks {
        read_marks(if jetsam { &self.cfg.jdir } else { &self.cfg.dir }, jetsam)
    }

    fn prune_marks(&mut self, live: &HashSet<i64>, now: f64) {
        if self.gc_t != 0.0 && now - self.gc_t < MARK_GC_EVERY {
            return;
        }
        self.gc_t = now;
        prune_marks(&self.cfg.dir, live, now);
        prune_marks(&self.cfg.jdir, live, now);
    }

    fn ask_front(&mut self, pids: &[i64]) {
        self.ask(pids, &[]);
    }

    fn front_state(&mut self) -> Option<Front> {
        front_state(&self.cfg.front(), 0.0)
    }

    fn wait_front(&mut self, pids: &[i64], dumps: &[(i64, String)]) -> Option<Front> {
        let t = now();
        self.ask(pids, dumps);
        while now() < t + 4.0 {
            if let Some(fs) = front_state(&self.cfg.front(), t) {
                return Some(fs);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        None
    }

    fn start_of(&mut self, lpid: i64) -> f64 {
        u32::try_from(lpid).ok().and_then(|p| crate::boot::proc::Proc(p).stat()).map_or(0.0, |s| self.boot + s.start as f64 / self.clk)
    }

    fn kill(&mut self, lpid: i64) -> bool {
        // SAFETY: kill(2) has no memory preconditions
        i32::try_from(lpid).is_ok_and(|p| p > 0 && unsafe { libc::kill(p, libc::SIGKILL) } == 0)
    }

    fn roomy(&mut self) -> bool {
        let (free, total) = crate::limits::mem_free_of_total();
        // the phone's cap (X86SIM_MEM_MAX: every phone has one) and all phones' together (X86SIM_TOTAL_MEM_MAX, their slice)
        let caps: Vec<(f64, f64)> = self.cg.iter().flat_map(|d| d.ancestors().take(2)).filter_map(used_of_cap).collect();
        let roomy = free > total / 2.0 && caps.iter().all(|(used, cap)| *used < cap / 2.0);
        if self.room.replace((roomy, caps.len())) != Some((roomy, caps.len())) {
            let caps: String = caps.iter().map(|(used, cap)| format!(", phone {used:.0} of its {cap:.0} MB cap")).collect();
            let app = self.cfg.k("APP").max(if roomy { self.cfg.k("IDLE_HOT") } else { 0.0 });
            info!("host {free:.0} of {total:.0} MB free{caps}: background apps stay {app:.0} s");
        }
        roomy
    }
}

// ---- a retail device ----

/// A retail device (x86Sim's retail iPhone, docs/RETAIL.md "Jetsam"): ikernel records the guest's memorystatus state
/// (kernel/jetsam.h) for the processes of the boot's cgroup, keyed by their pid in the device's PID namespace
pub struct Retail {
    cfg: Config,
    cg: PathBuf,
    exe: PathBuf,
    boot: f64,
    clk: f64,
    gc_t: f64,
}

impl Retail {
    pub fn new(cfg: Config, dir: &Path, cg: PathBuf) -> Retail {
        let up: f64 = std::fs::read_to_string("/proc/uptime").ok().and_then(|t| t.split_whitespace().next()?.parse().ok()).unwrap_or(0.0);
        // SAFETY: sysconf has no preconditions
        let clk = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        Retail { cfg, cg, exe: dir.join("exe"), boot: now() - up, clk, gc_t: 0.0 }
    }

    fn in_cgroup(&self, lpid: i64) -> bool {
        crate::oom::cgroup_pids(&self.cg).is_some_and(|v| v.iter().any(|&p| i64::from(p) == lpid))
    }
}

impl World for Retail {
    fn now(&mut self) -> f64 {
        now()
    }

    fn procs(&mut self) -> Procs {
        let mut out = vec![];
        for p in crate::oom::cgroup_pids(&self.cg).unwrap_or_default() {
            let Some(status) = crate::fsx::read_small_text(format!("/proc/{p}/status")) else { continue };
            let Some(dpid) = status.lines().find_map(|l| l.strip_prefix("NSpid:")).and_then(|l| l.split_whitespace().last()?.parse::<i64>().ok()) else { continue };
            let Some(st) = crate::boot::proc::Proc(p).stat().filter(|s| !s.gone()) else { continue };
            let start = self.boot + st.start as f64 / self.clk;
            // no executable recorded: not a guest process (gpu-host, the boot itself); one older than the process: an
            // earlier process's
            let ef = self.exe.join(dpid.to_string());
            if !crate::fsx::mtime_secs(&ef).is_some_and(|mt| mt + 1.0 >= start) {
                continue;
            }
            let Ok(exe) = std::fs::read_to_string(&ef) else { continue };
            out.push((dpid, Proc { lpid: i64::from(p), exe, start, cpu: st.ticks as f64 / self.clk }));
        }
        out
    }

    fn marks(&mut self, jetsam: bool) -> Marks {
        read_marks(if jetsam { &self.cfg.jdir } else { &self.cfg.dir }, jetsam)
    }

    fn prune_marks(&mut self, live: &HashSet<i64>, now: f64) {
        if self.gc_t != 0.0 && now - self.gc_t < MARK_GC_EVERY {
            return;
        }
        self.gc_t = now;
        prune_marks(&self.cfg.dir, live, now);
        prune_marks(&self.cfg.jdir, live, now);
        prune_marks(&self.exe, live, now);
        prune_marks(&self.exe.with_file_name("pid"), live, now);
    }

    fn ask_front(&mut self, _: &[i64]) {}

    fn front_state(&mut self) -> Option<Front> {
        None
    }

    fn wait_front(&mut self, _: &[i64], _: &[(i64, String)]) -> Option<Front> {
        None
    }

    fn start_of(&mut self, lpid: i64) -> f64 {
        u32::try_from(lpid).ok().and_then(|p| crate::boot::proc::Proc(p).stat()).map_or(0.0, |s| self.boot + s.start as f64 / self.clk)
    }

    fn kill(&mut self, lpid: i64) -> bool {
        // a process of this device only
        // SAFETY: kill(2) has no memory preconditions
        self.in_cgroup(lpid) && i32::try_from(lpid).is_ok_and(|p| p > 0 && unsafe { libc::kill(p, libc::SIGKILL) } == 0)
    }
}

/// A retail boot's jetsam, until `alive` goes false: `dir` is ikernel's IDROID_JETSAM_DIR; the processes are those of
/// this process's cgroup (the boot's scope)
pub fn run_retail(dir: &Path, alive: &std::sync::atomic::AtomicBool) -> anyhow::Result<()> {
    let rel = crate::boot::proc::Proc(std::process::id()).cgroup().ok_or_else(|| anyhow::anyhow!("no cgroup v2 of its own"))?;
    let cg = Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
    // without a scope of its own (no systemd user manager) the cgroup is the caller's: nothing to reclaim from
    anyhow::ensure!(rel.rsplit('/').next().is_some_and(|u| u.starts_with("x86sim-retail-") && u.ends_with(".scope")), "{}: not a device's scope", cg.display());
    let cfg = Config::retail(dir)?;
    let start = now();
    let mut w = Retail::new(cfg.clone(), dir, cg);
    let mut j = Jetsam::new(cfg, start);
    while alive.load(std::sync::atomic::Ordering::SeqCst) {
        j.sweep(&mut w, false, false);
        std::thread::sleep(Duration::from_secs_f64(POLL));
    }
    Ok(())
}

#[derive(Default, Debug)]
struct Seen {
    cpu: Vec<(f64, f64)>,
    bg: Option<f64>,
    why: String,
    uisvc: bool,
    fg_seen: f64,
    clean: Option<f64>,
}

type Key = (i64, u64);

/// The policy and what it remembers between sweeps
#[derive(Default)]
pub struct Jetsam {
    cfg: Config,
    start: f64,
    warned: f64,
    front_asked: f64,
    plists: HashMap<String, Option<plist::Dictionary>>,
    runner: HashMap<String, bool>,
    /// executable -> quick relaunches (each doubles its grace)
    kills: HashMap<String, i32>,
    killed_at: HashMap<String, f64>,
    instant: HashMap<String, i32>,
    seen: HashMap<Key, Seen>,
    /// the WATCHED daemons running at the last sweep, by (pid, start); None before the first sweep
    watched: Option<HashMap<Key, String>>,
    /// the Darling pids of WATCHED daemons this service reclaimed (logged as killed already)
    reclaimed: HashSet<i64>,
}

struct Row {
    dpid: i64,
    lpid: i64,
    exe: String,
    start: f64,
    key: Key,
    sm: Option<(f64, Vec<i64>)>,
    jm: Option<(f64, Vec<i64>)>,
    idle: bool,
}

/// RunningBoard's state of an app (openurl's dump lines) has FrontBoard's bootstrapping assertion: it is still launching
fn bootstrapping(dump: &[String]) -> bool {
    dump.iter().any(|l| l.contains("com.apple.frontboard:SuspendableBootstrapping"))
}

fn has_any(exe: &str, keys: &[&str]) -> bool {
    keys.iter().any(|k| exe.contains(k))
}

pub fn name_of(exe: &str) -> &str {
    exe.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

fn host_path(p: &str) -> &str {
    p.strip_prefix(VIEW).filter(|r| r.starts_with('/')).unwrap_or(p)
}

impl Jetsam {
    pub fn new(cfg: Config, start: f64) -> Jetsam {
        Jetsam { cfg, start, ..Default::default() }
    }

    /// An XCTest runner (issue #48): its bundle carries an .xctest plug-in, or it is <Target>-Runner / XCTRunner
    fn test_runner(&mut self, exe: &str) -> bool {
        *self.runner.entry(exe.to_string()).or_insert_with(|| {
            let app = exe.find(".app/").map_or("", |i| &exe[..i + 4]);
            let plug = std::fs::read_dir(Path::new(host_path(app)).join("PlugIns")).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".xctest"));
            plug || app.ends_with("-Runner.app") || app.ends_with("/XCTRunner.app")
        })
    }

    /// LLDB is attached (issue #60): its gdbstub socket, newer than the process (Darling pids are reused)
    fn debugged(&mut self, dpid: i64, start: f64) -> bool {
        let Some(udid) = &self.cfg.udid else { return false };
        let dir = self.cfg.dbg_dir.get_or_insert_with(|| crate::rundir::run_dir().to_string_lossy().into_owned());
        crate::fsx::mtime_secs(&Path::new(dir).join(format!("x86sim-dbg-{udid}-{dpid}.sock"))).is_some_and(|mt| mt + 1.0 >= start)
    }

    fn info(&mut self, exe: &str) -> Option<&plist::Dictionary> {
        let dir = Path::new(host_path(exe)).parent().map(Path::to_path_buf);
        self.plists.entry(exe.to_string()).or_insert_with(|| plist::Value::from_file(dir?.join("Info.plist")).ok()?.into_dictionary()).as_ref()
    }

    fn bundle_id(&mut self, exe: &str) -> Option<String> {
        self.info(exe)?.get("CFBundleIdentifier")?.as_string().map(str::to_string)
    }

    /// (background, foreground) evidence for an app: positive signals only; foreground wins. `sm` / `jm`: its marks.
    fn app_view(&mut self, r: &Row, sm: bool, jm: Option<&(f64, Vec<i64>)>, fs: Option<&Front>, start: f64, now: f64) -> (Vec<String>, Vec<String>) {
        let field = |i: usize| jm.and_then(|j| j.1.get(i).copied()).unwrap_or(-1);
        let (bg, role) = (field(3), field(4));
        let (mut back, mut fore) = (vec![], vec![]);
        back.extend(sm.then(|| "suspended".to_string()));
        back.extend((bg == 1).then(|| "darwin bg".to_string()));
        back.extend((role == 3 || role == 6).then(|| format!("role {role}")));
        if let Some(fs) = fs {
            let bid = self.bundle_id(&r.exe);
            let (vis, task, scenes) = fs.pids.get(&r.dpid).copied().unwrap_or((-1, -1, -1));
            // FrontBoard's per-scene visibility tells an app left at the home screen from one on screen
            match (scenes, vis) {
                (s, _) if s > 0 => fore.push("scene visible".into()),
                (0, 1) if now - start > SCENE_SETTLE => back.push("no visible scene".into()),
                (0, 1) => fore.push("launching".into()),
                (_, 1) => fore.push("visible".into()),
                (_, 0) => back.push("not visible".into()),
                _ => {}
            }
            // FrontBoard holds its bootstrapping assertion until a launching app's first scene connects: an app still
            // starting (a long App.init on a slow host) is not one left at the home screen. Only the dumps asked for
            // right before a kill carry it. Not past LAUNCH_MAX: an app hung before its first scene (that a device's
            // scene-create watchdog would end) is not kept for good once the user went home.
            if now - start < LAUNCH_MAX && fs.dumps.get(&r.dpid).is_some_and(|d| bootstrapping(d)) {
                fore.push("bootstrapping".into());
            }
            back.extend((task == RB_SUSPENDED).then(|| "rb suspended".to_string()));
            if let (Some(layout), Some(b)) = (&fs.layout, &bid) {
                if layout.contains(b) { &mut fore } else { &mut back }.push("layout".into());
            }
            if let (Some(front), Some(b)) = (&fs.front, &bid) {
                if front == b { &mut fore } else { &mut back }.push(format!("frontmost {front}"));
            }
        }
        if self.debugged(r.dpid, start) {
            fore.push("debugger".into());
        }
        // an audio-mode app streaming output (issue #60)
        let audio = self.info(&r.exe).and_then(|d| d.get("UIBackgroundModes")?.as_array()).is_some_and(|a| a.iter().any(|m| m.as_string() == Some("audio")));
        if audio && self.cfg.audio_out.join(r.lpid.to_string()).exists() {
            fore.push("playing audio".into());
        }
        if self.cfg.apps_need_suspension && !sm {
            back.clear();
        }
        (back, fore)
    }

    /// The simulator's memory-pressure event: touched when an app goes to the background, at most every WARN_EVERY s
    fn memory_warning(&mut self, now: f64) {
        if !self.cfg.warn || now - self.warned < self.cfg.k("WARN_EVERY") {
            return;
        }
        self.warned = now;
        let Ok(c) = std::ffi::CString::new(self.cfg.data.join("var/run/memory_warning_simulation").into_os_string().into_encoded_bytes()) else { return };
        // SAFETY: a valid path; NULL times means now
        if unsafe { libc::utimes(c.as_ptr(), std::ptr::null()) } == 0 {
            info!("memory warning");
        }
    }

    fn grace(&self, exe: &str, base: f64) -> f64 {
        self.cfg.k("MAX").min(base * 2f64.powi(self.kills.get(exe).copied().unwrap_or(0)))
    }

    /// Records a CPU sample; true when the process used under CPU_IDLE s over the last CPU_WIN s
    fn cpu_idle(&mut self, key: Key, now: f64, cpu: f64) -> bool {
        let h = &mut self.seen.entry(key).or_default().cpu;
        h.push((now, cpu));
        while h.len() > 2 && h[1].0 <= now - CPU_WIN {
            h.remove(0);
        }
        h[0].0 <= now - CPU_WIN + POLL && cpu - h[0].1 < CPU_IDLE
    }

    /// CPU samples only (--status samples CPU_WIN first)
    pub fn sample(&mut self, w: &mut dyn World) {
        for (dpid, p) in w.procs() {
            let t = w.now();
            self.cpu_idle((dpid, p.start.to_bits()), t, p.cpu);
        }
    }

    /// Relaunched soon after its kill: something needs it, its grace doubles
    fn came_back(&mut self, procs: &Procs) {
        for (_, p) in procs {
            let Some(&k) = self.killed_at.get(&p.exe) else { continue };
            if p.start >= k + RELAUNCH {
                self.killed_at.remove(&p.exe);
            }
            if !(k < p.start && p.start < k + RELAUNCH) {
                continue;
            }
            self.killed_at.remove(&p.exe);
            let n = *self.kills.entry(p.exe.clone()).and_modify(|n| *n += 1).or_insert(1);
            let name = name_of(&p.exe);
            if p.start < k + self.cfg.k("INSTANT") && !self.cfg.is_app(&p.exe) && !p.exe.contains(".appex/") {
                let i = *self.instant.entry(p.exe.clone()).and_modify(|n| *n += 1).or_insert(1);
                if i >= 2 && self.cfg.resident.insert(name.to_string()) {
                    info!("{name} is in use (back at once twice): kept from now on");
                }
            }
            info!("{name} came back {:.0} s after its kill; grace now x{}", p.start - k, 1u64 << n.min(63));
        }
    }

    /// The WATCHED daemons that went since the last sweep, other than by this service's reclaim, and those that
    /// started (after the first sweep): one line each, as logged.
    fn watch(&mut self, procs: &Procs, now: f64) -> Vec<String> {
        let cur: HashMap<Key, String> =
            procs.iter().filter(|(_, p)| WATCHED.contains(&name_of(&p.exe))).map(|(d, p)| ((*d, p.start.to_bits()), name_of(&p.exe).to_string())).collect();
        let mut lines = vec![];
        if let Some(prev) = self.watched.take() {
            let mut gone: Vec<(&Key, &String)> = prev.iter().filter(|(k, _)| !cur.contains_key(*k)).collect();
            gone.sort();
            for (k, name) in gone {
                if !self.reclaimed.remove(&k.0) {
                    lines.push(format!("{name} (pid {}) went after {:.0} s: exited, crashed or unloaded (not reclaimed here)", k.0, now - f64::from_bits(k.1)));
                }
            }
            let mut new: Vec<(&Key, &String)> = cur.iter().filter(|(k, _)| !prev.contains_key(*k)).collect();
            new.sort();
            for (k, name) in new {
                lines.push(format!("{name} started (pid {})", k.0));
            }
        }
        self.watched = Some(cur);
        lines
    }

    /// One sweep: reclaims what is due (status: prints what would be and when). Returns the Linux pids killed.
    pub fn sweep(&mut self, w: &mut dyn World, verbose: bool, status: bool) -> Vec<i64> {
        let now = w.now();
        let (susp, js, procs) = (w.marks(false), w.marks(true), w.procs());
        if !status && !procs.is_empty() {
            let live_pids: HashSet<i64> = procs.iter().map(|(d, _)| *d).collect();
            w.prune_marks(&live_pids, now);
        }
        self.came_back(&procs);
        if !status {
            for l in self.watch(&procs, now) {
                info!("{l}");
            }
        }
        let live: HashSet<Key> = procs.iter().map(|(d, p)| (*d, p.start.to_bits())).collect();
        self.seen.retain(|k, _| live.contains(k));
        let roomy = w.roomy();
        let mut rows = vec![];
        for (dpid, p) in procs {
            let key = (dpid, p.start.to_bits());
            // (a mark older than the process is a reused pid's)
            let mark = |m: &Marks| m.get(&dpid).filter(|m| m.0 + 1.0 >= p.start).cloned();
            let (sm, jm, idle) = (mark(&susp), mark(&js), self.cpu_idle(key, now, p.cpu));
            // arm64host matches park entries anywhere in the executable path.
            // A bundle such as Spotlight.app is absent from the basename.
            if !self.cfg.parked.iter().any(|k| p.exe.contains(k.as_str())) {
                rows.push(Row { dpid, lpid: p.lpid, exe: p.exe, start: p.start, key, sm, jm, idle });
            } else if status {
                println!("  parked {:<40} pid {dpid}", name_of(&p.exe));
            }
        }
        let mut app_rows: Vec<usize> = (0..rows.len()).filter(|&i| self.cfg.is_app(&rows[i].exe) && !has_any(&rows[i].exe, NEVER)).collect();
        // issue #60: no app is reclaimed while a UI test's runner lives (Apple's simulator has no jetsam in a test)
        let runners: Vec<usize> = app_rows.iter().copied().filter(|&i| self.test_runner(&rows[i].exe)).collect();
        app_rows.retain(|i| !runners.contains(i));
        let testing = !runners.is_empty();
        let mut fg_app = testing;
        if testing {
            app_rows.iter().for_each(|i| self.seen.get_mut(&rows[*i].key).unwrap().bg = None);
        }
        let judged: &[usize] = if testing { &[] } else { &app_rows };
        if !judged.is_empty() && now - self.front_asked > FRONT_EVERY {
            self.front_asked = now;
            w.ask_front(&judged.iter().map(|&i| rows[i].dpid).collect::<Vec<_>>());
        }
        let fs = w.front_state();
        let inp = crate::fsx::mtime_secs(&self.cfg.data.join("tmp/x86sim-input")).unwrap_or(0.0);
        // (not a UI service, background since, row)
        let mut apps: Vec<(bool, f64, usize)> = vec![];
        for &i in judged {
            let r = &rows[i];
            let (back, fore) = self.app_view(r, r.sm.is_some(), r.jm.as_ref(), fs.as_ref(), r.start, now);
            let uisvc = has_any(&r.exe, UISVC);
            if back.is_empty() || !fore.is_empty() {
                let st = self.seen.get_mut(&r.key).unwrap();
                (st.bg, st.fg_seen) = (None, now);
                fg_app |= !uisvc;
                continue;
            }
            // A status query has no previous observations. Nor is a UI service
            // first seen in the background an app leaving the foreground.
            let st = &self.seen[&r.key];
            if !status && st.bg.is_none() && (!uisvc || st.fg_seen > 0.0) {
                self.memory_warning(now);
            }
            let st = self.seen.get_mut(&r.key).unwrap();
            let since = *st.bg.get_or_insert(r.sm.as_ref().map_or(now, |m| m.0));
            st.why = back.join(", ");
            st.uisvc |= uisvc;
            apps.push((!st.uisvc, since, i));
        }
        // most recently backgrounded first; UI services last (stable, as seen)
        apps.sort_by(|a, b| (b.0, b.1).partial_cmp(&(a.0, a.1)).unwrap_or(std::cmp::Ordering::Equal));
        let mut due: Vec<(usize, String)> = vec![];
        for (n, &(_, since, i)) in apps.iter().enumerate() {
            let (r, st) = (&rows[i], &self.seen[&rows[i].key]);
            let knob = match (st.uisvc, (n as f64) < self.cfg.k("KEEP")) {
                (true, _) => "UISVC",
                (_, true) => "LAST",
                _ => "APP",
            };
            let base = self.cfg.k(knob).max(if roomy && !st.uisvc { self.cfg.k("IDLE_HOT") } else { 0.0 });
            let g = self.grace(&r.exe, base);
            // touched or typed while this app was in front: kept INPUT s
            let used = inp != 0.0 && now - inp < self.cfg.k("INPUT") && st.fg_seen >= inp - 2.0 * POLL;
            if now - since > g && !used {
                due.push((i, format!("app in the background {:.0} s ({})", now - since, st.why)));
            } else if status {
                println!("  app    {:<40} {:5.0} s of {g:.0} ({}){}", name_of(&r.exe), now - since, st.why, if used { ", in use" } else { "" });
            }
        }
        let mut killed: Vec<(i64, i64, String, String)> = vec![];
        if !due.is_empty() && !status {
            // right before the kill: RunningBoard's and SpringBoard's view again, fresh; anything in front now is kept
            let pids: Vec<i64> = due.iter().map(|d| rows[d.0].dpid).collect();
            let dumps: Vec<(i64, String)> = due.iter().filter_map(|d| Some((rows[d.0].dpid, self.bundle_id(&rows[d.0].exe)?))).collect();
            self.front_asked = w.now();
            let fresh = w.wait_front(&pids, &dumps);
            let (susp2, js2) = (w.marks(false), w.marks(true));
            for (i, why) in due {
                let r = &rows[i];
                let s0 = w.start_of(r.lpid);
                let sm2 = susp2.get(&r.dpid).is_some_and(|m| m.0 + 1.0 >= s0);
                let (back, fore) = self.app_view(r, sm2, js2.get(&r.dpid).filter(|m| m.0 + 1.0 >= s0), fresh.as_ref(), s0, w.now());
                // without a fresh answer only the Linux-side signals count (issue #60)
                if fresh.is_none() && fore.is_empty() && back.is_empty() {
                    continue;
                }
                if !fore.is_empty() || back.is_empty() {
                    let what = if fore.is_empty() { "no background signal any more".into() } else { format!("foreground ({})", fore.join(", ")) };
                    info!("kept {} (pid {}): {what}", name_of(&r.exe), r.dpid);
                    self.seen.get_mut(&r.key).unwrap().bg = None;
                    continue;
                }
                // killed on RunningBoard's view alone: its full state, for the log
                if !(sm2 || back.iter().any(|b| b == "darwin bg" || b.starts_with("role"))) {
                    let d = fresh.as_ref().and_then(|f| f.dumps.get(&r.dpid)).map(|v| v.join(" ")).unwrap_or_default();
                    let flat: String = d.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(4000).collect();
                    info!("{} (pid {}) state: {}", name_of(&r.exe), r.dpid, if flat.is_empty() { "-" } else { &flat });
                }
                killed.push((r.lpid, r.dpid, r.exe.clone(), why));
            }
        }
        // HOT's long grace is for app opens: not at an untouched home screen
        let warm = now - inp.max(self.start) < self.cfg.k("IDLE_HOT");
        let host_apps = app_rows.iter().any(|&i| !has_any(&rows[i].exe, UISVC));
        let tests_active = testing || crate::xctest::active(&self.cfg.data);
        for r in &rows {
            if r.exe.contains(".appex/") {
                if (self.cfg.webkit_with_app && r.exe.contains("com.apple.WebKit.") && host_apps) || has_any(&r.exe, NEVER_EXT) {
                    continue;
                }
                if let Some(sm) = r.sm.as_ref().filter(|sm| now - sm.0 > self.grace(&r.exe, self.cfg.k("EXT"))) {
                    if !self.debugged(r.dpid, r.start) {
                        killed.push((r.lpid, r.dpid, r.exe.clone(), format!("extension suspended {:.0} s", now - sm.0)));
                    }
                }
                continue;
            }
            let Some(jm) = r.jm.as_ref().filter(|j| j.1.len() >= 2) else { continue };
            let (dirty, name) = (jm.1[1], name_of(&r.exe));
            let idle_exit = dirty & 2 != 0 || self.cfg.demand.contains(name) || (self.cfg.xpc_idle && r.exe.contains(".xpc/"));
            if self.cfg.is_app(&r.exe) || !self.cfg.daemons || self.cfg.resident.contains(name) || dirty & 1 == 0 || !idle_exit {
                continue;
            }
            let st = self.seen.get_mut(&r.key).unwrap();
            // A target can exit before the next one installs or attaches.
            // Let these services earn a full idle interval after the run.
            let in_use = tests_active && TEST_SVC.contains(&name);
            if in_use || !r.idle || (dirty & 4 != 0 && !self.cfg.dirty_ok.contains(name)) {
                st.clean = None;
                continue;
            }
            // clean since its last dirty flip and since it was seen idle
            let since = jm.0.max(*st.clean.get_or_insert(now));
            let base = match (dirty & 4 != 0, fg_app || tests_active || roomy || (self.cfg.hot.contains(name) && warm)) {
                (true, _) => self.cfg.k("DIRTY_IDLE").max(if fg_app { self.cfg.k("IDLE_HOT") } else { 0.0 }),
                (false, true) => self.cfg.k("IDLE_HOT"),
                (false, false) => self.cfg.k("IDLE"),
            };
            let g = self.grace(&r.exe, base);
            if now - since > g {
                killed.push((r.lpid, r.dpid, r.exe.clone(), format!("daemon {} and idle {:.0} s", if dirty & 4 != 0 { "dirty" } else { "clean" }, now - since)));
            } else if status {
                println!("  daemon {name:<40} {:5.0} s of {g:.0}", now - since);
            }
        }
        if status {
            println!("  foreground app: {fg_app}{}", if testing { " (a UI test runs: no app is reclaimed)" } else { "" });
            return vec![];
        }
        let mut done = vec![];
        for (lpid, dpid, exe, why) in &killed {
            if w.kill(*lpid) {
                if WATCHED.contains(&name_of(exe)) {
                    self.reclaimed.insert(*dpid);
                }
                self.killed_at.insert(exe.clone(), w.now());
                info!("killed {} (pid {dpid}, {why})", name_of(exe));
                done.push(*lpid);
            }
        }
        if verbose {
            println!("{} suspended, {} tracked, {} killed", susp.len(), js.len(), killed.len());
        }
        done
    }
}

/// `x86sim ctl jetsam [--once] [-v] [--status]`
pub fn run(once: bool, verbose: bool, status: bool) -> anyhow::Result<()> {
    if env("X86SIM_JETSAM").as_deref() == Some("0") {
        return Ok(());
    }
    let cfg = Config::from_env()?;
    let start = now();
    let mut w = Live::new(cfg.clone(), start);
    let mut j = Jetsam::new(cfg, start);
    if status {
        while now() < start + CPU_WIN + POLL {
            j.sample(&mut w);
            std::thread::sleep(Duration::from_secs_f64(POLL));
        }
        j.sweep(&mut w, false, true);
        return Ok(());
    }
    loop {
        j.sweep(&mut w, verbose, false);
        if once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs_f64(POLL));
    }
}

// ---- a recorded scenario (tests, the old-vs-new oracle) ----

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// `--simulate FILE`: {"start": T, "sweeps": [Sweep]}; the rest (Info.plists, debug sockets, simaudio's marks, the
/// input mark) is read for real. Prints the log, then "sweep N killed: [lpids]" after each sweep.
#[derive(Deserialize)]
struct Scenario {
    start: Option<f64>,
    sweeps: Vec<Sweep>,
}

#[derive(Deserialize, Clone)]
struct Sweep {
    now: f64,
    /// [dpid, lpid, exe, start, cpu]
    procs: Vec<(i64, i64, String, f64, f64)>,
    /// [pid, mtime] (absent: the real directory)
    susp: Option<Vec<(i64, f64)>>,
    /// [pid, mtime, fields]
    jetsam: Option<Vec<(i64, f64, Vec<i64>)>>,
    #[serde(default)]
    front: Option<Front>,
    /// absent: as front
    #[serde(default, deserialize_with = "present")]
    fresh: Option<Option<Front>>,
    #[serde(default)]
    start_of: HashMap<String, f64>,
    #[serde(default)]
    roomy: bool,
    #[serde(default)]
    status: bool,
    #[serde(default)]
    verbose: bool,
}

struct Simulated {
    cfg: Config,
    s: Sweep,
    killed: Vec<i64>,
}

impl World for Simulated {
    fn now(&mut self) -> f64 {
        self.s.now
    }

    fn procs(&mut self) -> Procs {
        self.s.procs.iter().map(|p| (p.0, Proc { lpid: p.1, exe: p.2.clone(), start: p.3, cpu: p.4 })).collect()
    }

    fn marks(&mut self, jetsam: bool) -> Marks {
        match (jetsam, &self.s.susp, &self.s.jetsam) {
            (false, Some(m), _) => m.iter().map(|m| (m.0, (m.1, Vec::new()))).collect(),
            (true, _, Some(m)) => m.iter().map(|m| (m.0, (m.1, m.2.clone()))).collect(),
            _ => read_marks(if jetsam { &self.cfg.jdir } else { &self.cfg.dir }, jetsam),
        }
    }

    fn ask_front(&mut self, _: &[i64]) {}

    fn front_state(&mut self) -> Option<Front> {
        self.s.front.clone()
    }

    fn wait_front(&mut self, _: &[i64], _: &[(i64, String)]) -> Option<Front> {
        self.s.fresh.clone().unwrap_or_else(|| self.s.front.clone())
    }

    fn start_of(&mut self, lpid: i64) -> f64 {
        self.s.start_of.get(&lpid.to_string()).copied().or_else(|| self.s.procs.iter().find(|p| p.1 == lpid).map(|p| p.3)).unwrap_or(0.0)
    }

    fn kill(&mut self, lpid: i64) -> bool {
        self.killed.push(lpid);
        true
    }

    fn roomy(&mut self) -> bool {
        self.s.roomy
    }
}

pub fn simulate(path: &Path) -> anyhow::Result<()> {
    let sc: Scenario = serde_json::from_slice(&std::fs::read(path)?)?;
    let cfg = Config::from_env()?;
    let mut j = Jetsam::new(cfg.clone(), sc.start.unwrap_or_else(now));
    for (n, s) in sc.sweeps.into_iter().enumerate() {
        let (verbose, status) = (s.verbose, s.status);
        let mut w = Simulated { cfg: cfg.clone(), s, killed: Vec::new() };
        j.sweep(&mut w, verbose, status);
        println!("sweep {n} killed: [{}]", w.killed.iter().map(i64::to_string).collect::<Vec<_>>().join(", "));
    }
    Ok(())
}

/// `--front`: openurl's last answer for this device, parsed (JSON; null when none or stale)
pub fn front_json() -> anyhow::Result<String> {
    Ok(serde_json::to_string(&front_state(&Config::from_env()?.front(), 0.0))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_must_be_known_before_looking_at_guests() {
        assert!(is_guest_init("2423\t1"));
        assert!(is_guest_init("2423  2 1\n"));
        assert!(!is_guest_init("1"));
        assert!(!is_guest_init("2423 1 2"));
        assert!(!is_guest_init(""));
        let prefix = std::env::temp_dir().join(format!("no-container-{}", std::process::id()));
        let mut live = Live::new(Config { prefix: prefix.to_string_lossy().into_owned(), ..Default::default() }, now());
        assert!(live.procs().is_empty());
        assert!(live.ns.is_none() && live.cg.is_none());
        assert_eq!(live.full_t, 0.0);
        // still none past the first minute: said once in the log
        assert!(!live.ns_missing);
        live.start -= NS_KEEP + 1.0;
        assert!(live.procs().is_empty() && live.ns_missing);
    }

    /// a phone up for two days had 8985 marks of processes long gone, all read every 2 s
    #[test]
    fn marks_of_dead_pids_are_pruned() {
        let d = std::env::temp_dir().join(format!("x86sim-marks-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let t = now();
        for (pid, age) in [(1, 500.0), (2, 500.0), (3, 5.0)] {
            let f = std::fs::File::create(d.join(pid.to_string())).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs_f64(t - age)).unwrap();
        }
        let live = HashSet::from([1]);
        prune_marks(&d, &live, t);
        let mut left: Vec<i64> = read_marks(&d, false).into_keys().collect();
        left.sort();
        // 1 runs; 3 may have started since the processes were listed
        assert_eq!(left, [1, 3]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn front_answer_parsed() {
        let f = parse_front("com.apple.Maps\npid 7 1 4 0\ndump 7 state <RBS| task:running\n  endowments: x>\ndump 7 bks 8 (null)\npid 8 0 3\nlayout 2 a b\nlayout -1 c\npid x 1 2 3\n");
        assert_eq!(f.front.as_deref(), Some("com.apple.Maps"));
        assert_eq!(f.pids.get(&7), Some(&(1, 4, 0)));
        assert_eq!(f.pids.get(&8), Some(&(0, 3, -1)));
        assert_eq!(f.dumps[&7].len(), 3);
        assert_eq!(f.dumps[&7][1], "endowments: x>");
        assert_eq!(f.layout, Some(["a", "b"].iter().map(|s| s.to_string()).collect()));
        assert_eq!(parse_front("?\n").front, None);
    }

    #[test]
    fn launching_app_is_bootstrapping() {
        // the state dump of an app killed 91 s into its launch as "no visible scene", and of one at the home screen
        let f = parse_front(concat!(
            "com.apple.springboard\n",
            "pid 9 1 4 0\n",
            "dump 9 state <RBSProcessState| task:running-active cpuRole:UserInteractiveFocal rbAssertions:[ ",
            "<RBSProcessAssertionInfo| type:2 reason:10000 name:\"Domain\" domain:\"com.apple.frontboard:SuspendableRole-UIFocal,",
            "com.apple.frontboard:SuspendableJetsamPriority-Foreground,com.apple.frontboard:SuspendableBootstrapping,",
            "com.apple.pagein-prefetching:LaunchPrefetch\" expl:\"FBApplicationProcess\"> ]>\n",
            "dump 9 bks 8 { BKSApplicationStateAppIsFrontmost = 1; SBApplicationStateKey = 8; }\n",
            "pid 10 1 4 0\n",
            "dump 10 state <RBSProcessState| task:running-active rbAssertions:[ <RBSProcessAssertionInfo| type:2 ",
            "domain:\"com.apple.frontboard:SuspendableRole-UIFocal\" expl:\"FBApplicationProcess\"> ]>\n",
        ));
        assert!(super::bootstrapping(&f.dumps[&9]));
        assert!(!super::bootstrapping(&f.dumps[&10]));
        assert!(!super::bootstrapping(&[]));
        // foreground while launching, not for good: an app still bootstrapping LAUNCH_MAX s on is judged as any other
        let mut j = Jetsam::new(Config::default(), 0.0);
        let r = Row { dpid: 9, lpid: 9, exe: "/nonexistent/A.app/A".into(), start: 0.0, key: (9, 0), sm: None, jm: None, idle: true };
        let fore = |j: &mut Jetsam, now: f64| j.app_view(&r, false, None, Some(&f), 0.0, now).1;
        assert!(fore(&mut j, 100.0).contains(&"bootstrapping".to_string()));
        assert!(!fore(&mut j, super::LAUNCH_MAX + 1.0).contains(&"bootstrapping".to_string()));
    }

    /// A memory warning is a background transition: never from --status, nor a UI service first seen in the
    /// background (Spotlight at boot); an app first seen there still raises one
    #[test]
    fn warning_requires_a_background_event_outside_status() {
        let cfg = Config {
            data: std::env::temp_dir().join(format!("x86sim-warning-{}", std::process::id())),
            warn: true, knobs: KNOBS.into_iter().collect(), ..Default::default()
        };
        let check = |exe: &str, status: bool, first_in_front: bool| {
            let mut j = Jetsam::new(cfg.clone(), 0.0);
            let mut w = Simulated {
                cfg: cfg.clone(),
                s: Sweep {
                    now: 1000.0, procs: vec![(1, 101, exe.into(), 1.0, 0.0)],
                    susp: Some(vec![]), jetsam: Some(vec![]), front: None, fresh: None,
                    start_of: HashMap::new(), roomy: false, status, verbose: false,
                },
                killed: vec![],
            };
            if first_in_front {
                j.sweep(&mut w, false, status);
            }
            w.s.now = 1002.0;
            w.s.susp = Some(vec![(1, 1002.0)]);
            j.sweep(&mut w, false, status);
            w.s.now = 1015.0; // past WARN_EVERY, still the same background interval
            j.sweep(&mut w, false, status);
            j.warned
        };
        let service = "/Applications/Spotlight.app/Spotlight";
        let app = "/Applications/Example.app/Example";
        assert_eq!(check(app, true, false), 0.0);
        assert_eq!(check(service, false, false), 0.0);
        assert_eq!(check(service, false, true), 1002.0);
        assert_eq!(check(app, false, true), 1002.0);
        assert_eq!(check(app, false, false), 1002.0);
    }

    /// issue #295: MTLCompilerService and pkd going (not by a reclaim) and starting are logged; the first sweep, other
    /// processes and a reclaimed one are not
    #[test]
    fn watched_daemons_logged() {
        let p = |dpid: i64, exe: &str, start: f64| (dpid, Proc { lpid: dpid + 1000, exe: exe.into(), start, cpu: 0.0 });
        const MTLC: &str = "/Volumes/SystemRoot/System/Library/Frameworks/Metal.framework/XPCServices/MTLCompilerService.xpc/MTLCompilerService";
        let mut j = Jetsam::default();
        assert!(j.watch(&vec![p(10, MTLC, 1.0), p(11, "/usr/libexec/pkd", 2.0), p(12, "/usr/libexec/trustd", 3.0)], 5.0).is_empty());
        assert_eq!(j.watch(&vec![p(11, "/usr/libexec/pkd", 2.0)], 65.0), ["MTLCompilerService (pid 10) went after 64 s: exited, crashed or unloaded (not reclaimed here)"]);
        assert_eq!(j.watch(&vec![p(11, "/usr/libexec/pkd", 2.0), p(20, MTLC, 70.0)], 71.0), ["MTLCompilerService started (pid 20)"]);
        j.reclaimed.insert(11);
        // pid 11 reused by another pkd: the old one went (reclaimed: not logged), the new one started
        assert_eq!(j.watch(&vec![p(11, "/usr/libexec/pkd", 80.0), p(20, MTLC, 70.0)], 81.0), ["pkd started (pid 11)"]);
    }

    #[test]
    fn names() {
        assert_eq!(name_of("/Volumes/SystemRoot/x/Foo.app/Foo"), "Foo");
        assert_eq!(name_of("/usr/libexec/trustd/"), "trustd");
        assert_eq!(host_path("/Volumes/SystemRoot/a/b"), "/a/b");
    }

    #[test]
    fn parked_bundle_is_not_reaped_or_treated_as_a_background_app() {
        let cfg = Config { parked: vec!["Spotlight.app".into(), "WidgetRenderer".into()], knobs: KNOBS.into_iter().collect(), ..Default::default() };
        let mut j = Jetsam::new(cfg.clone(), 0.0);
        let mut world = Simulated {
            cfg,
            s: Sweep {
                now: 1000.0,
                procs: vec![
                    (1, 101, "/Applications/Spotlight.app/Spotlight".into(), 1.0, 0.0),
                    (2, 102, "/Applications/Other.app/WidgetRenderer".into(), 1.0, 0.0),
                    (3, 103, "/Applications/Other.app/Spotlight".into(), 1.0, 0.0),
                ],
                susp: Some(vec![(1, 5.0), (2, 5.0), (3, 5.0)]), jetsam: Some(vec![]),
                front: None, fresh: None, start_of: HashMap::new(), roomy: false, status: false, verbose: false,
            },
            killed: vec![],
        };
        // Same basename in an unrelated bundle still goes through the normal policy.
        assert_eq!(j.sweep(&mut world, false, false), [103]);
        assert!(!j.runner.contains_key(&world.s.procs[0].2));
        assert!(!j.runner.contains_key(&world.s.procs[1].2));
    }

    #[test]
    fn cgroup_covers_the_sweep() {
        // every container process the full sweep saw must be listed; one that has ended since does not count
        let listed = [10, 11];
        assert!(cgroup_covers(&listed, &["10".into(), "11".into()]));
        let me = std::process::id().to_string();
        assert!(!cgroup_covers(&listed, &["10".into(), me]));
        assert!(cgroup_covers(&listed, &["10".into(), "4294967294".into()]));
    }

    #[test]
    fn between_targets_only_the_test_services_keep_their_idle_grace() {
        let data = std::env::temp_dir().join(format!("x86sim-test-services-{}", std::process::id()));
        let work = crate::xctest::work_root(&data);
        std::fs::create_dir_all(&work).unwrap();
        let lock = std::fs::File::open(&work).unwrap();
        lock.try_lock_shared().unwrap();
        let cfg = Config { data: data.clone(), knobs: KNOBS.into_iter().collect(), daemons: true, ..Default::default() };
        let mut j = Jetsam::new(cfg.clone(), 0.0);
        let sweep = |j: &mut Jetsam, now: f64, other: bool| {
            let mut daemons = vec!["testmanagerd", "installd", "installcoordinationd", "com.apple.MobileInstallationHelperService"];
            if other {
                daemons.push("unrelated");
            }
            let s = Sweep {
                now,
                procs: daemons.iter().zip(1..).map(|(n, pid)| (pid, 100 + pid, format!("/usr/libexec/{n}"), 1.0, 0.0)).collect(),
                jetsam: Some((1..=daemons.len() as i64).map(|pid| (pid, 5.0, vec![0, 3])).collect()),
                susp: Some(vec![]), front: None, fresh: None, start_of: HashMap::new(), roomy: false, status: false, verbose: false,
            };
            j.sweep(&mut Simulated { cfg: cfg.clone(), s, killed: vec![] }, false, false)
        };
        assert!(sweep(&mut j, 1000.0, true).is_empty());
        assert!(sweep(&mut j, 1010.0, true).is_empty());
        // while the run holds the phone, other clean daemons have IDLE_HOT's grace (600 s), not IDLE's (30 s)
        assert!(sweep(&mut j, 1050.0, true).is_empty());
        assert_eq!(sweep(&mut j, 1611.0, true), [105]);
        drop(lock);
        assert!(sweep(&mut j, 1613.0, false).is_empty());
        assert_eq!(sweep(&mut j, 1645.0, false), [101, 102, 103, 104]);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn idle_daemons_stay_while_the_host_has_memory_to_spare() {
        let cfg = Config { knobs: KNOBS.into_iter().collect(), daemons: true, ..Default::default() };
        let mut j = Jetsam::new(cfg.clone(), 0.0);
        let mut sweep = |now: f64, roomy: bool| {
            let s = Sweep {
                now, procs: vec![(1, 101, "/usr/libexec/assetsd".into(), 1.0, 0.0)], jetsam: Some(vec![(1, 5.0, vec![0, 3])]),
                susp: Some(vec![]), front: None, fresh: None, start_of: HashMap::new(), roomy, status: false, verbose: false,
            };
            j.sweep(&mut Simulated { cfg: cfg.clone(), s, killed: vec![] }, false, false)
        };
        assert!(sweep(1000.0, true).is_empty());
        assert!(sweep(1010.0, true).is_empty());
        assert!(sweep(1050.0, true).is_empty());
        // memory got short: due at once by IDLE's grace
        assert_eq!(sweep(1052.0, false), [101]);
    }

    #[test]
    fn memory_used_of_a_cap() {
        let d = std::env::temp_dir().join(format!("x86sim-cap-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let used = |max: &str, anon: u64| {
            std::fs::write(d.join("memory.max"), max).unwrap();
            // the page cache does not count: the kernel drops it by itself
            std::fs::write(d.join("memory.stat"), format!("anon {anon}\nfile 11000000000\nshmem 100000000\nanon_thp 9000000000\n")).unwrap();
            used_of_cap(&d).map(|(used, cap)| (used as u64, cap as u64))
        };
        assert_eq!(used("12884901888\n", 1_900_000_000), Some((1907, 12288)));
        assert_eq!(used("max\n", 1_900_000_000), None);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn knobs_reject_non_finite_and_negative_values() {
        assert_eq!(parse_knob("APP", None, 30.0).unwrap(), 30.0);
        assert_eq!(parse_knob("APP", Some("0"), 30.0).unwrap(), 0.0);
        assert_eq!(parse_knob("APP", Some(" 12.5 "), 30.0).unwrap(), 12.5);
        for bad in ["-1", "-0.01", "NaN", "inf", "-inf", "infinity", "", "abc"] {
            assert!(parse_knob("APP", Some(bad), 30.0).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn marks_ignore_symlinks_special_files_and_oversized_entries() {
        let d = std::env::temp_dir().join(format!("x86sim-marks-safe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let t = now();
        let old = std::time::UNIX_EPOCH + Duration::from_secs_f64(t - 500.0);
        let write_old = |p: &Path, body: &str| {
            std::fs::write(p, body).unwrap();
            std::fs::File::open(p).unwrap().set_modified(old).unwrap();
        };
        write_old(&d.join("10"), "10 3 0 0 0\n");
        write_old(&d.join("target"), "10 3 0 0 0\n");
        std::os::unix::fs::symlink(d.join("target"), d.join("11")).unwrap();
        let fifo = d.join("12");
        let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        std::fs::create_dir(d.join("13")).unwrap();
        write_old(&d.join("14"), &"1 ".repeat(2500));

        // Only regular mark 10 is accepted for fields=true (14 exceeds the 4 KiB cap).
        let with_fields = read_marks(&d, true);
        assert_eq!(with_fields.keys().copied().collect::<Vec<_>>(), [10]);
        let mut without_fields: Vec<i64> = read_marks(&d, false).into_keys().collect();
        without_fields.sort();
        assert_eq!(without_fields, [10, 14]);

        // Prune removes stale regular numeric marks but leaves symlinks, FIFOs, dirs and non-numeric files untouched.
        prune_marks(&d, &HashSet::new(), t);
        assert!(!d.join("10").exists());
        assert!(!d.join("14").exists());
        assert!(d.join("target").exists());
        assert!(std::fs::symlink_metadata(d.join("11")).is_ok_and(|m| m.file_type().is_symlink()));
        assert!(std::fs::symlink_metadata(&fifo).is_ok());
        assert!(d.join("13").is_dir());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn status_is_read_only_and_prune_runs_on_its_own_cadence() {
        struct CountingWorld {
            now: f64,
            procs: Procs,
            pruned: Vec<(HashSet<i64>, f64)>,
        }
        impl World for CountingWorld {
            fn now(&mut self) -> f64 { self.now }
            fn procs(&mut self) -> Procs { self.procs.clone() }
            fn marks(&mut self, _: bool) -> Marks { Marks::new() }
            fn prune_marks(&mut self, live: &HashSet<i64>, now: f64) { self.pruned.push((live.clone(), now)); }
            fn ask_front(&mut self, _: &[i64]) {}
            fn front_state(&mut self) -> Option<Front> { None }
            fn wait_front(&mut self, _: &[i64], _: &[(i64, String)]) -> Option<Front> { None }
            fn start_of(&mut self, _: i64) -> f64 { 0.0 }
            fn kill(&mut self, _: i64) -> bool { false }
        }
        let cfg = Config { knobs: KNOBS.into_iter().collect(), ..Default::default() };
        let mut j = Jetsam::new(cfg, 0.0);
        let one = vec![(7, Proc { lpid: 107, exe: "/usr/libexec/demo".into(), start: 1.0, cpu: 0.0 })];
        let mut w = CountingWorld { now: 1000.0, procs: one.clone(), pruned: vec![] };
        j.sweep(&mut w, false, true);
        assert!(w.pruned.is_empty(), "--status must not prune marks");
        w.procs.clear();
        j.sweep(&mut w, false, false);
        assert!(w.pruned.is_empty(), "empty proc list must not prune marks");
        w.procs = one;
        j.sweep(&mut w, false, false);
        assert_eq!(w.pruned, vec![(HashSet::from([7]), 1000.0)]);

        // Both Live and Retail enforce MARK_GC_EVERY independently of full /proc sweeps.
        let root = std::env::temp_dir().join(format!("x86sim-gc-cadence-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (dir, jdir, exe) = (root.join("suspended"), root.join("jetsam"), root.join("exe"));
        for d in [&dir, &jdir, &exe] {
            std::fs::create_dir_all(d).unwrap();
        }
        let touch_old = |d: &Path, pid: i64, now: f64| {
            let f = std::fs::File::create(d.join(pid.to_string())).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs_f64(now - 500.0)).unwrap();
        };
        let live_set = HashSet::from([1]);
        let mut live = Live::new(Config { dir: dir.clone(), jdir: jdir.clone(), ..Default::default() }, 900.0);
        touch_old(&dir, 1, 1000.0);
        touch_old(&dir, 2, 1000.0);
        touch_old(&jdir, 2, 1000.0);
        live.prune_marks(&live_set, 1000.0);
        assert!(dir.join("1").exists() && !dir.join("2").exists() && !jdir.join("2").exists());
        touch_old(&dir, 3, 1030.0);
        live.prune_marks(&live_set, 1030.0);
        assert!(dir.join("3").exists(), "within MARK_GC_EVERY");
        live.prune_marks(&live_set, 1000.0 + MARK_GC_EVERY + 1.0);
        assert!(!dir.join("3").exists(), "pruned after MARK_GC_EVERY");

        let mut retail = Retail::new(Config { dir: dir.clone(), jdir: jdir.clone(), ..Default::default() }, &root, root.join("cg"));
        for d in [&dir, &jdir, &exe] {
            touch_old(d, 4, 2000.0);
        }
        retail.prune_marks(&live_set, 2000.0);
        assert!(!dir.join("4").exists() && !jdir.join("4").exists() && !exe.join("4").exists());
        touch_old(&exe, 5, 2030.0);
        retail.prune_marks(&live_set, 2030.0);
        assert!(exe.join("5").exists());
        retail.prune_marks(&live_set, 2000.0 + MARK_GC_EVERY + 1.0);
        assert!(!exe.join("5").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
