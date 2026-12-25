//! Recordings you start and stop: the screen (MCP `sim_record_video action=start|stop|status`, CLI `x86sim record`) and
//! the sound (MCP `sim_record_audio action=start|stop|status`, CLI `x86sim audio record start|stop|status`). The
//! recorder is `x86sim ctl simctl io recordVideo` (crate::simctl::record: simfb's frame ring to ffmpeg) or `x86sim audio
//! record --json` (share::audio::record_wav: simaudio's tap to a WAV), run in the background with --secs = max_secs;
//! stop sends it SIGTERM (to the process recorded at start, by pid and start time), which it takes as Ctrl-C: ffmpeg
//! finishes the file (moov atom), the audio recorder writes the WAV with what it has, and the recorder exits. One
//! recording of each kind per device; its state is a small JSON file in the scratch dir (record-<device id>.json,
//! record-audio-<device id>.json).
use crate::aot::{repo_root, scratch};
use crate::boot::proc::{Proc, ProcId};
use crate::instance::Instance;
use crate::json::Schema;
use crate::share::audio;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// What a recording records
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// the screen, an .mp4
    Video,
    /// the sound, a .wav
    Audio,
}

impl Kind {
    /// its files in the scratch dir: record-<prefix><device id>.json / .log
    fn prefix(self) -> &'static str {
        match self {
            Kind::Video => "",
            Kind::Audio => "audio-",
        }
    }

    fn tool(self) -> &'static str {
        match self {
            Kind::Video => "sim_record_video",
            Kind::Audio => "sim_record_audio",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Rec {
    pid: u32,
    /// the recorder's start time (ProcId): a pid reused since is never signalled. 0 in a state file from before it
    /// was kept: never ours
    #[serde(default)]
    start: u64,
    path: PathBuf,
    started: f64,
    max_secs: f64,
    log: PathBuf,
    /// where the recorder's answer goes (audio: its --json)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    out: Option<PathBuf>,
}

fn state_file(inst: &Instance, kind: Kind) -> PathBuf {
    scratch().join(format!("record-{}{}.json", kind.prefix(), inst.id))
}


/// Is the recorder still the process started for it (same pid and start time)
fn ours(r: &Rec) -> bool {
    r.start != 0 && ProcId { pid: r.pid, start: r.start }.alive()
}

fn load(inst: &Instance, kind: Kind) -> Option<Rec> {
    serde_json::from_slice(&std::fs::read(state_file(inst, kind)).ok()?).ok()
}

/// A recording's state (`x86sim record`, MCP sim_record_video action=start|stop|status; `x86sim audio record
/// start|status`, MCP sim_record_audio action=start|status); MCP sim_record_video secs=N: the finished file (stopped)
#[derive(Debug, Clone, Serialize, Default, schemars::JsonSchema)]
pub struct Recording {
    pub schema: Schema<1>,
    pub phone: String,
    /// the recorder is running
    pub recording: bool,
    /// it ended: stop's answer
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// the recorder's pid (start)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// the .mp4
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// its size so far
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// how long it has recorded
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// when it stops by itself
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_ms: Option<u64>,
    /// the finished video's frames
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    /// how many frames the phone showed that are not in the video
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lost_frames: Option<u64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

fn ms(secs: f64) -> Option<u64> {
    Some((secs * 1000.0).round() as u64)
}

fn file_info(inst: &Instance, p: &Path) -> Recording {
    Recording { phone: inst.name.clone(), path: Some(p.to_path_buf()), bytes: Some(std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)), ..Default::default() }
}

/// Starts recording the screen into `path` (an .mp4), at most `max_secs`; returns at once
pub fn start(inst: &Instance, path: &Path, max_secs: f64, codec: &str) -> Result<Recording> {
    anyhow::ensure!(matches!(codec, "h264" | "hevc"), "codec: h264 or hevc");
    spawn(inst, Kind::Video, path, max_secs, &["ctl", "simctl", "io", "recordVideo", "--codec", codec])
}

/// Starts recording the sound into `path` (a .wav), at most `max_secs`; returns at once
pub fn start_audio(inst: &Instance, path: &Path, max_secs: f64) -> Result<Recording> {
    anyhow::ensure!(audio::tap(inst).exists(), "{} plays no sound: it is not running", inst.name);
    spawn(inst, Kind::Audio, path, max_secs, &["audio", "record", "--json"])
}

/// The recorder `x86sim <args> --secs <max_secs> <path>` in the background, and its state file
fn spawn(inst: &Instance, kind: Kind, path: &Path, max_secs: f64, args: &[&str]) -> Result<Recording> {
    if let Some(r) = load(inst, kind).filter(ours) {
        bail!("{} is already being recorded into {} (pid {}): stop it first", inst.name, r.path.display(), r.pid);
    }
    anyhow::ensure!(!path.as_os_str().is_empty() && !path.to_string_lossy().starts_with('-'), "path: the file to write");
    let path = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).with_context(|| format!("{}", d.display()))?;
    }
    let max_secs = max_secs.clamp(1.0, audio::MAX_SECS);
    let log = scratch().join(format!("record-{}{}.log", kind.prefix(), inst.id));
    let err = std::fs::File::create(&log)?;
    // the audio recorder's answer (--json on stdout) apart from its log
    let out = (kind == Kind::Audio).then(|| scratch().join(format!("record-{}{}.out.json", kind.prefix(), inst.id)));
    let stdout = match &out {
        Some(o) => std::fs::File::create(o)?,
        None => err.try_clone()?,
    };
    let mut cmd = crate::aot::tool(args[0]);
    cmd.args(&args[1..]).args(["--secs", &max_secs.to_string()]).arg(&path);
    // this device, and its frame ring whatever the caller's environment says: an MCP server started from a shell that
    // sourced cli/lib/config.sh inherits the configured device's SIMFB_RING_LINUX
    cmd.env("X86SIM_DEVICE", &inst.dir).env("SIMFB_RING_LINUX", crate::ax::screen_ring(inst));
    cmd.current_dir(repo_root()).stdin(Stdio::null()).stdout(stdout).stderr(err);
    // its own session: an MCP server that exits does not take it along (it ends at max_secs, or at stop)
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("starting the recorder")?;
    let id = ProcId::of(child.id()).context("the recorder ended at once")?;
    let r = Rec { pid: id.pid, start: id.start, path: path.clone(), started: crate::now(), max_secs, log: log.clone(), out };
    // it says "recording" once it is fed (ffmpeg, the tap); a phone without frames fails at once
    let t0 = Instant::now();
    loop {
        if let Ok(Some(st)) = child.try_wait() {
            bail!("the recorder stopped ({st}): {}", std::fs::read_to_string(&log).unwrap_or_default().trim());
        }
        if std::fs::read_to_string(&log).unwrap_or_default().contains("recording") || t0.elapsed() > Duration::from_secs(5) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::fs::write(state_file(inst, kind), serde_json::to_vec(&r)?)?;
    // reap it in the background when it ends by itself (max_secs), so no zombie lingers in a long-lived server
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(Recording { phone: inst.name.clone(), recording: true, pid: Some(r.pid), path: Some(path), max_ms: ms(max_secs), ..Default::default() })
}

