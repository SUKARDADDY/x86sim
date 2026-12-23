//! First-run setup (the AppImage's wizard, docs/RELEASE.md): host checks, the one privileged step (Darling into
//! /opt/x86sim, bin/darling setuid root), an iOS runtime (downloaded from Apple, or one already on disk linked in),
//! and the setup state. In a checkout (no X86SIM_APP) the same checks run against the repo's darling-prefix.
use crate::aot::{repo_root, scratch};
use anyhow::{Context, Result};
use std::ffi::CStr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The iOS build the wizard offers first (the runtime everything is tested on)
pub const DEFAULT_BUILD: &str = "24B8117";
pub const DEFAULT_VERSION: &str = "27.2";
/// free space a download needs: the 8 GB archive, the decrypted image and the ~23 GB unpacked tree side by side
pub const DOWNLOAD_NEED_GB: f64 = 45.0;
/// /opt/x86sim/darling: the install prefix the release's Darling is built with (build/release/build.sh)
pub const OPT_DARLING: &str = "/opt/x86sim/darling";
/// Host libraries Darling's iokitd needs to start (its CMakeLists.txt: X11, XRandR, Xext). Darling's wrappers dlopen
/// them, so `ldd` names none; without one iokitd aborts and the phone stalls before Home.
const IOKITD_LIBS: [&CStr; 3] = [c"libX11.so.6", c"libXrandr.so.2", c"libXext.so.6"];

fn loads(lib: &CStr) -> bool {
    unsafe { !libc::dlopen(lib.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL).is_null() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Ok,
    Warn,
    Fail,
}

/// `x86sim aot setup check --json`: what the first-run setup still needs
#[derive(Debug, Clone, Default, serde::Serialize, schemars::JsonSchema)]
pub struct Checks {
    pub schema: crate::json::Schema<1>,
    /// x86Sim's version
    pub version: String,
    /// the checkout / data folder
    pub data: std::path::PathBuf,
    pub checks: Vec<Check>,
    /// setup has something to do
    pub needed: bool,
}

#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct Check {
    pub name: &'static str,
    pub level: Level,
    pub detail: String,
    /// what to do about it (empty when nothing)
    pub fix: String,
}

pub(crate) fn check(name: &'static str, level: Level, detail: impl Into<String>, fix: impl Into<String>) -> Check {
    Check { name, level, detail: detail.into(), fix: fix.into() }
}

/// Running from the AppImage (its AppRun sets X86SIM_APP to the payload copy in the data dir)
pub fn appimage() -> Option<PathBuf> {
    std::env::var_os("X86SIM_APP").map(PathBuf::from)
}

/// The AppImage runtime (type 2) leaves two descriptors open for AppRun, and so for everything it starts: the read
/// end of its keepalive pipe (its FUSE server unmounts the AppImage and exits once every copy of that end is closed)
/// and fd 1023 on the mount point. Neither is close-on-exec, so a phone a CLI call booted (a detached boot and its
/// container, a pool worker, a hub started in the background) kept that call's FUSE server and mount for as long as
/// it ran: dozens of mounts on a busy host, each server named after a CLI call long gone, and ending one ("a leaked
/// `pool take`") took the mount from under the phone (#296). Everything runs from the payload AppRun copied out
/// (X86SIM_APP), so both are made close-on-exec here, first thing: this process keeps its mount while it runs, what
/// it starts does not. Nothing to do outside the AppImage (no APPDIR / X86SIM_APP) or with APPIMAGE_EXTRACT_AND_RUN.
pub fn release_appimage_fds() {
    let (Some(appdir), Some(_)) = (std::env::var_os("APPDIR"), std::env::var_os("X86SIM_APP")) else { return };
    // the runtime names it as $TMPDIR has it (maybe through links or ..), /proc resolved
    let appdir = std::fs::canonicalize(&appdir).unwrap_or_else(|_| PathBuf::from(appdir));
    // a make jobserver's pipe (also full of tokens) goes on to the makes this starts
    let jobserver = jobserver_fds(&std::env::var("MAKEFLAGS").unwrap_or_default());
    let fds: Vec<i32> =
        std::fs::read_dir("/proc/self/fd").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|fd| *fd > 2 && !jobserver.contains(fd)).collect();
    for fd in fds {
        let Ok(target) = std::fs::read_link(format!("/proc/self/fd/{fd}")) else { continue };
        if appimage_fd(&target, &appdir, fd) {
            // SAFETY: plain fcntl calls on a descriptor this process has open
            unsafe {
                let f = libc::fcntl(fd, libc::F_GETFD);
                if f >= 0 {
                    libc::fcntl(fd, libc::F_SETFD, f | libc::FD_CLOEXEC);
                }
            }
        }
    }
}

/// The descriptors of a make jobserver named in MAKEFLAGS (`--jobserver-auth=R,W`, older makes `--jobserver-fds=R,W`)
fn jobserver_fds(makeflags: &str) -> Vec<i32> {
    makeflags
        .split_whitespace()
        .filter_map(|w| w.strip_prefix("--jobserver-auth=").or_else(|| w.strip_prefix("--jobserver-fds=")))
        .flat_map(|v| v.split(',').filter_map(|n| n.parse().ok()).collect::<Vec<i32>>())
        .collect()
}

