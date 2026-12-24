//! AOT cache 1: the AOT cache manages itself. Nothing here needs a user command; it runs from the normal flows:
//!
//! - app install (`x86sim install`): nothing, apps run live (docs/ARCHITECTURE.md). With `X86SIM_APP_AOT=1`: a job in
//!   the cache dir's queue (aot/queue/, `enqueue`), and the install returns at once (#294: each one waited for the
//!   transaction below, which rewrote the whole image under the cache dir's
//!   lock, so installs on every phone of the runtime ran one at a time, minutes each). One drainer per cache dir
//!   (`x86sim aot app drain`, niced, started by the install) waits until no job came for a few seconds, then runs the
//!   jobs it found as one transaction per phone: an app and its test runner go in together; the same app queued on
//!   several phones at once is translated for the phone with the newest remaining install (the others run it live); an
//!   app uninstalled before its turn is skipped. `X86SIM_APP_AOT=sync` runs the transaction in the install as before.
//! - app uninstall and erase queue nothing. Each transaction writes a whole new image (the placement table is part of
//!   the image's key: about 2.2 GB of image, 1.3 GB of its relocated copy and 0.6 GB of index, docs/ARCHITECTURE.md),
//!   and an uninstalled app's rows need no transaction of their own: a placed file that no phone has any more is never
//!   mapped, so the image stays right for every process, and the next install's
//!   transaction drops those rows with its own (`place_apps` prunes stale rows first). `x86sim aot app prune` drops
//!   them at once. Each transaction
//!   (`x86sim aot app install|prune`) runs under the cache dir's lock. crate::placement edits a *staged* copy of the placement table (stale app rows pruned, the new app
//!   in the first free gap, least recently used apps evicted when the window is full; system rows never move), the
//!   app's chunks are built against it, the image for the staged table is assembled, and only then is the table
//!   committed (a rename). Until that moment every phone keeps the last good table and the image named for it; if
//!   the build fails nothing is committed. A chunk that fails twice is left out of an image that is otherwise
//!   complete (aot::build_locked), so a failed app chunk never takes the system tier's image with it.
//! - `x86sim aot update` / `build` without `X86SIM_APP_AOT`: drops the rows of apps that earlier installs left
//!   (`without_apps`).
//! - every finished `x86sim aot update` / `build`, and each boot (`x86sim aot maintain`, from the boot once the
//!   phone is idle): `collect` below, and at boot first a heal: if the image the current table names is missing it
//!   is assembled from the chunks that are up to date (seconds), instead of every process translating live.
//!
//! `collect` bounds what the cache dir keeps:
//! - images (and their .map / .idx / .prelude) of keys no table names any more;
//! - manifest records and chunk files of apps no longer placed, chunk files no record references (rebuilt, evicted
//!   or dropped chunks: 16 GB of 18 GB in aot/chunks on 2026-11-14), aot/evicted, leftover staging / work dirs;
//! - per-process caches of old keys: every placement change (each app install) is a new key, and the old key's
//!   `<key>.<exe>.bin` (translated code, up to 100+ MB each, never loaded again) and `.live` files stayed forever
//!   (20 GB of .bin, 1.5 GB of .live). Their block descriptors are training (hot.rs reads every key's files), so they
//!   are folded into one descriptor-only archive per program (`<uuid>-archive.<exe>.bin` / `.live`, read by hot.rs
//!   like any training file, never loaded by libarm64jit) and then deleted: the hot set stays the same, minus blocks
//!   at addresses no placed system file has any more (old app slots, which a new app may now occupy);
//! - files of other dyld caches (a replaced runtime), stale temp files, and (thorough mode) whole cache dirs of
//!   runtimes that are gone, unused by any phone and untouched for 30 days.
use crate::aot::{self, BuildOpts, Config, Lock, Paths, Progress, STUB_BASE};
use crate::discover;
use crate::key;
use crate::placement::{Job, LO as WINDOW_LO};
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// files of a superseded key younger than this stay (processes started under it may still be writing them)
const GRACE: Duration = Duration::from_secs(15 * 60);
const TMP_AGE: Duration = Duration::from_secs(3600);
const STALE_DIR_AGE: Duration = Duration::from_secs(30 * 86400);
const PC_MASK: u64 = (1 << 56) - 1;
pub const ARCHIVE: &str = "archive";

fn progress_printer() -> impl FnMut(&Progress) {
    let mut last = std::time::Instant::now() - Duration::from_secs(10);
    let mut last_state = String::new();
    move |pr: &Progress| {
        if last.elapsed().as_secs() >= 5 || pr.state != last_state {
            last = std::time::Instant::now();
            last_state = pr.state.clone();
            println!("[{}] {} {}/{} chunks ({} skipped)", pr.state, pr.message, pr.chunks_done, pr.chunks_total, pr.chunks_skipped);
        }
    }
}

fn image_for(cfg: &Config, placement: &Path) -> Result<String> {
    let uuid = crate::dyldcache::Cache::open(&cfg.runtime_root).context("opening the dyld cache")?.uuid_hex();
    Ok(key::image_name(&uuid, key::build_id(placement)))
}

