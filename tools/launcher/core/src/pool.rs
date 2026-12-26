//! Phone pool: phones kept booted at their home screen for agents and CI to take and give back
//! (`x86sim pool up|take|release|renew|status|down|ksm`, MCP pool_status / phone_take / phone_release, the hub's
//! Pool section).
//!
//! - Members of pool P are the phones "<P>-1", "<P>-2", ... (var/device-a64-<P>-<n>), cloned from "<P>-template", a
//!   phone of the pool's model booted once to its home screen and stopped (so a clone never pays the first boot's
//!   LaunchServices / data migration work). A clone is `cp -a --reflink=auto` of the template (on btrfs / XFS a
//!   reflink: a 3.6 GB phone in well under a second and no extra disk until it diverges), then crate::repath (the
//!   data's absolute paths) and crate::mksimdevice (its own UDID, jobs and sim.env), as device create does. Without
//!   reflinks (ext4) a member's re-clone makes its own folder the template again in place, writing only what differs
//!   (`resync`, crate::mirror), rather than copying the whole template.
//! - State: var/pool/<P>.json, read and written under flock(var/pool/<P>.lock): a take is atomic across processes
//!   (two agents never get one phone), and the lock is held only for the read-modify-write, never across a boot.
//! - Leases: holder (text), holder pid + its start time (a reused pid is not the holder), expiry. Any pool command
//!   first reaps leases whose holder process is gone or whose time is up: the phone is reset with the lease's mode and
//!   then free again. The MCP server takes with its own pid: an agent session that ends frees its phones.
//! - Holders and the queue (crate::queue, docs/LIMITS.md): a lease is a hold of the device, renewed by its holder's
//!   use; a member its holder parked, or whose MCP lease ran out, stays as it is until a take waits: then it is reset
//!   and handed over. A free member is the pool's own hold, parked: a boot that waits for a device slot may have its
//!   room (it is stopped, and booted again by the next take that waits). Takes that wait get free members in the
//!   queue's order; the first in line with none free gets a parked one, or has a member that is off booted for it.
//! - Reset on release (in a background worker, `x86sim pool _reset`, so release returns at once; the phone is
//!   "resetting" until the worker is done, and a take never gets it before): none | apps (uninstall every app its
//!   template does not have: their data goes with them, app_state's last exits start over; then Home) | restart (a
//!   fresh boot) | erase (stop, re-clone from the template, boot).
//! - A free member whose phone or watch ended on its own (a crash or a shutdown, not a stop: crate::boot's
//!   <state>/boot-ended) is booted again with a `restart` reset, as one whose SpringBoard hangs is reset.
//! - Frozen while free (State::freeze_idle, `up --freeze on|off`, on by default): a free member at its home screen is
//!   frozen with its watch (crate::pause, the scope's cgroup freezer) once `up` booted it or its reset is done, so a
//!   phone nobody holds takes no CPU; a take thaws it under the lock before handing it out, a reset and `up`'s waits
//!   before they act on it, and a stop thaws by itself (instance::stop_container).
//! - Memory: `up N` boots phones one at a time and each only while MemAvailable stays above a reserve after the
//!   measured cost of one phone (its processes' PSS plus its share of the GPU helper, re-measured from the pool's
//!   running phones; 1500 MB until measured). systemd-oomd ends the whole user session when memory runs out, so a
//!   larger N is cut down rather than risked (--force overrides).
//! - KSM: pool phones are started from a process with PR_SET_MEMORY_MERGE (Linux 6.4+, no root), inherited by the
//!   whole phone (Darling, launchd_sim, every app): when /sys/kernel/mm/ksm/run is 1 their identical pages (the same
//!   runtime, the same translated code) are merged. Turning KSM on needs root: `x86sim pool ksm on` runs the two sudo
//!   commands in the open (on a terminal only); nothing is ever run with sudo behind the user's back.
//! - Paired watches (`up N --watch [MODEL]`, a take with `paired_watch`): member "<P>-<n>" gets the watch
//!   "<P>-<n>-watch", cloned from "<P>-watch-template" (the iPhone's watchOS version, the newest model unless one is
//!   given) and paired with it (crate::pairs, set to start and stop together). A paired take is a member whose phone and
//!   watch are both at their home screen; a pool without watches gets one for the member taken (it is leased while its
//!   watch is made and booted). A reset acts on both: apps uninstalls what either has beyond its
//!   template, restart boots both again, erase re-clones both (same folders, same UDIDs: the pair stays).
use crate::aot::repo_root;
use crate::boot::proc::ProcId;
use crate::instance::{self, Instance};
use crate::queue::{self, Hold, Who};
use crate::rename2;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const RESETS: [&str; 4] = ["none", "apps", "restart", "erase"];
pub const DEFAULT_TTL_S: u64 = queue::DEFAULT_TTL_S;
const DEFAULT_COST_MB: f64 = 1500.0;
/// a paired watch's share, until measured
const DEFAULT_WATCH_MB: f64 = 900.0;
pub const DEFAULT_RESERVE_MB: f64 = 3072.0;

/// what stays free after one more phone: DEFAULT_RESERVE_MB, or the host's X86SIM_MIN_FREE_MEM when larger
pub fn default_reserve_mb() -> f64 {
    crate::limits::status().map(|s| crate::limits::headroom(&s).0).unwrap_or(0.0).max(DEFAULT_RESERVE_MB)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Lease {
    pub holder: String,
    pub holder_pid: Option<u32>,
    /// the holder's start time (/proc/<pid>/stat field 22): a pid reused by another process is not the holder
    pub holder_start: Option<u64>,
    pub taken: u64,
    pub expires: u64,
    /// reset mode when it is released (or reaped)
    pub reset: String,
    /// bundle ids installed when it was taken (what reset "apps" keeps when the template is gone)
    pub apps_at_take: Vec<String>,
    /// the same for its paired watch
    #[serde(default)]
    pub watch_apps_at_take: Vec<String>,
    /// it has a hold in the queue (crate::queue), which has its expiry and says whether it is parked
    #[serde(default)]
    pub held: bool,
    /// when its time is up it is parked, not reset (a holder whose use renews it: an MCP session)
    #[serde(default)]
    pub parks: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Member {
    /// device folder (device-a64-pool-1)
    pub id: String,
    /// "free" | "leased" | "resetting" | "broken" (its folder is no device any more after a failed re-clone: never
    /// handed out; `pool prune` drops it, `pool up` makes it again)
    pub state: String,
    pub lease: Option<Lease>,
    /// the reset worker's pid while resetting
    pub worker: Option<u32>,
    /// its start time (ProcId): a pid reused by another process (another pool worker even) is not our worker
    #[serde(default)]
    pub worker_start: Option<u64>,
    /// last event (reaped: holder gone, reset failed: ...)
    pub note: String,
    /// its paired watch's folder (device-a64-pool-1-watch)
    #[serde(default)]
    pub watch: Option<String>,
}

impl Member {
    /// Free again, with no lease
    fn free(&mut self, note: String) {
        self.state = "free".into();
        self.lease = None;
        self.note = note;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub pool: String,
    pub model: String,
    /// measured memory of one booted phone (MB), 0 = not yet (a member with a watch: both)
    pub cost_mb: f64,
    /// the model of the members' paired watches ("" = members have none)
    #[serde(default)]
    pub watch_model: String,
    /// the saved state (x86sim saved) the template was made from ("" = a new device of the model)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// a free member at its home screen is frozen (crate::pause) until it is taken (`pool up --freeze on|off`)
    #[serde(default = "yes")]
    pub freeze_idle: bool,
    pub members: BTreeMap<String, Member>,
}

fn yes() -> bool {
    true
}

impl Default for State {
    fn default() -> State {
        State { pool: String::new(), model: String::new(), cost_mb: 0.0, watch_model: String::new(), from: String::new(), freeze_idle: true, members: BTreeMap::new() }
    }
}


pub fn dir() -> PathBuf {
    repo_root().join("var/pool")
}

fn check_name(pool: &str) -> Result<()> {
    anyhow::ensure!(!pool.is_empty() && pool.len() <= 16 && pool.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'), "pool name: 1-16 of a-z 0-9 -");
    Ok(())
}

/// Every pool's state as last saved (read without its lock: a snapshot)
fn states() -> impl Iterator<Item = State> {
    std::fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read(e.path()).ok().and_then(|b| serde_json::from_slice::<State>(&b).ok()))
}

/// How many pool devices the process `pid` holds now (every pool; an MCP session's process: share/mcphttp)
pub fn leases_held_by(pid: u32) -> usize {
    let start = ProcId::of(pid).map(|p| p.start);
    states().map(|st| st.members.values().filter_map(|m| m.lease.as_ref()).filter(|l| l.holder_pid == Some(pid) && (l.holder_start.is_none() || l.holder_start == start)).count()).sum()
}

/// Members taken or being reset, in every pool: tests run on them. The hub's automatic AOT runs wait while there is one
/// (share/hub/aot.rs), a phone's post-boot AOT upkeep while it is one, for a while (crate::boot, `in_use`).
pub fn busy() -> Vec<Member> {
    states().flat_map(|st| st.members.into_values()).filter(|m| matches!(m.state.as_str(), "leased" | "resetting")).collect()
}

/// The phone `dev` is taken or being reset (`busy`): a member, or a member's paired watch
pub fn in_use(dev: &Path) -> bool {
    let dev = crate::devlife::realpath(dev);
    busy().iter().flat_map(|m| std::iter::once(&m.id).chain(&m.watch)).any(|id| crate::devlife::realpath(&var_dir(id)) == dev)
}

/// The member's reset worker (its pid, with the start time recorded)
fn worker_proc(m: &Member) -> Option<ProcId> {
    m.worker.zip(m.worker_start).map(|(pid, start)| ProcId { pid, start })
}

/// The member's reset worker still runs
fn worker_running(m: &Member) -> bool {
    worker_proc(m).is_some_and(ProcId::alive)
}

fn holder_alive(l: &Lease) -> bool {
    match l.holder_pid {
        None => true,
        Some(p) => ProcId::of(p).is_some_and(|id| l.holder_start.is_none_or(|h| h == id.start)),
    }
}

/// What a member takes until one was measured: a retail device's estimate (crate::retail::RAM_MB), else a simulator
/// phone's, with its watch
fn default_cost(st: &State) -> f64 {
    if crate::retail::firmware(&st.model).is_some() {
        crate::retail::RAM_MB as f64
    } else if !st.watch_model.is_empty() {
        DEFAULT_COST_MB + DEFAULT_WATCH_MB
    } else {
        DEFAULT_COST_MB
    }
}

/// The pool's state under its lock: `f` reads and changes it; it is saved when `f` returns Ok and changed it.
pub fn with_state<T>(pool: &str, f: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
    let lock = lock_pool(pool)?;
    let path = dir().join(format!("{pool}.json"));
    let saved = std::fs::read(&path).ok();
    let mut st: State = saved.as_deref().and_then(|b| serde_json::from_slice(b).ok()).unwrap_or_else(|| State { pool: pool.into(), ..Default::default() });
    let r = f(&mut st)?;
    // A waiter checks repeatedly. Don't replace the state file just to
    // publish the same bytes, but still reconcile the free holds below.
    if saved.as_deref() != Some(serde_json::to_vec_pretty(&st)?.as_slice()) {
        crate::aot::write_json(&path, &st)?;
    }
    // a free member is the pool's own in the queue, parked: a boot that waits may have its room
    let free: Vec<String> = st.members.values().filter(|m| m.state == "free").map(|m| hold_key(&m.id)).collect();
    let _ = queue::with(|q| {
        for k in free {
            if !q.holds.get(&k).is_some_and(|h| h.who.pid.is_none() && h.pool == st.pool && h.parked.is_some()) {
                q.holds.insert(k, Hold::free_member(&st.pool));
            }
        }
    });
    drop(lock);
    Ok(r)
}

/// A member's key in the queue: its folder's real path
fn hold_key(id: &str) -> String {
    crate::devlife::realpath(&var_dir(id)).display().to_string()
}

/// The pool's lock, held (exclusive) until the file is dropped. The lock file can be removed (down --delete, holding
/// it): a waiter that then gets the lock on the removed file sees it is no longer the one at the path and opens again,
/// so two processes never both "hold" it.
fn lock_pool(pool: &str) -> Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    check_name(pool)?;
    std::fs::create_dir_all(dir())?;
    let path = dir().join(format!("{pool}.lock"));
    for _ in 0..100 {
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path)?;
        // SAFETY: flock on an fd we own; released when `lock` is dropped
        anyhow::ensure!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } == 0, "locking the pool");
        let (held, now) = (lock.metadata()?, std::fs::metadata(&path));
        if now.is_ok_and(|n| n.ino() == held.ino() && n.dev() == held.dev()) {
            return Ok(lock);
        }
    }
    anyhow::bail!("locking the pool: its lock file keeps changing")
}

pub fn template_name(pool: &str) -> String {
    format!("{pool}-template")
}

/// A device's folder (var/<id>)
fn var_dir(id: &str) -> PathBuf {
    repo_root().join("var").join(id)
}

fn member_dir(name: &str) -> PathBuf {
    var_dir(&format!("device-a64-{name}"))
}

/// A pool's template (phone or watch): kept for cloning, never offered for pairing
pub fn is_template(id: &str) -> bool {
    pools().iter().any(|p| id == format!("device-a64-{}", template_name(p)) || id == format!("device-a64-{}", watch_template_name(p)))
}

pub fn watch_template_name(pool: &str) -> String {
    format!("{pool}-watch-template")
}

/// The paired watch's name for member folder device-a64-<P>-<n>: <P>-<n>-watch
fn watch_name_of(member_id: &str) -> String {
    format!("{}-watch", member_id.strip_prefix("device-a64-").unwrap_or(member_id))
}

/// Gives member `id` (a phone, off or running) its paired watch: the pool's watch template (made and booted once if
/// needed: the phone's watchOS version, the pool's watch model), a clone of it, and a pair set to go together. Does not
/// boot it. Returns the watch's folder.
pub fn ensure_watch(pool: &str, id: &str, log: &mut dyn FnMut(&str)) -> Result<String> {
    let phone = instance::find(id).with_context(|| format!("{id} vanished"))?;
    let want = with_state(pool, |st| Ok(st.watch_model.clone()))?;
    let tname = watch_template_name(pool);
    let tpl = match instance::find(&format!("device-a64-{tname}")) {
        Some(t) => t,
        None => {
            let rt = crate::pairs::watch_runtime_for(&phone)?;
            let model = if want.is_empty() || want == "auto" { crate::pairs::watch_model_for(&rt)? } else { want.clone() };
            log(&format!("creating {tname} ({model})"));
            let d = crate::sim::create_device(&model, &tname, &rt)?;
            anyhow::ensure!(d == member_dir(&tname), "device create made {} (expected {})", d.display(), member_dir(&tname).display());
            instance::load(&d)
        }
    };
    with_state(pool, |st| {
        if st.watch_model.is_empty() || st.watch_model == "auto" {
            st.watch_model = tpl.model.clone();
        }
        Ok(())
    })?;
    anyhow::ensure!(!running(&tpl.id), "{} is running: stop it first (watches are copied from it)", tpl.name);
    prepare_template(&tpl, 0, log)?;
    wait_gone(&tpl.dir, 30)?;
    let wname = watch_name_of(id);
    // a watch folder left half made: made again
    if instance::orphan(&format!("device-a64-{wname}"), false).is_some() {
        discard(&format!("device-a64-{wname}"), log)?;
    }
    if member_dir(&wname).symlink_metadata().is_err() {
        let t0 = Instant::now();
        clone_phone(&tpl, &wname)?;
        log(&format!("{wname}: cloned from {} in {:.1} s", tpl.name, t0.elapsed().as_secs_f64()));
    }
    let w = instance::find(&format!("device-a64-{wname}")).context("the new watch vanished")?;
    let pairs = crate::pairs::list();
    match pairs.iter().find(|p| p.watch == w.udid) {
        Some(p) if p.phone == phone.udid => {
            if !p.active {
                crate::pairs::activate(&p.id)?;
            }
            if !p.together {
                crate::pairs::set_together(&p.id, true)?;
            }
        }
        other => {
            if let Some(p) = other {
                crate::pairs::unpair(&p.id)?;
            }
            let pid = crate::pairs::pair(&w, &phone)?;
            log(&format!("{wname} paired with {} (pair {pid})", phone.name));
        }
    }
    with_state(pool, |st| {
        if let Some(m) = st.members.get_mut(id) {
            m.watch = Some(w.id.clone());
        }
        Ok(())
    })?;
    Ok(w.id)
}