/// Where the recording is: running or not, how long so far, the file
pub fn status(inst: &Instance, kind: Kind) -> Result<Recording> {
    Ok(match load(inst, kind) {
        Some(r) => {
            let recording = ours(&r);
            let note = if recording { "" } else { "ended (max_secs reached, or stopped): stop answers the file" };
            Recording { recording, duration_ms: ms((crate::now() - r.started).min(r.max_secs)), max_ms: ms(r.max_secs), note: note.into(), ..file_info(inst, &r.path) }
        }
        None => Recording { phone: inst.name.clone(), ..Default::default() },
    })
}

/// Ends the recorder (SIGTERM, pinned to the process started for it) and waits for it to finish its file; the state
/// file goes
fn finish(inst: &Instance, kind: Kind) -> Result<Rec> {
    let Some(r) = load(inst, kind) else { bail!("{} is not being recorded ({} action=start)", inst.name, kind.tool()) };
    if ours(&r) {
        crate::boot::proc::end_if(&Proc(r.pid), |_| ours(&r));
        crate::boot::proc::wait_any(&[ProcId { pid: r.pid, start: r.start }], Duration::from_secs(60));
        anyhow::ensure!(!ours(&r), "the recorder (pid {}) did not finish within 60 s", r.pid);
    }
    let _ = std::fs::remove_file(state_file(inst, kind));
    Ok(r)
}

/// What the recorder reported: "x86sim: wrote <path> with <encoder> (<n> frames, <s> s, <n> lost)" (and the earlier
/// forms "... (<n> frames, <s> s)" and "... (<n> frames, <s> s, <encoder>)"), from the last parenthesis
fn wrote(line: &str) -> Option<Recording> {
    let l = line.strip_prefix("x86sim: wrote ")?;
    let inner = l[l.rfind('(')? + 1..].trim_end_matches(')');
    let field = |unit: &str| inner.split(", ").find_map(|f| f.strip_suffix(unit));
    let count = |unit| field(unit)?.parse().ok();
    Some(Recording { duration_ms: ms(field(" s")?.parse().ok()?), frames: count(" frames"), lost_frames: count(" lost"), ..Default::default() })
}

