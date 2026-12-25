//! host/openurl, the com.x86sim.openurl job in a device (what CoreSimulatorBridge does in a Mac's simulator): it takes
//! one line at a time from the queue file <data>/tmp/x86sim-openurl, a URL to open ("app <bundle id>": an app), or a
//! request "req <id> <json>" whose answer is the line "result <id> <json>" in <data>/var/log/x86sim-openurl.log.
//! Clients stage their line in a file of their own and rename it in under <queue>.lock once the queue is empty: the
//! helper takes the file whole and removes it (two clients at once otherwise lost a request).
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub fn queue(data: &Path) -> PathBuf {
    data.join("tmp/x86sim-openurl")
}

pub fn log(data: &Path) -> PathBuf {
    data.join("var/log/x86sim-openurl.log")
}

/// Puts `line` (no newline) in the device's queue: waits up to 10 s for an earlier one to be taken
fn put(data: &Path, staging_tag: &str, line: &str) -> std::io::Result<()> {
    let q = queue(data);
    let staging = PathBuf::from(format!("{}.new.{staging_tag}", q.display()));
    std::fs::write(&staging, format!("{line}\n"))?;
    let lock = std::fs::OpenOptions::new().create(true).append(true).open(format!("{}.lock", q.display()))?;
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
    for _ in 0..100 {
        if !q.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let r = std::fs::rename(&staging, &q);
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) };
    if r.is_ok() {
        wake(&q);
    }
    r
}

/// A retail device's openurl waits for a byte in the FIFO <queue>.wake (a real iOS has no inotify for it to watch the
/// queue with: host/openurl); a simulator's has none. Not waited for: no reader is no wake.
fn wake(q: &Path) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(mut w) = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(format!("{}.wake", q.display())) {
        let _ = w.write_all(b"1");
    }
}

/// Opens a URL as `simctl openurl` does ("app <bundle id>": an app, also one the home screen doesn't show)
pub fn enqueue(data: &Path, line: &str) -> std::io::Result<()> {
    put(data, &std::process::id().to_string(), line)
}

/// Snapshot the end before publishing a request. A warm device can have a long history
/// of app installs and JSON replies. Only consume appended bytes, including across wakes.
pub(crate) struct Answers {
    path: PathBuf,
    pos: u64,
    line: Vec<u8>,
}

impl Answers {
    pub(crate) fn new(data: &Path) -> Self {
        let path = log(data);
        let pos = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Self { path, pos, line: vec![] }
    }

    fn scan<T>(&mut self, parse: &impl Fn(&str) -> Option<T>) -> Option<T> {
        let mut f = std::fs::File::open(&self.path).ok()?;
        let len = f.metadata().ok()?.len();
        if len < self.pos {
            self.pos = 0;
            self.line.clear();
        }
        if len == self.pos {
            return None;
        }
        let mut b = vec![];
        f.seek(SeekFrom::Start(self.pos)).ok()?;
        f.take(len - self.pos).read_to_end(&mut b).ok()?;
        self.pos += b.len() as u64;
        // whole lines only: an install's "<bid>: " alone is not its answer, "failed ..." may be in the next write
        let lines = crate::logs::complete_lines(&mut self.line, &b);
        lines.split_inclusive(|&c| c == b'\n').find_map(|l| parse(String::from_utf8_lossy(l).trim_end_matches(['\r', '\n'])))
    }

    pub(crate) fn wait<T>(mut self, timeout: Duration, parse: impl Fn(&str) -> Option<T>) -> Option<T> {
        let end = Instant::now() + timeout;
        // Arm before the first read: even a reply already written or arriving during that
        // read is covered. A bounded fallback covers a missing log, lost events and rotation.
        let mut watch = watch_log(&self.path);
        let mut delay = Duration::from_millis(10);
        loop {
            if let Some(answer) = self.scan(&parse) {
                return Some(answer);
            }
            let left = end.checked_duration_since(Instant::now())?;
            if let Some(fd) = &mut watch {
                let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                let ms = left.as_millis().clamp(1, 500) as i32;
                // SAFETY: p is one writable entry; fd stays open for the call.
                let n = unsafe { libc::poll(&mut p, 1, ms) };
                if n < 0 || (n > 0 && !matches!(fd.read(&mut [0; 4096]), Ok(1..))) {
                    watch = None;
                }
            } else {
                std::thread::sleep(delay.min(left));
                delay = (delay * 2).min(Duration::from_millis(200));
            }
        }
    }
}

fn watch_log(path: &Path) -> Option<std::fs::File> {
    use std::os::fd::FromRawFd;
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: on success the returned descriptor is fresh, owned by the File below.
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if fd < 0 {
        return None;
    }
    let f = unsafe { std::fs::File::from_raw_fd(fd) };
    // SAFETY: both fd and the NUL-terminated name are live for this call.
    let wd = unsafe { libc::inotify_add_watch(fd, name.as_ptr(), libc::IN_MODIFY) };
    (wd >= 0).then_some(f)
}