/// Boots member `id` and its watch (if any) and waits for both home screens. A running phone whose pairing changed
/// since its boot is restarted for it (crate::pairs::apply).
fn bring_up_as(id: &str, watch: Option<&str>, who: &Who, wait_s: u64) -> Result<()> {
    let dev = var_dir(id);
    if !running(id) {
        crate::sim::start_as(&dev, wait_s, who)?;
    } else {
        let udids: Vec<String> = std::iter::once(id).chain(watch).filter_map(instance::find).map(|i| i.udid).collect();
        let u: Vec<&str> = udids.iter().map(String::as_str).collect();
        if !crate::pairs::apply(&u)?.is_empty() {
            std::thread::sleep(Duration::from_secs(5));
        }
    }
    wait_home(id, 900, &mut |_| {})?;
    if let Some(w) = watch {
        // the phone's start started it (pairs: together); one that is still off is started here
        if !running(w) {
            crate::sim::start_as(&var_dir(w), wait_s, who)?;
        }
        wait_home(w, 900, &mut |_| {})?;
    }
    Ok(())
}

fn bring_up(id: &str, watch: Option<&str>) -> Result<()> {
    bring_up_as(id, watch, &Who::me("pool"), 0)
}

/// Measuring the cost of a new member needs the GPU helper's share across
/// every running device. No SpringBoard or input probe is needed for this.
fn live() -> BTreeMap<String, instance::Summary> {
    instance::summaries_unprobed(0).into_iter().map(|s| (s.id.clone(), s)).collect()
}

/// booted, at its home screen, and its SpringBoard answers (a hung phone is no use to a taker)
fn ready(s: Option<&instance::Summary>) -> bool {
    // and its input answers (health.rs; a phone without input by design counts): a cold start could reach home with
    // a dead input socket, and every touch of its taker failed. Its SpringBoard not answering now (responsive false:
    // not yet the misses that make it hung) is no phone to hand out either (#293: two were, and both runs failed).
    s.is_some_and(|s| s.state == "running" && s.home && !s.hung && s.responsive != Some(false) && s.input.as_deref().is_none_or(|i| i == "ready" || i.starts_with("none:")))
}

/// Free members whose SpringBoard stopped answering, or whose backboardd is stuck (instance::Summary::hung), are reset:
/// the stuck service restarted through the phone's launchd (crate::recover), the phone itself when that fails
/// (reset_member). Under the lock.
fn recycle_hung(st: &mut State, lv: &BTreeMap<String, instance::Summary>) {
    let hung: Vec<String> = st.members.values().filter(|m| m.state == "free" && lv.get(&m.id).is_some_and(|s| s.hung)).map(|m| m.id.clone()).collect();
    for id in hung {
        let why = format!("SpringBoard does not answer ({})", lv[&id].hung_reason);
        if let Err(e) = spawn_reset(st, &id, "apps", &why) {
            st.members.get_mut(&id).unwrap().note = format!("{why}; restart failed to start: {e:#}");
        }
    }
}

/// Free members whose phone or paired watch ended on its own (crate::boot::ended: a shutdown or a crash, not a stop;
/// its boot stopped the container and is gone, so the phone shows off) are booted again: a `restart` reset, as for a
/// hung one. Before #763 such a member stayed free and "starting" for good. Under the lock.
fn recycle_ended(st: &mut State, lv: &BTreeMap<String, instance::Summary>) {
    let state_dir = |d: &str| instance::by_id(d).map(|i| i.state_dir);
    recycle_ended_with(
        st,
        &|d| lv.get(d).is_some_and(|s| s.state == "off"),
        &|d| state_dir(d).and_then(|s| crate::boot::ended(&s)),
        &|d| state_dir(d).iter().for_each(|s| crate::boot::clear_ended(s)),
        &mut |st, id, why| spawn_reset(st, id, "restart", why),
    );
}

/// `recycle_ended` with its reads and its reset given: a member's records (its phone's and its watch's) are cleared only
/// once its restart is on its way; one that failed to start is tried again at the next look
fn recycle_ended_with(
    st: &mut State,
    off: &dyn Fn(&str) -> bool,
    ended: &dyn Fn(&str) -> Option<String>,
    clear: &dyn Fn(&str),
    restart: &mut dyn FnMut(&mut State, &str, &str) -> Result<()>,
) {
    let found: Vec<(String, Vec<String>, String)> = st
        .members
        .values()
        .filter(|m| m.state == "free")
        .filter_map(|m| {
            let devs: Vec<String> = std::iter::once(m.id.clone()).chain(m.watch.clone()).collect();
            let why = devs.iter().filter(|d| off(d)).find_map(|d| ended(d))?;
            Some((m.id.clone(), devs, why))
        })
        .collect();
    for (id, devs, why) in found {
        let why = format!("ended on its own ({why})");
        match restart(st, &id, &why) {
            Ok(()) => devs.iter().for_each(|d| clear(d)),
            Err(e) => st.members.get_mut(&id).unwrap().note = format!("{why}; restart failed to start: {e:#}"),
        }
    }
}

/// A free member that nobody holds is frozen with its watch (crate::pause: its scope's cgroup freezer), when the pool
/// freezes idle members: at its home screen a phone still uses about a tenth of a core (timers, its services' polls).
/// It keeps its memory and is thawed at once by a take (`thaw`). Under the lock, so a take never gets a member a
/// freeze then reaches. Only a ready phone is frozen (a frozen one is not probed, so a stuck SpringBoard frozen would
/// never be seen and restarted, recycle_hung); one that cannot be paused (no scope of its own) runs on.
fn freeze_idle(st: &State, id: &str) {
    let Some(m) = st.members.get(id).filter(|m| st.freeze_idle && m.state == "free") else { return };
    for d in std::iter::once(m.id.as_str()).chain(m.watch.as_deref()) {
        let Some(inst) = instance::by_id(d) else { continue };
        if !ready(instance::readiness(vec![inst.clone()], true).first()) {
            continue;
        }
        if let Err(e) = crate::pause::pause(&inst) {
            tracing::info!(component = "pool", device = %d, "left running while free: {e:#}");
        }
    }
}

/// Thaws a member and its watch (frozen while free, `freeze_idle`) before anything acts on them: a take, a reset, a
/// boot's wait. A stop thaws by itself (instance::stop_container).
fn thaw(m: &Member) {
    for d in std::iter::once(m.id.as_str()).chain(m.watch.as_deref()) {
        if let Some(inst) = instance::by_id(d) {
            // Err: off or stopping, nothing to thaw
            let _ = crate::pause::resume(&inst);
        }
    }
}

/// Bundle ids of the apps installed on a phone (its Containers/Bundle/Application/*/*.app), read from the files
pub fn installed_apps(dev: &Path) -> Vec<String> {
    app_inventory(dev).0
}

/// Preserve the best-effort member list, but also report an unreadable path. A partial
/// template list cannot tell a reset which apps it is safe to remove.
fn app_inventory(dev: &Path) -> (Vec<String>, Option<PathBuf>) {
    let root = dev.join("data/Containers/Bundle/Application");
    let mut failed = None;
    let mut ids = vec![];
    let entries = |dir: &Path, failed: &mut Option<PathBuf>| {
        let mut v = vec![];
        match std::fs::read_dir(dir) {
            Ok(it) => {
                for e in it {
                    match e {
                        Ok(e) => v.push(e.path()),
                        Err(_) => *failed = Some(dir.to_owned()),
                    }
                }
            }
            // A fresh template may never have had any user apps.
            Err(e) if dir == root && e.kind() == std::io::ErrorKind::NotFound && dev.join("data").is_dir() => {}
            Err(_) => *failed = Some(dir.to_owned()),
        }
        v
    };
    for c in entries(&root, &mut failed) {
        if c.is_file() {
            continue;
        }
        for a in entries(&c, &mut failed) {
            if a.extension().is_some_and(|e| e == "app") {
                match crate::apps::bundle_id(&a).filter(|id| !id.trim().is_empty()) {
                    Some(id) => ids.push(id),
                    None => failed = Some(a.join("Info.plist")),
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    (ids, failed)
}

fn template_apps(dev: &Path) -> Result<Vec<String>> {
    let (ids, failed) = app_inventory(dev);
    if let Some(path) = failed {
        bail!("cannot read the template's apps at {}", path.display());
    }
    Ok(ids)
}

/// Starts the background reset of a member (marks it resetting). Called under the lock.
fn spawn_reset(st: &mut State, id: &str, mode: &str, why: &str) -> Result<()> {
    let m = st.members.get_mut(id).context("not a member")?;
    let apps = m.lease.as_ref().map(|l| l.apps_at_take.join(",")).unwrap_or_default();
    let watch_apps = m.lease.as_ref().map(|l| l.watch_apps_at_take.join(",")).unwrap_or_default();
    let log = std::fs::File::create(dir().join(format!("{}.{id}.reset.log", st.pool)))?;
    let mut cmd = Command::new(crate::aot::bin());
    cmd.args(["pool", "_reset", &st.pool, id, mode, &apps, &watch_apps]).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid in the child before exec: the worker outlives the caller (an MCP server, a CLI)
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("starting the reset worker")?;
    m.state = "resetting".into();
    m.worker = Some(child.id());
    m.worker_start = ProcId::of(child.id()).map(|p| p.start);
    // a long-lived caller (the MCP server, the hub) waits for it, so it leaves no zombie
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    m.note = format!("{why}; reset {mode}");
    m.lease = None;
    // (the worker holds it from here on, while it runs: reset_worker)
    let _ = queue::release(&var_dir(id), None);
    Ok(())
}

/// A lease ends: the member is reset as the lease said (none: free at once). Under the lock.
fn end_lease(st: &mut State, id: &str, why: &str, mode: Option<&str>) {
    let lease_mode = st.members[id].lease.as_ref().map(|l| l.reset.clone()).filter(|m| !m.is_empty()).unwrap_or_else(|| "apps".into());
    let mode = mode.unwrap_or(&lease_mode);
    if mode == "none" {
        st.members.get_mut(id).unwrap().free(format!("{why}; no reset"));
        freeze_idle(st, id);
    } else if let Err(e) = spawn_reset(st, id, mode, why) {
        st.members.get_mut(id).unwrap().note = format!("{why}; reset failed to start: {e:#}");
    }
}

/// Frees leases whose holder is gone or whose time is up, and settles members whose reset worker ended. Under the lock.
fn reap(st: &mut State) {
    let t = crate::now_s();
    let holds = queue::with(|q| q.holds.clone()).unwrap_or_default();
    let ids: Vec<String> = st.members.keys().cloned().collect();
    for id in ids {
        let m = st.members[&id].clone();
        match m.state.as_str() {
            "leased" => {
                let Some(l) = &m.lease else {
                    st.members.get_mut(&id).unwrap().state = "free".into();
                    continue;
                };
                let hold = holds.get(&hold_key(&id)).filter(|h| h.who.holder == l.holder);
                let expires = hold.map_or(l.expires as f64, |h| h.expires);
                if !holder_alive(l) {
                    end_lease(st, &id, &format!("holder {} (pid {}) is gone", l.holder, l.holder_pid.unwrap_or(0)), None);
                } else if l.held && hold.is_none() {
                    // its room went to a boot that waited (crate::limits), which stops it: cleaned while it is off
                    end_lease(st, &id, &format!("parked by {}: its room went to a waiter", l.holder), Some(if l.reset == "none" { "none" } else { "clean" }));
                } else if !l.parks && t as f64 >= expires {
                    end_lease(st, &id, &format!("lease of {} expired", l.holder), None);
                }
            }
            "resetting" if !worker_running(&m) => settle_reset(st.members.get_mut(&id).unwrap()),
            _ => {}
        }
    }
}

/// Keeps the measured cost when there is one now
fn remeasure(st: &mut State, lv: &BTreeMap<String, instance::Summary>) {
    let m = measure(st, lv);
    if m > 0.0 {
        st.cost_mb = m;
    }
}

/// Measured memory of one booted pool phone: its PSS plus its share of the GPU helper (0 if none is up). Not a frozen
/// one's: its memory goes to zram (crate::pause) and comes back when it is taken
fn measure(st: &State, lv: &BTreeMap<String, instance::Summary>) -> f64 {
    let v: Vec<f64> = st
        .members
        .keys()
        .filter_map(|id| lv.get(id))
        .filter(|s| s.state == "running" && s.home && !s.paused)
        .map(|s| {
            let one = |s: &instance::Summary| s.memory_mb + s.gpu_memory_mb.unwrap_or(0.0) / s.gpu_shared_by.unwrap_or(1).max(1) as f64;
            let w = st.members.get(&s.id).and_then(|m| m.watch.as_ref()).and_then(|w| lv.get(w)).filter(|w| w.state == "running").map(one).unwrap_or(0.0);
            one(s) + w
        })
        .collect();
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

// ---- KSM ----

/// `x86sim pool ksm --json`: the kernel's same-page merging, which pool devices opt in to
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct Ksm {
    pub schema: crate::json::Schema<1>,
    /// /sys/kernel/mm/ksm exists
    pub available: bool,
    /// /sys/kernel/mm/ksm/run == 1
    pub running: bool,
    pub pages_to_scan: u64,
    pub sleep_millisecs: u64,
    /// MB saved now (pages_sharing * page size)
    pub saved_mb: f64,
    /// the commands that turn it on (root), scanning at the boot rate
    pub enable: Vec<String>,
    /// the pages a scan once the pool's devices are up (X86SIM_KSM_IDLE_SCAN, default 100)
    pub idle_pages: u64,
    /// the commands that slow it to idle_pages (root)
    pub idle: Vec<String>,
}

/// ksmd's pages a scan while devices boot (every new device's memory is new to it)
pub const KSM_BOOT_PAGES: u64 = 1000;

/// ksmd's pages a scan once a pool is up: 1000 pages / 20 ms kept 0.15-0.3 of a core busy with eight devices,
/// 100 pages 0.02-0.05, and their memory still merged (the devices change little of it once booted)
pub fn ksm_idle_pages() -> u64 {
    std::env::var("X86SIM_KSM_IDLE_SCAN").ok().and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0).unwrap_or(100)
}

/// Sets ksmd's pages a scan without sudo when this user may (a udev rule or tmpfiles.d entry that opened it up);
/// false when it needs root
pub fn ksm_set_pages(n: u64) -> bool {
    std::fs::write("/sys/kernel/mm/ksm/pages_to_scan", n.to_string()).is_ok()
}

pub fn ksm() -> Ksm {
    let r = |f: &str| std::fs::read_to_string(format!("/sys/kernel/mm/ksm/{f}")).ok().and_then(|s| s.trim().parse::<u64>().ok());
    // SAFETY: plain libc call
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as f64;
    Ksm {
        schema: Default::default(),
        available: Path::new("/sys/kernel/mm/ksm/run").exists(),
        running: r("run") == Some(1),
        pages_to_scan: r("pages_to_scan").unwrap_or(0),
        sleep_millisecs: r("sleep_millisecs").unwrap_or(0),
        saved_mb: r("pages_sharing").unwrap_or(0) as f64 * page / 1048576.0,
        enable: vec![format!("echo {KSM_BOOT_PAGES} | sudo tee /sys/kernel/mm/ksm/pages_to_scan"), "echo 1 | sudo tee /sys/kernel/mm/ksm/run".into()],
        idle_pages: ksm_idle_pages(),
        idle: vec![format!("echo {} | sudo tee /sys/kernel/mm/ksm/pages_to_scan", ksm_idle_pages())],
    }
}

/// Marks this process (and so every phone it starts: the flag is inherited across fork and exec) for KSM merging.
/// Unprivileged; does nothing until KSM runs.
pub fn opt_in_ksm() -> bool {
    // SAFETY: prctl(PR_SET_MEMORY_MERGE = 67, 1); fails harmlessly on kernels before 6.4
    unsafe { libc::prctl(67, 1, 0, 0, 0) == 0 }
}

// ---- clone ----

/// Whether `cp --reflink` really reflinks where phones live (btrfs, XFS): tried on a small file in var/pool
pub fn reflink_supported() -> bool {
    // #308: kept a while (the hub's pools page asks for the pools' status every 3 s; each probe was a `cp`)
    static LAST: std::sync::Mutex<Option<(PathBuf, std::time::Instant, bool)>> = std::sync::Mutex::new(None);
    let d = dir();
    if let Some((p, t, ok)) = LAST.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if *p == d && t.elapsed() < Duration::from_secs(600) {
            return *ok;
        }
    }
    let ok = reflink_probe(&d);
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((d, std::time::Instant::now(), ok));
    ok
}

fn reflink_probe(d: &Path) -> bool {
    let _ = std::fs::create_dir_all(d);
    let (a, b) = (d.join(".reflink-probe"), d.join(".reflink-probe2"));
    let _ = std::fs::write(&a, b"x");
    let ok = Command::new("cp").args(["--reflink=always"]).arg(&a).arg(&b).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    let _ = std::fs::remove_file(&a);
    let _ = std::fs::remove_file(&b);
    ok
}

/// Makes phone `name` (var/device-a64-<name>, which must not exist) a copy of the template `tpl` (off): reflink copy,
/// then its own paths (crate::repath) and identity (crate::mksimdevice: UDID, jobs, sim.env), as device create does for
/// its base. See `clone_into`.
pub fn clone_phone(tpl: &Instance, name: &str) -> Result<PathBuf> {
    clone_into(tpl, name, false)
}

/// A folder beside the device folders for member `name`'s copies (var/.device-a64-<name>.<kind>-<pid>-<ns>): not a
/// device folder name, so nothing lists, boots or picks it
fn side_dir(name: &str, kind: &str) -> PathBuf {
    let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    repo_root().join("var").join(format!(".device-a64-{name}.{kind}-{}-{ns}", std::process::id()))
}

/// The process that made side folder `file` (side_dir), if `file` is one of member `name`'s
fn side_pid(file: &str, name: &str) -> Option<u32> {
    let rest = file.strip_prefix(&format!(".device-a64-{name}."))?;
    let rest = rest.strip_prefix("clone-").or_else(|| rest.strip_prefix("old-"))?;
    rest.split('-').next()?.parse().ok()
}

/// Removes member `name`'s side folders whose process is gone (a copy cut short, an old phone that could not all go)
fn sweep_side(name: &str) {
    for e in std::fs::read_dir(repo_root().join("var")).into_iter().flatten().flatten() {
        let f = e.file_name().to_string_lossy().into_owned();
        if side_pid(&f, name).is_some_and(|p| ProcId::of(p).is_none()) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// renameat2's flags are not known to this file system (or kernel)
fn no_flags(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::ENOTSUP))
}

/// Waits until nothing of the phone in `dir` runs (a boot, its launchd_sim, its prefix's darlingserver, a process in
/// its data): stopped once more after a minute, then given up on after another (Err)
fn quiesce(dir: &Path) -> Result<()> {
    let idle = || !instance::runs_anything(dir) && crate::devlife::data_procs(dir) == 0 && crate::devlife::boot_processes(dir).is_empty();
    for round in 0..2 {
        for _ in 0..60 {
            if idle() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if round == 0 {
            tracing::info!(component = "pool", device = %dir.display(), "still running a minute after its stop: stopping it again");
            let _ = crate::sim::stop(dir);
        }
    }
    bail!("{}: still running after its stop ({} process(es) in its data, {} booting or running it)", dir.display(), crate::devlife::data_procs(dir), crate::devlife::boot_processes(dir).len())
}

/// Makes phone `name` a copy of the template `tpl` (off). The copy is made beside the device folders (side_dir) and
/// moved into place whole, holding the copy's lifecycle lock (a boot of it refuses) until its identity is written:
/// a copy that fails or is cut short, or one racing anything still writing the folder, is never a half-made device
/// with the template's name and no model (#293: such a folder was handed out by pool take). `replace`: the folder
/// exists (an erase, or a clean reset, of a member): its phone must be gone first (quiesce); the two are swapped at
/// once (RENAME_EXCHANGE) and the old one removed; where the file system has no reflinks the member is made the
/// template again in place instead (`resync`). Either way the phone's Darling prefix is set up anew at its next
/// boot (a re-cloned member kept the old phone's prefix, broken by an earlier cut-short setup: every boot then
/// waited for a shellspawn that never came).
pub fn clone_into(tpl: &Instance, name: &str, replace: bool) -> Result<PathBuf> {
    anyhow::ensure!(!name.is_empty() && !name.contains('/') && !name.contains(".."), "bad device name {name:?}");
    let dst = member_dir(name);
    anyhow::ensure!(replace || dst.symlink_metadata().is_err(), "{} exists", dst.display());
    sweep_side(name);
    if replace && dst.join("runtime").is_file() && !reflink_supported() {
        resync(tpl, name, &dst)?;
        return Ok(dst);
    }
    let stage = side_dir(name, "clone");
    let made = (|| -> Result<()> {
        if tpl.retail.is_some() {
            crate::retail::copies::copy(&tpl.dir, &stage)?;
            std::fs::write(stage.join("name"), format!("{name}\n"))?;
            return Ok(());
        }
        let out = Command::new("cp").args(["-a", "--reflink=auto"]).arg(&tpl.dir).arg(&stage).output()?;
        anyhow::ensure!(out.status.success(), "copying {}: {}", tpl.dir.display(), String::from_utf8_lossy(&out.stderr).trim());
        anyhow::ensure!(stage.join("sim.env").is_file(), "the copy of {} has no sim.env", tpl.dir.display());
        // the template's lock file came with the copy (this copy's own is taken below)
        let _ = std::fs::remove_file(stage.join(".lifecycle.lock"));
        make_own(&stage, &dst, tpl, name)
    })();
    if let Err(e) = made {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e.context(format!("cloning {name} from {}", tpl.name)));
    }
    // a boot of the new phone waits for this lock to go (crate::boot: it refuses while held)
    let lock = std::fs::OpenOptions::new().create(true).append(true).open(stage.join(".lifecycle.lock"))?;
    // SAFETY: flock on an fd we own; released when `lock` is dropped
    unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) };
    let placed = (|| -> Result<()> {
        if replace && dst.symlink_metadata().is_ok() {
            quiesce(&dst)?;
            let _old = crate::devlife::Lifecycle::take(&dst, "re-clone")?;
            match rename2(&stage, &dst, libc::RENAME_EXCHANGE) {
                Ok(()) => {}
                Err(e) if no_flags(&e) => {
                    let old = side_dir(name, "old");
                    std::fs::rename(&dst, &old)?;
                    if let Err(e) = std::fs::rename(&stage, &dst) {
                        let _ = std::fs::rename(&old, &dst);
                        return Err(e.into());
                    }
                    let _ = std::fs::rename(&old, &stage);
                }
                Err(e) => return Err(e.into()),
            }
            // the old phone, now at the side folder (one that cannot all go stays there, hidden; sweep_side removes it)
            let _ = std::fs::remove_dir_all(&stage);
        } else {
            match rename2(&stage, &dst, libc::RENAME_NOREPLACE) {
                Ok(()) => {}
                Err(e) if no_flags(&e) && dst.symlink_metadata().is_err() => std::fs::rename(&stage, &dst)?,
                Err(e) => return Err(anyhow::Error::from(e).context(format!("moving the copy to {}", dst.display()))),
            }
        }
        Ok(())
    })();
    if let Err(e) = placed {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e.context(format!("putting the new {name} in place")));
    }
    if let Err(e) = identity(tpl, name, &dst) {
        // not left as a device with the template's identity
        let aside = side_dir(name, "old");
        if std::fs::rename(&dst, &aside).is_ok() {
            let _ = std::fs::remove_dir_all(&aside);
        }
        return Err(e);
    }
    drop(lock);
    Ok(dst)
}

