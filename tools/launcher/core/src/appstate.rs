//! What an app is doing on a phone (`x86sim app-state`, MCP `app_state`): installed or not, its process(es) (the
//! Darwin pid inside the phone, as simctl launch answers), state (foreground / background from the app's own simax
//! reader, suspended when RunningBoard suspended it, not responding when nothing did and its reader still does not
//! answer), memory and CPU, uptime, and how its last run
//! ended (launchd's exit line, since the phone's last pool reset). Processes are found in /proc below the phone's
//! launchd_sim, by the app's executable path, as simctl's pidof (crate::simctl::pidof) does.
use crate::boot::proc::ProcId;
use crate::instance::Instance;
use crate::json::Schema;
use crate::procs::{mb, status_kb};
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Default, JsonSchema)]
pub struct Proc {
    /// the pid inside the phone (Darling's pid namespace)
    pub pid: u32,
    /// the Linux pid
    pub host_pid: u32,
    /// foreground, foreground (inactive), background, suspended, busy (main thread not answering), not responding (no
    /// thread answers and nothing suspended it: hung, or held by a debugger), running (no UI reader: not a UIKit
    /// process, or not yet)
    pub state: String,
    pub memory_mb: f64,
    /// over the last fraction of a second
    pub cpu_pct: f64,
    pub uptime_ms: u64,
}

#[derive(Debug, Clone, Serialize, Default, JsonSchema)]
pub struct Exit {
    /// launchd's time of the line (the phone's clock)
    pub when: String,
    /// "exit(3)", "SIGABRT", "SIGKILL" ...
    pub how: String,
    /// launchd's line as it is
    pub line: String,
    /// why it died, when that was recorded (an abort reason)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default, JsonSchema)]
pub struct AppState {
    pub bundle_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub installed: bool,
    pub running: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub processes: Vec<Proc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_exit: Option<Exit>,
    /// not an installed app but a process of the system (SpringBoard, a daemon), found by its launchd label
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub system: bool,
}

/// `x86sim app-state --json`, MCP app_state: what the apps are doing
#[derive(Debug, Clone, Serialize, Default, JsonSchema)]
pub struct AppStates {
    pub schema: Schema<1>,
    pub phone: String,
    /// the app asked for, or every running app
    pub apps: Vec<AppState>,
    /// the device is locked: the Lock Screen is up and apps are behind it (None: SpringBoard did not say)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
}

/// Installed apps (simctl listapps --json): bundle id -> its Info (Path, CFBundleExecutable, CFBundleDisplayName ...)
/// A device that is off answers at once (its openurl cannot answer: listapps waited its whole 60 s, and sim_capture
/// with it)
pub fn installed(inst: &Instance) -> Result<HashMap<String, Value>> {
    let dev = crate::simctl::Dev::of(inst);
    if !dev.running() {
        bail!("{} is off (start it: sim_start)", inst.name);
    }
    let apps = crate::simctl::listapps(&dev).map_err(|e| anyhow::anyhow!("listapps: {e}"))?;
    Ok(apps.into_iter().collect())
}

/// A path inside Darling as the Linux path
pub(crate) fn linux_path(p: &str) -> String {
    for pre in ["/private/Volumes/SystemRoot", "/Volumes/SystemRoot"] {
        if let Some(r) = p.strip_prefix(pre) {
            if r.starts_with('/') {
                return r.to_string();
            }
        }
    }
    p.to_string()
}

pub(crate) struct Row {
    pub ppid: u32,
    pub comm: String,
    pub ticks: u64,
    sampled: Instant,
    pub start: u64,
    pub state: char,
}

impl Row {
    fn read(pid: u32) -> Option<Self> {
        let s = crate::boot::proc::Proc(pid).stat()?;
        Some(Row { ppid: s.ppid, comm: s.comm, ticks: s.ticks, sampled: Instant::now(), start: s.start, state: s.state })
    }

