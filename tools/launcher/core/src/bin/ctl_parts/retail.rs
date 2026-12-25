//! x86sim firmware: Apple's iPhone firmware for retail devices (core retail/, docs/RETAIL.md); x86sim ctl retail run:
//! a retail device's boot (what `x86sim boot` / the hub start for one)
use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;
use x86sim_core::retail;

#[derive(Parser)]
enum Cmd {
    /// The firmwares x86Sim can fetch, and which are here (--json: docs/JSON.md firmware-list)
    List {
        #[arg(long)]
        json: bool,
    },
    /// Experimental: download a firmware from Apple (only the members a boot needs: 5-14 GB, an iPhone's 10.9) and
    /// prepare it (iDroid's fwprep: 12-30 GB in runtimes/retail, an iPhone's 22); `firmware list` says each one's sizes
    Fetch {
        /// its model ("iPhone 14", "iPhone14,7"), build or id
        #[arg(default_value = "iPhone14,7")]
        firmware: String,
    },
    /// Remove a prepared firmware (refused while a device uses it)
    Delete { firmware: String },
}

pub fn main(a: Vec<String>) -> Result<i32> {
    let a = if a.is_empty() { vec!["list".into()] } else { a };
    match super::parse("x86sim firmware", a) {
        Cmd::List { json: true } => x86sim_core::json::print(&retail::list())?,
        Cmd::List { json: false } => {
            for f in retail::list().firmwares {
                let state = if f.installed { format!("installed, {:.1} GB", f.size_bytes as f64 / 1e9) } else { format!("not downloaded ({:.1} GB, {} GB on disk)", f.download_bytes as f64 / 1e9, f.disk_gb) };
                let devs = if f.devices.is_empty() { String::new() } else { format!("  devices: {}", f.devices.join(", ")) };
                println!("{:26} {:10} {:12} {:8} {state}{devs}", f.id, f.model, f.os, f.build);
            }
        }
        Cmd::Fetch { firmware } => {
            let fw = find(&firmware)?;
            retail::fetch(fw, &mut std::io::stdout())?;
        }
        Cmd::Delete { firmware } => {
            let fw = find(&firmware)?;
            retail::delete(fw)?;
            println!("removed {}", fw.dir().display());
        }
    }
    Ok(0)
}

fn find(key: &str) -> Result<&'static retail::Firmware> {
    retail::firmware(key).ok_or_else(|| {
        let known: Vec<String> = retail::FIRMWARES.iter().map(|f| format!("{} ({})", f.model_id, f.model)).collect();
        x86sim_core::exit::fail(2, format!("no firmware {key:?}: one of {}", known.join(", ")))
    })
}

#[derive(Parser)]
enum Ctl {
    /// A retail device's boot, in the foreground (the launcher starts it detached)
    Run { dir: PathBuf },
    /// The video decoder of a retail device's boot, on GPU (its id, x86sim gpu list --json): with CODECS (a mask),
    /// sessions from the listening socket on stdin; without, prints the mask of the codecs that GPU decodes
    Video { gpu: String, codecs: Option<u8> },
}

/// x86sim ctl retail
pub fn ctl(a: Vec<String>) -> Result<i32> {
    match super::parse("x86sim ctl retail", a) {
        Ctl::Run { dir } => retail::run::run(&dir),
        Ctl::Video { gpu, codecs } => retail::video::run(&gpu, codecs).map(|()| 0),
    }
}