/// What a member's folder keeps through `resync`, paths below it: the lifecycle lock its caller holds, its sim.env
/// (gone while it is re-made, written last by its identity) and run state, which `make_own` empties
const RESYNC_KEEP: [&str; 8] = [".lifecycle.lock", "sim.env", "data/var/log", "data/var/run", "data/tmp", "data/simhid.sock", "data/framebuffer.bgra", "launcher.json.lock"];

/// `clone_into` of a member whose folder is there, on a file system with no reflinks (ext4: GitHub's runners' /mnt,
/// WSL's disk), where a copy is a full copy of the template's gigabytes while the member differs from it in what its
/// lease changed. Its folder is made the template again in place (crate::mirror: only what differs is written, what
/// the lease added goes), then the member's as a copy is (`make_own`, `identity`); no second copy of the member is
/// made, beside it or kept. Under the folder's lifecycle lock (a boot of it refuses), with no sim.env meanwhile: one
/// cut short is no device (settle_reset marks the member broken, `pool up` makes it again), never the template's
/// identity under the member's name.
fn resync(tpl: &Instance, name: &str, dst: &Path) -> Result<()> {
    quiesce(dst)?;
    let _lock = crate::devlife::Lifecycle::take(dst, "re-clone")?;
    let t0 = Instant::now();
    match std::fs::remove_file(dst.join("sim.env")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(anyhow::Error::from(e).context(format!("{}: sim.env", dst.display()))),
        _ => {}
    }
    let keep: Vec<&Path> = RESYNC_KEEP.iter().map(Path::new).collect();
    let s = crate::mirror::mirror(&tpl.dir, dst, &keep).with_context(|| format!("making {name} {} again", tpl.name))?;
    make_own(dst, dst, tpl, name).with_context(|| format!("making {name} {} again", tpl.name))?;
    identity(tpl, name, dst)?;
    tracing::info!(
        component = "pool",
        device = %name,
        "made {} again in place in {:.1} s (no reflinks here): {} file(s) written ({:.0} MB), {} removed, {} other change(s), {} entries compared",
        tpl.name,
        t0.elapsed().as_secs_f64(),
        s.files,
        s.bytes as f64 / 1048576.0,
        s.removed,
        s.other,
        s.seen
    );
    Ok(())
}

/// A copy of the template `tpl` in `dir` made member `name`'s, whose folder it is or becomes (`dst`): its run state
/// emptied (crate::devlife::clean_run_state), its name and model, its data's paths (crate::repath). Its identity is
/// next (`identity`).
fn make_own(dir: &Path, dst: &Path, tpl: &Instance, name: &str) -> Result<()> {
    crate::devlife::clean_run_state(dir).map_err(|(d, e)| anyhow::anyhow!("{}: {e}", d.display()))?;
    let _ = std::fs::remove_file(dir.join(".stall-restart"));
    std::fs::write(dir.join("name"), format!("{name}\n"))?;
    if std::fs::read_to_string(dir.join("model")).map_or(true, |m| m.trim().is_empty()) {
        std::fs::write(dir.join("model"), format!("{}\n", tpl.model))?;
    }
    anyhow::ensure!(dir.join("runtime").is_file(), "the copy of {} has no runtime", tpl.dir.display());
    // without it the clone's apps would run in the template's containers: a failure is fatal
    // --force: the copy has never booted, and the script's own "booted" check also matches any shell whose command
    // line mentions the dir
    let still = crate::repath::repath_as(dir, dst, &tpl.dir, true, &mut std::io::sink()).with_context(|| format!("repath {name}"))?;
    anyhow::ensure!(still.is_empty(), "repath {name}: {} file(s) still have the template's paths: {}", still.len(), still.join(", "));
    Ok(())
}

/// Member `name`'s own identity in its folder `dst` (crate::mksimdevice: UDID, jobs, sim.env, as device create
/// writes them), with its Darling prefix set up anew at its next boot
fn identity(tpl: &Instance, name: &str, dst: &Path) -> Result<()> {
    if tpl.retail.is_some() {
        // (a retail device's UDID; its hardware identity its first boot makes: crate::retail::copies)
        return crate::retail::copies::renew(dst).with_context(|| format!("giving {name} its own identity"));
    }
    match instance::reset_prefix(&format!("device-a64-{name}")) {
        Ok(Some(left)) => tracing::warn!(component = "pool", device = %name, "its old Darling prefix could not all be removed: {}", left.display()),
        Ok(None) => {}
        Err(e) => tracing::warn!(component = "pool", device = %name, "its Darling prefix is kept: {e:#}"),
    }
    let env = crate::mksimdevice::Env::process()
        .set("X86SIM_ARCH", "arm64")
        .set("X86SIM_DEVICE", dst)
        .set("X86SIM_RUNTIME", &tpl.runtime_root)
        .set("X86SIM_STATE", repo_root().join("var/run-a64"))
        .set("X86SIM_JOBLOG", "1");
    crate::mksimdevice::make(dst, &[], &env).map(drop).with_context(|| format!("giving {name} its own identity"))
}

/// Removes what is left of a member folder that is no device (`instance::orphan`: a copy cut short before clone_into
/// made copies whole, a phone that ran on after its folder went): what still runs of it is stopped, the folder goes,
/// and its Darling prefix is set up anew
fn discard(id: &str, log: &mut dyn FnMut(&str)) -> Result<()> {
    let dir = var_dir(id);
    let name = id.strip_prefix("device-a64-").context("not a pool device folder")?;
    anyhow::ensure!(!dir.join("sim.env").is_file(), "{id} is a device");
    if instance::runs_anything(&dir) {
        log(&format!("{name}: stopping the phone that still runs from it"));
        crate::sim::stop(&dir)?;
        quiesce(&dir)?;
    }
    if dir.symlink_metadata().is_ok() {
        let aside = side_dir(name, "old");
        std::fs::rename(&dir, &aside).with_context(|| format!("moving {} aside", dir.display()))?;
        if std::fs::remove_dir_all(&aside).is_err() {
            log(&format!("{name}: {} could not all be removed (removed later)", aside.display()));
        }
    }
    if let Err(e) = instance::reset_prefix(id) {
        log(&format!("{name}: {e:#}"));
    }
    Ok(())
}

// ---- boot helpers ----

/// At its home screen, it answers: its input is up (or it has none by design), its SpringBoard is not silent, its
/// app list answers within `max` (#443) and SpringBoard's accessibility names its icons (a tap on one by name works)
fn answers(inst: &Instance, s: &instance::Status, max: Duration) -> bool {
    let input = crate::health::input(inst);
    (input.ready() || matches!(input, crate::health::InputState::None(_)))
        && s.boot_time.is_none_or(|b| crate::liveness::check(inst, b).responsive != Some(false))
        && crate::health::apps_answer(inst, max)
        && crate::health::icons_answer(inst, max)
}

