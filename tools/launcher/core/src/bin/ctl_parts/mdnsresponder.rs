//! x86sim ctl mdnsresponder SOCKET [--phone NAME]: a phone's host mDNSResponder (core services/mdns.rs; the boot,
//! X86SIM_MDNS=0 off). Requests are logged at debug (X86SIM_LOG=x86sim_core::services::mdns=debug).
use anyhow::{Context, Result};
use std::path::PathBuf;

#[derive(clap::Parser)]
struct Args {
    socket: PathBuf,
    /// the phone's name, for its host name on the network ("<host>-<phone>.local.")
    #[arg(long, default_value = "")]
    phone: String,
}

pub fn main(a: Vec<String>) -> Result<i32> {
    let a: Args = super::parse("x86sim ctl mdnsresponder", a);
    x86sim_core::services::mdns::run(&a.socket, &a.phone).with_context(|| a.socket.display().to_string())?;
    Ok(0)
}
