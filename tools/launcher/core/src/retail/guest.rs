//! x86Sim's own guest parts on a retail device (docs/RETAIL.md "x86Sim's guest parts"): the programs a simulator device
//! runs for the app commands and the agents' tools, from the same sources, built for real iOS (host/<part>/arm64-iphoneos:
//! build/mac-build-arm64-shims.sh with X86SIM_PLATFORM=iphoneos, against sdks/iPhoneOS.sdk, which `x86sim dev setup
//! sdks --firmware` makes from a prepared firmware). At every boot they go into the device's root where they differ:
//! - openurl, the app commands' device side, the job com.x86sim.openurl as on a simulator (with x86Sim's own code,
//!   own.m: there is no CoreSimulatorBridge), registered by `fwprep job` from the host's jobs folder. Its HOME is
//!   [`HOME`]: core reaches its queue and its answers there through the running device's root ([`data`]), where a
//!   simulator device's are in its data folder (crate::simctl::Dev::data), and wakes it through a FIFO beside the
//!   queue (crate::openurl).
//! - libsimshim, only its part that loads x86Sim's libraries where they are wanted (host/simshim/compat/simshim_load.c):
//!   ikernel inserts it into every program (--insert-library), and it loads libsimax into those with UIKit, as on a
//!   simulator. simax's sockets are in [`HOME`]/ax.
use anyhow::Result;
use std::path::{Path, PathBuf};

/// openurl's HOME in the guest, the mobile user's: tmp/x86sim-openurl (the queue), var/log/x86sim-openurl.log (its
/// answers); core's crate::devlife::data, as a simulator device's data/ is its user's home
pub const HOME: &str = "/private/var/mobile";

/// simax's sockets: not in HOME's tmp, which iOS empties early in its boot
pub const AX: &str = "/private/var/x86sim/ax";

/// (the build, relative to the checkout; where it goes in the guest)
const PARTS: [(&str, &str); 3] = [
    ("host/openurl/arm64-iphoneos/openurl", "/usr/libexec/x86sim/openurl"),
    ("host/simshim/arm64-iphoneos/libsimshim.dylib", "/usr/lib/x86sim/libsimshim.dylib"),
    ("host/simax/arm64-iphoneos/libsimax.dylib", "/usr/lib/x86sim/libsimax.dylib"),
];

/// launchd's job for openurl, in the folder `fwprep job` registers the host's jobs from (iDroid's tools/fwprep/pkgjobs.go)
const JOB: &str = "/private/var/idroid/LaunchDaemons/com.x86sim.openurl.plist";

fn at(root: &Path, guest: &str) -> PathBuf {
    root.join(guest.trim_start_matches('/'))
}

/// The parts this system takes: an iPhone's or iPad's (the others' are not built yet)
fn takes(driver: super::Driver) -> bool {
    driver == super::Driver::Phone
}

/// The retail device `dir` gets x86Sim's guest parts (crate::caps): its firmware's system takes them
pub fn serves(dir: &Path) -> bool {
    super::of_dir(dir).is_some_and(|f| takes(f.driver))
}

/// Ours into the device's root `root` (mounted: the boot's own), before `fwprep job`: the parts that are built, openurl's
/// job and folders; without a build of openurl none of ours stays in the root
pub fn install(root: &Path, driver: super::Driver) -> Result<()> {
    let job = at(root, JOB);
    let built = takes(driver) && crate::aot::repo_root().join(PARTS[0].0).is_file();
    if !built {
        for p in std::iter::once(JOB).chain(PARTS.map(|p| p.1)) {
            let _ = std::fs::remove_file(at(root, p));
        }
        return Ok(());
    }
    for (src, dst) in PARTS {
        let src = crate::aot::repo_root().join(src);
        if src.is_file() {
            let dst = at(root, dst);
            std::fs::create_dir_all(dst.parent().unwrap_or(root))?;
            super::run::copy_changed(&src, &dst)?;
        }
    }
    // (simax's sockets of the last boot's processes: none of them is there any more)
    let _ = std::fs::remove_dir_all(at(root, AX));
    std::fs::create_dir_all(at(root, AX))?;
    for d in ["tmp", "var/log"] {
        std::fs::create_dir_all(at(root, HOME).join(d))?;
    }
    let mut env = plist::Dictionary::new();
    env.insert("HOME".into(), HOME.into());
    // x86Sim's own app commands (own.m): Apple's CoreSimulatorBridge is a simulator's
    env.insert("X86SIM_BRIDGE".into(), "own".into());
    let mut j = plist::Dictionary::new();
    j.insert("Label".into(), "com.x86sim.openurl".into());
    j.insert("ProgramArguments".into(), plist::Value::Array(vec![PARTS[0].1.into()]));
    j.insert("EnvironmentVariables".into(), env.into());
    // the user apps and their settings belong to, as a simulator's processes are all the user's
    j.insert("UserName".into(), "mobile".into());
    j.insert("RunAtLoad".into(), true.into());
    j.insert("KeepAlive".into(), true.into());
    j.insert("ProcessType".into(), "Interactive".into());
    std::fs::create_dir_all(job.parent().unwrap_or(root))?;
    let mut b = vec![];
    plist::to_writer_xml(&mut b, &plist::Value::Dictionary(j))?;
    if std::fs::read(&job).ok() != Some(b.clone()) {
        std::fs::write(&job, b)?;
    }
    Ok(())
}

/// ikernel's options for ours: the loader into every program, where to find simax and put its sockets
pub fn ikernel_args(root: &Path, driver: super::Driver) -> Vec<String> {
    let (loader, ax) = (PARTS[1].1, PARTS[2].1);
    if !takes(driver) || !at(root, loader).is_file() {
        return vec![];
    }
    let mut a = vec!["--insert-library".into(), loader.into()];
    if at(root, ax).is_file() {
        a.extend(["--system-env".into(), format!("X86SIM_AX_DYLIB={ax}"), "--system-env".into(), format!("X86SIM_AX_DIR={AX}")]);
    }
    a
}

/// A path in the device's root as the host reaches it: through the running device's root, or in its overlay's upper
/// folder while it is off (what is written there is in the device at its next boot)
pub fn at_root(dir: &Path, guest: &str) -> PathBuf {
    match super::install::root_view(&crate::instance::load(dir)) {
        Some(root) => at(&root, guest),
        None => at(&dir.join("volume/upper"), guest),
    }
}

/// openurl's HOME as the host reaches it (crate::devlife::data)
pub fn data(dir: &Path) -> PathBuf {
    at_root(dir, HOME)
}