/// Waits until the phone is running, at its home screen and answering (restarting a stalled first boot once). A boot
/// that failed (crate::boot::failure: its container never started the phone) or that the boot watchdog left stalled
/// (crate::bootwatch::stalled) ends the wait at once, with why. `log`: its state every 30 s.
pub fn wait_home(id: &str, secs: u64, log: &mut dyn FnMut(&str)) -> Result<()> {
    let t0 = Instant::now();
    let since = crate::now_s() as f64 - 2.0;
    let (mut restarted, mut said) = (false, t0);
    let mut mon = instance::Monitor::default();
    loop {
        let inst = instance::by_id(id).context("device vanished")?;
        if let Some(s) = mon.poll_boot(&inst).as_ref() {
            if s.phase == instance::Phase::Running && s.home && answers(&inst, s, Duration::from_secs(secs.saturating_sub(t0.elapsed().as_secs()).max(30))) {
                return Ok(());
            }
            if s.phase == instance::Phase::Off {
                if let Some(why) = crate::boot::failure(&s.state_dir, since) {
                    bail!("{id} did not start: {why}");
                }
            }
            if let Some(why) = crate::bootwatch::stalled(&s.state_dir).filter(|_| s.phase == instance::Phase::Starting) {
                bail!("{id}: its boot {why}");
            }
            if said.elapsed().as_secs() >= 30 {
                said = Instant::now();
                log(&format!("{}: {:?}, {} s into its boot, no home screen yet", inst.name, s.phase, s.uptime_s.unwrap_or(0.0) as u64));
            }
            // once, and not when the boot watchdog (bootwatch.rs) just did
            if !restarted && instance::first_boot_stalled(s) && !crate::bootwatch::restarted_recently(&inst.dir) {
                restarted = true;
                crate::bootwatch::note_restart(&inst.dir, "first boot idle before its home screen (pool)");
                crate::sim::restart(&inst.dir)?;
            }
            // off for a moment while the watchdog restarts it: still booting
            if s.phase == instance::Phase::Off && t0.elapsed().as_secs() > 60 && !crate::bootwatch::restarted_recently(&inst.dir) {
                bail!("{id} stopped while booting (see {})", instance::boot_log(&inst).display());
            }
        }
        anyhow::ensure!(t0.elapsed().as_secs() < secs, "{id}: no home screen after {secs} s");
        std::thread::sleep(Duration::from_secs(3));
    }
}

fn running(id: &str) -> bool {
    let Some(i) = instance::by_id(id) else { return false };
    instance::readiness(vec![i], false).first().is_some_and(|s| s.state != "off")
}