/// Install: place `apps` (an installed .app dir each, or a single Mach-O) and build their chunks, committed together.
pub fn app_install(p: &Paths, cfg: &Config, apps: &[PathBuf], workers: usize) -> Result<String> {
    // the app's chunks only (its container UUID); library feedback stays with the boot-time / explicit update
    let only: Vec<String> = apps
        .iter()
        .map(|a| {
            let rp = std::fs::canonicalize(a).unwrap_or_else(|_| a.clone());
            if rp.to_string_lossy().contains("/Containers/") && rp.is_dir() {
                rp.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            } else {
                rp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    transact(p, cfg, Job::Install(apps), only, workers)
}

/// `x86sim aot app prune`: drop the rows of apps that exist on no phone now, in a transaction of its own (`data`: an
/// uninstalling phone's data dir). Uninstalls do not run it: the next install's transaction drops them too.
pub fn app_prune(p: &Paths, cfg: &Config, data: Option<&Path>, workers: usize) -> Result<String> {
    transact(p, cfg, Job::Prune(data), vec![], workers)
}

/// A copy of the placement table to edit: (its dir, the copy)
fn stage_table(p: &Paths) -> Result<(PathBuf, PathBuf)> {
    p.ensure_table()?;
    let stage = p.aot.join("stage");
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage)?;
    let staged = stage.join("placement.txt");
    if p.placement().exists() {
        std::fs::copy(p.placement(), &staged)?;
    }
    Ok((stage, staged))
}

/// From here on every process that starts finds the staged table and the image named for it.
fn commit(p: &Paths, staged: &Paths, image: &str) -> Result<()> {
    std::fs::rename(staged.placement(), p.placement()).context("committing the placement table")?;
    aot::drop_other_images(p, image);
    let _ = std::fs::remove_dir_all(p.aot.join("stage"));
    Ok(())
}

/// For an update while installs leave the image alone (X86SIM_APP_AOT unset): `build` on a table without the rows that
/// earlier installs left, which becomes the current one with its image. None: there are none.
pub fn without_apps(p: &Paths, cfg: &Config, build: impl FnOnce(&Paths) -> Result<Progress>) -> Result<Option<Progress>> {
    if crate::apps::app_aot_mode() != crate::apps::AppAot::Off || !discover::read_placement(&p.placement()).iter().any(|r| r.key.starts_with("Containers/")) {
        return Ok(None);
    }
    let (stage, _) = stage_table(p)?;
    let sp = Paths::staged(&p.jc, &stage);
    let r = crate::placement::place_apps(&stage, &p.jc, Job::Clear, &mut |l| eprintln!("{l}")).map_err(Into::into).and_then(|_| build(&sp));
    let name = image_for(cfg, &sp.placement())?;
    if matches!(&r, Ok(b) if b.state == "done") && p.jc.join(&name).exists() {
        commit(p, &sp, &name)?;
    } else {
        let _ = std::fs::remove_dir_all(&stage);
    }
    r.map(Some)
}

fn transact(p: &Paths, cfg: &Config, job: Job, only: Vec<String>, workers: usize) -> Result<String> {
    let _lock = Lock::acquire(&aot::jc_lock_path(p), "the AOT cache")?;
    let (stage, staged) = stage_table(p)?;
    let is_install = matches!(job, Job::Install(_));
    // its lines go to the install log (stdout's last line is the result)
    let placed = crate::placement::place_apps(&stage, &p.jc, job, &mut |l| eprintln!("{l}"));
    let same = std::fs::read(&staged).ok() == std::fs::read(p.placement()).ok();
    if matches!(placed, Ok(false)) || (placed.is_ok() && same) {
        let _ = std::fs::remove_dir_all(&stage);
        let _ = collect(p, cfg, false);
        return Ok("placement unchanged".into());
    }
    if let Err(e) = placed {
        let _ = std::fs::remove_dir_all(&stage);
        bail!("placing the apps failed ({e}); placement and image unchanged");
    }
    let sp = Paths::staged(&p.jc, &stage);
    // #318: if the slab guard dropped all requested app chunks under scope=hot, leave placement and image untouched
    let (name, first) = if is_install && !only.is_empty() {
        let planned = aot::plan(&sp, cfg)?;
        let kept = planned
            .chunks
            .iter()
            .any(|c| c.src.kind == discover::Kind::App && c.want > 0 && only.iter().any(|o| c.src.name.contains(o.as_str())));
        if !kept {
            let _ = std::fs::remove_dir_all(&stage);
            bail!("app tier does not fit beside the system hot set; placement and image unchanged: the app runs live");
        }
        (planned.image_name.clone(), Some(planned))
    } else {
        (image_for(cfg, &staged)?, None)
    };
    let opts = BuildOpts { workers, only: Some(only), ..Default::default() };
    let r = aot::build_with_plan(&sp, cfg, &opts, first, &mut progress_printer());
    let ok = matches!(&r, Ok(r) if r.state == "done") && p.jc.join(&name).exists();
    if !ok {
        let why = match r {
            Ok(r) => format!("{}: {}", r.state, r.message),
            Err(e) => format!("{e:#}"),
        };
        let _ = std::fs::remove_dir_all(&stage);
        bail!("no image for the new placement ({why}); placement and image unchanged: the app runs live");
    }
    // the apps whose rows changed (installed again, replaced, pruned): their old builds' files go now
    let old_rows: HashSet<String> = discover::read_placement(&p.placement()).into_iter().map(|x| format!("{:x} {}", x.addr, x.key)).collect();
    let new_rows: HashSet<String> = discover::read_placement(&staged).into_iter().map(|x| format!("{:x} {}", x.addr, x.key)).collect();
    let changed: HashSet<String> = old_rows.symmetric_difference(&new_rows).filter(|r| r.contains(" Containers/")).filter_map(|r| r.rsplit('/').next().map(String::from)).collect();
    commit(p, &sp, &name)?;
    let r = r.unwrap();
    match collect_with(p, cfg, false, &changed) {
        Ok(c) => eprintln!("x86sim-aot: {c}"),
        Err(e) => eprintln!("x86sim-aot: cache cleanup: {e:#}"),
    }
    Ok(r.message)
}

// ---- the app tier's queue (#294) ----

/// A drainer starts on the jobs once none came for this long (an app and its test runner are installed seconds apart;
/// a pool's reset uninstalls, then the next take installs) ...
const SETTLE: Duration = Duration::from_secs(15);
/// ... but waits no longer than this after its first look
const SETTLE_MAX: Duration = Duration::from_secs(90);

/// A queued app-tier job
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Queued {
    /// "install" (`path`: the installed .app). Jobs of another kind ("prune", queued by uninstalls before they stopped
    /// writing an image of their own) are dropped unrun.
    pub kind: String,
    /// the phone it happened on (its apps' chunks are built for it)
    pub device: PathBuf,
    pub path: PathBuf,
}

pub fn queue_dir(jc: &Path) -> PathBuf {
    jc.join("aot/queue")
}

fn queue_lock(jc: &Path) -> PathBuf {
    jc.join("aot/queue.lock")
}

/// The drainers' log (each appends; cut when it passed 1 MB)
pub fn queue_log(jc: &Path) -> PathBuf {
    jc.join("aot/queue.log")
}

/// Adds a job (a file of its own: writers never wait for each other or for the drainer)
pub fn enqueue(jc: &Path, job: &Queued) -> Result<()> {
    let d = queue_dir(jc);
    std::fs::create_dir_all(&d)?;
    let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let name = format!("{t:024}-{}.job", std::process::id());
    let tmp = d.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(job)?)?;
    std::fs::rename(&tmp, d.join(&name)).with_context(|| format!("queueing {}", d.join(&name).display()))?;
    Ok(())
}

/// The queued jobs, oldest first (an unreadable one is dropped)
pub fn pending(jc: &Path) -> Vec<(PathBuf, Queued)> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(queue_dir(jc)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "job")).collect();
    v.sort();
    v.into_iter()
        .filter_map(|f| match std::fs::read(&f).ok().and_then(|b| serde_json::from_slice::<Queued>(&b).ok()) {
            Some(j) => Some((f, j)),
            None => {
                let _ = std::fs::remove_file(&f);
                None
            }
        })
        .collect()
}

