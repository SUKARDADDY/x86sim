//! x86sim ctl simctl: simctl's developer commands for the configured device (core simctl.rs)
use super::{catch, stopped};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{json, Map, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use x86sim_core::simctl::{self as sc, Dev};

/// K=V
fn kv(s: &str) -> Result<(String, String), String> {
    s.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).ok_or_else(|| format!("{s}: not K=V"))
}

#[derive(Parser)]
enum Cmd {
    /// One host/openurl request and its answer (JSON), for host/ideagent
    #[command(name = "_request", hide = true)]
    Request {
        cmd: String,
        #[arg(default_value = "{}")]
        kw: String,
        #[arg(long, default_value_t = 60.0)]
        timeout: f64,
    },
    /// An .app, .ipa, .xcarchive, .zip, .tar(.gz) or http(s) URL (a device build is made a simulator app first)
    Install {
        app: String,
    },
    Uninstall {
        bundle: String,
    },
    /// A program run in the device: its output and exit status (SIMCTL_CHILD_* variables passed on)
    Spawn {
        #[arg(long, value_parser = kv)]
        env: Vec<(String, String)>,
        #[arg(long, default_value_t = 120.0)]
        timeout: f64,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true, value_name = "PROGRAM [ARGS]")]
        cmd: Vec<String>,
    },
    /// Opens an app (SIMCTL_CHILD_NAME=value here: NAME=value in its environment)
    Launch {
        /// stream the app's stdout / stderr here until Ctrl-C, --console-secs or the app's exit
        #[arg(long, overrides_with = "console_pty")]
        console: bool,
        /// as --console, through a pseudo-terminal (the app's stdout / stderr are a tty)
        #[arg(long, overrides_with = "console")]
        console_pty: bool,
        #[arg(long)]
        console_secs: Option<f64>,
        #[arg(long)]
        stdout: Option<String>,
        #[arg(long)]
        stderr: Option<String>,
        #[arg(short = 'w', long)]
        wait_for_debugger: bool,
        #[arg(long)]
        terminate_running_process: bool,
        /// the app's os_log to <data>/var/log/oslog.<executable>.<pid>.log (x86sim log stream)
        #[arg(long)]
        oslog: bool,
        #[arg(long, value_parser = kv)]
        env: Vec<(String, String)>,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true, value_name = "BUNDLE_ID [ARGS]")]
        cmd: Vec<String>,
    },
    Terminate {
        bundle: String,
    },
    #[command(name = "get_app_container")]
    GetAppContainer {
        bundle: String,
        /// app, data, groups or a group id
        #[arg(default_value = "app")]
        kind: String,
    },
    Listapps {
        #[arg(long)]
        json: bool,
    },
    /// A simulated remote notification: [BUNDLE_ID] PAYLOAD.json (- for stdin; no bundle id: the payload's
    /// "Simulator Target Bundle")
    Push {
        #[arg(num_args = 1..=2, required = true)]
        args: Vec<String>,
    },
    Pidof {
        bundle: String,
    },
    /// set <lat>,<lon> | clear | list | run <scenario> | start|run [--speed=] [--distance=|--interval=] <lat>,<lon>...
    Location {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// grant|revoke|reset <service> [<bundle id>]
    Privacy {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Images and videos into the Photos library
    Addmedia {
        #[arg(required = true)]
        files: Vec<String>,
    },
    /// stream: the device's os_log as it comes, as its own `log stream` prints it (--app: the app relaunched with its
    /// os_log formatted into a file by libsimshim); show: what logd stored (`log show`, the last 10 minutes)
    Log {
        #[arg(value_parser = ["stream", "show"])]
        what: String,
        #[arg(long)]
        app: Option<String>,
        /// a process name or pid
        #[arg(long)]
        process: Option<String>,
        /// only messages containing this text
        #[arg(long = "match")]
        matching: Option<String>,
        /// the lowest message type shown
        #[arg(long, value_parser = ["default", "info", "debug"])]
        level: Option<String>,
        #[arg(long, value_parser = ["default", "compact", "json", "ndjson", "syslog"])]
        style: Option<String>,
        /// show: how far back (30s, 5m, 2h, 1d, boot; default 10m)
        #[arg(long)]
        last: Option<String>,
    },
    Io {
        #[command(subcommand)]
        cmd: IoCmd,
    },
    /// The app's information, as simctl appinfo prints it
    Appinfo {
        bundle: String,
    },
    /// The app's data container replaced by an .xcappdata package's AppData
    #[command(name = "install_app_data")]
    InstallAppData {
        path: String,
    },
    #[command(name = "icloud_sync")]
    IcloudSync,
}

#[derive(Subcommand)]
enum IoCmd {
    Screenshot {
        #[arg(default_value = "screenshot.png")]
        out: String,
    },
    /// Until Ctrl-C, SIGTERM or --secs
    #[command(name = "recordVideo")]
    RecordVideo {
        #[arg(long, default_value = "h264", value_parser = ["h264", "hevc"])]
        codec: String,
        #[arg(long)]
        secs: Option<f64>,
        out: PathBuf,
    },
}

/// A line on stdout, flushed; a reader that went away (`| head`) ends us quietly
fn out(s: &str) {
    out_bytes(format!("{s}\n").as_bytes());
}

fn out_bytes(b: &[u8]) {
    let mut o = std::io::stdout().lock();
    if o.write_all(b).and_then(|_| o.flush()).is_err() {
        std::process::exit(1);
    }
}

pub fn main(a: Vec<String>) -> Result<i32> {
    let dev = Dev::configured();
    let mut env = Map::new();
    match super::parse("x86sim", a) {
        Cmd::Request { cmd, kw, timeout } => out(&sc::request(&dev, &cmd, serde_json::from_str(&kw)?, timeout.ceil().max(1.0) as u64)?.to_string()),
        Cmd::Install { app } => {
            if !app.starts_with("http://") && !app.starts_with("https://") && !Path::new(&app).exists() {
                return Err(x86sim_core::exit::fail(2, format!("x86sim install: {app}: no such file")));
            }
            let i = x86sim_core::apps::install_at(&dev.dir, app.trim_end_matches('/'))?;
            i.converted.iter().flat_map(|p| &p.notes).for_each(|n| eprintln!("devapp: {n}"));
            i.notes.iter().for_each(|n| eprintln!("x86sim install: {n}"));
            out(&i.answer)
        }
        Cmd::Uninstall { bundle } => out(&x86sim_core::apps::uninstall_at(&dev.dir, &bundle)?),
        Cmd::Spawn { env: e, timeout, cmd } => {
            env.extend(e.into_iter().map(|(k, v)| (k, json!(v))));
            sc::simctl_child_env(&mut env);
            let st = sc::spawn(&dev, &cmd[0], &cmd[1..], &env, timeout, &mut |b| out_bytes(b), &mut |l| eprintln!("{l}"))?;
            return Ok(sc::spawn_exit(st));
        }
        Cmd::Launch { console, console_pty, console_secs, stdout, stderr, wait_for_debugger, terminate_running_process, oslog, env: e, cmd } => {
            let mut l = sc::Launch { bundle: cmd[0].clone(), args: cmd[1..].to_vec(), stdout, stderr, wait_for_debugger, terminate: terminate_running_process, ..Default::default() };
            l.env.extend(e.into_iter().map(|(k, v)| (k, json!(v))));
            sc::simctl_child_env(&mut l.env);
            if oslog {
                l.env.extend(sc::oslog_env(&dev));
            }
            launch(&dev, l, console, console_pty, console_secs)?;
        }
        Cmd::Terminate { bundle } => sc::terminate(&dev, &bundle)?,
        Cmd::GetAppContainer { bundle, kind } => sc::container(&dev, &bundle, &kind)?.iter().for_each(|l| out(l)),
        Cmd::Listapps { json: true } => out(&serde_json::to_string_pretty(&sc::Apps { phone: x86sim_core::instance::load(&dev.dir).name, apps: sc::listapps(&dev)?, ..Default::default() })?),
        Cmd::Listapps { json: false } => out_bytes(sc::listapps_text(&sc::listapps(&dev)?).as_bytes()),
        Cmd::Push { args } => {
            let (bid, src) = if args.len() == 2 { (Some(args[0].as_str()), &args[1]) } else { (None, &args[0]) };
            let mut text = vec![];
            if src == "-" { std::io::stdin().read_to_end(&mut text).map(|_| ()) } else { std::fs::read(src).map(|b| text = b) }.with_context(|| format!("x86sim push: {src}"))?;
            let payload: Value = serde_json::from_slice(&text).with_context(|| format!("x86sim push: {src}: not JSON"))?;
            out(&sc::push(&dev, bid, &payload)?);
        }
        Cmd::Pidof { bundle } => out(&sc::pidof(&dev, &bundle, 0.0)?.with_context(|| format!("x86sim pidof: {bundle} is not running"))?.to_string()),
        Cmd::Location { args } => {
            if let Some(t) = sc::location_cmd(&dev, &args, &mut std::io::stdin())? {
                out(&t);
            }
        }
        Cmd::Privacy { args } => sc::privacy_cmd(&dev, &args)?,
        Cmd::Addmedia { files } => out(&format!("x86sim addmedia: added {}", sc::addmedia(&dev, &files)?)),
        Cmd::Log { what, app, mut process, matching, level, style, last } => {
            if let Some(bid) = &app {
                if process.is_none() {
                    process = sc::app_info(&dev, bid)?["CFBundleExecutable"].as_str().map(String::from);
                }
            }
            let q = sc::LogQuery { process: process.clone(), matching: matching.clone(), level, style, last };
            catch(&[libc::SIGINT, libc::SIGTERM]);
            // a reader that went away (`| head`) stops us as Ctrl-C does: the device's `log` must be ended, not left
            // running in the phone, so a write to a closed pipe has to fail rather than end us by SIGPIPE (the CLI keeps
            // its default action) or exit on the spot (out_bytes)
            // SAFETY: signal() with SIG_IGN, for the rest of this command
            unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
            let gone = std::cell::Cell::new(false);
            let stop = || stopped() || gone.get();
            let mut put = |b: &[u8]| {
                let mut o = std::io::stdout().lock();
                if o.write_all(b).and_then(|_| o.flush()).is_err() {
                    gone.set(true);
                }
            };
            if what == "show" {
                // an app's (--app): what its executable logged
                let st = sc::device_log(&dev, &q.args(true), &mut put, &mut |l| eprintln!("{l}"), &stop)?;
                return Ok(st.map_or(0, |s| sc::spawn_exit(Some(s))));
            }
            // stream --app: relaunched with its os_log to a file (not to logd: only the file has it); else the device's
            // own log stream, and the files of apps launched with --oslog
            let device = match &app {
                Some(bid) => {
                    let r = sc::relaunch_with_oslog(&dev, bid)?;
                    eprintln!("x86sim: {bid} relaunched with os_log to a file (pid {})", r["pid"]);
                    None
                }
                None => Some(&q),
            };
            sc::log_stream(&dev, process.as_deref(), matching.as_deref(), device, &mut |l| put(format!("{l}\n").as_bytes()), &mut |l| eprintln!("{l}"), &stop)?;
        }
        Cmd::Io { cmd: IoCmd::Screenshot { out: o } } => {
            sc::screenshot(&sc::device_ring(&dev), Path::new(&o))?;
            out(&o);
        }
        Cmd::Io { cmd: IoCmd::RecordVideo { codec, secs, out } } => {
            catch(&[libc::SIGINT, libc::SIGTERM]);
            // SAFETY: signal() with SIG_IGN, for the rest of this command (sc::record)
            unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
            sc::record(&sc::device_ring(&dev), &dev.dir, &out, &sc::Record { codec, secs }, &stopped, &mut |l| eprintln!("{l}"))?;
        }
        Cmd::Appinfo { bundle } => out(&sc::appinfo(&dev, &bundle)?),
        Cmd::InstallAppData { path } => sc::install_app_data(&dev, &path)?,
        Cmd::IcloudSync => sc::icloud_sync(&dev)?,
    }
    Ok(0)
}

/// simctl launch, then its --console / --console-pty streaming
fn launch(dev: &Dev, mut l: sc::Launch, console: bool, pty: bool, secs: Option<f64>) -> Result<()> {
    if pty {
        // the app's stdout and stderr: a Linux pty's slave, opened by path through the container's view of the root
        let (mut m, mut s) = (-1, -1);
        // SAFETY: plain libc calls on the descriptors openpty gives
        let name = unsafe {
            anyhow::ensure!(libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) == 0, "x86sim launch: openpty: {}", std::io::Error::last_os_error());
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(s, &mut t);
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(s, libc::TCSAFLUSH, &t);
            std::ffi::CStr::from_ptr(libc::ttyname(s)).to_string_lossy().into_owned()
        };
        let p = format!("{}{name}", sc::DVIEW);
        (l.stdout, l.stderr) = (Some(p.clone()), Some(p));
        let pid = announce(&l, sc::launch(dev, &l)?);
        // SAFETY: the app holds its own slave now
        unsafe { libc::close(s) };
        follow(dev, pid, secs, || relay_pty(m));
        return Ok(());
    }
    let mut files = vec![];
    if console {
        // FrontBoard takes file paths (as the Bridge's __StandardOutPath): the app writes files in the device's tmp,
        // which we follow. New ones for each launch: an instance still running (--terminate-running-process ends it
        // only after the launch answers) keeps writing to its own, not into this launch's console.
        let d = dev.data().join("tmp/x86sim-console");
        std::fs::create_dir_all(&d)?;
        let name = format!("{}.{}", l.bundle, sc::rand_hex(8));
        for (s, to_out) in [("stdout", true), ("stderr", false)] {
            let p = d.join(format!("{name}.{s}"));
            std::fs::File::create(&p).with_context(|| format!("x86sim launch: {}", p.display()))?;
            let rel = Some(format!("tmp/x86sim-console/{name}.{s}"));
            if to_out {
                l.stdout = rel
            } else {
                l.stderr = rel
            }
            files.push((p, to_out, 0u64));
        }
    }
    let launched = sc::launch(dev, &l);
    if let Ok(pid) = &launched {
        let pid = announce(&l, *pid);
        if console {
            follow(dev, pid, secs, || copy_new(&mut files));
        }
    }
    // (an app still running writes on into its unlinked files)
    for (p, ..) in &files {
        let _ = std::fs::remove_file(p);
    }
    launched.map(|_| ())
}