/// Waits up to `secs` for a device to be off; whether it is
fn wait_stopped(id: &str, secs: u64) -> bool {
    for _ in 0..secs {
        if !running(id) {
            return true;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    !running(id)
}

/// Waits until a stopped phone has no process left (up to `secs`)
fn wait_gone(dev: &Path, secs: u64) -> Result<()> {
    for _ in 0..secs {
        if crate::devlife::data_procs(dev) == 0 {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    bail!("{}: {} process(es) still run after its stop", dev.display(), crate::devlife::data_procs(dev))
}

/// Boots the pool's template once to its home screen and stops it: clones start from a phone that booted. At a host
/// limit its boot waits up to `wait_s` for room, as the members' do (`pool up --wait`)
pub fn prepare_template(tpl: &Instance, wait_s: u64, log: &mut dyn FnMut(&str)) -> Result<()> {
    if instance::home_marker(&tpl.dir).exists() {
        return Ok(());
    }
    log(&format!("preparing {}: first boot (once; its clones skip it)", tpl.name));
    opt_in_ksm();
    crate::sim::start_as(&tpl.dir, wait_s, &Who::me("pool"))?;
    let r = wait_home(&tpl.id, 1200, log);
    crate::sim::stop(&tpl.dir)?;
    r?;
    // its stop must be complete before it is copied
    wait_stopped(&tpl.id, 60);
    wait_gone(&tpl.dir, 90)
}

#[derive(Debug, Clone, Default)]
pub struct UpOpts {
    pub model: String,
    /// iOS version / build (as sim_add_device); empty: the runtime `device create` picks (crate::devices)
    pub os: String,
    pub preset: Option<String>,
    pub reserve_mb: f64,
    pub force: bool,
    /// give each member a paired watch: Some("") / Some("auto") the newest model for the phone's watchOS, else a model
    pub watch: Option<String>,
    /// make the template from this saved state (x86sim saved restore) instead of a new device of the model
    pub from: Option<String>,
    /// make the members, boot none (a take that waits boots one that is off)
    pub no_boot: bool,
    /// at a host limit, wait up to this many seconds in the boot queue for room (crate::limits), as a take does; 0:
    /// stop there
    pub wait_s: u64,
    /// freeze free members while nobody holds them (State::freeze_idle); None: as the pool is (on for a new one)
    pub freeze: Option<bool>,
}

/// The pool's template made from a saved state (core saved.rs restore), when it has none yet; the pool takes
/// the state's model. A pool made from one state is not switched to another (down --delete first).
fn template_from_saved(pool: &str, from: &str, log: &mut dyn FnMut(&str)) -> Result<()> {
    let tname = template_name(pool);
    let have = instance::find(&format!("device-a64-{tname}")).is_some();
    let was = with_state(pool, |st| Ok(st.from.clone()))?;
    if have {
        anyhow::ensure!(
            was == from,
            "pool {pool}'s template was made from {} (down --delete to make it from {from})",
            if was.is_empty() { "a new device".to_string() } else { format!("saved {was}") }
        );
        return Ok(());
    }
    log(&format!("making {tname} from saved {from}"));
    crate::saved::restore(from, &tname, false).map_err(|e| anyhow::anyhow!("saved restore {from}: {e}"))?;
    let d = member_dir(&tname);
    anyhow::ensure!(d.join("runtime").exists(), "saved restore {from} made no {}", d.display());
    let model = std::fs::read_to_string(d.join("model")).map(|s| s.trim().to_string()).unwrap_or_default();
    with_state(pool, |st| {
        if st.model.is_empty() || st.members.is_empty() {
            st.model = model.clone();
        }
        st.from = from.to_string();
        Ok(())
    })
}

/// Makes the pool N phones big and boots those that are off, one at a time, while memory allows (none with
/// `no_boot`). A member whose boot fails is left off with why in its note, and the next one is booted. Returns the
/// members booted and running, and those that failed.
pub fn up(pool: &str, n: usize, o: &UpOpts, log: &mut dyn FnMut(&str)) -> Result<Up> {
    check_name(pool)?;
    if let Some(f) = o.from.as_deref().filter(|f| !f.is_empty()) {
        template_from_saved(pool, f, log)?;
    }
    let model = with_state(pool, |st| {
        if st.model.is_empty() {
            st.model = if o.model.is_empty() { "iPhone 17 Pro".into() } else { o.model.clone() };
        } else if !o.model.is_empty() && o.model != st.model {
            bail!("pool {pool} is of {} devices (down --delete to change the model)", st.model);
        }
        if let Some(w) = &o.watch {
            if st.watch_model.is_empty() || (w != "auto" && !w.is_empty() && *w != st.watch_model && instance::find(&format!("device-a64-{}", watch_template_name(pool))).is_none()) {
                st.watch_model = if w.is_empty() { "auto".into() } else { w.clone() };
            }
        }
        if let Some(f) = o.freeze {
            st.freeze_idle = f;
        }
        Ok(st.model.clone())
    })?;
    let with_watches = with_state(pool, |st| Ok(!st.watch_model.is_empty()))?;
    // the template
    let tname = template_name(pool);
    let tpl = match instance::find(&format!("device-a64-{tname}")) {
        Some(t) => t,
        None => {
            log(&format!("creating {tname} ({model})"));
            // without --os, the runtime `device create` picks (crate::devices): the model's own build, else the default
            // iOS runtime when it is installed, else the newest that takes the model; a fixed 27.2 made no pool on a
            // host that only has a newer runtime (issue #598)
            let d = if let Some(fw) = crate::retail::firmware(&model) {
                crate::retail::create(fw, Some(tname.as_str()))?
            } else if o.os.is_empty() {
                crate::devices::create(&model, None, Some(tname.as_str()), &mut std::io::sink())?
            } else {
                let rt = pick_runtime(&model, &o.os)?;
                crate::sim::create_device(&model, &tname, &rt)?
            };
            // only ever a phone dir of ours under var/ (never a path made of a script's report)
            anyhow::ensure!(d == member_dir(&tname), "device create made {} (expected {})", d.display(), member_dir(&tname).display());
            if let Some(p) = &o.preset {
                crate::features::apply_preset(&d, p)?;
            }
            instance::load(&d)
        }
    };
    anyhow::ensure!(!running(&tpl.id), "{} is running: stop it first (clones are copied from it)", tpl.name);
    prepare_template(&tpl, o.wait_s, log)?;
    wait_gone(&tpl.dir, 30)?;
    // members 1..n (clones)
    let reflink = reflink_supported();
    for i in 1..=n {
        let name = format!("{pool}-{i}");
        let id = format!("device-a64-{name}");
        // a folder that is no device (a copy cut short, a phone that ran on after its folder went): made again
        if instance::orphan(&id, false).is_some() {
            let busy = with_state(pool, |st| Ok(st.members.get(&id).is_some_and(|m| m.state == "leased" || (m.state == "resetting" && worker_running(m)))))?;
            if busy {
                log(&format!("{name}: no device (its folder is half made), but taken or resetting: left as it is"));
                continue;
            }
            log(&format!("{name}: its folder is no device (half made): made again"));
            discard(&id, log)?;
        }
        if member_dir(&name).symlink_metadata().is_err() {
            let t0 = Instant::now();
            clone_phone(&tpl, &name)?;
            log(&format!("{name}: cloned from {} in {:.1} s ({})", tpl.name, t0.elapsed().as_secs_f64(), if reflink { "reflink" } else { "full copy: this file system has no reflinks" }));
        }
        with_state(pool, |st| {
            let m = st.members.entry(id.clone()).or_insert_with(|| Member { id: id.clone(), state: "free".into(), ..Default::default() });
            if m.state == "broken" {
                m.free("made again by pool up".into());
            }
            Ok(())
        })?;
        if with_watches {
            // a member frozen while free (freeze_idle) is paired while it runs
            if let Some(m) = with_state(pool, |st| Ok(st.members.get(&id).cloned()))? {
                thaw(&m);
            }
            ensure_watch(pool, &id, log)?;
        }
    }
    // boot those that are off, one at a time, within memory
    opt_in_ksm();
    {
        let k = ksm();
        if !o.no_boot && k.running && k.pages_to_scan < KSM_BOOT_PAGES && (1..=n).any(|i| !running(&format!("device-a64-{pool}-{i}"))) {
            ksm_set_pages(KSM_BOOT_PAGES);
        }
    }
    let mut up = vec![];
    let mut failed = vec![];
    // a member whose boot failed: off, why in its note; the next one is booted
    let mut boot = |id: &str, watch: Option<&str>, log: &mut dyn FnMut(&str)| -> Result<bool> {
        // a running member frozen while free answers nothing: thawed for the wait for its home screen (frozen again
        // at the end, while it is still free)
        if let Some(m) = with_state(pool, |st| Ok(st.members.get(id).cloned()))? {
            thaw(&m);
        }
        match bring_up_as(id, watch, &Who::me("pool"), o.wait_s) {
            Ok(()) => Ok(true),
            Err(e) => {
                log(&format!("{}: not booted: {e:#}", id.strip_prefix("device-a64-").unwrap_or(id)));
                with_state(pool, |st| {
                    if let Some(m) = st.members.get_mut(id) {
                        m.note = format!("pool up: not booted: {e:#}");
                    }
                    Ok(())
                })?;
                failed.push(id.to_string());
                Ok(false)
            }
        }
    };
    for i in 1..=n {
        let id = format!("device-a64-{pool}-{i}");
        if o.no_boot {
            break;
        }
        let lv = live();
        if !lv.contains_key(&id) {
            continue;
        }
        if let Some(s) = lv.get(&id).filter(|s| s.state != "off") {
            // frozen: at its home screen and answering when it was (freeze_idle), so it stays frozen, and the boots
            // below have the host to themselves
            if s.paused {
                up.push(id);
                continue;
            }
            let watch = with_state(pool, |st| Ok(st.members.get(&id).and_then(|m| m.watch.clone())))?;
            if boot(&id, watch.as_deref(), log)? {
                up.push(id);
            }
            continue;
        }
        let cost = with_state(pool, |st| {
            remeasure(st, &lv);
            Ok(if st.cost_mb > 0.0 { st.cost_mb } else { default_cost(st) })
        })?;
        // the host limits (crate::limits: devices running, free memory, load) always; --force does not pass them
        if let Err(e) = crate::limits::check(Some(&member_dir(&format!("{pool}-{i}")))) {
            if o.wait_s == 0 {
                log(&format!("stopping at {} of {n} devices: {e:#} (--wait S waits for room)", up.len()));
                break;
            }
            log(&format!("{pool}-{i}: waiting up to {} s for room: {e:#}", o.wait_s));
        }
        let avail = crate::limits::mem_available_mb();
        let reserve = if o.reserve_mb > 0.0 { o.reserve_mb } else { default_reserve_mb() };
        if avail - cost < reserve && !o.force {
            log(&format!(
                "stopping at {} of {n} devices: {avail:.0} MB available, one more needs ~{cost:.0} MB and {reserve:.0} MB stay free (--reserve-mb / --force){}",
                up.len(),
                if ksm().running { "" } else { "; KSM is off: `x86sim pool ksm on` lets devices share identical memory" }
            ));
            break;
        }
        let watch = with_state(pool, |st| Ok(st.members.get(&id).and_then(|m| m.watch.clone())))?;
        log(&format!("booting {pool}-{i}{} ({avail:.0} MB available, ~{cost:.0} MB per device)", if watch.is_some() { " and its watch" } else { "" }));
        if boot(&id, watch.as_deref(), log)? {
            log(&format!("{pool}-{i}: at its home screen"));
            up.push(id);
        }
    }
    // every device is up: ksmd can scan slower (it merged the boots' memory; little changes now)
    let k = ksm();
    if k.running && !up.is_empty() && k.pages_to_scan > k.idle_pages {
        if ksm_set_pages(k.idle_pages) {
            log(&format!("KSM: {} pages a scan now that the devices are up (was {})", k.idle_pages, k.pages_to_scan));
        } else {
            log(&format!(
                "KSM scans {} pages every {} ms; with the devices up, `x86sim pool ksm idle` slows it to {} (less CPU, merging goes on; needs root)",
                k.pages_to_scan, k.sleep_millisecs, k.idle_pages
            ));
        }
    }
    // measure now that they are up, then freeze the free ones (or, the pool's freezing turned off, thaw them)
    let lv = live();
    with_state(pool, |st| {
        remeasure(st, &lv);
        for m in st.members.values().filter(|m| m.state == "free") {
            if st.freeze_idle {
                if up.contains(&m.id) {
                    freeze_idle(st, &m.id);
                }
            } else {
                thaw(m);
            }
        }
        Ok(())
    })?;
    Ok(Up { pool: pool.into(), running: up, failed, ..Default::default() })
}

fn pick_runtime(model: &str, want: &str) -> Result<PathBuf> {
    let model_id = crate::sim::models().into_iter().find(|m| m.0 == model || m.1 == model).map(|m| m.1).with_context(|| format!("no model {model:?} (x86sim device models)"))?;
    let pname = crate::sim::platform_name(crate::sim::model_platform(&model_id));
    let c: Vec<_> = crate::sim::runtimes()
        .into_iter()
        .filter(|r| r.0.starts_with(&format!("{pname} ")) && (r.0.starts_with(&format!("{pname} {want} ")) || r.0.contains(want)))
        .filter(|r| crate::sim::runtime_allows(&r.1, &model_id))
        .collect();
    c.iter().find(|r| !crate::sim::runtime_restricted_to(&r.1).is_empty()).or(c.first()).map(|r| r.1.clone()).with_context(|| format!("no {pname} {want} runtime for {model}"))
}

// ---- take / release ----

#[derive(Debug, Clone, Default)]
pub struct TakeOpts {
    pub holder: String,
    pub holder_pid: Option<u32>,
    pub ttl_s: u64,
    pub reset: String,
    /// wait up to this long for a free phone
    pub wait_s: u64,
    /// a phone with its paired watch, both booted (a member without one gets one: ensure_watch)
    pub paired_watch: bool,
    /// those the holder works with and its rank among them (crate::queue; "": X86SIM_GROUP / X86SIM_PRIORITY)
    pub group: String,
    pub priority: String,
    /// its lease is renewed by its use and parks the device when it runs out (an MCP session)
    pub parks: bool,
    /// never has a member that is off booted for it: only a booted one (free, or parked and handed over)
    pub booted_only: bool,
    /// features (crate::features ids) the phone must have on: a free member that has them first, else one has them
    /// turned on and is restarted for it while it is held. They stay on after the lease (a reset `erase` re-clones the
    /// template's set)
    pub needs: Vec<String>,
}

impl TakeOpts {
    fn who(&self) -> Result<Who> {
        let env = Who::me("cli");
        let holder = if self.holder.is_empty() { "?".to_string() } else { self.holder.clone() };
        let pid = self.holder_pid.map(|p| p as i64);
        Who { group: if self.group.is_empty() { std::env::var("X86SIM_GROUP").ok().filter(|g| !g.is_empty()).unwrap_or_else(|| holder.clone()) } else { self.group.clone() }, holder, pid, start: pid.and_then(crate::boot::proc::ProcId::start_of), priority: env.priority }
            .priority(Some(&self.priority))
    }
}

/// how long a take waits for the parked device it was given to be reset, whatever its own wait
const HANDOVER_WAIT_S: f64 = 120.0;

/// `x86sim pool take --json`, MCP phone_take: a leased device
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct Taken {
    pub schema: crate::json::Schema<1>,
    /// the phone's name (as x86sim / MCP tools take it)
    pub phone: String,
    pub id: String,
    pub path: PathBuf,
    /// when the lease ends (unix seconds)
    pub expires: u64,
    pub ttl_ms: u64,
    pub reset: String,
    /// its paired watch's name (paired_watch), released and reset with it
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch_path: Option<PathBuf>,
    /// the features asked for (--needs), all on
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
}

/// Takes a booted, free phone of the pool (atomic across processes); with `paired_watch`, one whose paired watch is
/// booted too (a free phone without one gets one, made and booted while it is held). A take waits in the pool's
/// queue (crate::queue): free phones go to those ahead first. The first in line with none free is given a parked
/// one (reset, then handed over) or, when it waits, has a member that is off booted for it (through the host's own
/// queue for a device slot, as the taker), unless `booted_only`.
pub fn take(pool: &str, o: &TakeOpts) -> Result<Taken> {
    check_name(pool)?;
    let reset = if o.reset.is_empty() { "apps".to_string() } else { o.reset.clone() };
    anyhow::ensure!(RESETS.contains(&reset.as_str()), "reset: one of {}", RESETS.join(", "));
    let ttl = if o.ttl_s == 0 { DEFAULT_TTL_S } else { o.ttl_s };
    crate::features::check(&o.needs)?;
    let who = o.who()?;
    let ticket = queue::Ticket::new();
    let line = dir().join(pool).display().to_string();
    let t0 = Instant::now();
    let mut until = o.wait_s as f64;
    loop {
        let lv = live_of_pool(pool, None);
        // a phone made ready here while it is held: its watch (re)made, or booted because it was off
        let mut setup: Option<String> = None;
        let mut cancelled = false;
        let mut handed = false;
        let mut resetting = vec![];
        // (one that is off: it is its taker's in the queue only once it is up, so its boot waits for a device slot as
        // any other does)
        let mut boots = false;
        // no member at all (or none that still exists): nothing can ever serve this take, so it doesn't wait
        let mut empty = false;
        let got = with_state(pool, |st| {
            reap(st);
            recycle_hung(st, &lv);
            recycle_ended(st, &lv);
            if !st.members.keys().any(|id| lv.contains_key(id)) {
                empty = true;
                return Ok(None);
            }
            let Some(ahead) = queue::pool_wait(&line, &ticket.0, &who)? else {
                cancelled = true;
                return Ok(None);
            };
            resetting.extend(st.members.values().filter(|m| m.state == "resetting").filter_map(worker_proc));
            let free = |m: &&Member| m.state == "free" && ready(lv.get(&m.id));
            let watch_ready = |m: &Member| m.watch.as_ref().is_some_and(|w| ready(lv.get(w)));
            // has the features asked for on (--needs): taken before one that must be restarted with them
            let fits = |m: &Member| crate::features::has(&var_dir(&m.id), &o.needs);
            let nfree = st.members.values().filter(free).count();
            let pick = |ok: &dyn Fn(&Member) -> bool| {
                st.members.values().filter(free).filter(|m| ok(m)).find(|m| fits(m)).or_else(|| st.members.values().filter(free).find(|m| ok(m))).map(|m| m.id.clone())
            };
            let id = if nfree <= ahead {
                None
            } else if o.paired_watch {
                pick(&|m| watch_ready(m))
            } else {
                // without a watch asked for: a phone that has none first (its watch stays for paired takes)
                pick(&|m| m.watch.is_none()).or_else(|| pick(&|_| true))
            };
            let (id, prov) = match id {
                Some(id) => (id, false),
                // no free pair: a free phone gets its watch (one that has an off or missing one, else any)
                None if o.paired_watch && nfree > ahead => {
                    let pick = st.members.values().filter(free).find(|m| m.watch.is_some()).or_else(|| st.members.values().find(|m| free(m))).map(|m| m.id.clone());
                    match pick {
                        Some(id) => (id, true),
                        None => return Ok(None),
                    }
                }
                // the next in line and none free: one being reset is on its way; else a parked one is reset for it;
                // else, for a taker that waits, one that is off is booted
                None if ahead == 0 && nfree == 0 && !st.members.values().any(|m| m.state == "resetting") => {
                    let holds = queue::with(|q| q.holds.clone())?;
                    let t = crate::now();
                    let parked = |m: &&Member| m.state == "leased" && m.lease.as_ref().is_some_and(|l| l.held) && ready(lv.get(&m.id)) && holds.get(&hold_key(&m.id)).is_some_and(|h| h.yields(t));
                    let off = |m: &&Member| m.state == "free" && lv.get(&m.id).is_some_and(|s| s.state == "off");
                    if let Some(id) = st.members.values().find(parked).map(|m| m.id.clone()) {
                        let by = st.members[&id].lease.as_ref().map(|l| l.holder.clone()).unwrap_or_default();
                        end_lease(st, &id, &format!("parked by {by}: given to {}", who.holder), None);
                        // its reset is this taker's to wait for
                        resetting.extend(worker_proc(&st.members[&id]));
                        handed = true;
                        return Ok(None);
                    }
                    match st.members.values().find(off).filter(|_| o.wait_s > 0 && !o.booted_only).map(|m| m.id.clone()) {
                        Some(id) => {
                            boots = true;
                            (id, true)
                        }
                        None => return Ok(None),
                    }
                }
                None => return Ok(None),
            };
            let dev = lv[&id].path.clone();
            let w = st.members[&id].watch.clone();
            // frozen while it was free (freeze_idle): running again before its taker or its setup touches it
            thaw(&st.members[&id]);
            // restarted with the features asked for, as one that is off is booted: out of the queue until it is up
            let restarts = !boots && !fits(&st.members[&id]);
            let prov = prov || restarts;
            let l = Lease {
                holder: who.holder.clone(),
                holder_pid: o.holder_pid,
                holder_start: o.holder_pid.and_then(ProcId::of).map(|p| p.start),
                taken: crate::now_s(),
                expires: crate::now_s() + ttl,
                reset: reset.clone(),
                apps_at_take: installed_apps(&dev),
                watch_apps_at_take: w.as_ref().map(|w| installed_apps(&var_dir(w))).unwrap_or_default(),
                held: !boots && !restarts,
                parks: o.parks,
            };
            anyhow::ensure!(o.holder_pid.is_none() || l.holder_start.is_some(), "holder pid {} is not running", o.holder_pid.unwrap_or(0));
            if boots || restarts {
                queue::release(&dev, None)?;
            } else {
                queue::hold(&dev, Hold { pool: pool.into(), ..Hold::new(who.clone(), ttl) })?;
            }
            queue::with(|q| q.waiters.remove(&ticket.0))?;
            let m = st.members.get_mut(&id).unwrap();
            m.state = "leased".into();
            m.note = if prov { "leased; being made ready for its taker (booted, its features, its paired watch)".into() } else { String::new() };
            let expires = l.expires;
            m.lease = Some(l);
            if prov {
                setup = Some(id.clone());
            }
            let wi = w.as_ref().and_then(|w| lv.get(w));
            Ok(Some(Taken {
                phone: lv[&id].name.clone(),
                id: id.clone(),
                path: dev,
                expires,
                ttl_ms: ttl * 1000,
                reset: reset.clone(),
                watch: if o.paired_watch { wi.map(|s| s.name.clone()) } else { None },
                watch_id: if o.paired_watch { w.clone() } else { None },
                watch_path: if o.paired_watch { wi.map(|s| s.path.clone()) } else { None },
                needs: o.needs.clone(),
                ..Default::default()
            }))
        })?;
        anyhow::ensure!(!cancelled, "taken out of the queue of pool {pool}");
        if handed {
            until = until.max(t0.elapsed().as_secs_f64() + HANDOVER_WAIT_S);
        }
        if let (Some(mut t), Some(id)) = (got.clone(), setup) {
            let left = (until - t0.elapsed().as_secs_f64()).max(0.0) as u64;
            let r = (|| -> Result<Option<String>> {
                let w = if o.paired_watch { Some(ensure_watch(pool, &id, &mut |s| tracing::info!(component = "pool", device = %id, "{s}"))?) } else { None };
                // the features asked for apply at its next boot: a running one is stopped for it
                if crate::features::turn_on(&var_dir(&id), &o.needs)? && running(&id) {
                    tracing::info!(component = "pool", device = %id, "restarting it with {} on for its taker", o.needs.join(", "));
                    crate::sim::stop(&var_dir(&id))?;
                    anyhow::ensure!(wait_stopped(&id, 120), "it did not stop within 120 s");
                }
                bring_up_as(&id, w.as_deref(), &who, left)?;
                Ok(w)
            })();
            match r {
                Ok(w) => {
                    let wi = w.as_ref().map(|w| instance::find(w).context("the watch vanished")).transpose()?;
                    with_state(pool, |st| {
                        if let Some(l) = st.members.get_mut(&id).and_then(|m| m.lease.as_mut()) {
                            if let Some(wi) = &wi {
                                l.watch_apps_at_take = installed_apps(&wi.dir);
                            }
                            if !l.held {
                                l.held = true;
                                queue::hold(&t.path, Hold { pool: pool.into(), ..Hold::new(who.clone(), ttl) })?;
                            }
                        }
                        if let Some(m) = st.members.get_mut(&id) {
                            m.note.clear();
                        }
                        Ok(())
                    })?;
                    if let Some(wi) = wi {
                        t.watch = Some(wi.name);
                        t.watch_id = Some(wi.id);
                        t.watch_path = Some(wi.dir);
                    }
                    return Ok(t);
                }
                Err(e) => {
                    with_state(pool, |st| {
                        if let Some(m) = st.members.get_mut(&id) {
                            m.free(format!("making it ready for its taker failed: {e:#}"));
                        }
                        Ok(())
                    })?;
                    return Err(e.context(format!("making {} ready (booted, its features, its paired watch)", t.phone)));
                }
            }
        }
        if let Some(t) = got {
            return Ok(t);
        }
        anyhow::ensure!(!empty, "the pool '{pool}' has no devices: make them with x86sim pool up N --pool {pool}, or start a device of your own (x86sim start NAME / MCP sim_start)");
        if t0.elapsed().as_secs_f64() >= until {
            bail!("{}", none_free(pool, &status(pool)?, o.wait_s, t0.elapsed().as_secs(), o.booted_only));
        }
        crate::cancel::check()?;
        // a reset often finishes just after the check: woken by the workers' end (never while holding a pool or queue
        // lock), else at the next queue heartbeat
        crate::boot::proc::wait_any(&resetting, Duration::from_secs_f64((until - t0.elapsed().as_secs_f64()).clamp(0.0, 2.0)));
    }
}

/// Why a take got no device: the members' states, who holds the leased ones, and what would give one. A pool never
/// grows by itself (docs/LIMITS.md "Holders and the queue"): with room on the host, the taker is told how to grow it
/// or to start a device of its own, rather than only that it waited.
fn none_free(pool: &str, s: &PoolStatus, wait_s: u64, waited_s: u64, booted_only: bool) -> String {
    let off = s.members.iter().filter(|m| !m.ready && m.state == "free").count();
    let leased: Vec<&MemberStatus> = s.members.iter().filter(|m| m.state == "leased").collect();
    let mut msg = format!(
        "no free {}device in pool {pool} ({} members: {} leased, {} resetting, {} not booted)",
        if booted_only { "booted " } else { "" },
        s.members.len(),
        leased.len(),
        s.members.iter().filter(|m| m.state == "resetting").count(),
        off
    );
    if wait_s > 0 {
        msg += &format!(" after waiting {waited_s} s in its queue");
    }
    if !leased.is_empty() {
        let held: Vec<String> = leased
            .iter()
            .map(|m| format!("{} by {}{}", m.phone, m.holder.as_deref().unwrap_or("?"), if m.parked { " (parked)" } else { " (in use)" }))
            .collect();
        msg += &format!("; held: {}", held.join(", "));
    }
    if s.members.is_empty() {
        msg += &format!(": x86sim pool up N --pool {pool}");
    } else if off > 0 && wait_s == 0 && !booted_only {
        msg += ": a take that waits (wait_s / --wait) has one booted";
    } else if s.room_for > 0 {
        msg += &format!(
            ". The pool does not grow by itself; the host has room for {} more device{}: grow it (x86sim pool up {} --pool {pool}) or start one of your own (MCP sim_start, x86sim start NAME)",
            s.room_for,
            if s.room_for == 1 { "" } else { "s" },
            s.members.len() + 1
        );
    }
    msg
}

fn member_of(st: &State, phone: &str) -> Result<String> {
    // a name devices share: this pool's member of that name (#454), else an error naming them
    let shared = instance::ambiguous(phone).map(|dirs| dirs.into_iter().find(|d| st.members.contains_key(&*d.file_name().unwrap_or_default().to_string_lossy())));
    let inst = match shared {
        Some(Some(d)) => instance::load(&d),
        Some(None) => bail!("{}", instance::ambiguous_error(phone).unwrap_or_default()),
        None => instance::find(phone).with_context(|| format!("no device {phone:?}"))?,
    };
    // a member's paired watch names its member (released, renewed together)
    if let Some(m) = st.members.values().find(|m| m.watch.as_deref() == Some(inst.id.as_str())) {
        return Ok(m.id.clone());
    }
    anyhow::ensure!(st.members.contains_key(&inst.id), "{phone} is not in pool {}", st.pool);
    Ok(inst.id)
}

/// Gives a phone back: it is reset in the background (`reset`: none | apps | restart | erase; default the lease's)
pub fn release(pool: &str, phone: &str, reset: Option<&str>) -> Result<String> {
    with_state(pool, |st| {
        reap(st);
        let id = member_of(st, phone)?;
        let m = &st.members[&id];
        anyhow::ensure!(m.state == "leased", "{phone} is not taken ({}{})", m.state, if m.note.is_empty() { String::new() } else { format!(": {}", m.note) });
        let mode = reset.map(String::from).or_else(|| m.lease.as_ref().map(|l| l.reset.clone())).filter(|s| !s.is_empty()).unwrap_or_else(|| "apps".into());
        anyhow::ensure!(RESETS.contains(&mode.as_str()), "reset: one of {}", RESETS.join(", "));
        if mode == "none" {
            st.members.get_mut(&id).unwrap().free("released (no reset)".into());
            freeze_idle(st, &id);
        } else {
            spawn_reset(st, &id, &mode, "released")?;
        }
        Ok(mode)
    })
}

/// Extends a lease
pub fn renew(pool: &str, phone: &str, ttl_s: u64) -> Result<u64> {
    with_state(pool, |st| {
        reap(st);
        let id = member_of(st, phone)?;
        let m = st.members.get_mut(&id).unwrap();
        let l = m.lease.as_mut().filter(|_| m.state == "leased").with_context(|| format!("{phone} is not taken"))?;
        l.expires = crate::now_s() + if ttl_s == 0 { DEFAULT_TTL_S } else { ttl_s };
        if l.held {
            queue::renew(&var_dir(&id), ttl_s)?;
        }
        Ok(l.expires)
    })
}

/// The reset worker (`x86sim pool _reset`): runs detached, then frees the member itself (reap does it for a worker that
/// was killed).
/// A member with a paired watch: the watch is reset the same way. A reset that fails says why in the member's note;
/// one that left the phone (or its watch) no device (a re-clone that failed) marks it broken: never handed out, and
/// `pool prune` / `pool up` deal with it.
pub fn reset_worker(pool: &str, id: &str, mode: &str, apps_at_take: &[String], watch_apps_at_take: &[String]) -> Result<()> {
    let r = reset_member(pool, id, mode, apps_at_take, watch_apps_at_take);
    // a phone just back from a restarted service (or Home pressed) may take a moment to answer: frozen only once it
    // is ready (freeze_idle), so it is given that moment here, outside the lock
    if r.is_ok() {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(30) {
            let s = instance::by_id(id).and_then(|i| instance::readiness(vec![i], true).pop());
            // (one a clean reset left off has nothing to wait for)
            if s.as_ref().is_none_or(|s| s.state == "off") || ready(s.as_ref()) {
                break;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }
    // settled here, under the lock a take waits on (reap does it for a worker that was killed)
    with_state(pool, |st| {
        if let Some(m) = st.members.get_mut(id) {
            finish_reset(m, std::process::id(), r.as_ref().err().map(|e| format!("reset {mode} failed: {e:#}")));
        }
        // free again: idle until a take (a failed reset's phone too, if it is at its home screen)
        freeze_idle(st, id);
        Ok(())
    })?;
    r
}

/// The reset worker's end: settles the member it still resets (not a later lease, nor another worker's reset), with why
/// it failed in its note
fn finish_reset(m: &mut Member, worker: u32, failed: Option<String>) {
    if m.state != "resetting" || m.worker != Some(worker) {
        return;
    }
    if let Some(why) = failed {
        m.note = format!("{}; {why}", m.note);
    }
    settle_reset(m);
}

/// A member whose reset ended (its worker's end, or reap's for a worker that was killed): free, or broken when the
/// reset left it (or its watch) no device, e.g. a re-clone cut short: never handed out
fn settle_reset(m: &mut Member) {
    let gone = std::iter::once(m.id.as_str()).chain(m.watch.as_deref()).any(|id| !var_dir(id).join("sim.env").is_file());
    m.state = if gone { "broken" } else { "free" }.into();
    if gone && !m.note.contains("no device left") {
        m.note += "; its reset ended with no device left (x86sim pool prune drops it, pool up N makes it again)";
    }
    m.worker = None;
    m.worker_start = None;
}

/// #317: sweep uncleaned XCTest attachments (`com.apple.testmanagerd/tmp/Attachments/*`) and stale install staging
/// (`data/tmp/x86sim-install/*`, `data/tmp/NSIRD_installd_*`) left behind by a completed lease. x86sim test collects
/// its attachments on the host (libsimshim, X86SIM_XCTEST_ATTACHMENTS), never from testmanagerd's container. A
/// directory on the way that is a symlink is not followed (only what is in the device's data dir goes).
fn sweep_temp_leaks(dev: &Path, say: &dyn Fn(&str)) -> usize {
    let data = dev.join("data");
    let mut removed = 0usize;
    let real_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    let rm_entry = |p: &Path| -> bool {
        if real_dir(p) {
            std::fs::remove_dir_all(p).is_ok()
        } else {
            std::fs::remove_file(p).is_ok()
        }
    };
    if let Ok(rd) = std::fs::read_dir(data.join("Containers/Data/InternalDaemon")) {
        for ent in rd.flatten() {
            let dir = ent.path();
            let meta = dir.join(".com.apple.mobile_container_manager.metadata.plist");
            let att = dir.join("tmp/Attachments");
            if !(real_dir(&dir) && real_dir(&dir.join("tmp")) && real_dir(&att)) {
                continue;
            }
            let id = plist::Value::from_file(&meta).ok().and_then(|v| v.into_dictionary()?.get("MCMMetadataIdentifier")?.as_string().map(str::to_string));
            if id.as_deref() != Some("com.apple.testmanagerd") {
                continue;
            }
            if let Ok(files) = std::fs::read_dir(&att) {
                for f in files.flatten() {
                    if rm_entry(&f.path()) {
                        removed += 1;
                    }
                }
            }
        }
    }
    let (tmp, stage) = (data.join("tmp"), data.join("tmp/x86sim-install"));
    if real_dir(&tmp) && real_dir(&stage) {
        for ent in std::fs::read_dir(&stage).into_iter().flatten().flatten() {
            if rm_entry(&ent.path()) {
                removed += 1;
            }
        }
    }
    if real_dir(&tmp) {
        for ent in std::fs::read_dir(&tmp).into_iter().flatten().flatten() {
            if ent.file_name().to_string_lossy().starts_with("NSIRD_installd_") && rm_entry(&ent.path()) {
                removed += 1;
            }
        }
    }
    if removed > 0 {
        say(&format!("swept {removed} temp leak item(s) (testmanagerd attachments / install staging)"));
    }
    removed
}

/// What a lease may leave on a phone besides its apps: leaked XCTest/install temp files (#317), its orientation
/// (portrait again; #293: a run ended in landscape and every launch of the next lease was sideways) and its appearance
/// (the template's, light unless it was made dark). Orientation and appearance are iOS/iPadOS only.
fn tidy(d: &Instance, tpl: Option<&Instance>, say: &dyn Fn(&str)) {
    sweep_temp_leaks(&d.dir, say);
    if d.platform != "ios" {
        return;
    }
    if let Some(was) = d.orientation().filter(|o| o != "portrait" && running(&d.id)) {
        crate::hid::Hid::new(&d.sock).orientation("portrait");
        say(&format!("{}: orientation portrait (was {was})", d.name));
    }
    let ui = |dir: &Path, args: &[&str]| crate::devctl::run_captured(dir, "ui", &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(), &|| false);
    let want = tpl.and_then(|t| ui(&t.dir, &["appearance"]).ok()).filter(|v| v == "light" || v == "dark").unwrap_or_else(|| "light".into());
    match ui(&d.dir, &["appearance"]) {
        Ok(now) if now == want => {}
        Ok(now) => match ui(&d.dir, &["appearance", &want]) {
            Ok(_) => say(&format!("{}: appearance {want} (was {now})", d.name)),
            Err(e) => say(&format!("{}: appearance {want}: {e:#}", d.name)),
        },
        Err(e) => say(&format!("{}: appearance: {e:#}", d.name)),
    }
}

fn reset_member(pool: &str, id: &str, mode: &str, apps_at_take: &[String], watch_apps_at_take: &[String]) -> Result<()> {
    opt_in_ksm();
    let inst = instance::find(id).context("device vanished")?;
    let member = with_state(pool, |st| Ok(st.members.get(id).cloned()))?;
    // one frozen while free (a hung one recycled, a lease that never thawed it): running before it is reset
    if let Some(m) = &member {
        thaw(m);
    }
    let watch = member.and_then(|m| m.watch).and_then(|w| instance::find(&w));
    let _s = tracing::info_span!("reset", component = "pool", device = %inst.name, mode).entered();
    let say = |s: &str| tracing::info!("{s}");
    // a phone whose SpringBoard stopped answering is restarted whatever the mode: uninstalling and Home need it
    // One observation for the reset. Only an apps reset needs a liveness
    // probe: restart and erase already replace the boot, clean waits for off.
    let phone = if mode == "clean" { None } else { instance::readiness(vec![inst.clone()], mode == "apps").pop() };
    let mut up = phone.as_ref().is_some_and(|s| s.state != "off");
    // a stuck backboardd or SpringBoard is restarted through the phone's launchd first (crate::recover: seconds, the
    // phone stays booted); the phone is restarted only when that does not bring it back
    let stuck = phone.filter(|s| s.hung).map(|s| s.hung_reason);
    let recovered = match &stuck {
        Some(why) if mode == "apps" => {
            say(&format!("stuck ({why}): restarting the service through its launchd"));
            match crate::recover::recover(&inst, None, Duration::from_secs(120)) {
                Ok(r) => {
                    say(&format!("{} restarted: back in {:.1} s", r.restarted.as_deref().unwrap_or("nothing"), r.back_in_ms as f64 / 1000.0));
                    true
                }
                Err(e) => {
                    say(&format!("{e:#}: restarting the phone"));
                    false
                }
            }
        }
        _ => false,
    };
    let mode = if stuck.is_some() && !recovered && mode == "apps" { "restart" } else { mode };
    // a reset of a running phone keeps its device slot while it is off (erase); one that is off already (its room went
    // to a waiter) has none and waits for one as any boot does
    if up {
        let me = std::process::id() as i64;
        queue::hold(&inst.dir, Hold { pool: pool.into(), ttl: 0.0, expires: 0.0, ..Hold::new(Who::pool(pool, Some(me)), 0) })?;
    }
    let new_on = |d: &Instance, before: &[String]| installed_apps(&d.dir).iter().any(|a| !before.contains(a));
    // a fresh clone of the template in the same folder: the same UDID (crate::mksimdevice), so a pair still names it.
    // Made beside it and swapped in once the old phone is all gone (clone_into)
    let reclone = |d: &Instance, tpl: &str| -> Result<()> {
        let t = instance::find(&format!("device-a64-{tpl}")).with_context(|| format!("the pool's {tpl} is gone"))?;
        let t0 = Instant::now();
        clone_into(&t, d.id.strip_prefix("device-a64-").context("not a pool device folder")?, true)?;
        say(&format!("{}: a fresh copy of {tpl} in {:.1} s ({})", d.name, t0.elapsed().as_secs_f64(), if reflink_supported() { "reflink" } else { "only what differs written" }));
        Ok(())
    };
    let template = instance::find(&format!("device-a64-{}", template_name(pool)));
    // Use the template's apps (#595), falling back to the lease only when the template is gone.
    // Check both inventories before touching either device, including a clean reset's re-clone.
    let keep = |tpl: Option<&Instance>, at_take: &[String]| -> Result<Vec<String>> {
        match tpl {
            Some(t) if matches!(mode, "apps" | "clean") => template_apps(&t.dir),
            _ => Ok(at_take.to_vec()),
        }
    };
    let phone_keep = keep(template.as_ref(), apps_at_take)?;
    let watch_keep = if watch.is_some() {
        keep(instance::find(&format!("device-a64-{}", watch_template_name(pool))).as_ref(), watch_apps_at_take)?
    } else {
        vec![]
    };
    // Remove apps outside the baseline on a running device.
    let uninstall_new = |d: &Instance, before: &[String]| {
        let now_apps = installed_apps(&d.dir);
        let gone: Vec<String> = now_apps.iter().filter(|a| !before.contains(a)).cloned().collect();
        for a in &gone {
            match crate::apps::uninstall(d, a) {
                Ok(_) => say(&format!("{}: uninstalled {a}", d.name)),
                Err(e) => say(&format!("{}: uninstall {a}: {e:#}", d.name)),
            }
        }
        // VoiceOver a test turned on and left on (core axreset.rs; restart and erase clear it at boot)
        if let Err(e) = crate::axreset::clear(&d.dir) {
            say(&format!("{}: VoiceOver preferences: {e:#}", d.name));
        }
        // the lease's app exits stay in launchd's log of this boot: the next holder's app_state reads only later ones
        // (restart and erase boot anew, with a new log)
        if let Err(e) = crate::appstate::mark_exits(d, &gone) {
            say(&format!("{}: app exits mark: {e:#}", d.name));
        }
        crate::hid::Hid::new(&d.sock).press_for("home", 100);
    };
    match mode {
        // its room went to a waiter while it was parked, and it is stopped: what the lease left on it goes with a
        // fresh clone (it stays off: the next take that waits boots it)
        "clean" => {
            for (d, before, tpl) in std::iter::once((&inst, phone_keep.as_slice(), template_name(pool))).chain(watch.as_ref().map(|w| (w, watch_keep.as_slice(), watch_template_name(pool)))) {
                anyhow::ensure!(wait_stopped(&d.id, 120), "{} did not stop", d.id);
                wait_gone(&d.dir, 90)?;
                if new_on(d, before) {
                    reclone(d, &tpl)?;
                    say(&format!("{}: apps were left on it: a fresh clone of the template", d.name));
                }
            }
            tidy(&inst, template.as_ref(), &say);
        }
        "apps" => {
            let mut watch_up = watch.as_ref().is_some_and(|w| running(&w.id));
            let off = !up || (watch.is_some() && !watch_up);
            if off && (new_on(&inst, phone_keep.as_slice()) || watch.as_ref().is_some_and(|w| new_on(w, watch_keep.as_slice()))) {
                say("off: apps left; booting instead");
                bring_up(id, watch.as_ref().map(|w| w.id.as_str()))?;
                up = true;
                watch_up = watch.is_some();
            }
            if up {
                uninstall_new(&inst, phone_keep.as_slice());
            }
            if let Some(w) = watch.as_ref().filter(|_| watch_up) {
                uninstall_new(w, watch_keep.as_slice());
            }
            tidy(&inst, template.as_ref(), &say);
            say("home");
        }
        "restart" => {
            crate::sim::restart(&inst.dir)?;
            if let Some(w) = &watch {
                crate::sim::restart(&w.dir)?;
            }
            std::thread::sleep(Duration::from_secs(5));
            bring_up(id, watch.as_ref().map(|w| w.id.as_str()))?;
            tidy(&inst, template.as_ref(), &say);
            say("restarted");
        }
        "erase" => {
            let devs: Vec<(&Instance, String)> = std::iter::once((&inst, template_name(pool))).chain(watch.as_ref().map(|w| (w, watch_template_name(pool)))).collect();
            for (_, tpl) in &devs {
                instance::find(&format!("device-a64-{tpl}")).with_context(|| format!("the pool's {tpl} is gone"))?;
            }
            // the phone's stop also stops its watch (pairs: together); one still up is stopped after it
            for (d, _) in &devs {
                if running(&d.id) {
                    crate::sim::stop(&d.dir)?;
                }
                anyhow::ensure!(wait_stopped(&d.id, 60), "{} did not stop", d.id);
                wait_gone(&d.dir, 90)?;
            }
            for (d, tpl) in &devs {
                reclone(d, tpl)?;
            }
            bring_up(id, watch.as_ref().map(|w| w.id.as_str()))?;
            tidy(&inst, template.as_ref(), &say);
            say("erased (fresh clone of the template) and booted");
        }
        _ => {}
    }
    Ok(())
}

// ---- status / down ----

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct MemberStatus {
    pub phone: String,
    pub id: String,
    /// free | leased | resetting | broken (no device left after a failed re-clone: never handed out; pool prune)
    pub state: String,
    /// booted, at its home screen and its SpringBoard answers
    pub ready: bool,
    /// running but its SpringBoard does not answer (it is restarted when free)
    pub hung: bool,
    /// free and frozen until a take (the pool's freeze_idle): no CPU, its memory kept, thawed at once when taken
    pub frozen: bool,
    /// off | starting | running | stopping
    pub phase: String,
    pub memory_mb: f64,
    pub holder: Option<String>,
    pub holder_pid: Option<u32>,
    /// the time left on the lease
    pub expires_in_ms: Option<i64>,
    /// its holder parked it, or its lease ran out: the next take that waits gets it (reset first)
    pub parked: bool,
    pub reset: Option<String>,
    pub note: String,
    /// its paired watch, if it has one
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchStatus>,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct WatchStatus {
    pub phone: String,
    pub id: String,
    pub ready: bool,
    pub phase: String,
    pub memory_mb: f64,
}

/// `x86sim pool status --json`, MCP pool_status
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct PoolStatus {
    pub schema: crate::json::Schema<1>,
    pub pool: String,
    pub model: String,
    pub template: Option<String>,
    /// the members' paired watch model ("" = no watches)
    pub watch_model: String,
    /// free members are frozen until taken (`pool up --freeze on|off`)
    pub freeze_idle: bool,
    pub members: Vec<MemberStatus>,
    /// members whose phone and paired watch are both free and ready (phone_take paired_watch)
    pub free_pairs: usize,
    pub free: usize,
    pub cost_mb: f64,
    pub mem_available_mb: f64,
    /// phones that could still boot now (by available memory, the cost and the default reserve, and the host's
    /// device limit)
    pub room_for: usize,
    /// the host limits and their use (crate::limits::status)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<crate::limits::Status>,
    pub ksm: Ksm,
    pub reflink: bool,
}

/// Only this pool's members and paired watches. A take makes this check on
/// every pass through the queue, without reading memory or waking other pools.
/// The lock still decides the lease. Members added meanwhile appear next time.
fn live_of_pool(pool: &str, report: Option<&instance::Snapshot>) -> BTreeMap<String, instance::Summary> {
    let st: Option<State> = std::fs::read(dir().join(format!("{pool}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let ids: std::collections::BTreeSet<&str> = st.iter().flat_map(|st| st.members.values()).flat_map(|m| std::iter::once(m.id.as_str()).chain(m.watch.as_deref())).collect();
    let members = ids.into_iter().filter_map(instance::by_id).collect();
    let live = match report {
        Some(snapshot) => instance::report(members, snapshot),
        None => instance::readiness(members, true),
    };
    live.into_iter().map(|s| (s.id.clone(), s)).collect()
}

/// How long `status` may take: it answers an error after this rather than hang (#294: CI pollers waited 15-37 min)
const STATUS_TIMEOUT: Duration = Duration::from_secs(60);

/// The pool's status, within STATUS_TIMEOUT: a read that never returns (the pool's or the limits' lock held by a
/// stuck process, a phone process's /proc files under an mm lock that never frees) leaves its thread behind and the
/// caller gets an error (a CLI then exits; the kernel's waits for an mm lock end with the process)
pub fn status(pool: &str) -> Result<PoolStatus> {
    check_name(pool)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let p = pool.to_string();
    // the caller's page poll (instance::showing) holds in the thread too
    let showing = instance::is_showing();
    std::thread::Builder::new().name("pool-status".into()).spawn(move || {
        let _ = tx.send(if showing { instance::showing(|| status_now(&p)) } else { status_now(&p) });
    })?;
    match rx.recv_timeout(STATUS_TIMEOUT) {
        Ok(r) => r,
        Err(_) => bail!("pool {pool}: no status in {} s (its state lock or a device's process does not answer; try again)", STATUS_TIMEOUT.as_secs()),
    }
}

fn status_now(pool: &str) -> Result<PoolStatus> {
    let report = instance::report_snapshot();
    let lv = live_of_pool(pool, Some(&report));
    let st = with_state(pool, |st| {
        reap(st);
        recycle_hung(st, &lv);
        recycle_ended(st, &lv);
        remeasure(st, &lv);
        Ok(st.clone())
    })?;
    let t = crate::now_s() as i64;
    let holds = queue::with(|q| q.holds.clone()).unwrap_or_default();
    let hold = |m: &Member| holds.get(&hold_key(&m.id)).filter(|_| m.lease.as_ref().is_some_and(|l| l.held));
    let boots = if lv.values().any(|s| s.state != "off") { crate::boot::boots_in(&report.1) } else { Vec::new() };
    // a running member started by another x86Sim version, or from files an update removed (#296)
    let stale = |m: &Member| lv.get(&m.id).filter(|s| s.state != "off").and_then(|s| crate::update::stale_phone(&boots, &s.path));
    let members: Vec<MemberStatus> = st
        .members
        .values()
        .map(|m| {
            let s = lv.get(&m.id);
            MemberStatus {
                phone: s.map(|s| s.name.clone()).unwrap_or_else(|| m.id.clone()),
                id: m.id.clone(),
                state: m.state.clone(),
                ready: ready(s),
                hung: s.is_some_and(|s| s.hung),
                frozen: s.is_some_and(|s| s.paused),
                phase: s.map(|s| s.state.clone()).unwrap_or_else(|| "missing".into()),
                memory_mb: s.map(|s| s.memory_mb).unwrap_or(0.0),
                holder: m.lease.as_ref().map(|l| l.holder.clone()),
                holder_pid: m.lease.as_ref().and_then(|l| l.holder_pid),
                expires_in_ms: m.lease.as_ref().map(|l| (hold(m).map_or(l.expires as i64, |h| h.expires as i64) - t) * 1000),
                parked: hold(m).is_some_and(|h| h.yields(crate::now())),
                reset: m.lease.as_ref().map(|l| l.reset.clone()),
                note: match (m.note.as_str(), stale(m)) {
                    (n, Some(why)) if !n.is_empty() => format!("{n}; {why}"),
                    (_, Some(why)) => why,
                    (n, None) => n.to_string(),
                },
                watch: m.watch.as_ref().map(|w| {
                    let s = lv.get(w);
                    WatchStatus {
                        phone: s.map(|s| s.name.clone()).unwrap_or_else(|| w.clone()),
                        id: w.clone(),
                        ready: ready(s),
                        phase: s.map(|s| s.state.clone()).unwrap_or_else(|| "missing".into()),
                        memory_mb: s.map(|s| s.memory_mb).unwrap_or(0.0),
                    }
                }),
            }
        })
        .collect();
    let cost = if st.cost_mb > 0.0 { st.cost_mb } else { default_cost(&st) };
    let avail = crate::limits::mem_available_mb();
    let lim = crate::limits::status_with(Some(&report.1)).ok();
    let (floor, slots) = lim.as_ref().and_then(|l| serde_json::to_value(l).ok()).as_ref().map(crate::limits::headroom).unwrap_or((0.0, None));
    let by_mem = ((avail - floor.max(DEFAULT_RESERVE_MB)) / cost).floor().max(0.0) as usize;
    Ok(PoolStatus {
        pool: pool.into(),
        model: st.model.clone(),
        template: instance::find(&format!("device-a64-{}", template_name(pool))).map(|t| t.name),
        watch_model: st.watch_model.clone(),
        freeze_idle: st.freeze_idle,
        free: members.iter().filter(|m| m.state == "free" && m.ready).count(),
        free_pairs: members.iter().filter(|m| m.state == "free" && m.ready && m.watch.as_ref().is_some_and(|w| w.ready)).count(),
        members,
        cost_mb: (cost * 10.0).round() / 10.0,
        mem_available_mb: avail.round(),
        room_for: slots.map_or(by_mem, |n| n.min(by_mem)),
        limits: lim,
        ksm: ksm(),
        reflink: reflink_supported(),
        ..Default::default()
    })
}

/// `x86sim pool up N --json`: the pool's devices at their home screen
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct Up {
    pub schema: crate::json::Schema<1>,
    pub pool: String,
    pub running: Vec<String>,
    /// members whose boot failed: left off, why in their note (pool status)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<String>,
}

/// Pools with a state file (var/pool/*.json)
pub fn pools() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir()).into_iter().flatten().flatten().filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".json").map(String::from)).collect();
    v.sort();
    v
}

/// `x86sim pool prune --json`: the members dropped
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct Pruned {
    pub schema: crate::json::Schema<1>,
    pub pool: String,
    /// --dry-run: listed, nothing dropped
    pub dry_run: bool,
    /// the members dropped (their folders)
    pub dropped: Vec<String>,
    /// members that are no device but taken or resetting: kept (--force drops a taken one)
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<String>,
}

/// A member is no device any more: its folder is gone or half made (no sim.env), or its re-clone failed (broken)
fn lost(m: &Member) -> bool {
    m.state == "broken" || !var_dir(&m.id).join("sim.env").is_file()
}

/// Drops the members that are no device any more (`lost`: the rows pool status shows "missing", and broken ones): what
/// is left of each (a half-made folder, a phone still running from it, a paired watch that is no device either, their
/// pairs) goes, and the row. A taken one only with `force`; one being reset never. `pool up N` makes them again.
pub fn prune(pool: &str, dry_run: bool, force: bool, log: &mut dyn FnMut(&str)) -> Result<Pruned> {
    let st = with_state(pool, |st| {
        reap(st);
        Ok(st.clone())
    })?;
    let (mut dropped, mut kept) = (vec![], vec![]);
    for m in st.members.values().filter(|m| lost(m)) {
        if (m.state == "resetting" && worker_running(m)) || (m.state == "leased" && !force) {
            kept.push(m.id.clone());
            continue;
        }
        dropped.push(m.id.clone());
        if dry_run {
            continue;
        }
        let mut gone: Vec<&str> = vec![&m.id];
        gone.extend(m.watch.as_deref().filter(|w| !var_dir(w).join("sim.env").is_file()));
        // their pairs (a UDID is its folder's path: crate::mksimdevice::udid)
        let udids: Vec<String> = gone.iter().map(|d| crate::mksimdevice::udid(&crate::devlife::realpath(&var_dir(d)))).collect();
        for p in crate::pairs::list().into_iter().filter(|p| udids.contains(&p.phone) || udids.contains(&p.watch)) {
            crate::pairs::unpair(&p.id)?;
        }
        for d in gone {
            if instance::orphan(d, false).is_some() {
                discard(d, log)?;
            }
        }
        let _ = queue::release(&var_dir(&m.id), None);
        log(&format!("dropped {}", m.id));
    }
    if !dry_run {
        with_state(pool, |st| {
            for id in &dropped {
                st.members.remove(id);
            }
            Ok(())
        })?;
    }
    Ok(Pruned { pool: pool.into(), dry_run, dropped, kept, ..Default::default() })
}

/// Stops the pool's phones (leased ones only with `force`); `delete`: removes them, the template and the state too
pub fn down(pool: &str, delete: bool, force: bool, log: &mut dyn FnMut(&str)) -> Result<()> {
    let st = with_state(pool, |st| {
        reap(st);
        Ok(st.clone())
    })?;
    let busy: Vec<&String> = st.members.values().filter(|m| m.state != "free" && m.state != "broken").map(|m| &m.id).collect();
    anyhow::ensure!(force || busy.is_empty(), "taken or resetting: {} (--force to stop them anyway)", busy.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "));
    for id in st.members.keys() {
        // a reset worker still running would boot it again
        if let Some(p) = st.members[id].worker.filter(|_| worker_running(&st.members[id])) {
            // SAFETY: the worker pid recorded for this member, checked to be our worker (pid and start time)
            unsafe {
                libc::kill(p as i32, libc::SIGTERM);
            }
        }
        if running(id) {
            log(&format!("stopping {id}"));
            crate::sim::stop(&var_dir(id))?;
        }
        if let Some(w) = st.members[id].watch.as_ref().filter(|w| running(w)) {
            log(&format!("stopping {w}"));
            crate::sim::stop(&var_dir(w))?;
        }
    }
    if delete {
        let mut ids: Vec<String> = st.members.keys().cloned().collect();
        ids.extend(st.members.values().filter_map(|m| m.watch.clone()));
        ids.push(format!("device-a64-{}", template_name(pool)));
        ids.push(format!("device-a64-{}", watch_template_name(pool)));
        // the members' pairs go with them
        let udids: Vec<String> = ids.iter().filter_map(|i| instance::find(i)).map(|i| i.udid).collect();
        for p in crate::pairs::list().into_iter().filter(|p| udids.contains(&p.watch) || udids.contains(&p.phone)) {
            crate::pairs::unpair(&p.id)?;
        }
        let mut mon = instance::Monitor::default();
        for id in ids {
            let Some(inst) = instance::find(&id) else {
                // a member folder that is no device (half made), or a phone that runs on from one that went
                if instance::orphan(&id, false).is_some() {
                    discard(&id, log)?;
                    log(&format!("deleted {id} (no device: its folder was half made)"));
                }
                continue;
            };
            let mut ok = false;
            for _ in 0..60 {
                let s = mon.poll(std::slice::from_ref(&inst));
                if s.first().is_none_or(|s| s.phase == instance::Phase::Off && s.launchd_pid.is_none()) {
                    ok = true;
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            anyhow::ensure!(ok, "{id} did not stop");
            // as `x86sim device delete`: also the prefix's overlay work folder, which holds a root-owned dir
            let d = crate::devdelete::delete(&inst, false, false)?;
            log(&format!("deleted {id}"));
            for l in &d.left {
                log(&format!("{id}: left behind: {l}"));
            }
        }
        // removed while holding the lock (lock_pool: a waiter on the old file opens the path again)
        let lock = lock_pool(pool)?;
        let _ = std::fs::remove_file(dir().join(format!("{pool}.json")));
        let _ = std::fs::remove_file(dir().join(format!("{pool}.lock")));
        drop(lock);
        for e in std::fs::read_dir(dir()).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(&format!("{pool}.device-a64-")) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    } else {
        with_state(pool, |st| {
            for m in st.members.values_mut().filter(|m| m.state != "broken") {
                m.state = "free".into();
                m.lease = None;
                m.worker = None;
                m.worker_start = None;
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dead_and_reused_holders() {
        let me = std::process::id();
        let l = Lease { holder_pid: Some(me), holder_start: ProcId::of(me).map(|p| p.start), ..Default::default() };
        assert!(holder_alive(&l));
        let reused = Lease { holder_pid: Some(me), holder_start: ProcId::of(me).map(|p| p.start + 1), ..Default::default() };
        assert!(!holder_alive(&reused));
        let gone = Lease { holder_pid: Some(0x3fff_fff0), holder_start: Some(1), ..Default::default() };
        assert!(!holder_alive(&gone));
        assert!(holder_alive(&Lease::default()));
    }

    #[test]
    fn workers_by_pid_and_start_time() {
        let me = std::process::id();
        let m = |pid: Option<u32>, start: Option<u64>| Member { worker: pid, worker_start: start, ..Default::default() };
        assert!(worker_running(&m(Some(me), ProcId::of(me).map(|p| p.start))));
        // the pid reused by another process (here: this test, under another start time) is not our worker
        assert!(!worker_running(&m(Some(me), ProcId::of(me).map(|p| p.start + 1))));
        assert!(!worker_running(&m(Some(0x3fff_fff0), Some(1))));
        assert!(!worker_running(&m(None, None)));
    }

    #[test]
    fn a_member_or_its_watch_is_in_use_while_taken_or_resetting() {
        // a pool of this test's own in var/pool (busy reads every pool there)
        let pool = format!("u{}", std::process::id() % 100000);
        let (id, watch, other) = (format!("device-a64-{pool}-1"), format!("device-a64-{pool}-1-watch"), format!("device-a64-{pool}-2"));
        let path = dir().join(format!("{pool}.json"));
        std::fs::create_dir_all(dir()).unwrap();
        let save = |state: &str| {
            let m = |id: &str, state: &str, watch: Option<String>| (id.to_string(), Member { id: id.into(), state: state.into(), watch, ..Default::default() });
            let st = State { pool: pool.clone(), members: [m(&id, state, Some(watch.clone())), m(&other, "free", None)].into(), ..Default::default() };
            std::fs::write(&path, serde_json::to_vec(&st).unwrap()).unwrap();
        };
        for (state, used) in [("leased", true), ("resetting", true), ("free", false), ("broken", false)] {
            save(state);
            assert_eq!(in_use(&var_dir(&id)), used, "{state}");
            assert_eq!(in_use(&var_dir(&watch)), used, "{state}: its watch");
            assert!(!in_use(&var_dir(&other)));
            assert_eq!(busy().iter().any(|m| m.id == id), used);
        }
        std::fs::remove_file(&path).unwrap();
        assert!(!in_use(&var_dir(&id)));
    }

    #[test]
    fn a_removed_lock_file_is_not_held_twice() {
        // a pool name of this test's own; its lock and state live in var/pool
        let pool = format!("t{}", std::process::id() % 100000);
        let a = lock_pool(&pool).unwrap();
        let p = dir().join(format!("{pool}.lock"));
        let (tx, rx) = std::sync::mpsc::channel();
        let pool2 = pool.clone();
        let waiter = std::thread::spawn(move || {
            let l = lock_pool(&pool2).unwrap();
            use std::os::unix::fs::MetadataExt;
            tx.send(l.metadata().unwrap().ino()).unwrap();
            l
        });
        std::thread::sleep(Duration::from_millis(200));
        // removed while held (down --delete); a third process opens the new file
        std::fs::remove_file(&p).unwrap();
        drop(a);
        let ino = rx.recv().unwrap();
        use std::os::unix::fs::MetadataExt;
        assert_eq!(ino, std::fs::metadata(&p).unwrap().ino(), "the waiter holds the file at the path, not the removed one");
        drop(waiter.join().unwrap());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn an_incomplete_template_is_not_an_empty_app_list() {
        let t = std::env::temp_dir().join(format!("x86sim-pool-inventory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(t.join("data")).unwrap();
        assert!(template_apps(&t).unwrap().is_empty());
        let root = t.join("data/Containers/Bundle/Application");
        let good = root.join("A/Keep.app");
        let bad = root.join("B/AlsoKeep.app");
        std::fs::create_dir_all(&good).unwrap();
        let mut plist = plist::Dictionary::new();
        plist.insert("CFBundleIdentifier".into(), "org.example.keep".into());
        plist::to_file_binary(good.join("Info.plist"), &plist).unwrap();
        assert_eq!(template_apps(&t).unwrap(), ["org.example.keep"]);
        std::fs::create_dir_all(&bad).unwrap();
        assert!(template_apps(&t).is_err());
        std::fs::write(bad.join("Info.plist"), "bad plist").unwrap();
        assert!(template_apps(&t).unwrap_err().to_string().contains("AlsoKeep.app/Info.plist"));
        assert_eq!(installed_apps(&t), ["org.example.keep"]);
        plist::to_file_xml(bad.join("Info.plist"), &plist).unwrap();
        assert_eq!(template_apps(&t).unwrap(), ["org.example.keep"]);
        std::fs::remove_dir_all(t).unwrap();
    }

    /// #234: a take that waits on a pool with no devices fails at once (nothing could ever serve it), and leaves no
    /// waiter in the queue
    #[test]
    fn a_take_on_an_empty_pool_does_not_wait() {
        let pool = format!("e{}", std::process::id() % 100000);
        let t0 = Instant::now();
        let e = take(&pool, &TakeOpts { holder: "test".into(), wait_s: 600, ..Default::default() }).unwrap_err().to_string();
        assert!(t0.elapsed() < Duration::from_secs(30), "waited {:?}", t0.elapsed());
        assert!(e.contains("has no devices") && e.contains(&format!("x86sim pool up N --pool {pool}")), "{e}");
        let line = dir().join(&pool).display().to_string();
        assert!(!queue::with(|q| q.waiters.values().any(|w| w.pool == line)).unwrap());
        let _ = std::fs::remove_file(dir().join(format!("{pool}.json")));
        let _ = std::fs::remove_file(dir().join(format!("{pool}.lock")));
    }

    /// a take that waited out its time on a pool whose one member is in use: says it waited, who holds it, and, the
    /// host having room, how to get a device (unity3 dogfood: "1 leased" alone sent the agent hunting)
    #[test]
    fn a_take_that_waited_says_who_holds_and_what_would_help() {
        let m = MemberStatus { phone: "pool-1".into(), id: "device-a64-pool-1".into(), state: "leased".into(), ready: true, hung: false, frozen: false, phase: "running".into(), memory_mb: 0.0, holder: Some("mcp:42".into()), holder_pid: Some(42), expires_in_ms: None, parked: false, reset: None, note: String::new(), watch: None };
        let mut s = PoolStatus { pool: "pool".into(), members: vec![m], room_for: 1, ..Default::default() };
        let e = none_free("pool", &s, 600, 600, false);
        assert!(e.starts_with("no free device in pool pool (1 members: 1 leased, 0 resetting, 0 not booted) after waiting 600 s"), "{e}");
        assert!(e.contains("held: pool-1 by mcp:42 (in use)") && e.contains("x86sim pool up 2 --pool pool") && e.contains("sim_start"), "{e}");
        s.room_for = 0;
        let e = none_free("pool", &s, 0, 0, false);
        assert!(!e.contains("after waiting") && !e.contains("pool up"), "{e}");
    }

    /// #293: a copy is made beside the device folders under a name nothing lists, boots or picks, and one left by a
    /// process that is gone is known by its pid
    #[test]
    fn side_folders() {
        let d = side_dir("pool-1", "clone");
        let f = d.file_name().unwrap().to_string_lossy().into_owned();
        assert!(f.starts_with(".device-a64-pool-1.clone-") && !f.starts_with("device-a64"), "{f}");
        assert_eq!(side_pid(&f, "pool-1"), Some(std::process::id()));
        assert_eq!(side_pid(&f, "pool-10"), None);
        assert_eq!(side_pid(".device-a64-pool-1.old-42-7", "pool-1"), Some(42));
        assert_eq!(side_pid("device-a64-pool-1", "pool-1"), None);
        assert_eq!(side_pid(".device-a64-pool-1.other-42", "pool-1"), None);
    }

    /// the new copy and the old phone change places at once (no moment without the folder), and a new one never lands
    /// on a folder that is there
    #[test]
    fn swapped_in_whole() {
        let t = std::env::temp_dir().join(format!("x86sim-pool-swap-{}", std::process::id()));
        let (a, b) = (t.join("new"), t.join("device"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("name"), "pool-1\n").unwrap();
        std::fs::write(b.join("name"), "old\n").unwrap();
        match rename2(&a, &b, libc::RENAME_EXCHANGE) {
            Ok(()) => {
                assert_eq!(std::fs::read_to_string(b.join("name")).unwrap(), "pool-1\n");
                assert_eq!(std::fs::read_to_string(a.join("name")).unwrap(), "old\n");
            }
            Err(e) => assert!(no_flags(&e), "{e}"),
        }
        match rename2(&a, &b, libc::RENAME_NOREPLACE) {
            Ok(()) => panic!("moved onto a folder that is there"),
            Err(e) => assert!(no_flags(&e) || e.kind() == std::io::ErrorKind::AlreadyExists, "{e}"),
        }
        std::fs::remove_dir_all(&t).unwrap();
    }

    /// #293: a phone whose SpringBoard does not answer right now is not handed out, nor one whose input is down
    #[test]
    fn only_answering_phones_are_ready() {
        let s = |responsive: Option<bool>, input: Option<&str>| instance::Summary { state: "running".into(), home: true, responsive, input: input.map(String::from), ..Default::default() };
        assert!(ready(Some(&s(Some(true), Some("ready")))));
        assert!(ready(Some(&s(None, None))));
        assert!(ready(Some(&s(Some(true), Some("none: X86SIM_HID=0")))));
        assert!(!ready(Some(&s(Some(false), Some("ready")))));
        assert!(!ready(Some(&s(Some(true), Some("down: nothing listens on the input socket")))));
        assert!(!ready(Some(&instance::Summary { hung: true, ..s(Some(true), Some("ready")) })));
        assert!(!ready(None));
        // frozen while free: not probed (instance::summaries), still one to hand out (a take thaws it)
        assert!(ready(Some(&instance::Summary { paused: true, ..s(None, None) })));
    }

    /// a re-sync in place leaves the lock its caller holds and what make_own empties (run state) to them, and writes
    /// sim.env last (identity)
    #[test]
    fn a_resync_keeps_the_lock_and_run_state_to_its_steps() {
        for k in crate::devlife::RUN_DIRS.iter().chain(&[".lifecycle.lock", "sim.env"]) {
            assert!(RESYNC_KEEP.contains(k), "{k}");
        }
    }

    /// a pool saved before freezing existed freezes its free members; one turned off stays off
    #[test]
    fn freezing_idle_members_is_a_pool_setting_on_by_default() {
        let old: State = serde_json::from_str(r#"{"pool":"p","model":"iPhone 17 Pro","cost_mb":0,"members":{}}"#).unwrap();
        assert!(old.freeze_idle);
        assert!(State::default().freeze_idle);
        let off: State = serde_json::from_str(r#"{"pool":"p","model":"","cost_mb":0,"freeze_idle":false,"members":{}}"#).unwrap();
        assert!(!off.freeze_idle);
        assert!(!serde_json::from_str::<State>(&serde_json::to_string(&off).unwrap()).unwrap().freeze_idle);
        // only a free member is frozen: a leased or resetting one (or none of the pool's) is left as it is
        let mut st = State { members: BTreeMap::from([("device-a64-x86sim-freeze-fixture".to_string(), Member { id: "device-a64-x86sim-freeze-fixture".into(), state: "leased".into(), ..Default::default() })]), ..Default::default() };
        freeze_idle(&st, "device-a64-x86sim-freeze-fixture");
        freeze_idle(&st, "device-a64-not-a-member");
        st.members.values_mut().for_each(|m| m.state = "free".into());
        // free, but no such device: nothing to freeze, no error
        freeze_idle(&st, "device-a64-x86sim-freeze-fixture");
    }

    /// a reset worker's late completion frees only the member it still resets (not a new lease, not another worker's
    /// reset); one that left no device marks it broken
    #[test]
    fn stale_reset_completion_never_frees_a_later_lease_or_a_new_worker() {
        let mut m = Member { id: "device-a64-gone-fixture".into(), state: "leased".into(), ..Default::default() };
        finish_reset(&mut m, 42, None);
        assert_eq!(m.state, "leased");
        m.state = "resetting".into();
        m.worker = Some(43);
        m.worker_start = Some(100);
        finish_reset(&mut m, 42, Some("reset apps failed: x".into()));
        assert_eq!(m.state, "resetting");
        assert_eq!(m.note, "");
        finish_reset(&mut m, 43, Some("reset apps failed: x".into()));
        assert_eq!(m.state, "broken");
        assert!(m.note.starts_with("; reset apps failed: x; its reset ended with no device left"), "{}", m.note);
        assert_eq!(m.worker, None);
        assert_eq!(m.worker_start, None);
    }

    /// a member whose re-clone failed, or whose folder is gone or half made, is no device: pool prune's
    #[test]
    fn lost_members() {
        let m = |id: &str, state: &str| Member { id: id.into(), state: state.into(), ..Default::default() };
        let id = format!("device-a64-t293l-{}", std::process::id());
        assert!(lost(&m(&id, "free")));
        let dir = var_dir(&id);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        assert!(lost(&m(&id, "free")));
        std::fs::write(dir.join("sim.env"), "").unwrap();
        assert!(!lost(&m(&id, "free")));
        assert!(lost(&m(&id, "broken")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// #763: a free member whose phone or paired watch ended on its own (off, with its boot's record) is restarted once:
    /// not a taken one, not one that is up (an old record), not one off with no record (stopped, or a waiter's room).
    /// Its records are cleared only once the restart is on its way: one that failed to start is tried again.
    #[test]
    fn members_that_ended_are_restarted_once() {
        use std::cell::RefCell;
        use std::collections::BTreeSet;
        let m = |id: &str, state: &str, watch: Option<&str>| (id.to_string(), Member { id: id.into(), state: state.into(), watch: watch.map(String::from), ..Default::default() });
        let mut st = State {
            members: BTreeMap::from([
                m("p1", "free", None),
                m("p2", "free", Some("w2")),
                m("p3", "leased", None),
                m("p4", "free", None),
                m("p5", "free", None),
                m("p6", "free", None),
            ]),
            ..Default::default()
        };
        // up: p2 (its watch is off), p5 (an old record); everything else is off
        let off = |d: &str| !["p2", "p5"].contains(&d);
        let records = RefCell::new(BTreeSet::from(["p1", "w2", "p3", "p5", "p6"]));
        let ended = |d: &str| records.borrow().contains(d).then(|| format!("{d} ended"));
        let clear = |d: &str| {
            records.borrow_mut().remove(d);
        };
        let restarted = RefCell::new(vec![]);
        let mut restart = |st: &mut State, id: &str, why: &str| -> Result<()> {
            if id == "p6" {
                anyhow::bail!("no log file");
            }
            restarted.borrow_mut().push(format!("{id}: {why}"));
            st.members.get_mut(id).unwrap().state = "resetting".into();
            Ok(())
        };
        recycle_ended_with(&mut st, &off, &ended, &clear, &mut restart);
        assert_eq!(*restarted.borrow(), ["p1: ended on its own (p1 ended)", "p2: ended on its own (w2 ended)"]);
        assert_eq!(st.members["p6"].note, "ended on its own (p6 ended); restart failed to start: no log file");
        assert_eq!(*records.borrow(), BTreeSet::from(["p3", "p5", "p6"]));
        // the restarted ones are not restarted again; the one that failed is, once it can be
        st.members.values_mut().filter(|m| m.state == "resetting").for_each(|m| m.state = "free".into());
        let mut ok = |st: &mut State, id: &str, _: &str| -> Result<()> {
            restarted.borrow_mut().push(id.to_string());
            st.members.get_mut(id).unwrap().state = "resetting".into();
            Ok(())
        };
        recycle_ended_with(&mut st, &off, &ended, &clear, &mut ok);
        assert_eq!(restarted.borrow().last().map(String::as_str), Some("p6"));
        assert_eq!(restarted.borrow().len(), 3);
        assert_eq!(*records.borrow(), BTreeSet::from(["p3", "p5"]));
    }

    #[test]
    fn names() {
        assert!(check_name("pool").is_ok());
        assert!(check_name("wt-pool").is_ok());
        assert!(check_name("../x").is_err());
        assert!(check_name("").is_err());
    }

    /// #317: sweep_temp_leaks removes com.apple.testmanagerd attachments and stale install staging without touching
    /// other daemon containers or unrelated tmp dirs
    #[test]
    fn sweep_temp_leaks_cleans_testmanagerd_and_install_staging() {
        let t = std::env::temp_dir().join(format!("x86sim-pool-leak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let tm = t.join("data/Containers/Data/InternalDaemon/UUID-TM");
        let other = t.join("data/Containers/Data/InternalDaemon/UUID-OTHER");
        std::fs::create_dir_all(tm.join("tmp/Attachments")).unwrap();
        std::fs::create_dir_all(other.join("tmp/Attachments")).unwrap();
        let meta = |d: &Path, id: &str| {
            let mut m = plist::Dictionary::new();
            m.insert("MCMMetadataIdentifier".into(), id.into());
            plist::Value::Dictionary(m).to_file_binary(d.join(".com.apple.mobile_container_manager.metadata.plist")).unwrap();
        };
        meta(&tm, "com.apple.testmanagerd");
        // a container whose identifier only contains the name is not testmanagerd's
        meta(&other, "com.apple.testmanagerd.other");
        std::fs::write(tm.join("tmp/Attachments/shot-1"), b"png").unwrap();
        std::fs::write(other.join("tmp/Attachments/keep-1"), b"keep").unwrap();
        // a link in a container (to a dir outside the device) is removed as a link, never followed
        let outside = t.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, tm.join("tmp/Attachments/link")).unwrap();
        // testmanagerd's container whose tmp is a link: not swept
        let linked = t.join("data/Containers/Data/InternalDaemon/UUID-LINKED");
        std::fs::create_dir_all(outside.join("Attachments")).unwrap();
        std::fs::write(outside.join("Attachments/keep-2"), b"keep").unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        meta(&linked, "com.apple.testmanagerd");
        std::os::unix::fs::symlink(&outside, linked.join("tmp")).unwrap();
        std::fs::create_dir_all(t.join("data/tmp/x86sim-install/Foo.app")).unwrap();
        std::fs::write(t.join("data/tmp/x86sim-install/Foo.app/bin"), b"app").unwrap();
        std::fs::create_dir_all(t.join("data/tmp/NSIRD_installd_abc123")).unwrap();
        std::fs::create_dir_all(t.join("data/tmp/com.apple.backboardd")).unwrap();

        let n = sweep_temp_leaks(&t, &|_| {});
        assert_eq!(n, 4);
        assert!(tm.join("tmp/Attachments").is_dir());
        assert!(!tm.join("tmp/Attachments/shot-1").exists());
        assert!(std::fs::symlink_metadata(tm.join("tmp/Attachments/link")).is_err());
        assert!(outside.join("keep").exists() && outside.join("Attachments/keep-2").exists());
        assert!(other.join("tmp/Attachments/keep-1").exists());
        assert!(!t.join("data/tmp/x86sim-install/Foo.app").exists());
        assert!(!t.join("data/tmp/NSIRD_installd_abc123").exists());
        assert!(t.join("data/tmp/com.apple.backboardd").is_dir());
        let _ = std::fs::remove_dir_all(&t);
    }
}