/// Starts a drainer for the cache dir in the background (its own session, nice 19, idle IO; it exits at once when
/// one runs already, which takes the new jobs too)
pub fn spawn_drainer(jc: &Path) -> Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let log_path = queue_log(jc);
    if let Some(d) = log_path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let cut = std::fs::metadata(&log_path).is_ok_and(|m| m.len() > 1 << 20);
    let log = std::fs::OpenOptions::new().create(true).append(!cut).write(true).truncate(cut).open(&log_path)?;
    let start = |niced: bool| -> std::io::Result<std::process::Child> {
        let mut c = if niced {
            let mut c = Command::new("nice");
            c.args(["-n", "19", "ionice", "-c", "3"]).arg(aot::bin());
            c
        } else {
            Command::new(aot::bin())
        };
        c.arg("aot").arg("--jc").arg(jc).args(["app", "drain"]).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log.try_clone()?);
        // SAFETY: setsid in the child before exec: the drainer outlives the install that started it
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        c.spawn()
    };
    let mut child = start(true).or_else(|_| start(false)).context("starting the AOT queue's drainer")?;
    // a long-lived caller (the hub, the MCP server) waits for it, so it leaves no zombie
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// `x86sim aot app drain`: runs the queued jobs until the queue is empty. One drainer per cache dir: another one
/// answers at once.
pub fn drain(p: &Paths, base: &Config, workers: usize) -> Result<String> {
    let mut out = vec![];
    loop {
        let Some(lock) = Lock::try_acquire(&queue_lock(&p.jc))? else {
            out.push("another drainer runs: it takes the queued jobs".to_string());
            break;
        };
        loop {
            settle(&p.jc);
            let jobs = pending(&p.jc);
            if jobs.is_empty() {
                break;
            }
            for l in run_jobs(p, base, &jobs, workers) {
                eprintln!("x86sim-aot: {l}");
                out.push(l);
            }
            for (f, _) in &jobs {
                let _ = std::fs::remove_file(f);
            }
        }
        drop(lock);
        // a job queued after the last look whose own drainer found the lock still held: taken here
        if pending(&p.jc).is_empty() {
            break;
        }
    }
    Ok(if out.is_empty() { "queue empty".into() } else { out.join("\n") })
}

/// Waits until no job was added for SETTLE (at most SETTLE_MAX)
fn settle(jc: &Path) {
    let t0 = std::time::Instant::now();
    while t0.elapsed() < SETTLE_MAX {
        let newest = std::fs::read_dir(queue_dir(jc)).into_iter().flatten().flatten().filter_map(|e| e.metadata().ok()?.modified().ok()).max();
        let Some(age) = newest.map(|t| SystemTime::now().duration_since(t).unwrap_or_default()) else { return };
        if age >= SETTLE {
            return;
        }
        std::thread::sleep((SETTLE - age).min(Duration::from_secs(2)).max(Duration::from_millis(200)));
    }
}