/// Whether open descriptor `fd` (on `target`, its /proc/self/fd link) is one the AppImage runtime left: on the mount
/// point, or the keepalive pipe's read end. That pipe is never empty: the FUSE server's thread fills it, and the runtime
/// read a single byte (a caller's pipe passed on is left alone unless it is read-only with data waiting, too).
fn appimage_fd(target: &Path, appdir: &Path, fd: i32) -> bool {
    if target == appdir {
        return true;
    }
    if !target.to_string_lossy().starts_with("pipe:") {
        return false;
    }
    let mut n: libc::c_int = 0;
    // SAFETY: plain fcntl / ioctl calls on a descriptor this process has open; FIONREAD writes one int
    unsafe { libc::fcntl(fd, libc::F_GETFL) & libc::O_ACCMODE == libc::O_RDONLY && libc::ioctl(fd, libc::FIONREAD, &mut n) == 0 && n > 0 }
}

/// This x86Sim's version: the AppImage's (AppRun's X86SIM_VERSION), else the checkout's from git when it was built
/// ("0.12.9-24-ga0a94e08 (checkout)": a build past the 0.12.9 tag; update.rs never compares a checkout's)
pub fn version() -> String {
    std::env::var("X86SIM_VERSION").unwrap_or_else(|_| format!("{} (checkout)", env!("X86SIM_GIT_VERSION")))
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum DarlingState {
    /// installed, setuid root, the version this AppImage carries
    Ready,
    /// no bin/darling
    Missing,
    /// installed but not setuid root
    NotSetuid,
    /// installed from another AppImage version (an update brings a new Darling)
    Outdated { installed: String },
}

/// bin/darling of what boots: X86SIM_DARLING, by default the data dir's darling-prefix (-> /opt/x86sim/darling in the
/// AppImage)
pub fn darling_bin() -> PathBuf {
    crate::config::get("X86SIM_DARLING").map_or_else(|| repo_root().join("darling-prefix/bin/darling"), PathBuf::from)
}

pub fn darling_state() -> DarlingState {
    let bin = darling_bin();
    let Ok(md) = std::fs::metadata(&bin) else { return DarlingState::Missing };
    if !userns() && !nonroot() && (md.uid() != 0 || md.mode() & 0o4000 == 0) {
        return DarlingState::NotSetuid;
    }
    if let Ok(want) = std::env::var("X86SIM_DARLING_ID") {
        let have = std::fs::read_to_string(repo_root().join("darling-prefix/.x86sim-complete")).unwrap_or_default().trim().to_string();
        if have != want.trim() {
            return DarlingState::Outdated { installed: have };
        }
    }
    DarlingState::Ready
}

/// A checkout whose external/darling is behind the commit it pins (a pull without a submodule update): phones boot on a
/// Darling without the fixes merged since (2026-12-16: one built before #439's fix, so a Vision Pro never reached its
/// home screen). None: the pinned commit, or no Darling checkout (an AppImage, a worktree using another's build).
pub fn darling_behind() -> Option<String> {
    let root = repo_root();
    let src = root.join("external/darling");
    let git = |dir: &Path, rev: &str| {
        let o = Command::new("git").arg("-C").arg(dir).args(["rev-parse", rev]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    if !src.join(".git").exists() {
        return None;
    }
    let (pin, head) = (git(&root, "HEAD:external/darling")?, git(&src, "HEAD")?);
    // behind only: a Darling checkout ahead of the pin (work on the fork) is no reason to reset it
    let behind = pin != head
        && Command::new("git").arg("-C").arg(&src).args(["merge-base", "--is-ancestor", &head, &pin]).stdin(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    behind.then(|| format!("external/darling is at {head:.9}, x86Sim pins {pin:.9}: run build/submodules.sh external/darling, then make darling-install"))
}

/// Darling runs without root, through a user namespace (the AppImage's userns mode, build/release/darling-userns.sh)
pub fn userns() -> bool {
    repo_root().join("darling-prefix/.x86sim-userns").exists()
}

/// Darling runs without root and without namespaces (the AppImage's nonroot mode, build/release/darling-nonroot.sh)
pub fn nonroot() -> bool {
    repo_root().join("darling-prefix/.x86sim-nonroot").exists()
}

/// The command the privileged step runs (shown to the user, also for running it by hand with sudo)
pub fn install_command(stage: &Path) -> Option<Vec<String>> {
    let app = appimage()?;
    let id = std::env::var("X86SIM_DARLING_ID").ok()?;
    Some(vec!["sh".into(), app.join("install-helper.sh").to_string_lossy().into(), "install".into(), stage.to_string_lossy().into(), id.trim().into()])
}

pub fn stage_dir() -> PathBuf {
    scratch().join("darling-stage")
}

/// The running AppImage mounted anew (`--appimage-mount`: its runtime prints the mount point and keeps it until it is
/// ended): the runtime process and the mount point
fn mount_appimage() -> Result<(std::process::Child, PathBuf)> {
    use std::io::BufRead;
    let app = crate::update::running_appimage().context("the AppImage this runs from is gone (moved or updated): start x86Sim again")?;
    let mut c = Command::new(&app).arg("--appimage-mount").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().with_context(|| format!("mounting {}", app.display()))?;
    let mut line = String::new();
    let _ = std::io::BufReader::new(c.stdout.take().context("no output")?).read_line(&mut line);
    let dir = PathBuf::from(line.trim());
    if line.trim().is_empty() || !dir.is_dir() {
        let _ = c.kill();
        let _ = c.wait();
        anyhow::bail!("mounting {} failed", app.display());
    }
    Ok((c, dir))
}

/// The privileged step (blocking; run it on a thread): copy the AppImage's Darling tree out of the AppImage mount (root
/// can't read a user's FUSE mount) and install it with pkexec. Progress lines go to `say`.
pub fn install_darling(say: &dyn Fn(&str)) -> Result<()> {
    let mut src = std::env::var_os("X86SIM_DARLING_STAGE").map(PathBuf::from).context("not running from the AppImage")?;
    let stage = stage_dir();
    say("Copying Darling out of the AppImage…");
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(stage.parent().unwrap())?;
    // the mount this process started with is gone when it runs detached from the call that started it (a hub started in
    // the background: release_appimage_fds): the AppImage is mounted again for the copy
    let mut mount = None;
    if !src.join("bin/darling").exists() {
        let (child, dir) = mount_appimage()?;
        src = dir.join("usr/share/x86sim/darling");
        mount = Some(child);
    }
    let st = Command::new("cp").arg("-a").arg(&src).arg(&stage).status();
    if let Some(mut c) = mount {
        // its runtime unmounts when it ends
        let _ = c.kill();
        let _ = c.wait();
    }
    anyhow::ensure!(st?.success(), "copying {} failed", src.display());
    let cmd = install_command(&stage).context("no install helper")?;
    say("Waiting for your password (system dialog)…");
    let tool = if crate::dev::shims::on_path("pkexec").is_some() { "pkexec" } else { anyhow::bail!("pkexec is not installed; run this in a terminal instead:\n  sudo {}", cmd.join(" ")) };
    let out = Command::new(tool).args(&cmd).stdin(Stdio::null()).output()?;
    let _ = std::fs::remove_dir_all(&stage);
    match out.status.code() {
        Some(0) => {}
        Some(126) | Some(127) => anyhow::bail!("not authorized (the password dialog was cancelled or refused)"),
        _ => anyhow::bail!("install failed: {}", String::from_utf8_lossy(&out.stderr).trim()),
    }
    relink_prefix(&repo_root(), Path::new(OPT_DARLING))?;
    anyhow::ensure!(darling_state() == DarlingState::Ready, "installed, but {} is not ready ({:?})", OPT_DARLING, darling_state());
    Ok(())
}

/// The data dir's darling-prefix at the Darling just installed, as AppRun links it when x86Sim starts: relative, to the
/// versioned folder /opt/x86sim/darling points at. The install switched that link; a prefix AppRun made before still
/// points at the previous folder until x86Sim starts again, and the check after the install read its old id (#368).
/// Only a system-mode prefix (userns and nonroot ones are the AppImage's own copy) that is a link or missing
fn relink_prefix(data: &Path, opt: &Path) -> Result<()> {
    let link = data.join("darling-prefix");
    if link.join(".x86sim-userns").exists() || link.join(".x86sim-nonroot").exists() {
        return Ok(());
    }
    if link.symlink_metadata().is_ok_and(|m| !m.file_type().is_symlink()) {
        return Ok(());
    }
    let target = relative(&opt.canonicalize().with_context(|| opt.display().to_string())?, &data.canonicalize()?);
    if std::fs::read_link(&link).is_ok_and(|t| t == target) {
        return Ok(());
    }
    let tmp = data.join(format!(".darling-prefix.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(&target, &tmp)?;
    std::fs::rename(&tmp, &link).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

/// The user's inotify instances (`max`): every guest process that watches a file holds one (Darling's libkqueue), 70 in
/// all during a boot and about 40 after it (iPhone, iOS 27.2). Past the limit file watches fail, and fseventsd exits.
fn inotify_check(max: u64) -> Check {
    const BOOT: u64 = 70;
    let detail = format!("{max} inotify instances (a device takes about {BOOT})");
    if max / BOOT >= 4 {
        return check("File watches", Level::Ok, detail, "");
    }
    let fix = "Past the limit apps and daemons in a device cannot watch files. For several devices: sudo sysctl -w fs.inotify.max_user_instances=1024 (and the same line in /etc/sysctl.d/ to keep it).";
    check("File watches", Level::Warn, detail, fix)
}

/// Host checks: CPU, kernel, memory, disk, GPU, tools. Cheap (a few file reads and one dlopen); run on a thread.
pub fn checks() -> Vec<Check> {
    let mut v = vec![];
    // CPU: the translator's code uses SSE4.1, POPCNT and CMPXCHG16B
    let cpu = crate::fsx::read("/proc/cpuinfo");
    let flags: Vec<&str> = cpu.lines().find(|l| l.starts_with("flags")).map(|l| l.split_whitespace().collect()).unwrap_or_default();
    let missing: Vec<&str> = ["sse4_1", "popcnt", "cx16"].into_iter().filter(|f| !flags.contains(f)).collect();
    let model = cpu.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(':').nth(1)).unwrap_or("").trim().to_string();
    let cores = cpu.lines().filter(|l| l.starts_with("processor")).count();
    v.push(if std::env::consts::ARCH != "x86_64" {
        check("Processor", Level::Fail, format!("{} (x86-64 needed)", std::env::consts::ARCH), "x86Sim runs on 64-bit Intel and AMD processors.")
    } else if !missing.is_empty() {
        check("Processor", Level::Fail, format!("{model}: no {}", missing.join(", ")), "The translator needs SSE4.1, POPCNT and CMPXCHG16B (any x86-64 CPU since about 2009).")
    } else {
        check("Processor", if cores >= 4 { Level::Ok } else { Level::Warn }, format!("{model}, {cores} threads"), if cores >= 4 { "" } else { "4 or more threads recommended." })
    });
    // kernel: overlayfs (Darling's container), PROCMAP_QUERY (6.11+, or a backport: faster darlingserver)
    let rel = crate::fsx::read("/proc/sys/kernel/osrelease").trim().to_string();
    let mut it = rel.split(|c: char| !c.is_ascii_digit()).filter_map(|x| x.parse::<u32>().ok());
    let (maj, min) = (it.next().unwrap_or(0), it.next().unwrap_or(0));
    let overlay = overlay_available(&rel);
    v.push(if !overlay {
        check("Linux kernel", Level::Fail, format!("{rel}: no overlayfs"), "Darling mounts each device's system with overlayfs: use a kernel with CONFIG_OVERLAY_FS.")
    } else if (maj, min) < (5, 15) {
        check("Linux kernel", Level::Warn, rel, "Linux 5.15 or newer recommended (developed on 6.x and 7.x).")
    } else if !procmap_query() {
        check(
            "Linux kernel",
            Level::Warn,
            format!("{rel}: no PROCMAP_QUERY"),
            "darlingserver reads /proc/<pid>/maps for every memory lookup, which slows boots: Linux 6.11 or newer recommended (Ubuntu 24.04: linux-generic-hwe-24.04).",
        )
    } else {
        check("Linux kernel", Level::Ok, rel, "")
    });
    // memory
    let kb: f64 = crate::fsx::read("/proc/meminfo").lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|x| x.parse().ok()).unwrap_or(0.0);
    let gb = kb / 1024.0 / 1024.0;
    v.push(match gb {
        g if g >= 15.0 => check("Memory", Level::Ok, format!("{g:.0} GB"), ""),
        g if g >= 7.5 => check("Memory", Level::Warn, format!("{g:.0} GB"), "A device uses about 1-3 GB; 16 GB recommended."),
        g => check("Memory", Level::Fail, format!("{g:.1} GB"), "At least 8 GB needed."),
    });
    // disk: the data dir (runtimes) and the cache (AOT images, prefixes)
    let have_rt = crate::host::runtimes().iter().any(|r| r.present);
    let d = crate::host::disk(&repo_root());
    let need = if have_rt { 10.0 } else { DOWNLOAD_NEED_GB };
    v.push(check(
        "Disk space",
        if d.free_gb >= need {
            Level::Ok
        } else if d.free_gb >= need * 0.6 {
            Level::Warn
        } else {
            Level::Fail
        },
        format!("{:.0} GB free in {}", d.free_gb, repo_root().display()),
        if d.free_gb >= need { String::new() } else { format!("About {need:.0} GB needed{}.", if have_rt { "" } else { " to download and unpack iOS (30 GB once unpacked)" }) },
    ));
    v.extend(crate::fsx::read("/proc/sys/fs/inotify/max_user_instances").trim().parse().ok().map(inotify_check));
    // GPU: a Vulkan loader and a driver (ICD); software rendering otherwise
    let loader = loads(c"libvulkan.so.1");
    let mut icds: Vec<String> = vulkan_icd_files()
        .iter()
        .map(|f| f.file_name().unwrap_or_default().to_string_lossy().into_owned())
        .filter(|n| !n.contains("lvp"))
        .map(|n| n.trim_end_matches(".json").trim_end_matches(".x86_64").trim_end_matches("_icd").to_string())
        .collect();
    icds.sort();
    icds.dedup();
    let dev = Path::new("/dev/nvidiactl").exists() || std::fs::read_dir("/dev/dri").into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().starts_with("renderD"));
    v.push(if loader && !icds.is_empty() && dev {
        check("Graphics (Vulkan)", Level::Ok, format!("drivers: {}", icds.join(", ")), "")
    } else {
        let why = if !loader {
            "no Vulkan loader (libvulkan.so.1)"
        } else if icds.is_empty() {
            "no Vulkan driver"
        } else {
            "no GPU device node"
        };
        check(
            "Graphics (Vulkan)",
            Level::Warn,
            why,
            "Install your GPU's Vulkan driver (NVIDIA's driver, or Mesa RADV / ANV) and vulkan-icd-loader. Without it devices draw on the CPU (a device's GPU setting has CPU for that): slower.",
        )
    });
    // AMD (Mesa RADV) refuses to import guest buffers by address: mtlvk hands them over as udmabufs instead, which
    // needs /dev/udmabuf (kernel CONFIG_UDMABUF) open to this user; without it buffers are copied each time they change
    let amd = std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("renderD") && std::fs::read_to_string(e.path().join("device/vendor")).is_ok_and(|v| v.trim() == "0x1002"));
    if amd {
        let open = std::fs::OpenOptions::new().read(true).write(true).open("/dev/udmabuf");
        v.push(match open {
            Ok(_) => check("GPU buffers (AMD)", Level::Ok, "shared through /dev/udmabuf", ""),
            Err(e) => {
                let why = if e.kind() == std::io::ErrorKind::NotFound { "/dev/udmabuf missing: kernel without udmabuf".to_string() } else { format!("/dev/udmabuf: {e}") };
                check("GPU buffers (AMD)", Level::Warn, format!("{why}: copied, slower"), "Load the udmabuf module and give your user read/write access to /dev/udmabuf (e.g. the kvm group).")
            }
        });
    }
    // the host programs x86Sim and its features run (hosttools.rs)
    v.extend(crate::hosttools::checks());
    // shared libraries the shipped binaries need from the host (issue #16: darlingserver linked against
    // libxml2.so.2, which Arch replaced with libxml2.so.16, and every pre-translate worker failed)
    let mut bins: Vec<PathBuf> = vec![];
    if let Some(dir) = darling_bin().parent() {
        bins.extend(["darling", "darlingserver"].map(|b| dir.join(b)));
    }
    bins.extend(std::env::current_exe().ok());
    let mut unresolved: Vec<String> = vec![];
    for b in bins.iter().filter(|b| b.is_file()) {
        let Ok(out) = Command::new("ldd").arg(b).stdin(Stdio::null()).stderr(Stdio::null()).output() else { continue };
        for l in String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.contains("not found")) {
            let lib = l.split_whitespace().next().unwrap_or("").to_string();
            let name = b.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let entry = format!("{lib} (for {name})");
            if !unresolved.contains(&entry) {
                unresolved.push(entry);
            }
        }
    }
    unresolved.extend(IOKITD_LIBS.iter().filter(|l| !loads(l)).map(|l| format!("{} (for iokitd)", l.to_string_lossy())));
    if !unresolved.is_empty() {
        v.push(check("Shared libraries", Level::Fail, format!("missing: {}", unresolved.join(", ")), "Install the package that provides them with your package manager."));
    }
    // systemd is optional: with a user manager each phone runs in a scope with a disk IO cap, low CPU weight and the
    // optional memory cap (core boot/container.rs scope); without one (no systemd, or a session without a user manager)
    // phones run uncapped
    v.push(if crate::sim::user_systemd() {
        check("Resource limits", Level::Ok, "systemd user manager: devices get a disk IO cap and low CPU priority", "")
    } else {
        check(
            "Resource limits",
            Level::Warn,
            "no systemd user manager: devices run without the disk IO cap, CPU weight or X86SIM_MEM_MAX",
            "Optional. A cold boot may make the desktop stutter while it reads the runtime from disk.",
        )
    });
    // runtimes newer than the parts' Xcode: their phones use x86Sim's own in auto mode (applesim::unfit, #579)
    let newer: Vec<String> = crate::host::runtimes().iter().filter(|r| r.present && crate::applesim::unfit(&r.root).is_some()).map(|r| r.label()).collect();
    // Apple's simulator parts from the user's Xcode.xip: optional (phones fall back to x86Sim's own SimulatorHID and
    // app-command code), they give Apple's own SimulatorHID and the CoreSimulatorBridge simctl's app commands talk to
    v.push(match (crate::applesim::problem(None), crate::applesim::own_hid("ios")) {
        (None, _) if !newer.is_empty() => check(
            "Apple's simulator parts",
            Level::Warn,
            format!(
                "CoreSimulator {} from {} is too old for {}: those phones use x86Sim's own SimulatorHID and app commands, the others Apple's",
                crate::applesim::version().unwrap_or_default(),
                crate::applesim::origin().unwrap_or_else(|| "Xcode".into()),
                newer.join(", ")
            ),
            format!("Optional. An Xcode as new as the runtime adds {}: {}.", crate::applesim::ADDS, crate::applesim::FIX),
        ),
        (None, _) => check(
            "Apple's simulator parts",
            Level::Ok,
            format!(
                "CoreSimulator {} from {}: phones use Apple's own SimulatorHID and CoreSimulatorBridge",
                crate::applesim::version().unwrap_or_default(),
                crate::applesim::origin().unwrap_or_else(|| "Xcode".into())
            ),
            "",
        ),
        (Some(why), Some(_)) => check(
            "Apple's simulator parts",
            Level::Warn,
            format!("optional: phones use x86Sim's own SimulatorHID and app commands (touch, keys, buttons, install, launch work); {why}"),
            format!("Optional. Xcode adds {}: {}.", crate::applesim::ADDS, crate::applesim::FIX),
        ),
        (Some(why), None) => check(
            "Apple's simulator parts",
            Level::Fail,
            format!("no SimulatorHID for the phones (x86Sim's own is not built: build/mac-build-arm64-shims.sh simhid); {why}"),
            format!("Phones have no input without a SimulatorHID: {}, or build x86Sim's own.", crate::applesim::FIX),
        ),
    });
    // the privileged step
    v.push(match darling_state() {
        DarlingState::Ready if userns() => check("Darling", Level::Ok, "runs without root (user namespace)", ""),
        DarlingState::Ready if nonroot() => check("Darling", Level::Ok, "runs without root or namespaces (nonroot mode: each device's prefix is a copy)", ""),
        DarlingState::Ready => check("Darling", Level::Ok, format!("installed ({})", darling_bin().display()), ""),
        DarlingState::Missing => check(
            "Darling",
            Level::Fail,
            "not installed yet",
            match userns_blocker() {
                Some(why) => format!("Install it below (asks for your password once). No-root mode is not available: {why}."),
                None => "Install it below (asks for your password once).".to_string(),
            },
        ),
        DarlingState::NotSetuid => check("Darling", Level::Fail, "bin/darling is not setuid root", "Install it below (asks for your password once)."),
        DarlingState::Outdated { installed } => {
            check("Darling", Level::Warn, format!("an older build is installed ({})", if installed.is_empty() { "unknown" } else { &installed }), "Update it below (asks for your password once).")
        }
    });
    if let Some(why) = darling_behind() {
        v.push(check("Darling source", Level::Warn, "behind the commit x86Sim pins", format!("{why}.")));
    }
    v
}

/// The kernel answers PROCMAP_QUERY (Linux 6.11+) on a `/proc/<pid>/maps` descriptor: darlingserver looks up a
/// process's memory regions with it, and otherwise reads the whole maps text each time
fn procmap_query() -> bool {
    use std::os::fd::AsRawFd;
    // _IOWR('f', 17, struct procmap_query), 104 bytes: size, query_flags, query_addr, then what the kernel fills in
    const PROCMAP_QUERY: libc::c_ulong = 0xc068_6611;
    let Ok(f) = std::fs::File::open("/proc/self/maps") else { return false };
    let mut q = [0u64; 13];
    q[0] = std::mem::size_of_val(&q) as u64;
    q[2] = procmap_query as fn() -> bool as usize as u64;
    // SAFETY: q is the size the request names, and the kernel writes only within it (no name or build-id buffers)
    let r = unsafe { libc::ioctl(f.as_raw_fd(), PROCMAP_QUERY, q.as_mut_ptr()) };
    r == 0 || !matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ENOTTY | libc::EINVAL))
}