/// Stops the screen recording (ffmpeg finishes the file) and answers the file: path, length, size
pub fn stop(inst: &Instance) -> Result<Recording> {
    let r = finish(inst, Kind::Video)?;
    let log = std::fs::read_to_string(&r.log).unwrap_or_default();
    let w = log.lines().filter_map(wrote).next_back().unwrap_or_else(|| Recording { duration_ms: ms((crate::now() - r.started).min(r.max_secs)), ..Default::default() });
    let v = file_info(inst, &r.path);
    anyhow::ensure!(v.bytes.unwrap_or(0) > 0, "no video written: {}", log.trim());
    Ok(Recording { stopped: true, duration_ms: w.duration_ms, frames: w.frames, lost_frames: w.lost_frames, ..v })
}

/// Stops the sound recording (the recorder writes the WAV with what it has) and answers what `x86sim audio record
/// --json` does: the file, its length, levels and where there was sound
pub fn stop_audio(inst: &Instance) -> Result<audio::Recorded> {
    let r = finish(inst, Kind::Audio)?;
    let out = r.out.as_ref().and_then(|o| std::fs::read_to_string(o).ok()).unwrap_or_default();
    if let Some(o) = &r.out {
        let _ = std::fs::remove_file(o);
    }
    serde_json::from_str(&out).map_err(|_| anyhow::anyhow!("no sound written: {}", std::fs::read_to_string(&r.log).unwrap_or_default().trim()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn stop_reads_the_length_the_recorder_wrote() {
        let wrote = |l: &str| super::wrote(l).map(|w| (w.frames, w.duration_ms, w.lost_frames));
        assert_eq!(wrote("x86sim: wrote /x/out.mp4 with libx264 (117 frames, 1.9 s)"), Some((Some(117), Some(1900), None)));
        assert_eq!(wrote("x86sim: wrote /x/out.mp4 with libx264 (590 frames, 10.0 s, 2 lost)"), Some((Some(590), Some(10000), Some(2))));
        // a path with parentheses, and the earlier forms (before and with #384)
        assert_eq!(wrote("x86sim: wrote /x/a (2).mp4 with h264_nvenc (60 frames, 1.0 s)"), Some((Some(60), Some(1000), None)));
        assert_eq!(wrote("x86sim: wrote out.mp4 (117 frames, 1.9 s)"), Some((Some(117), Some(1900), None)));
        assert_eq!(wrote("x86sim: wrote out.mp4 (117 frames, 1.9 s, libx264)"), Some((Some(117), Some(1900), None)));
        assert_eq!(wrote("x86sim: recording out.mp4 (Ctrl-C to stop)"), None);
    }

    /// A recorder is its pid and start time: a reused pid, or a state file without the start, is never signalled; a
    /// stop ends the one started (SIGTERM), waits for it and removes the state file; each kind has its own
    #[test]
    fn stop_ends_only_its_own_recorder() {
        use super::*;
        let inst = crate::instance::load(&scratch().join(format!("device-a64-rectest{}", std::process::id())));
        std::fs::create_dir_all(scratch()).unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let id = ProcId::of(child.id()).unwrap();
        let rec = |start| Rec { pid: id.pid, start, path: "/nonexistent.wav".into(), started: crate::now(), max_secs: 30.0, log: "/nonexistent.log".into(), out: None };
        assert!(ours(&rec(id.start)) && !ours(&rec(id.start + 1)) && !ours(&rec(0)));
        assert_ne!(state_file(&inst, Kind::Video), state_file(&inst, Kind::Audio));
        // another start time: left alone
        std::fs::write(state_file(&inst, Kind::Audio), serde_json::to_vec(&rec(id.start + 1)).unwrap()).unwrap();
        finish(&inst, Kind::Audio).unwrap();
        assert!(id.alive() && !state_file(&inst, Kind::Audio).exists());
        // its own: ended
        std::fs::write(state_file(&inst, Kind::Audio), serde_json::to_vec(&rec(id.start)).unwrap()).unwrap();
        let reap = std::thread::spawn(move || child.wait());
        finish(&inst, Kind::Audio).unwrap();
        assert!(!reap.join().unwrap().unwrap().success());
        assert!(!state_file(&inst, Kind::Audio).exists());
        let e = finish(&inst, Kind::Audio).unwrap_err().to_string();
        assert!(e.contains("is not being recorded (sim_record_audio action=start)"), "{e}");
        assert!(!status(&inst, Kind::Video).unwrap().recording);
    }
}