fn announce(l: &sc::Launch, pid: i64) -> i64 {
    out(&format!("{}: {pid}", l.bundle));
    if l.wait_for_debugger {
        eprintln!("x86sim: {} waits for a debugger (pid {pid}); see README: Debugging", l.bundle);
    }
    pid
}

/// Runs `step` (it copies what came; false: the stream ended) until Ctrl-C, `secs` (0: no limit) or the app's exit
/// (checked every 2 s; then 0.5 s more for the rest)
fn follow(dev: &Dev, pid: i64, secs: Option<f64>, mut step: impl FnMut() -> bool) {
    let watch = sc::AppWatch::default();
    catch(&[libc::SIGINT]);
    let mut until = secs.filter(|s| *s != 0.0).map(|s| Instant::now() + Duration::from_secs_f64(s.max(0.0)));
    let mut checked = Instant::now();
    while !stopped() && until.is_none_or(|u| Instant::now() < u) && step() {
        if pid > 0 && checked.elapsed() > Duration::from_secs(2) {
            checked = Instant::now();
            if !watch.follows(dev, pid) {
                until = Some(until.map_or(Instant::now(), |u| u.min(Instant::now())) + Duration::from_millis(500));
            }
        }
    }
}

/// What the app wrote to the pty since the last call (waits up to 0.5 s); false once no process has the slave open
fn relay_pty(master: i32) -> bool {
    let mut pfd = libc::pollfd { fd: master, events: libc::POLLIN, revents: 0 };
    let mut buf = [0u8; 65536];
    // SAFETY: plain libc calls on our descriptor and buffer
    unsafe {
        if libc::poll(&mut pfd, 1, 500) <= 0 {
            return true;
        }
        let r = libc::read(master, buf.as_mut_ptr() as *mut libc::c_void, buf.len());
        if r > 0 {
            out_bytes(&buf[..r as usize]);
        }
        r > 0 || std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
    }
}

/// tail -F of the console files to our stdout / stderr, a round every 0.2 s
fn copy_new(files: &mut [(PathBuf, bool, u64)]) -> bool {
    for (p, to_out, pos) in files.iter_mut() {
        let mut b = vec![];
        if let Ok(mut f) = std::fs::File::open(&*p) {
            use std::io::{Seek, SeekFrom};
            let _ = f.seek(SeekFrom::Start(*pos)).and_then(|_| f.read_to_end(&mut b));
        }
        *pos += b.len() as u64;
        if *to_out {
            out_bytes(&b);
        } else {
            let _ = std::io::stderr().write_all(&b);
        }
    }
    std::thread::sleep(Duration::from_millis(200));
    true
}
