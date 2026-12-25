//! x86sim ctl device: arm64 devices of the phone models (core devices.rs; `x86sim device`)
use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;
use x86sim_core::{devices, instance, sim};

#[derive(Parser)]
enum Cmd {
    /// The models (cli/lib/devicetypes-a64.json)
    Models,
    /// var/device-a64* with model, screen and OS (--json: every device's state, as MCP phones_list)
    List {
        #[arg(long)]
        json: bool,
    },
    /// The runtimes in runtimes/
    Runtimes,
    /// A new var/device-a64-<name>; prints its dir (the base phone's copy report goes to stderr)
    Create {
        /// the model; with --retail: the firmware's (default iPhone 14)
        #[arg(long, required_unless_present = "retail")]
        model: Option<String>,
        /// a retail device: Apple's iPhone firmware, not the Simulator runtime (x86sim firmware; docs/RETAIL.md)
        #[arg(long)]
        retail: bool,
        /// the runtime: version, build or runtimes/ dir
        #[arg(long, alias = "os")]
        ios: Option<String>,
        name: Option<String>,
    },
    /// Delete a device: its folder, state and run folders, prefix, overlay work folder and frame ring (exit 3: something
    /// was left). Also a folder that is no device (half made, or one a phone still runs from: --stop stops it)
    Delete {
        name: Option<String>,
        /// stop it first when it runs
        #[arg(long)]
        stop: bool,
        /// remove what an older Darling left root-owned through pkexec
        #[arg(long)]
        privileged: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove the runtimes' LaunchAngels folders of devices that are gone (each device's boot makes one; only those of
    /// no device and no running phone go), the scratch's prefix work folders whose prefix is gone and the run dir's
    /// sockets of UDIDs no device has, and stop the phones that run with no device (their folder gone or half made)
    Prune {
        /// list them, remove nothing
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// The folder of a device named by its name, folder, path or UDID (exit 2: no such device)
    Path { name: String },
    /// Exit 1 with the reason when DEVICE's runtime refuses its model
    Check { device: PathBuf },
    /// DEVICE's data copied from BASE (default var/device-a64): its paths rewritten to DEVICE's; exit 1 when files
    /// still have BASE's
    Repath {
        device: PathBuf,
        base: Option<PathBuf>,
        /// even when DEVICE looks booted
        #[arg(long)]
        force: bool,
    },
}

pub fn main(a: Vec<String>) -> Result<i32> {
    let a = if a.is_empty() { vec!["list".into()] } else { a };
    match super::parse("x86sim device", a) {
        Cmd::Models => {
            for m in devices::models()? {
                let scale = m.scale.parse::<f64>().unwrap_or(0.0);
                let plat = if m.platform == "ios" { String::new() } else { format!("  {}", sim::platform_name(&m.platform)) };
                println!("{:34} {:12} {}x{} @{scale}x{plat}", m.name, m.model, m.w, m.h);
            }
            // retail devices (device create --retail): Apple's firmware itself, experimental
            for f in x86sim_core::retail::offered() {
                let state = if f.ready() { String::new() } else { format!(", not downloaded: x86sim firmware fetch ({:.1} GB, {} GB on disk)", f.download_bytes() as f64 / 1e9, f.disk_gb) };
                println!("{:34} {:12} {}x{} @{}x  retail (experimental), {}{state}", format!("{} (retail)", f.model), f.model_id, f.screen.0, f.screen.1, f.scale, f.os());
            }
        }
        Cmd::List { json: true } => x86sim_core::json::print(&instance::Phones::now())?,
        Cmd::List { json: false } => print!("{}", devices::list_text()),
        Cmd::Runtimes => print!("{}", devices::runtimes_text()),
        Cmd::Create { model, retail, ios: _, name } if retail || model.as_deref().is_some_and(|m| m.ends_with("(retail)")) => {
            let key = model.as_deref().unwrap_or("iPhone14,7");
            let fw = x86sim_core::retail::firmware(key).ok_or_else(|| x86sim_core::exit::fail(2, format!("no retail firmware for {key:?} (x86sim firmware list)")))?;
            let dev = x86sim_core::retail::create(fw, name.as_deref()).map_err(|e| e.context("device create"))?;
            println!("{}", dev.display());
        }
        Cmd::Create { model, retail: _, ios, name } => {
            let model = model.unwrap_or_default();
            let dev = devices::create(&model, ios.as_deref(), name.as_deref(), &mut std::io::stderr()).map_err(|e| e.context("device create"))?;
            println!("{}", dev.display());
        }
        Cmd::Delete { name, stop, privileged, json } => {
            let name = name.ok_or_else(|| anyhow::anyhow!("device delete NAME [--stop] [--privileged]"))?;
            // a folder that is no device (a half-made clone, one a phone runs on from) can go too
            let inst = instance::find(&name).or_else(|| instance::orphan(&name, false).map(|d| instance::load(&d))).ok_or_else(|| anyhow::anyhow!("no device {name:?} (x86sim device list)"))?;
            let d = x86sim_core::devdelete::delete(&inst, stop, privileged)?;
            if json {
                x86sim_core::json::print(&d)?;
            } else {
                print!("{}", d.text());
            }
            return Ok(if d.left.is_empty() { 0 } else { 3 });
        }
        Cmd::Prune { dry_run, json } => {
            let stopped = x86sim_core::devdelete::stop_orphans(dry_run)?;
            let v = x86sim_core::devdelete::prune_angels(dry_run)?;
            let workdirs = x86sim_core::devdelete::prune_workdirs(dry_run)?;
            let sockets = x86sim_core::devdelete::prune_sockets(dry_run)?;
            if json {
                x86sim_core::json::print(&x86sim_core::devdelete::Pruned { dry_run, removed: v, stopped, workdirs, sockets, ..Default::default() })?;
            } else {
                for d in &stopped {
                    println!("{} {} (a phone running with no device)", if dry_run { "would stop" } else { "stopped" }, d.display());
                }
                for a in &v {
                    println!("{}", a.path.display());
                }
                for w in workdirs.iter().chain(&sockets) {
                    println!("{}", w.display());
                }
                println!("{} {} LaunchAngels folder(s), {} work folder(s) and {} socket(s) of deleted devices", if dry_run { "would remove" } else { "removed" }, v.len(), workdirs.len(), sockets.len());
            }
        }
        Cmd::Path { name } => println!("{}", instance::pick(&name).ok_or_else(|| x86sim_core::exit::fail(2, format!("no device {name} (x86sim device list)")))?.dir.display()),
        Cmd::Check { device } => {
            if let Some(why) = sim::device_unavailable(&device) {
                anyhow::bail!("{} is unavailable: {why}", device.file_name().unwrap_or_default().to_string_lossy());
            }
        }
        Cmd::Repath { device, base, force } => {
            let base = base.unwrap_or_else(|| x86sim_core::aot::repo_root().join("var/device-a64"));
            let still = x86sim_core::repath::repath(&device, &base, force, &mut std::io::stdout())?;
            return Ok(i32::from(!still.is_empty()));
        }
    }
    Ok(0)
}