/// The config of a transaction for `device`: its apps' chunks are built for it, in its iOS version
fn config_for(base: &Config, device: &Path) -> Config {
    Config { device: Some(device.to_path_buf()), runtime_root: crate::sim::device_runtime(device), ..base.clone() }
}

fn short(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// What a drainer does with the jobs it found: per phone, the apps to place in one transaction (each also drops the
/// rows of apps no phone has any more); a line per job left out
#[derive(Debug, Default, PartialEq)]
struct Batch {
    installs: BTreeMap<PathBuf, Vec<PathBuf>>,
    notes: Vec<String>,
}

fn batch(jobs: &[Queued]) -> Batch {
    let mut b = Batch::default();
    // Pick the newest copy still installed on any phone. A queued install can disappear
    // during the settle window, and must not displace another phone's copy.
    let mut newest = BTreeMap::new();
    let mut picked = Vec::new();
    for j in jobs.iter().rev() {
        if j.kind != "install" {
            continue;
        }
        let Some(name) = j.path.file_name() else { continue };
        if !j.path.exists() {
            b.notes.push(format!("{}: {}: uninstalled meanwhile, skipped", short(&j.device), short(&j.path)));
            continue;
        }
        if !j.device.is_dir() {
            b.notes.push(format!("{}: the device is gone, {} skipped", short(&j.device), short(&j.path)));
            continue;
        }
        let chosen = newest.entry(name).or_insert_with(|| {
            picked.push(j);
            j
        });
        if chosen.device != j.device {
            b.notes.push(format!("{}: {}: translated for {} instead (installed there later); runs live here", short(&j.device), short(&j.path), short(&chosen.device)));
        }
    }
    // Place the selected apps in their original queue order.
    for j in picked.into_iter().rev() {
        b.installs.entry(j.device.clone()).or_default().push(j.path.clone());
    }
    b
}

/// The jobs as transactions (see the module doc); a line per decision
fn run_jobs(p: &Paths, base: &Config, jobs: &[(PathBuf, Queued)], workers: usize) -> Vec<String> {
    let jobs: Vec<Queued> = jobs.iter().map(|x| x.1.clone()).collect();
    let b = batch(&jobs);
    let mut out = b.notes;
    for (dev, apps) in &b.installs {
        let names = apps.iter().map(|a| short(a)).collect::<Vec<_>>().join(", ");
        match app_install(p, &config_for(base, dev), apps, workers) {
            Ok(m) => out.push(format!("{}: install {names}: {m}", short(dev))),
            Err(e) => out.push(format!("{}: install {names}: {e:#}", short(dev))),
        }
    }
    out
}

/// Maintenance can only build an app placed on this phone. A shared image
/// can list many other phones' apps, especially after a pool reset. Avoid
/// planning the whole runtime just to discover an empty list of local apps.
fn has_local_app(placement: &Path, device: Option<&Path>) -> bool {
    let Some(device) = device else { return false };
    let data = device.join("data");
    discover::read_placement(placement).iter().any(|pl| pl.key.starts_with("Containers/") && data.join(&pl.key).is_file())
}

/// Boot-time upkeep (the boot, once the phone is idle): skipped while another build / install holds the cache.
pub fn maintain(p: &Paths, cfg: &Config) -> Result<String> {
    // jobs a drainer left (it was killed, the machine went down): a new one takes them
    if !pending(&p.jc).is_empty() {
        let _ = spawn_drainer(&p.jc);
    }
    let Some(_lock) = Lock::try_acquire(&aot::jc_lock_path(p))? else {
        return Ok("busy: another build or install holds the cache".into());
    };
    let mut out = vec![];
    if p.placement().exists() {
        let name = image_for(cfg, &p.placement())?;
        if !p.jc.join(&name).exists() {
            eprintln!("x86sim-aot: no image {name} for the current placement: assembling it from the chunks that are up to date");
            let opts = BuildOpts { workers: 1, assemble_only: true, ..Default::default() };
            match aot::build_locked(p, cfg, &opts, &mut progress_printer()) {
                Ok(r) => out.push(format!("heal: {}: {}", r.state, r.message)),
                Err(e) => out.push(format!("heal failed: {e:#}")),
            }
        }
    }
    // an image that leaves each process under FULL_LIVE_ROOM_MB for its own code (an update before 2026-11-28 placed
    // slots up to the slab end; busy apps then live on the overflow region): the chunks past the limit come out and the
    // image is reassembled (seconds, no full build). Nothing to do once it fits, so this runs at most once per image.
    if p.placement().exists() {
        let img = p.jc.join(image_for(cfg, &p.placement())?);
        if let Some(mb) = aot::image_code_bytes(&img).map(|b| b >> 20).filter(|&mb| aot::process_room_mb(mb) < aot::FULL_LIVE_ROOM_MB) {
            let gone = aot::evict_past_room(p)?;
            if gone.is_empty() {
                out.push(format!("room: image {mb} MB leaves {} MB per process, no chunk lies past the limit (x86sim aot build --full trims it)", aot::process_room_mb(mb)));
            } else {
                let opts = BuildOpts { workers: 1, assemble_only: true, ..Default::default() };
                let r = aot::build_locked(p, cfg, &opts, &mut progress_printer());
                let now = aot::image_code_bytes(&img).map(|b| b >> 20).unwrap_or(0);
                out.push(match r {
                    Ok(r) => format!(
                        "room: image {mb} MB left {} MB per process: {} chunk(s) placed past the {} MB limit left out ({}); reassembled: {}: image {now} MB, {} MB per process",
                        aot::process_room_mb(mb),
                        gone.len(),
                        aot::SLAB_MB - aot::FULL_LIVE_ROOM_MB,
                        gone.iter().map(|n| n.rsplit('/').next().unwrap_or(n)).collect::<Vec<_>>().join(", "),
                        r.state,
                        aot::process_room_mb(now)
                    ),
                    Err(e) => format!("room: reassembling without {} chunk(s) failed: {e:#}", gone.len()),
                });
            }
        }
    }
    // this phone's app chunks that a failed install left out (or an app placed without an image): built now, into
    // the image of the current placement (its key does not change)
    if crate::apps::app_aot_mode() != crate::apps::AppAot::Off && has_local_app(&p.placement(), cfg.device.as_deref()) {
        let plan = aot::plan(p, cfg)?;
        let st = plan.status(p);
        let apps: Vec<String> = st.chunks.iter().filter(|c| c.kind == crate::discover::Kind::App && !matches!(c.state.as_str(), "up-to-date" | "failed")).map(|c| c.name.clone()).collect();
        if !apps.is_empty() {
            let opts = BuildOpts { workers: 1, only: Some(apps.clone()), ..Default::default() };
            match aot::build_with_plan(p, cfg, &opts, Some(plan), &mut progress_printer()) {
                Ok(r) => out.push(format!("app chunks ({}): {}: {}", apps.len(), r.state, r.message)),
                Err(e) => out.push(format!("app chunks: {e:#}")),
            }
        }
    }
    let g = collect(p, cfg, true)?;
    out.push(g.to_string());
    Ok(out.join("\n"))
}

#[derive(Default, Debug)]
pub struct Collected {
    pub freed: u64,
    pub files: usize,
    pub folded: usize,
    pub records: usize,
    pub dirs: Vec<String>,
    pub kept: u64,
}

impl std::fmt::Display for Collected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cache cleanup: freed {:.1} GB ({} files, {} folded into training archives, {} manifest records){}; cache dir now {:.1} GB",
            self.freed as f64 / 1e9,
            self.files,
            self.folded,
            self.records,
            if self.dirs.is_empty() { String::new() } else { format!(", removed {}", self.dirs.join(", ")) },
            self.kept as f64 / 1e9
        )
    }
}