/// One request (`cmd` plus the fields of `kw`, an object) and its answer; None when none came in `timeout`.
/// The helper writes and flushes one line, the same as for installs.
pub fn request(data: &Path, cmd: &str, kw: &Value, timeout: Duration) -> std::io::Result<Option<Value>> {
    let mut req = kw.as_object().cloned().unwrap_or_default();
    req.insert("cmd".into(), Value::String(cmd.into()));
    let rid = crate::share::random_token()[..12].to_string();
    let answers = Answers::new(data);
    put(data, &format!("{}.{rid}", std::process::id()), &format!("req {rid} {}", Value::Object(req)))?;
    let key = format!("result {rid} ");
    Ok(answers.wait(timeout, |line| serde_json::from_str(line.strip_prefix(&key)?).ok()))
}

/// The environment of an app whose os_log goes to <data>/var/log/oslog.<executable>.<pid>.log: libsimshim's os_log
/// formatter (host/simshim/diag/oslogdiag.m) turns on for X86SIM_OSLOG, without logd or diagnosticd
pub fn oslog_env(data: &Path) -> serde_json::Map<String, Value> {
    oslog_env_in(&format!("{}{}", crate::rundir::DARLING_VIEW, data.join("var/log").display()))
}

/// [`oslog_env`] with the folder as the device sees it
pub fn oslog_env_in(dir: &str) -> serde_json::Map<String, Value> {
    [("X86SIM_OSLOG".to_string(), Value::from("all")), ("X86SIM_OSLOG_DIR".to_string(), Value::from(dir))].into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_only_parse_new_complete_lines_once() {
        use std::io::Write;
        let data = std::env::temp_dir().join(format!("x86sim-answers-{}", std::process::id()));
        std::fs::create_dir_all(data.join("var/log")).unwrap();
        let mut f = std::fs::File::create(log(&data)).unwrap();
        writeln!(f, "uninstall example: ok").unwrap();
        let mut answers = Answers::new(&data);
        let count = std::cell::Cell::new(0);
        let parse = |l: &str| {
            count.set(count.get() + 1);
            l.strip_prefix("uninstall example: ").map(String::from)
        };
        write!(f, "other client\nuninstall example: ").unwrap();
        assert_eq!(answers.scan(&parse), None);
        assert_eq!(answers.scan(&parse), None);
        assert_eq!(count.get(), 1);
        f.write_all(b"failed \xc3").unwrap();
        assert_eq!(answers.scan(&parse), None);
        f.write_all(b"\xa9\r\n").unwrap();
        assert_eq!(answers.scan(&parse).as_deref(), Some("failed é"));
        assert_eq!(count.get(), 2);
        std::fs::write(log(&data), "uninstall example: ok\n").unwrap();
        assert_eq!(answers.scan(&parse).as_deref(), Some("ok"));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn missing_log_can_still_deliver_a_reply() {
        let data = std::env::temp_dir().join(format!("x86sim-late-log-{}", std::process::id()));
        std::fs::create_dir_all(data.join("var/log")).unwrap();
        let answers = Answers::new(&data);
        assert!(watch_log(&answers.path).is_none());
        let path = log(&data);
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            std::fs::write(path, "other\nresult tag 42\n").unwrap();
        });
        assert_eq!(answers.wait(Duration::from_secs(5), |l| l.strip_prefix("result tag ")?.parse::<u32>().ok()), Some(42));
        writer.join().unwrap();
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn request_round_trip() {
        // a stand-in helper: takes the queued request, answers it in the log
        let t = std::env::temp_dir().join(format!("x86sim-openurl-{}", std::process::id()));
        std::fs::create_dir_all(t.join("tmp")).unwrap();
        std::fs::create_dir_all(t.join("var/log")).unwrap();
        std::fs::write(log(&t), "result old {}\n").unwrap();
        let data = t.clone();
        let helper = std::thread::spawn(move || {
            let q = queue(&data);
            for _ in 0..200 {
                if let Ok(l) = std::fs::read_to_string(&q) {
                    std::fs::remove_file(&q).unwrap();
                    let mut it = l.trim_end().splitn(3, ' ');
                    assert_eq!(it.next(), Some("req"));
                    let rid = it.next().unwrap().to_string();
                    let v: Value = serde_json::from_str(it.next().unwrap()).unwrap();
                    use std::io::Write;
                    let mut f = std::fs::OpenOptions::new().append(true).open(log(&data)).unwrap();
                    writeln!(f, "result {rid} {}", serde_json::json!({"ok": true, "echo": v})).unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let r = request(&t, "ui", &serde_json::json!({"what": "appearance"}), Duration::from_secs(5)).unwrap().unwrap();
        helper.join().unwrap();
        assert_eq!(r["echo"], serde_json::json!({"cmd": "ui", "what": "appearance"}));
        // nobody answers: None in time
        assert!(request(&t, "ui", &serde_json::json!({}), Duration::from_millis(300)).unwrap().is_none());
        std::fs::remove_dir_all(&t).unwrap();
    }
}