    // The PID is the map key. A new start time means it belongs to a different process.
    fn cpu_since(&self, before: &Self, hz: f64) -> Option<f64> {
        if self.start != before.start {
            return None;
        }
        let secs = self.sampled.duration_since(before.sampled).as_secs_f64();
        let ticks = self.ticks.saturating_sub(before.ticks);
        Some(if secs > 0.0 { (ticks as f64 / hz / secs * 100.0).round() } else { 0.0 })
    }
}

pub(crate) fn scan() -> HashMap<u32, Row> {
    crate::boot::proc::Proc::all().filter_map(|p| Some((p.0, Row::read(p.0)?))).collect()
}

/// Re-read only the processes to be shown. The time between stat reads includes finding the apps,
/// collecting metadata and scheduling delays as well as the sleep.
pub(crate) fn sample(procs: &HashMap<u32, Row>, pids: impl Iterator<Item = u32>, hz: f64) -> HashMap<u32, (Row, f64)> {
    let mut pids = pids.peekable();
    if pids.peek().is_some() {
        std::thread::sleep(Duration::from_millis(300));
    }
    pids.filter_map(|pid| {
        let row = Row::read(pid)?;
        let cpu = row.cpu_since(procs.get(&pid)?, hz)?;
        Some((pid, (row, cpu)))
    })
    .collect()
}

/// The phone's processes: its launchd_sim (devlife::launchd_pid) and everything below it in `procs` (Linux pids)
pub(crate) fn phone_pids(inst: &Instance, procs: &HashMap<u32, Row>) -> Vec<u32> {
    let Some(l) = crate::devlife::launchd_pid(&inst.dir) else { return vec![] };
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    for (p, r) in procs {
        kids.entry(r.ppid).or_default().push(*p);
    }
    let (mut out, mut work) = (vec![], vec![l]);
    while let Some(p) = work.pop() {
        out.push(p);
        work.extend(kids.get(&p).into_iter().flatten().copied());
    }
    out
}

pub(crate) fn ns_pid(p: u32) -> u32 {
    crate::simctl::nspid(p).unwrap_or(p)
}

/// The pid a process has in the device, which launchd's log, FrontBoard and `launch` call it by: its pid in the
/// device's PID namespace; on a retail device ikernel's own, which it records beside its jetsam records
pub(crate) fn guest_pid(inst: &Instance, host: u32) -> u32 {
    let ns = ns_pid(host);
    if inst.retail.is_none() {
        return ns;
    }
    crate::fsx::read(inst.state_dir.join(format!("jetsam/pid/{ns}"))).trim().parse().unwrap_or(ns)
}

/// Read the phone's command lines once per query, even when matching every installed bundle. (A retail device's
/// processes all run ikernel: their executable, crate::procs::program, stands for the command line.)
fn phone_cmdlines(inst: &Instance, procs: &HashMap<u32, Row>) -> Vec<(u32, String)> {
    let line = |p: u32| if inst.retail.is_some() { format!("{}\0", crate::procs::program(inst, p)) } else { crate::fsx::read(&format!("/proc/{p}/cmdline")) };
    phone_pids(inst, procs).into_iter().map(|p| (p, line(p))).collect()
}

/// The Linux pids of an app's process(es) on the phone: its executable (or arm64host loading it) by path
fn app_pids(app: &Value, cmdlines: &[(u32, String)]) -> Vec<u32> {
    let exe = app["CFBundleExecutable"].as_str().unwrap_or("");
    let path = linux_path(app["Path"].as_str().unwrap_or(""));
    if exe.is_empty() || path.is_empty() {
        return vec![];
    }
    let tail = format!("/{exe}");
    let matches = |arg: &str| arg.ends_with(&tail) && arg.contains(&path);
    cmdlines
        .iter()
        .filter_map(|(pid, cl)| {
            let mut a = cl.split('\0');
            let a0 = a.next().unwrap_or("");
            (matches(a0) || (a0.ends_with("/arm64host") && a.next().is_some_and(matches))).then_some(*pid)
        })
        .collect()
}

/// The app's state from its own simax reader (foreground / background), or what its process says (suspended).
/// Inactive is mostly a moment: an app going to the background (Home, the app switcher, the lock) is inactive until
/// it has run its resign / background handlers, which under the translator can take a second or two, and an agent
/// asking then read "foreground (inactive)" for an app behind the home screen. So an inactive app is asked again
/// for up to INACTIVE_SETTLE until it is something else; one that stays inactive is on screen under something
/// (Control Center, an alert, Notification Center) or behind the Lock Screen (`locked`).
fn ui_state(inst: &Instance, pid: u32, row: &Row, sb: &Springboard, marks: &Path, start: f64) -> String {
    // FrontBoard suspended it: not asked (a request to a suspended app waits in its socket after the client gave up,
    // and its answer went into a closed connection when it came back: SIGPIPE killed it). FrontBoard says so of an app
    // that plays in the background too, which runs on (host/simaudio/playing.h): that one has no mark
    if sb.suspended.contains(&pid) && marked_now(suspend_mark(marks, pid), start) {
        return "suspended".into();
    }
    let locked = sb.locked;
    let t0 = std::time::Instant::now();
    loop {
        let st = ui_state_now(inst, pid, row, marks, start);
        if st != "foreground (inactive)" {
            return st;
        }
        if t0.elapsed() >= INACTIVE_SETTLE {
            return if locked == Some(true) { "foreground (inactive, behind the Lock Screen)".into() } else { st };
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// SpringBoard's word on the device (its simax `info`): locked, and the processes FrontBoard suspended
#[derive(Default)]
struct Springboard {
    locked: Option<bool>,
    suspended: std::collections::HashSet<u32>,
}

impl Springboard {
    fn of(inst: &Instance) -> Springboard {
        let v = crate::ax::springboard_info(inst).unwrap_or_default();
        Springboard { locked: v["locked"].as_bool(), suspended: v["suspended"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(|p| p as u32).collect() }
    }
}

/// How long an inactive app is given to become active or go to the background (ui_state)
const INACTIVE_SETTLE: Duration = Duration::from_secs(2);

fn ui_state_now(inst: &Instance, pid: u32, row: &Row, marks: &Path, start: f64) -> String {
    let marked = || marked_now(suspend_mark(marks, pid), start);
    if marked() || matches!(row.state, 'T' | 't') {
        return "suspended".into();
    }
    let has_reader = crate::ax::endpoints(inst).iter().any(|e| crate::ax::pid_of_sock(&e.sock) == pid);
    if !has_reader {
        return "running".into();
    }
    match crate::ax::ask_pid(inst, pid, &json!({"op": "info"}), Duration::from_millis(1200)) {
        Ok(v) if v["error"].as_str().is_some_and(|e| e.starts_with("busy")) => "busy (main thread not answering)".into(),
        Ok(v) => match v["state"].as_str().unwrap_or("") {
            "active" => "foreground".into(),
            "inactive" => "foreground (inactive)".into(),
            "background" => "background".into(),
            s => s.to_string(),
        },
        // (looked at again: RunningBoard may have suspended it while it was asked)
        Err(_) => unanswered(marked()),
    }
}

/// A reader that does not even accept. Suspended only when RunningBoard suspended the process (`marked`: its
/// pid_suspend mark); else every thread of the app is stuck (issue #231: a Unity app no thread of which answered read
/// "suspended", and so did not look like the hang it was)
fn unanswered(marked: bool) -> String {
    if marked { "suspended" } else { "not responding (no thread answers: hung, or held by a debugger)" }.into()
}

/// When RunningBoard suspended this pid, None when it is not suspended: pid_suspend's mark in `marks` (Darling's
/// libsystem_kernel writes <prefix>/private/var/run/x86sim-suspended/<pid> and removes it on pid_resume)
fn suspend_mark(marks: &Path, pid: u32) -> Option<f64> {
    let m = std::fs::metadata(marks.join(pid.to_string())).ok()?;
    use std::os::unix::fs::MetadataExt;
    Some(m.mtime() as f64 + m.mtime_nsec() as f64 / 1e9)
}

/// A pid_suspend mark of this process, not of an earlier one that had its pid (`start`: the process's start, epoch s)
fn marked_now(mark: Option<f64>, start: f64) -> bool {
    mark.is_some_and(|m| m + 1.0 >= start)
}

/// The state dir and Darling prefix this boot of the phone uses
fn dirs(inst: &Instance) -> (PathBuf, PathBuf) {
    match crate::instance::Monitor::lifecycle(std::slice::from_ref(inst)).into_iter().next() {
        Some(s) => (s.state_dir, s.prefix),
        None => (inst.state_dir.clone(), inst.prefix.clone()),
    }
}

/// launchd's lines of the phone this boot, lossy text: launchd's own log in the prefix (complete), else the state dir's
/// copy (the boot tails it only for the boot's first SECS seconds: a launcher boot stops copying early, and exits
/// after that were missing)
pub(crate) fn launchd_log(inst: &Instance) -> String {
    let (state, prefix) = dirs(inst);
    launchd_log_at(inst, &state, &prefix)
}

fn launchd_log_at(inst: &Instance, state: &std::path::Path, prefix: &std::path::Path) -> String {
    let own = prefix.join(format!("private/var/tmp/com.apple.CoreSimulator.SimDevice.{}/launchd.log", inst.udid));
    let t = crate::fsx::read(&own);
    if !t.is_empty() {
        return t;
    }
    crate::fsx::read(&state.join("launchd.log"))
}

/// The newest abort line in a file: simshim's records ("<time> abort_with_reason namespace 1 code 0x2a: ...") or the
/// translator's ("_abort_with_payload: namespace 6 code 0x4: Symbol not found: ... (lr 0x...)"). The translator's own
/// fatal message ("translator fatal: dynarmic assertion failed: ...") comes first: it is why that process died.
fn abort_line(text: &str) -> Option<String> {
    if let Some(l) = text.lines().filter_map(|l| l.split_once("translator fatal: ")).next_back() {
        return Some(format!("translator: {}", l.1.trim()));
    }
    // a fault, exception or signal no guest handler took (SIGSEGV / SIGBUS / SIGTRAP; one sent by kill), or a fault in
    // native code
    if let Some(l) = text.lines().find(|l| ["guest fault at pc", "fatal native fault", "guest exception ", "no guest action: default action"].iter().any(|m| l.contains(m))) {
        return Some(format!("translator: {}", l.trim()));
    }
    let l = text.lines().rev().find(|l| (l.contains("abort_with_payload") || l.contains("abort_with_reason")) && l.contains("namespace"))?;
    let i = l.find("namespace")?;
    let mut r = l[i..].to_string();
    if let Some(j) = r.rfind(" (lr 0x") {
        r.truncate(j);
    }
    // namespace 6 is dyld's (OS_REASON_DYLD): its reason says what it could not do
    if r.starts_with("namespace 6 ") {
        r = format!("dyld: {}", r.split_once(": ").map(|x| x.1).unwrap_or(&r));
    }
    Some(r)
}

/// The translator's log folders of a phone, newest boot first: libarm64jit's lines of each process, and libsimshim's
/// (<prefix>/private/var/tmp/x86sim-a64/<exe>.<pid>.log; the last boot's in x86sim-a64.prev). They are not in the
/// process's stderr, which is the app's console.
fn translator_dirs(prefix: &std::path::Path) -> [PathBuf; 2] {
    [prefix.join("private/var/tmp/x86sim-a64"), prefix.join("private/var/tmp/x86sim-a64.prev")]
}

/// The translator's log of one process of this boot (`exe`: its executable's file name), empty when it has none
pub fn translator_log(inst: &Instance, exe: &str, pid: i64) -> String {
    crate::fsx::read(&translator_dirs(&dirs(inst).1)[0].join(format!("{exe}.{pid}.log")))
}

/// Why a process of `exe` aborted, newest first by file time: simshim's records in the device's log folder
/// (data/var/log/x86sim-exit/<exe>.<pid>.log) and the translator's process logs (<prefix>/private/var/tmp/x86sim-a64
/// and .prev, <exe>.<pid>.log: dyld's halts come before libsimshim is loaded). `pid`: only that process's; else the
/// newest within `max_age`.
pub fn abort_reason(inst: &Instance, exe: &str, pid: Option<u32>, max_age: Duration) -> Option<String> {
    if exe.is_empty() {
        return None;
    }
    let prefix = dirs(inst).1;
    let [t, prev] = translator_dirs(&prefix);
    let roots = [inst.dir.join("data/var/log/x86sim-exit"), t, prev];
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = vec![];
    for d in roots {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let Some(rest) = n.strip_prefix(&format!("{exe}.")).and_then(|r| r.strip_suffix(".log")) else { continue };
            if pid.is_some_and(|p| rest != p.to_string()) || rest.parse::<u32>().is_err() {
                continue;
            }
            let Ok(t) = e.metadata().and_then(|m| m.modified()) else { continue };
            if pid.is_none() && t.elapsed().unwrap_or_default() > max_age {
                continue;
            }
            files.push((t, e.path()));
        }
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files.into_iter().find_map(|(_, p)| abort_line(&crate::fsx::read(&p)))
}

/// The pid of launchd's line ("... [1853]) <Notice>: exited ...")
fn line_pid(l: &str) -> Option<u32> {
    let head = l.split(") <").next()?;
    let i = head.rfind(" [")?;
    head[i + 2..].trim_end_matches(']').parse().ok()
}

/// launchd's exit lines of an app's job (UIKitApplication:<bid>[...]), oldest first
fn exit_lines<'a>(log: &'a str, bundle: &str) -> impl DoubleEndedIterator<Item = &'a str> + 'a {
    let key = format!("UIKitApplication:{bundle}[");
    log.lines().filter(move |l| l.contains(&key) && (l.contains("exited due to") || l.contains("exited with")))
}

/// The last "exited due to ..." line of an app's job in launchd's log
pub fn last_exit_in(log: &str, bundle: &str) -> Option<Exit> {
    exit_lines(log, bundle).next_back().map(exit_of)
}

/// Where a pool reset marks launchd's log (mark_exits): in the phone's state dir
fn exits_mark(state: &std::path::Path) -> PathBuf {
    state.join("app-exits-mark")
}

/// A pool's "apps" reset hands the phone on without a new boot, so launchd's log of this boot still holds the last
/// holder's app exits (an app it crashed, uninstalled and then installed again by the next holder showed that crash
/// as its last exit): marks how far the log goes, and app_state reads the exits after the mark. An app of UNINSTALLED
/// that was still running is ended by its uninstall, and launchd writes its exit a moment later: the mark waits for
/// those lines (at most MARK_WAIT)
pub fn mark_exits(inst: &Instance, uninstalled: &[String]) -> Result<()> {
    let t0 = std::time::Instant::now();
    let (state, prefix) = dirs(inst);
    let mut log = launchd_log_at(inst, &state, &prefix);
    while uninstalled.iter().any(|b| running_in(&log, b)) && t0.elapsed() < MARK_WAIT {
        std::thread::sleep(Duration::from_millis(250));
        log = launchd_log_at(inst, &state, &prefix);
    }
    std::fs::write(exits_mark(&state), mark_of(&log))?;
    Ok(())
}

/// How long mark_exits waits for the exit lines of the apps an uninstall ended
const MARK_WAIT: Duration = Duration::from_secs(5);

/// launchd's log says the app's job has a process it has not seen exit: more spawns than exits
fn running_in(log: &str, bundle: &str) -> bool {
    let key = format!("UIKitApplication:{bundle}[");
    log.lines().filter(|l| l.contains(&key) && l.contains("Successfully spawned")).count() > exit_lines(log, bundle).count()
}

/// The mark of a log: its number of lines (one launchd was still writing counts), and its first line
fn mark_of(log: &str) -> String {
    format!("{}\n{}\n", log.lines().count(), log.lines().next().unwrap_or(""))
}

/// LOG after MARK's lines; all of it without a mark or with another log's (a new boot's, or one launchd rotated:
/// another first line)
fn since_mark<'a>(log: &'a str, mark: &str) -> &'a str {
    let (n, first) = mark.split_once('\n').unwrap_or_default();
    let Ok(n) = n.trim().parse::<usize>() else { return log };
    if n == 0 || log.lines().next().unwrap_or("") != first.trim_end_matches('\n') {
        return log;
    }
    match log.match_indices('\n').nth(n - 1) {
        Some((i, _)) => &log[i + 1..],
        None => "",
    }
}

fn exit_of(l: &str) -> Exit {
    let when = l.split(" (").next().unwrap_or("").trim().to_string();
    let how = l.split_once("exited due to ").or_else(|| l.split_once("exited with ")).map(|(_, r)| r.split(", ran for").next().unwrap_or(r).trim().to_string()).unwrap_or_default();
    Exit { when, how, line: l.trim().to_string(), reason: None }
}

/// The state of one app, or (bundle None) of every app running on the phone
pub fn app_state(inst: &Instance, bundle: Option<&str>) -> Result<Vec<AppState>> {
    Ok(states(inst, bundle)?.apps)
}

/// `app_state` with the device's lock state (`x86sim app-state --json`, MCP app_state)
pub fn states(inst: &Instance, bundle: Option<&str>) -> Result<AppStates> {
    let apps = installed(inst)?;
    let sb = Springboard::of(inst);
    let marks = dirs(inst).1.join("private/var/run/x86sim-suspended");
    let of = |apps: Vec<AppState>| AppStates { phone: inst.name.clone(), apps, locked: sb.locked, ..Default::default() };
    if let Some(b) = bundle.filter(|b| !apps.contains_key(*b)) {
        return Ok(of(vec![system_state(inst, b)]));
    }
    // (the exits since the phone's last pool reset: mark_exits)
    let (state, prefix) = dirs(inst);
    let log = launchd_log_at(inst, &state, &prefix);
    let log = since_mark(&log, &crate::fsx::read(&exits_mark(&state)));
    let (hz, btime) = (crate::boot::proc::hz(), crate::boot::proc::boot_time());
    let now = crate::now();
    let procs = scan();
    let cmdlines = phone_cmdlines(inst, &procs);
    let want: Vec<String> = match bundle {
        Some(b) => vec![b.to_string()],
        None => apps.keys().cloned().collect(),
    };
    let found: Vec<(String, Vec<u32>)> = want.iter().map(|b| (b.clone(), apps.get(b).map(|a| app_pids(a, &cmdlines)).unwrap_or_default())).collect();
    // CPU over a short window
    let samples = sample(&procs, found.iter().flat_map(|(_, pids)| pids.iter().copied()), hz);
    let mut out = vec![];
    for (b, hp) in found {
        let app = apps.get(&b);
        if bundle.is_none() && hp.is_empty() {
            continue;
        }
        let processes: Vec<Proc> = hp
            .iter()
            .filter_map(|&p| {
                let (row, cpu_pct) = samples.get(&p)?;
                let pid = guest_pid(inst, p);
                let start = row.start as f64 / hz + btime;
                Some(Proc {
                    pid,
                    host_pid: p,
                    state: ui_state(inst, pid, row, &sb, &marks, start),
                    memory_mb: mb(status_kb(&crate::fsx::read(&format!("/proc/{p}/status")), "VmRSS:")),
                    cpu_pct: *cpu_pct,
                    uptime_ms: ((now - start).max(0.0) * 1000.0) as u64,
                })
            })
            .collect();
        out.push(AppState {
            name: app.and_then(|a| a["CFBundleDisplayName"].as_str().or(a["CFBundleName"].as_str())).map(String::from),
            installed: app.is_some(),
            running: !processes.is_empty(),
            processes,
            last_exit: last_exit_in(log, &b).map(|mut e| {
                let exe = app.and_then(|a| a["CFBundleExecutable"].as_str()).unwrap_or("");
                e.reason = line_pid(&e.line).and_then(|p| abort_reason(inst, exe, Some(p), Duration::ZERO));
                // a SIGKILL the kernel's OOM killer gave this app (its process name, at most 15 characters)
                if e.reason.is_none() && e.how == "SIGKILL" && !exe.is_empty() {
                    e.reason = crate::oom::note(&inst.state_dir, true).filter(|n| n.split("killed its ").nth(1).and_then(|t| t.split(" (pid").next()).is_some_and(|t| !t.is_empty() && exe.starts_with(t)));
                }
                e
            }),
            bundle_id: b,
            system: false,
        });
    }
    out.sort_by(|a, b| a.bundle_id.cmp(&b.bundle_id));
    Ok(of(out))
}

impl AppStates {
    /// One line per app (or "no app running"), and whether the device is locked
    pub fn text(&self) -> String {
        let mut t = if self.apps.is_empty() { "no app running".to_string() } else { self.apps.iter().map(|x| x.text()).collect::<Vec<_>>().join("\n") };
        if self.locked == Some(true) {
            t += "\ndevice locked: the Lock Screen is up (sim_system unlock)";
        }
        t
    }
}

/// A bundle id that is no installed app: a process of the system whose launchd label (or app bundle id) it is,
/// case-insensitively (com.apple.springboard finds com.apple.SpringBoard), as procs lists them
fn system_state(inst: &Instance, b: &str) -> AppState {
    let ps: Vec<crate::procs::GuestProc> = crate::procs::list(inst, None, None)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.label.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(b)) || p.bundle_id.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(b)))
        .collect();
    AppState {
        bundle_id: b.to_string(),
        name: ps.first().map(|p| p.name.clone()),
        installed: false,
        running: !ps.is_empty(),
        system: !ps.is_empty(),
        processes: ps
            .iter()
            .map(|p| Proc {
                pid: p.pid,
                host_pid: p.host_pid,
                state: if p.state == "T" { "suspended".into() } else { "running".into() },
                memory_mb: p.rss_mb,
                cpu_pct: p.cpu_pct,
                uptime_ms: p.uptime_ms,
            })
            .collect(),
        last_exit: None,
    }
}