fn disk(m: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    m.blocks() * 512
}

fn older(m: &std::fs::Metadata, age: Duration) -> bool {
    m.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|d| d > age)
}

fn rm(path: &Path, c: &mut Collected) -> bool {
    let Ok(m) = std::fs::symlink_metadata(path) else { return false };
    let r = if m.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
    if r.is_ok() {
        c.files += 1;
    }
    r.is_ok()
}

/// `dir`'s files named `*.tmp.*` older than TMP_AGE: what a writer that died between create and rename left (a
/// running writer's file is younger)
fn rm_stale_tmp(dir: &Path, c: &mut Collected) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().contains(".tmp.") && e.metadata().is_ok_and(|m| m.is_file() && older(&m, TMP_AGE)) {
            rm(&e.path(), c);
        }
    }
}

fn dir_size(p: &Path) -> u64 {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                n += if m.is_dir() { dir_size(&e.path()) } else { disk(&m) };
            }
        }
    }
    n
}

/// `<32 hex uuid>-<key>.<rest>` -> (uuid, key, rest)
fn split_name(n: &str) -> Option<(&str, &str, &str)> {
    if n.len() < 35 || n.as_bytes()[32] != b'-' || !n[..32].bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let rest = &n[33..];
    let dot = rest.find('.')?;
    Some((&n[..32], &rest[..dot], &rest[dot + 1..]))
}

/// The cache dir's cleanup (see the module doc). The caller holds the cache dir's lock. `thorough`: also fold old
/// keys' training into the archives and remove other runtimes' stale cache dirs (boot upkeep, finished updates).
pub fn collect(p: &Paths, cfg: &Config, thorough: bool) -> Result<Collected> {
    collect_with(p, cfg, thorough, &HashSet::new())
}