/// overlayfs (Darling's container): registered, or built as a module (a mount loads it, also in a user namespace; #35).
/// Modules are looked for where distributions keep them (NixOS: /run/current-system/kernel-modules), then in the
/// kernel's own config.
fn overlay_available(rel: &str) -> bool {
    if crate::fsx::read("/proc/filesystems").lines().any(|l| l.trim_end().ends_with("overlay")) {
        return true;
    }
    let roots = ["/lib/modules", "/usr/lib/modules", "/run/current-system/kernel-modules/lib/modules", "/run/booted-system/kernel-modules/lib/modules"];
    if roots.iter().any(|r| Path::new(&format!("{r}/{rel}/kernel/fs/overlayfs")).exists()) {
        return true;
    }
    roots.iter().any(|r| crate::fsx::read(&format!("{r}/{rel}/modules.builtin")).lines().any(|l| l.ends_with("/overlay.ko")))
        || Command::new("zcat")
            .arg("/proc/config.gz")
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l == "CONFIG_OVERLAY_FS=y" || l == "CONFIG_OVERLAY_FS=m"))
}

/// The Vulkan driver manifests the loader would find: VK_DRIVER_FILES / VK_ICD_FILENAMES (files or directories) when
/// set, else vulkan/icd.d under XDG_CONFIG_DIRS, /etc, XDG_DATA_HOME and XDG_DATA_DIRS, plus NixOS's
/// /run/opengl-driver (which AppRun adds to XDG_DATA_DIRS; #35). VK_ADD_DRIVER_FILES adds to either.
fn vulkan_icd_files() -> Vec<PathBuf> {
    let list = |v: &str| std::env::var(v).ok().filter(|s| !s.is_empty()).map(|s| s.split(':').filter(|x| !x.is_empty()).map(PathBuf::from).collect::<Vec<_>>());
    let mut places = match list("VK_DRIVER_FILES").or_else(|| list("VK_ICD_FILENAMES")) {
        Some(v) => v,
        None => {
            let mut dirs: Vec<PathBuf> = vec![];
            let xdg = |v: &str, d: &str| std::env::var(v).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| d.to_string());
            dirs.extend(xdg("XDG_CONFIG_DIRS", "/etc/xdg").split(':').filter(|x| !x.is_empty()).map(PathBuf::from));
            dirs.push(PathBuf::from("/etc"));
            if let Some(h) = std::env::var_os("XDG_DATA_HOME").filter(|h| !h.is_empty()).map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))) {
                dirs.push(h);
            }
            dirs.extend(xdg("XDG_DATA_DIRS", "/usr/local/share:/usr/share").split(':').filter(|x| !x.is_empty()).map(PathBuf::from));
            dirs.extend(["/usr/local/share", "/usr/share", "/run/opengl-driver/share"].map(PathBuf::from));
            dirs.into_iter().map(|d| d.join("vulkan/icd.d")).collect()
        }
    };
    places.extend(list("VK_ADD_DRIVER_FILES").unwrap_or_default());
    let mut files = vec![];
    for p in places {
        if p.is_dir() {
            files.extend(std::fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()).filter(|f| f.extension().is_some_and(|x| x == "json")));
        } else if p.is_file() {
            files.push(p);
        }
    }
    files.sort();
    files.dedup();
    files
}

