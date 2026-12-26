//! x86sim ctl boot: boots or stops a phone (core boot/; A64_DEVICE and the A64_* / X86SIM_* knobs from the environment)
use anyhow::Result;
use clap::Parser;
use x86sim_core::boot;

#[derive(Parser)]
struct Args {
    /// Stop the device instead (A64_KEEP_MTLVK=1: its GPU helper stays)
    #[arg(long)]
    stop: bool,
    /// Extra jobs: a runtime job's label, or label=program[|arg|...|mach:<service>|env:K=V|load] (mksimdevice)
    jobs: Vec<String>,
}

pub fn main(a: Vec<String>) -> Result<i32> {
    // the boot's own steps: `inner` (in the systemd scope, becomes the container), `join` (its cgroup sweep),
    // `scope [--device DIR] CMD...` (CMD in a device's scope, as a boot runs its container), and `pageout SCOPE_DIR` (a
    // paused phone's memory to zram, core pause.rs)
    match a.first().map(String::as_str) {
        Some("inner") => return boot::container::inner(),
        Some("join") => return boot::container::join_loop(),
        Some("pageout") => {
            if let Some(d) = a.get(1) {
                x86sim_core::pause::page_out(std::path::Path::new(d));
            }
            return Ok(0);
        }
        Some("scope") => {
            let (dev, cmd) = match a.get(1).map(String::as_str) {
                Some("--device") => (a.get(2).map(std::path::PathBuf::from), &a[3.min(a.len())..]),
                _ => (None, &a[1..]),
            };
            return boot::scope_cli(dev.as_deref(), cmd);
        }
        _ => {}
    }
    let a: Args = super::parse("x86sim ctl boot", a);
    if a.stop {
        boot::stop_cli()
    } else {
        boot::start(&a.jobs)
    }
}