/// `now`: programs (executable names) whose old-key per-process files go right away, without the grace period: an
/// app that was just installed again (its previous build's .bin / .live describe code at its old slot)
pub fn collect_with(p: &Paths, cfg: &Config, thorough: bool, now: &HashSet<String>) -> Result<Collected> {
    let mut c = Collected::default();
    let size0 = dir_size(&p.jc);
    let table = p.jc.join("placement.txt");
    let uuid = crate::dyldcache::Cache::open(&cfg.runtime_root).context("opening the dyld cache")?.uuid_hex();
    let build = key::build_id(&table);
    let cur_key = format!("{build:016x}");
    let cur_image = key::image_name(&uuid, build);
    let placements = discover::read_placement(&table);
    let placed: HashSet<&str> = placements.iter().map(|pl| pl.key.as_str()).collect();

    // aot/: leftovers of interrupted runs (nothing else uses them while the lock is held)
    for d in ["stage", "work", "evicted", "relocate"] {
        rm(&p.aot.join(d), &mut c);
    }
    // and the temporary file of a hot.bin writer that died before its rename (hot::cache_ranks, ~150 MB)
    rm_stale_tmp(&p.aot, &mut c);
    // manifest: apps no longer placed (uninstalled, replaced, evicted from the table): their records and chunk files
    let mut man = p.load_manifest();
    let before = man.chunks.len();
    let gone: Vec<String> = man.chunks.keys().filter(|n| n.starts_with("Containers/") && !placed.contains(n.as_str())).cloned().collect();
    for n in &gone {
        if let Some(f) = man.chunks.remove(n).and_then(|r| r.file) {
            rm(&p.chunks().join(f), &mut c);
        }
    }
    if man.chunks.len() != before {
        c.records += before - man.chunks.len();
        aot::write_json(&p.manifest(), &man)?;
    }
    // chunk files no record references
    let referenced: HashSet<String> = man.chunks.values().filter_map(|r| r.file.clone()).collect();
    if let Ok(rd) = std::fs::read_dir(p.chunks()) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if referenced.contains(&n) {
                continue;
            }
            if n.contains(".tmp.") && !e.metadata().is_ok_and(|m| older(&m, TMP_AGE)) {
                continue;
            }
            rm(&e.path(), &mut c);
        }
    }
    // images of other keys: only once the current one exists (it is the one every process looks for)
    if p.jc.join(&cur_image).exists() {
        aot::drop_other_images(p, &cur_image);
    }
    // the cache dir's own files
    let mut old_layouts = BTreeMap::new();
    let mut fold: BTreeMap<(String, String), Vec<PathBuf>> = BTreeMap::new(); // (exe, ext) -> old keys' files
    let mut keys_left: HashSet<String> = HashSet::new();
    let mut stubs: Vec<(PathBuf, String, std::fs::Metadata)> = vec![];
    for e in std::fs::read_dir(&p.jc)?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let Ok(m) = e.metadata() else { continue };
        if !m.is_file() {
            continue;
        }
        if n == "placement.txt.pre-install" || n == "placement.txt.pre-uninstall" {
            rm(&e.path(), &mut c); // the backups of the install / uninstall scripts before the staged table
            continue;
        }
        if n.contains(".tmp.") {
            if older(&m, TMP_AGE) {
                rm(&e.path(), &mut c);
            }
            continue;
        }
        let Some((u, k, rest)) = split_name(&n) else { continue };
        if u != uuid {
            // Do not unlink a layout that drop_other_images left for a publisher.
            // Without a current image, keep the grace period for all parts of the layout.
            if let Some(map) = aot::layout_map(&n) {
                if !p.jc.join(&cur_image).exists() {
                    *old_layouts.entry(map.to_owned()).or_insert(true) &= older(&m, GRACE);
                }
            } else if older(&m, GRACE) {
                rm(&e.path(), &mut c);
            }
            continue;
        }
        if k == cur_key || k == ARCHIVE {
            continue;
        }
        if rest == "stubs" {
            stubs.push((e.path(), k.to_string(), m));
            continue;
        }
        let ext = rest.rsplit('.').next().unwrap_or("");
        let exe = rest[..rest.len().saturating_sub(ext.len() + 1)].to_string();
        let fold_now = now.contains(&exe);
        if !(ext == "bin" || ext == "live") || !(fold_now || thorough && older(&m, GRACE)) {
            keys_left.insert(k.to_string());
            continue;
        }
        fold.entry((exe, ext.to_string())).or_default().push(e.path());
    }
    for (map, expired) in old_layouts {
        if expired {
            aot::remove_layout(&p.jc.join(map));
        }
    }
    if !fold.is_empty() {
        // the placed system files' slots by start, each with the furthest end up to it: a pc is in one of them when the
        // furthest end of those starting at or below it lies above it
        let mut sys: Vec<(u64, u64)> = placements.iter().filter(|pl| !pl.key.starts_with("Containers/")).map(|pl| (pl.addr, pl.addr + pl.slot)).collect();
        sys.sort_unstable();
        let mut end = 0;
        for r in &mut sys {
            end = end.max(r.1);
            r.1 = end;
        }
        let keep = |d: u64| {
            let pc = d & PC_MASK;
            let i = sys.partition_point(|r| r.0 <= pc);
            !(WINDOW_LO..STUB_BASE).contains(&pc) || (i > 0 && pc < sys[i - 1].1)
        };
        for ((exe, ext), files) in &fold {
            let arch = p.jc.join(format!("{uuid}-{ARCHIVE}.{exe}.{ext}"));
            // (the order and the counts of a training run too: hot::Run)
            let mut blocks = vec![crate::hot::read_runs(&arch).unwrap_or_default()];
            let mut newest = std::fs::metadata(&arch).and_then(|m| m.modified()).ok();
            for f in files {
                let Some(v) = crate::hot::read_runs(f) else { continue };
                blocks.insert(0, v);
                let t = std::fs::metadata(f).and_then(|m| m.modified()).ok();
                newest = newest.max(t);
            }
            let mut blocks: Vec<_> = crate::hot::merge_runs(blocks).into_iter().filter(|b| keep(b.0)).collect();
            blocks.sort_unstable_by_key(|b| b.0);
            write_archive(&arch, &uuid, &blocks, newest)?;
            for f in files {
                rm(f, &mut c);
                c.folded += 1;
            }
        }
    }
    for (path, k, m) in stubs {
        if !keys_left.contains(&k) && older(&m, GRACE) {
            rm(&path, &mut c);
        }
    }
    // Count the current cache by its net shrinkage (a fold also writes new archives).
    c.kept = dir_size(&p.jc);
    c.freed = size0.saturating_sub(c.kept);
    // Stale siblings are outside that measurement.
    if thorough {
        stale_dirs(p, &mut c);
    }
    Ok(c)
}

