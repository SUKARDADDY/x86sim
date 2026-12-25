//! x86sim ctl nfc: `x86sim nfc`, NFC tag reading with virtual tags (x86sim_core::nfc, docs/protocols/NFC.md). `on`
//! turns on the device feature "nfc" (off by default, as Apple's simulators have no NFC; from the next start), with
//! which libsimshim fills in the simulator's stub CoreNFC in third-party apps: readingAvailable is true and reader
//! sessions work. `tap FILE` holds a tag with FILE's NDEF message to the phone for a few seconds; the app whose session
//! is reading gets it (readerSession(_:didDetectNDEFs:), or a tag it connects to, reads and writes). `log` prints what
//! apps did (JSON lines).
use crate::x86sim_parts::args::flag;
use anyhow::{bail, Context, Result};
use std::io::Write;
use x86sim_core::{clock, exit, features, logs, nfc, simctl::Dev};

const USAGE: &str = "x86sim nfc on | off | tap FILE | log [--follow] | clear";

pub fn main(mut a: Vec<String>) -> Result<i32> {
    let dev = Dev::configured();
    let sub = if a.is_empty() { String::new() } else { a.remove(0) };
    match (sub.as_str(), a.as_slice()) {
        (w @ ("on" | "off"), []) => {
            if nfc::enabled(&dev.dir) != (w == "on") {
                features::set(&dev.dir, "nfc", w == "on")?;
                println!("NFC is now {w} for this phone, from its next start (x86sim restart)");
            }
        }
        ("tap", [f]) => {
            if !nfc::enabled(&dev.dir) {
                bail!(exit::fail(1, "the phone's nfc feature is off: x86sim nfc on, then x86sim restart"));
            }
            let text = std::fs::read(f).with_context(|| f.clone())?;
            let tap = nfc::tap_json(&text, clock::date(&dev.dir)).map_err(|e| exit::fail(2, format!("{f}: {e}")))?;
            let Some(ack) = nfc::tap(&dev.dir, &tap)? else {
                eprintln!("no app read the tag in {} s: none had an NFC reader session active (x86sim nfc log)", nfc::TAP_SECS);
                return Ok(1);
            };
            let n = tap["records"].as_array().map_or(0, Vec::len);
            println!("{n} record(s) read by {} ({}, pid {})", ack["app"].as_str().unwrap_or("?"), ack["session"].as_str().unwrap_or("?"), ack["pid"]);
        }
        ("log", _) => {
            let path = nfc::log(&dev.dir);
            if !logs::read_appended(&path, flag(&mut a, "--follow") || flag(&mut a, "-f"), |lines| std::io::stdout().write_all(lines))? {
                eprintln!("no NFC activity yet ({})", path.display());
                return Ok(1);
            }
        }
        ("clear", []) => {
            let _ = std::fs::remove_file(nfc::log(&dev.dir));
        }
        _ => bail!(exit::fail(2, USAGE)),
    }
    Ok(0)
}