/// Whether Ubuntu/AppArmor restricts unprivileged user namespaces (`kernel.apparmor_restrict_unprivileged_userns=1`).
pub fn apparmor_userns_restricted() -> bool {
    apparmor_userns_restricted_in(Path::new("/proc/sys/kernel/apparmor_restrict_unprivileged_userns"))
}

fn apparmor_userns_restricted_in(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|s| s.trim() == "1")
}

fn userns_blocker_with(unshare_user: bool, opt_exists: bool, unshare_proc: bool, apparmor: bool) -> Option<&'static str> {
    if !unshare_user {
        Some(if apparmor {
            "AppArmor restricts unprivileged user namespaces (kernel.apparmor_restrict_unprivileged_userns=1; allow with: sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0)"
        } else {
            "this system blocks unprivileged user namespaces"
        })
    } else if !opt_exists {
        Some("/opt does not exist (create it once: sudo mkdir /opt; on NixOS systemd.tmpfiles.rules = [ \"d /opt 0755 root root -\" ])")
    } else if !unshare_proc {
        Some("a new process namespace cannot mount its /proc here (a container that masks parts of /proc)")
    } else {
        None
    }
}

/// Why the AppImage's no-root (userns) mode cannot run here, as AppRun probes it (#13, #35): None when it can.
pub fn userns_blocker() -> Option<&'static str> {
    let ok = |args: &[&str]| Command::new("unshare").args(args).arg("true").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    userns_blocker_with(ok(&["-r", "-m"]), Path::new("/opt").is_dir(), ok(&["-r", "-m", "-p", "-f", "--mount-proc"]), apparmor_userns_restricted())
}