/// The host process that this guest launched. A recycled pid must not make
/// the original launch succeed, or prolong the wait for an exit.
fn launched_process(inst: &Instance, pid: u32) -> Option<ProcId> {
    let procs = scan();
    phone_pids(inst, &procs).into_iter().find_map(|host| {
        let r = procs.get(&host)?;
        (r.state != 'Z' && r.state != 'X' && guest_pid(inst, host) == pid).then_some(ProcId { pid: host, start: r.start })
    })
}

/// Why a launch failed, from what launchd logged since (`n0` exit lines before it): "; exit(3) at ..."
fn why(inst: &Instance, bundle: &str, n0: usize) -> String {
    let exe = installed(inst).ok().and_then(|a| a.get(bundle).and_then(|x| x["CFBundleExecutable"].as_str().map(String::from))).unwrap_or_default();
    // launchd writes the line a moment after the process ends
    for _ in 0..8 {
        let log = launchd_log(inst);
        let ex: Vec<&str> = exit_lines(&log, bundle).collect();
        if let Some(l) = ex.last().filter(|_| ex.len() > n0) {
            let e = exit_of(l);
            let reason = line_pid(&e.line).and_then(|p| abort_reason(inst, &exe, Some(p), Duration::ZERO));
            return format!(": {} at {}{}", e.how, e.when, reason.map(|r| format!("; reason: {r}")).unwrap_or_default());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    // no exit line (no process at all): an abort recorded in the last half minute
    abort_reason(inst, &exe, None, Duration::from_secs(30)).map(|r| format!("; reason: {r}")).unwrap_or_default()
}

/// How long a launched app must stay alive to count as started
pub const LAUNCH_WATCH: Duration = Duration::from_secs(3);

/// Launches an app (apps::launch_env, simctl launch) and checks it started: a pid came back and the process is still
/// alive after LAUNCH_WATCH. Else an error with launchd's exit line (exit code, signal). Answers the helper's line.
pub fn launch_checked(inst: &Instance, bundle: &str, args: &[String], env: &[(String, String)]) -> Result<String> {
    let n0 = exit_lines(&launchd_log(inst), bundle).count();
    let a = match crate::apps::launch_env(inst, bundle, args, env) {
        Ok(a) => a,
        Err(e) => bail!("{e:#}{}", why(inst, bundle, n0)),
    };
    let pid: i64 = a.rsplit(": ").next().and_then(|p| p.trim().parse().ok()).unwrap_or(-1);
    if pid <= 0 {
        bail!("launching {bundle}: no process started (pid {pid}){}", why(inst, bundle, n0));
    }
    // Resolve the phone's process tree once. Each subsequent check reads
    // just the launched process's stat, including its original start tick.
    let app = launched_process(inst, pid as u32);
    let t0 = std::time::Instant::now();
    while t0.elapsed() < LAUNCH_WATCH {
        if !app.is_some_and(ProcId::alive) {
            let secs = t0.elapsed().as_secs_f64();
            bail!("{bundle} (pid {pid}) died within {secs:.1} s of its launch{}", why(inst, bundle, n0));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(a)
}

/// Kills an app's process(es) with SIGKILL, as a crash or the kernel would end them (`app_terminate signal=kill`):
/// its own processes only, found below the phone's launchd_sim by the app's executable path, signalled by pid. Waits
/// until they are gone (3 s). Answers the pids (inside the phone) it killed.
pub fn kill_app(inst: &Instance, bundle: &str) -> Result<Vec<u32>> {
    let apps = installed(inst)?;
    let app = apps.get(bundle).ok_or_else(|| anyhow::anyhow!("{bundle} is not installed on {}", inst.name))?;
    let procs = scan();
    let hp = app_pids(app, &phone_cmdlines(inst, &procs));
    anyhow::ensure!(!hp.is_empty(), "{bundle} is not running");
    let pids: Vec<u32> = hp.iter().map(|p| guest_pid(inst, *p)).collect();
    let targets: Vec<_> = hp.iter().map(|&pid| ProcId { pid, start: procs[&pid].start }).collect();
    for p in &targets {
        if p.alive() {
            unsafe {
                libc::kill(p.pid as i32, libc::SIGKILL);
            }
        }
    }
    let t0 = std::time::Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        if targets.iter().all(|p| !p.alive()) {
            return Ok(pids);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("{bundle}: pid(s) {pids:?} still there 3 s after SIGKILL")
}

impl AppState {
    pub fn text(&self) -> String {
        let mut s = format!("{}{}: ", self.bundle_id, self.name.as_deref().map(|n| format!(" ({n})")).unwrap_or_default());
        if !self.system && !self.installed {
            s += "not installed, and no running process has that launchd label (sim_processes / x86sim ps lists every process)";
        } else if !self.system && !self.running {
            s += "installed, not running";
        } else {
            let what = if self.system { "system process" } else { "running" };
            s += &self.processes.iter().map(|p| format!("{what}, pid {} {}, {:.0} MB, {:.0}% CPU, up {} s", p.pid, p.state, p.memory_mb, p.cpu_pct, p.uptime_ms / 1000)).collect::<Vec<_>>().join("; ");
        }
        if let Some(e) = &self.last_exit {
            s += &format!("\n  last exit: {} at {}", e.how, e.when);
            if let Some(r) = &e.reason {
                s += &format!("\n  reason: {r}");
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_pids_match_the_bundle_and_executable_in_one_snapshot() {
        let cmds = vec![
            (1, "/apps/A.app/Run\0--flag\0".into()),
            (2, "/bin/arm64host\0/Volumes/SystemRoot/apps/A.app/Run\0".into()),
            (3, "/apps/B.app/Run\0/apps/A.app/Run\0".into()),
            (4, "/apps/A.app/Runner\0".into()),
            (5, "/bin/arm64host\0/apps/B.app/Run\0/apps/A.app/Run\0".into()),
            (6, String::new()),
            (7, "/bin/arm64host\0\0/apps/A.app/Run\0".into()),
            (8, "/apps/C.app/arm64host\0--flag\0".into()),
        ];
        let app = |path: &str| json!({"Path": path, "CFBundleExecutable": "Run"});
        assert_eq!(app_pids(&app("/private/Volumes/SystemRoot/apps/A.app"), &cmds), [1, 2]);
        assert_eq!(app_pids(&app("/apps/B.app"), &cmds), [3, 5]);
        assert_eq!(app_pids(&json!({"Path": "/apps/C.app", "CFBundleExecutable": "arm64host"}), &cmds), [8]);
        assert!(app_pids(&app(""), &cmds).is_empty());
        assert!(app_pids(&json!({"Path": "/apps/A.app"}), &cmds).is_empty());
    }

    #[test]
    fn scan_rows_give_the_process_identity() {
        // launch checks and kill_app make a ProcId from a scan row: its start must be the one ProcId reads (ProcId's
        // own checks, a reused pid and a zombie, are boot::proc's tests)
        let pid = std::process::id();
        assert_eq!(Some(ProcId { pid, start: scan()[&pid].start }), ProcId::of(pid));
    }

    #[test]
    fn cpu_uses_elapsed_time_and_the_same_process() {
        let now = Instant::now();
        let row = |start, ticks, ms| Row {
            ppid: 1,
            comm: String::new(),
            ticks,
            sampled: now + Duration::from_millis(ms),
            start,
            state: 'R',
        };
        let before = row(12, 50, 0);
        // 30 ticks at 100 Hz over 600 ms, including time spent matching apps before the 300 ms sleep.
        assert_eq!(row(12, 80, 600).cpu_since(&before, 100.0), Some(50.0));
        assert_eq!(row(12, 140, 600).cpu_since(&before, 100.0), Some(150.0));
        assert_eq!(row(13, 80, 600).cpu_since(&before, 100.0), None);
        assert_eq!(row(12, 49, 600).cpu_since(&before, 100.0), Some(0.0));
        assert_eq!(before.cpu_since(&before, 100.0), Some(0.0));
    }

    #[test]
    fn suspended_or_hung() {
        // a reader that does not answer: suspended only with RunningBoard's mark of this process
        assert_eq!(unanswered(true), "suspended");
        assert_eq!(unanswered(false), "not responding (no thread answers: hung, or held by a debugger)");
        // a mark made after the process started is its own; one from before is an earlier process's (a reused pid)
        assert!(marked_now(Some(1000.0), 990.0));
        assert!(marked_now(Some(999.5), 1000.0));
        assert!(!marked_now(Some(900.0), 1000.0));
        assert!(!marked_now(None, 1000.0));
    }

    #[test]
    fn exit_lines() {
        let log = "2026-11-25 13:43:07.474116 (user/1000/UIKitApplication:com.x.a[2957][rb-legacy] [1853]) <Notice>: Successfully spawned a[1853]\n\
2026-11-25 13:43:15.140071 (user/1000/UIKitApplication:com.x.a[2957][rb-legacy] [1853]) <Notice>: exited due to SIGKILL, ran for 12276414149556ms\n\
2026-11-25 13:50:01.000001 (user/1000/UIKitApplication:com.x.a[2958][rb-legacy] [1900]) <Notice>: exited due to exit(3), ran for 5ms\n\
2026-11-25 13:51:01.000001 (user/1000/UIKitApplication:com.x.ab[2959][rb-legacy] [1901]) <Notice>: exited due to SIGABRT | sent by x86forms[1901], ran for 9ms\n";
        let e = last_exit_in(log, "com.x.a").unwrap();
        assert_eq!(e.how, "exit(3)");
        assert_eq!(e.when, "2026-11-25 13:50:01.000001");
        assert_eq!(last_exit_in(log, "com.x.ab").unwrap().how, "SIGABRT | sent by x86forms[1901]");
        assert!(last_exit_in(log, "com.x").is_none());
        assert_eq!(linux_path("/Volumes/SystemRoot/srv/x/a.app"), "/srv/x/a.app");
        assert_eq!(linux_path("/Applications/A.app"), "/Applications/A.app");
        assert_eq!(line_pid("2026-11-25 13:43:15.140071 (user/1000/UIKitApplication:com.x.a[2957][rb-legacy] [1853]) <Notice>: exited due to SIGKILL"), Some(1853));
        assert_eq!(
            abort_line("x\n[a64] _abort_with_payload: namespace 6 code 0x4: Symbol not found: _x86sim_no_such_symbol | Referenced from: /x (lr 0x1234)\n").as_deref(),
            Some("dyld: Symbol not found: _x86sim_no_such_symbol | Referenced from: /x")
        );
        assert_eq!(abort_line("2026-11-25T13:00:00Z abort_with_reason namespace 1 code 0x2a: test abort\n").as_deref(), Some("namespace 1 code 0x2a: test abort"));
        assert_eq!(
            abort_line("_abort_with_payload: namespace 6 code 0x4: x (lr 0x1)\ntranslator fatal: dynarmic assertion failed: !conf.shared_translations: dynarmic: shared code cache full (67108864 bytes)\nSIGABRT (code -6 pid 7) on tid 7\n").as_deref(),
            Some("translator: dynarmic assertion failed: !conf.shared_translations: dynarmic: shared code cache full (67108864 bytes)")
        );
        assert_eq!(
            abort_line("jitcache: loaded\nguest fault at pc 0x1e674be84 cache (signal 11): no guest handler, killing pid 1944\n").as_deref(),
            Some("translator: guest fault at pc 0x1e674be84 cache (signal 11): no guest handler, killing pid 1944")
        );
        assert_eq!(
            abort_line("signal 11 sent by pid 0 (code 0), no guest action: default action\n").as_deref(),
            Some("translator: signal 11 sent by pid 0 (code 0), no guest action: default action")
        );
        assert_eq!(abort_line("fatal native fault (rip not in JIT code): killing pid 7\n").as_deref(), Some("translator: fatal native fault (rip not in JIT code): killing pid 7"));
    }

    /// a pooled phone handed on after an "apps" reset keeps its boot and launchd's log: the last holder's crash of an
    /// app is not the next holder's last exit of the same app (the mark is made at the reset)
    #[test]
    fn exits_since_the_pool_reset() {
        let held = "2026-12-12 22:06:10.000001 (user/501/UIKitApplication:com.x.a[1a2b][rb-legacy] [5101]) <Notice>: Successfully spawned a[5101]\n\
2026-12-12 22:06:28.000001 (user/501/UIKitApplication:com.x.a[1a2b][rb-legacy] [5101]) <Notice>: exited due to SIGABRT, ran for 14365ms\n";
        let mark = mark_of(held);
        // the whole log: the last holder's crash
        assert_eq!(last_exit_in(held, "com.x.a").unwrap().how, "SIGABRT");
        assert!(last_exit_in(since_mark(held, &mark), "com.x.a").is_none());
        // the new holder's own run of the app
        let now = format!("{held}2026-12-12 22:30:00.000001 (user/501/UIKitApplication:com.x.a[3c4d][rb-legacy] [5300]) <Notice>: exited due to exit(3), ran for 5ms\n");
        assert_eq!(last_exit_in(since_mark(&now, &mark), "com.x.a").unwrap().how, "exit(3)");
        // a line launchd was still writing at the reset is the last holder's
        let m = mark_of(&held[..held.len() - 10]);
        assert!(last_exit_in(since_mark(held, &m), "com.x.a").is_none());
        assert_eq!(last_exit_in(since_mark(&now, &m), "com.x.a").unwrap().how, "exit(3)");
        // another boot's log (or a rotated one: another first line), or no mark: all of it
        let boot = "2026-12-12 23:00:00.000001 (system/com.apple.x) <Notice>: Successfully spawned x[90]\n";
        assert_eq!(since_mark(boot, &mark), boot);
        assert_eq!(since_mark(held, ""), held);
        assert_eq!(since_mark(held, &mark_of("")), held);
        // the reset's mark waits while an app it uninstalled has no exit line for its last spawn yet
        assert!(!running_in(held, "com.x.a"));
        let spawned = held.lines().next().unwrap();
        assert!(running_in(spawned, "com.x.a") && !running_in(spawned, "com.x.ab"));
    }
}
