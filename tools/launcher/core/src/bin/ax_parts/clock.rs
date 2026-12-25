//! x86sim clock: the speed of a phone's clock (x86sim_core::clock, linux/arm64jit/clock.cpp).
use anyhow::{bail, Result};
use x86sim_core::{clock, instance::Instance};

pub const USAGE: &str = "  clock  |  clock SPEED (0.05 to 1)  |  clock catchup";

pub fn run(inst: &Instance, args: Vec<String>) -> Result<()> {
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => {}
        ["catchup"] => clock::catch_up(inst)?,
        [s] if s.parse::<f64>().is_ok() => clock::set(inst, s.parse()?)?,
        _ => bail!("usage:\n{USAGE}"),
    }
    println!("{}: {}", inst.name, clock::status(inst));
    Ok(())
}