/// Links an iOS runtime that's already on disk (another checkout's runtimes/<dir>, or a previous install) into
/// runtimes/ instead of downloading it again. `src`: the runtimes/<dir> (with RuntimeRoot) or its RuntimeRoot.
/// Returns the dir name.
pub fn link_runtime(src: &Path) -> Result<String> {
    let src = if src.file_name().is_some_and(|n| n == "RuntimeRoot") { src.parent().unwrap().to_path_buf() } else { src.to_path_buf() };
    let src = src.canonicalize().with_context(|| format!("{} not found", src.display()))?;
    let rr = src.join("RuntimeRoot");
    anyhow::ensure!(crate::dyldcache::Cache::cache_dir(&rr).join(crate::dyldcache::CACHE_NAME).exists(), "{} has no simulator runtime (no RuntimeRoot with a dyld cache)", src.display());
    let name = src.file_name().unwrap().to_string_lossy().into_owned();
    // Platforms 1: tvOS / watchOS runtimes too (tvos-<version>-<build>-arm64, watchos-...)
    anyhow::ensure!(crate::sim::parse_runtime_dir(&name).is_some(), "{name}: expected a runtimes/ios-<version>-<build>-arm64 dir (or tvos-..., watchos-...)");
    let dst = repo_root().join("runtimes").join(&name);
    anyhow::ensure!(dst.symlink_metadata().is_err(), "runtimes/{name} already exists");
    std::fs::create_dir_all(repo_root().join("runtimes"))?;
    // relative: the scripts hand these paths to Darling as /Volumes/SystemRoot/<path>, where an absolute link target
    // would resolve against the container's own root (launchd_sim "No such file or directory")
    let base = repo_root().join("runtimes").canonicalize()?;
    std::os::unix::fs::symlink(relative(&src, &base), &dst)?;
    Ok(name)
}