/// A descriptor-only training file in the layout hot::read_descs reads (A64JC06 header: uuid at 8, count at 40;
/// 24-byte entries from 160: the descriptor, then hot::Run as hot::read_runs reads it: the place, the runs above the
/// size's 32 bits). Build 0: libarm64jit never takes it for one of its caches.
fn write_archive(path: &Path, uuid: &str, blocks: &[(u64, crate::hot::Run)], mtime: Option<SystemTime>) -> Result<()> {
    let mut b = vec![0u8; 160 + blocks.len() * 24];
    b[..8].copy_from_slice(b"A64JC06\0");
    for i in 0..16 {
        b[8 + i] = u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap_or(0);
    }
    b[40..48].copy_from_slice(&(blocks.len() as u64).to_le_bytes());
    for (e, (d, run)) in b[160..].chunks_exact_mut(24).zip(blocks) {
        e[..8].copy_from_slice(&d.to_le_bytes());
        e[8..16].copy_from_slice(&(run.place as u64).to_le_bytes());
        e[16..].copy_from_slice(&((run.runs as u64) << 32).to_le_bytes());
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, &b)?;
    // as old as what it holds: "each program's newest .live" (export-training) stays the current session's
    if let Some(t) = mtime {
        let _ = std::fs::File::options().write(true).open(&tmp).and_then(|f| f.set_modified(t));
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Cache dirs (`jc-<build>`, `jitcache` = 24A434) next to this one whose runtime is gone from runtimes/, that no
/// phone's sim.env names, and that nothing touched for 30 days.
fn stale_dirs(p: &Paths, c: &mut Collected) {
    let Some(parent) = p.jc.parent() else { return };
    let root = aot::repo_root();
    let runtimes: Vec<String> = std::fs::read_dir(root.join("runtimes")).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let envs: String = std::fs::read_dir(root.join("var")).into_iter().flatten().flatten().filter_map(|e| std::fs::read_to_string(e.path().join("sim.env")).ok()).collect::<Vec<_>>().join("\n");
    let Ok(rd) = std::fs::read_dir(parent) else { return };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let build = if n == "jitcache" {
            "24A434".to_string()
        } else if let Some(b) = n.strip_prefix("jc-") {
            b.to_string()
        } else {
            continue;
        };
        // a runtime build ("24B8117"); experiment dirs (jc-plat-<env>) are not runtimes' caches
        if build.is_empty() || !build.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let d = e.path();
        if d == p.jc || !d.join("placement.txt").exists() && !d.join("aot").is_dir() {
            continue;
        }
        if runtimes.iter().any(|r| r.split('-').any(|f| f == build)) || envs.contains(&d.to_string_lossy().into_owned()) {
            continue;
        }
        let newest = [d.clone(), d.join("aot")].iter().filter_map(|x| std::fs::read_dir(x).ok()).flatten().flatten().filter_map(|e| e.metadata().ok()?.modified().ok()).max();
        if newest.and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age > STALE_DIR_AGE) {
            let size = if e.file_type().is_ok_and(|t| t.is_dir()) { dir_size(&d) } else { 0 };
            if rm(&d, c) {
                c.freed += size;
                c.dirs.push(n);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upkeep_only_plans_apps_present_on_this_device() {
        let dir = std::env::temp_dir().join(format!("x86sim-app-upkeep-{}", std::process::id()));
        let table = dir.join("placement.txt");
        let local = dir.join("phone");
        let other = dir.join("other");
        let rel = "Containers/Bundle/Application/ID/My App.app/My App";
        let app = local.join("data").join(rel);
        std::fs::create_dir_all(app.parent().unwrap()).unwrap();
        std::fs::write(&app, "").unwrap();
        assert!(!has_local_app(&table, Some(&local)));
        std::fs::write(&table, "1000 800 10 1 System/Library/PrivateFrameworks/A\n").unwrap();
        assert!(!has_local_app(&table, Some(&local)));
        std::fs::write(&table, format!("2000 800 10 1 {rel}\n")).unwrap();
        assert!(has_local_app(&table, Some(&local)));
        assert!(!has_local_app(&table, Some(&other)));
        assert!(!has_local_app(&table, None));
        std::fs::remove_file(app).unwrap();
        assert!(!has_local_app(&table, Some(&local)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_temporary_files_go_and_live_ones_stay() {
        let d = std::env::temp_dir().join(format!("x86sim-aot-tmp-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let old = SystemTime::now() - TMP_AGE - Duration::from_secs(60);
        for n in ["hot.tmp.1.ab", "hot.bin", "hot.tmp.2.cd"] {
            std::fs::write(d.join(n), "x").unwrap();
        }
        for n in ["hot.tmp.1.ab", "hot.bin"] {
            std::fs::File::options().write(true).open(d.join(n)).unwrap().set_modified(old).unwrap();
        }
        let mut c = Collected::default();
        rm_stale_tmp(&d, &mut c);
        assert_eq!(c.files, 1);
        assert!(!d.join("hot.tmp.1.ab").exists() && d.join("hot.bin").exists() && d.join("hot.tmp.2.cd").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn stale_cache_bytes_add_to_the_current_cache_savings() {
        let root = std::env::temp_dir().join(format!("x86sim-stale-gc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let p = Paths::new(&root.join("jc-current"));
        let old = root.join("jc-oldtest");
        let fresh = root.join("jc-freshtest");
        for d in [&p.jc, &old, &fresh] {
            std::fs::create_dir_all(d.join("aot")).unwrap();
            std::fs::write(d.join("aot/image"), [1u8; 8192]).unwrap();
        }
        let time = SystemTime::now() - STALE_DIR_AGE - Duration::from_secs(60);
        for path in [old.join("aot/image"), old.join("aot")] {
            std::fs::File::open(path).unwrap().set_modified(time).unwrap();
        }
        let bytes = disk(&std::fs::metadata(old.join("aot/image")).unwrap());
        let mut c = Collected { freed: 123, ..Collected::default() };
        stale_dirs(&p, &mut c);
        assert_eq!(c.freed, 123 + bytes);
        assert_eq!(c.dirs, ["jc-oldtest"]);
        assert!(!old.exists() && fresh.exists() && p.jc.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn names_split_into_uuid_key_rest() {
        let u = "c54ad6fa9ff23edb9c8a53a82682d342";
        assert_eq!(split_name(&format!("{u}-d4940e8e00060040.sdkcov.live")), Some((u, "d4940e8e00060040", "sdkcov.live")));
        assert_eq!(split_name(&format!("{u}-archive.com.apple.WebKit.WebContent.bin")), Some((u, "archive", "com.apple.WebKit.WebContent.bin")));
        assert_eq!(split_name("placement.txt"), None);
        assert_eq!(split_name("mrc.113"), None);
    }

    #[test]
    fn queued_jobs_coalesce() {
        let d = std::env::temp_dir().join(format!("x86sim-appq-{}", std::process::id()));
        let (a, b) = (d.join("device-a64-a"), d.join("device-a64-b"));
        let app = |dev: &Path, c: &str, n: &str| {
            let p = dev.join("data/Containers/Bundle/Application").join(c).join(n);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let (x_a, r_a, x_b) = (app(&a, "1", "X.app"), app(&a, "2", "XUITests-Runner.app"), app(&b, "3", "X.app"));
        let jc = d.join("jc");
        let job = |kind: &str, dev: &Path, path: &Path| Queued { kind: kind.into(), device: dev.into(), path: path.into() };
        // queued in order; read back oldest first
        for j in [job("install", &a, &x_a), job("install", &a, &r_a), job("prune", &b, &b.join("data")), job("install", &b, &x_b)] {
            enqueue(&jc, &j).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        let jobs: Vec<Queued> = pending(&jc).into_iter().map(|x| x.1).collect();
        assert_eq!(jobs.iter().map(|j| j.path.clone()).collect::<Vec<_>>(), vec![x_a.clone(), r_a.clone(), b.join("data"), x_b.clone()]);
        let bt = batch(&jobs);
        // the app and its runner in one transaction; X.app for the phone that installed it last; the prune is dropped
        assert_eq!(bt.installs.get(&a), Some(&vec![r_a.clone()]));
        assert_eq!(bt.installs.get(&b), Some(&vec![x_b.clone()]));
        assert_eq!(bt.installs.len(), 2);
        assert!(bt.notes.iter().any(|n| n.contains("X.app") && n.contains("translated for device-a64-b")), "{:?}", bt.notes);
        // The last install vanished during the wait. Keep the other phone's app and runner, in order.
        std::fs::remove_dir_all(&x_b).unwrap();
        let bt = batch(&jobs);
        assert_eq!(bt.installs, BTreeMap::from([(a.clone(), vec![x_a.clone(), r_a.clone()])]));
        assert_eq!(bt.notes.len(), 1);
        assert!(bt.notes[0].contains("uninstalled meanwhile"), "{bt:?}");
        // an app uninstalled before its turn is skipped; uninstalls alone (prune jobs an older version queued) run no
        // transaction: no new image
        std::fs::remove_dir_all(&r_a).unwrap();
        let bt = batch(&[job("install", &a, &r_a), job("prune", &a, &a.join("data")), job("prune", &b, &b.join("data"))]);
        assert!(bt.installs.is_empty() && bt.notes.len() == 1 && bt.notes[0].contains("uninstalled meanwhile"), "{bt:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn archives_read_back_as_training() {
        let d = std::env::temp_dir().join(format!("x86sim-appcache-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("c54ad6fa9ff23edb9c8a53a82682d342-archive.sdkcov.live");
        let run = |place, runs| crate::hot::Run { place, runs };
        write_archive(&f, "c54ad6fa9ff23edb9c8a53a82682d342", &[1, 5, 9].map(|d| (d, run(0, 0))), None).unwrap();
        assert_eq!(crate::hot::read_descs(&f), Some(vec![1, 5, 9]));
        // a training run's .bin: its order and counts
        let f = f.with_extension("bin");
        write_archive(&f, "c54ad6fa9ff23edb9c8a53a82682d342", &[(1, run(2, 7)), (5, run(1, 20)), (9, run(3, 0))], None).unwrap();
        assert_eq!(crate::hot::read_runs(&f), Some(vec![(5, run(1, 20)), (1, run(2, 7)), (9, run(3, 0))]));
        let _ = std::fs::remove_dir_all(&d);
    }
}