/// `to` relative to the directory `from` (both absolute, canonical)
fn relative(to: &Path, from: &Path) -> PathBuf {
    let (t, f): (Vec<_>, Vec<_>) = (to.components().collect(), from.components().collect());
    let common = t.iter().zip(&f).take_while(|(a, b)| a == b).count();
    let mut r: PathBuf = std::iter::repeat_n("..", f.len() - common).collect();
    r.extend(&t[common..]);
    r
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct State {
    /// version that finished setup (or skipped it)
    pub done_version: String,
}

fn state_path() -> PathBuf {
    repo_root().join("setup.json")
}

pub fn load_state() -> State {
    std::fs::read(state_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn mark_done() -> Result<()> {
    crate::aot::write_json(&state_path(), &State { done_version: version() })
}

/// Whether the launcher should open on the setup page: from the AppImage, until it was finished once, or whenever
/// something it can't run without is missing (Darling not installed / outdated, no iOS runtime)
pub fn needed() -> bool {
    if appimage().is_none() {
        return false;
    }
    load_state().done_version.is_empty() || darling_state() != DarlingState::Ready || !crate::host::runtimes().iter().any(|r| r.present)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After the Darling update (#368): a system prefix follows /opt/x86sim/darling to the new folder, relative as AppRun
    /// makes it; a userns prefix and a real directory are left alone
    #[test]
    fn darling_prefix_follows_the_install() {
        use std::os::unix::fs::symlink;
        let t = crate::aot::scratch().join(format!("darling-prefix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let (opt, data) = (t.join("opt"), t.join("data"));
        for v in ["darling-old", "darling-new"] {
            std::fs::create_dir_all(opt.join(v).join("bin")).unwrap();
            std::fs::write(opt.join(v).join(".x86sim-complete"), v).unwrap();
        }
        std::fs::create_dir_all(&data).unwrap();
        symlink("darling-new", opt.join("darling")).unwrap();
        let prefix = data.join("darling-prefix");
        let id = || std::fs::read_to_string(prefix.join(".x86sim-complete")).unwrap();
        // as AppRun linked it before the install
        symlink("../opt/darling-old", &prefix).unwrap();
        super::relink_prefix(&data, &opt.join("darling")).unwrap();
        assert_eq!(std::fs::read_link(&prefix).unwrap(), Path::new("../opt/darling-new"));
        assert_eq!(id(), "darling-new");
        super::relink_prefix(&data, &opt.join("darling")).unwrap();
        assert_eq!(std::fs::read_link(&prefix).unwrap(), Path::new("../opt/darling-new"));
        // none yet
        std::fs::remove_file(&prefix).unwrap();
        super::relink_prefix(&data, &opt.join("darling")).unwrap();
        assert_eq!(id(), "darling-new");
        // userns: the AppImage's copy stays
        std::fs::remove_file(&prefix).unwrap();
        std::fs::create_dir_all(data.join("app/darling-userns")).unwrap();
        std::fs::write(data.join("app/darling-userns/.x86sim-userns"), "").unwrap();
        symlink("app/darling-userns", &prefix).unwrap();
        super::relink_prefix(&data, &opt.join("darling")).unwrap();
        assert_eq!(std::fs::read_link(&prefix).unwrap(), Path::new("app/darling-userns"));
        // a directory of its own (a dev checkout's prefix)
        std::fs::remove_file(&prefix).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();
        super::relink_prefix(&data, &opt.join("darling")).unwrap();
        assert!(prefix.symlink_metadata().unwrap().is_dir());
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn apparmor_userns_sysctl_parsing() {
        let d = std::env::temp_dir().join(format!("x86sim-setup-apparmor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("sysctl");
        assert!(!apparmor_userns_restricted_in(&f));
        std::fs::write(&f, "1\n").unwrap();
        assert!(apparmor_userns_restricted_in(&f));
        std::fs::write(&f, "0\n").unwrap();
        assert!(!apparmor_userns_restricted_in(&f));
        std::fs::write(&f, "").unwrap();
        assert!(!apparmor_userns_restricted_in(&f));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn jobserver_fds_from_makeflags() {
        assert_eq!(jobserver_fds(" -j8 --jobserver-auth=3,4"), vec![3, 4]);
        assert_eq!(jobserver_fds("--jobserver-fds=5,6 -j"), vec![5, 6]);
        // a named pipe (make 4.4) has no descriptors to keep
        assert!(jobserver_fds("--jobserver-auth=fifo:/tmp/GMfifo1").is_empty());
        assert!(jobserver_fds("").is_empty());
    }

    #[test]
    fn appimage_fds_are_the_mount_and_a_full_pipe() {
        let mut p = [0; 2];
        // SAFETY: plain libc calls on descriptors made here
        unsafe {
            assert_eq!(libc::pipe(p.as_mut_ptr()), 0);
            let target = |fd: i32| std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
            assert!(!appimage_fd(&target(p[0]), Path::new("/x"), p[0]), "an empty pipe is someone else's");
            libc::write(p[1], b"x".as_ptr().cast(), 1);
            assert!(appimage_fd(&target(p[0]), Path::new("/x"), p[0]), "the keepalive pipe's read end");
            assert!(!appimage_fd(&target(p[1]), Path::new("/x"), p[1]), "a write end");
            assert!(appimage_fd(Path::new("/x"), Path::new("/x"), 1023));
            libc::close(p[0]);
            libc::close(p[1]);
        }
    }

    #[test]
    fn userns_blocker_messages() {
        let app = userns_blocker_with(false, true, true, true).unwrap();
        assert!(app.contains("kernel.apparmor_restrict_unprivileged_userns=1") && app.contains("sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0"), "{app}");
        assert_eq!(userns_blocker_with(false, true, true, false), Some("this system blocks unprivileged user namespaces"));
        assert!(userns_blocker_with(true, false, true, false).unwrap().contains("/opt does not exist"));
        assert!(userns_blocker_with(true, true, false, false).unwrap().contains("/proc"));
        assert_eq!(userns_blocker_with(true, true, true, true), None);
    }
}
