//! Which Vulkan device mtlvk serves on: the list (`mtlvk --list-gpus`), the choice (MTLVK_DEVICE_ID, MTLVK_DEVICE)
//! and the record of what it chose (`<socket>.gpu` beside its socket, read by the boot and the launcher).
//!
//! A GPU is named by its Vulkan deviceUUID, which the spec keeps the same across processes, reboots and driver
//! versions, with its PCI vendor:device as a fallback (RADV derives its UUID from the PCI address, so a card moved to
//! another slot gets a new one): MTLVK_DEVICE_ID="<uuid>,<vendor>:<device>" takes the first that matches. "cpu" is a
//! software device (lavapipe: everything on the CPU, no GPU at all), "auto" (or unset) mtlvk's own pick. vrooom, the
//! other software device that comes with x86Sim, is taken only when its id names it. The loader's order, which
//! MTLVK_DEVICE=<n> indexes, can change between boots.

use metal2vulkan_runtime::PhysicalDevice;
use std::io::Write;

pub struct Gpu {
    pub index: usize,
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    /// discrete | integrated | virtual | cpu | other
    pub kind: &'static str,
    pub driver: String,
    pub uuid: String,
    /// above metal2vulkan-runtime's floor
    pub usable: bool,
    /// Vulkan's driverID
    pub driver_id: i32,
    /// Each item of the floor the device lacks, in the runtime's words (`floor::Missing`'s Display); empty when usable
    pub missing: Vec<String>,
}

/// vrooom's vendor:device
const VROOOM: &str = "1ae0:56520001";

impl Gpu {
    pub fn pci(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor_id, self.device_id)
    }
    /// Never auto's pick nor what "cpu" means: newer and less tested than lavapipe
    fn only_by_name(&self) -> bool {
        self.pci() == VROOOM
    }
    /// The setting's form: the UUID, then vendor:device
    pub fn id(&self) -> String {
        format!("{},{}", self.uuid, self.pci())
    }
    fn json(&self, auto: bool) -> String {
        format!(
            "{{\"index\":{},\"id\":{},\"uuid\":{},\"pci\":{},\"name\":{},\"type\":{},\"driver\":{},\"usable\":{},\"auto\":{},\"missing\":[{}]}}",
            self.index,
            json_str(&self.id()),
            json_str(&self.uuid),
            json_str(&self.pci()),
            json_str(&self.name),
            json_str(self.kind),
            json_str(&self.driver),
            self.usable,
            auto,
            self.missing.iter().map(|m| json_str(m)).collect::<Vec<_>>().join(",")
        )
    }
}

/// A JSON string (quotes, backslashes and control characters escaped)
pub fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn uuid_str(u: &[u8; 16]) -> String {
    let h: String = u.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// What mtlvk was asked for: MTLVK_DEVICE_ID, else MTLVK_DEVICE's index, else auto (the boot's key for it, core boot/mtlvk.rs, says
/// the same, to tell whether a running mtlvk serves the GPU a boot wants)
pub fn want() -> String {
    match std::env::var("MTLVK_DEVICE_ID").map(|v| v.trim().to_string()) {
        Ok(v) if !v.is_empty() && v != "auto" => v,
        _ => match std::env::var("MTLVK_DEVICE").ok().and_then(|v| v.trim().parse::<usize>().ok()) {
            Some(n) => format!("index:{n}"),
            None => "auto".into(),
        },
    }
}

/// A software driver that comes with x86Sim, by its manifest: "lavapipe/lvp_icd.json" (build/lavapipe.sh: Mesa's CPU
/// Vulkan driver with LLVM linked in, and a copy of the Vulkan loader) or "vrooom/vrooom_icd.json" (build/vrooom.sh),
/// under `<mtlvk's dir>/..`, which is linux/mtlvk/target in a checkout and in an AppImage's payload
fn bundled(manifest: &str) -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.parent()?.join(manifest)).filter(|p| p.exists())
}

/// $XDG_DATA_HOME, else ~/.local/share
fn data_home() -> Option<std::path::PathBuf> {
    std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".local/share")))
}

/// Whether a lavapipe is installed where the Vulkan loader looks by itself (the distribution's package)
fn system_lavapipe() -> bool {
    let mut dirs: Vec<std::path::PathBuf> = ["/usr/share/vulkan/icd.d", "/usr/local/share/vulkan/icd.d", "/etc/vulkan/icd.d"].iter().map(Into::into).collect();
    if let Some(d) = data_home() {
        dirs.push(d.join("vulkan/icd.d"));
    }
    dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().any(|e| e.file_name().to_string_lossy().starts_with("lvp_icd"))
}

/// A software Vulkan driver's manifest to add to the loader's search: MTLVK_LAVAPIPE_ICD, else
/// $XDG_DATA_HOME/x86sim/lavapipe/lvp_icd.json (a user's own unpacked lavapipe), else, when the distribution has none
/// installed (the loader finds that one itself, and two would list the CPU twice), the one that comes with x86Sim.
fn lavapipe_icd() -> Option<String> {
    if let Some(p) = std::env::var_os("MTLVK_LAVAPIPE_ICD").filter(|p| !p.is_empty()) {
        return Some(p.to_string_lossy().into_owned());
    }
    if let Some(p) = data_home().map(|d| d.join("x86sim/lavapipe/lvp_icd.json")).filter(|p| p.exists()) {
        return Some(p.to_string_lossy().into_owned());
    }
    if system_lavapipe() {
        return None;
    }
    bundled("lavapipe/lvp_icd.json").map(|p| p.to_string_lossy().into_owned())
}

/// A host with no Vulkan loader at all (a server, a container): load the copy beside the bundled lavapipe, so the
/// runtime's own dlopen of "libvulkan.so.1" finds it loaded (glibc matches a loaded library by its soname)
fn ensure_loader() {
    // SAFETY: dlopen of a library by name; the handle is kept for the life of the process (never closed)
    unsafe {
        if !libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL).is_null() {
            return;
        }
        let Some(lib) = bundled("lavapipe/libvulkan.so.1") else { return };
        let Ok(c) = std::ffi::CString::new(lib.to_string_lossy().as_bytes()) else { return };
        if libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL).is_null() {
            eprintln!("mtlvk: no Vulkan loader on this computer, and {} did not load", lib.display());
        }
    }
}

/// Before the Vulkan instance: let the loader also find a lavapipe that is not installed system-wide, and vrooom, when
/// the list or that device is wanted (a GPU choice loads neither)
pub fn prepare_loader(listing: bool) {
    let want = want();
    let vrooom = want.to_ascii_lowercase().contains(VROOOM);
    if !(listing || want == "cpu" || vrooom) {
        return;
    }
    ensure_loader();
    if listing || want == "cpu" {
        add_driver(lavapipe_icd());
    }
    if listing || vrooom {
        add_driver(bundled("vrooom/vrooom_icd.json").map(|p| p.to_string_lossy().into_owned()));
    }
    if vrooom && std::env::var_os("VROOOM_THREADS").is_none() {
        // its own default is a worker per hardware thread but one: more than 8 cost CPU time and drew no more frames
        let n = std::thread::available_parallelism().map_or(1, |n| n.get());
        std::env::set_var("VROOOM_THREADS", (n - 1).clamp(1, 8).to_string());
    }
}

/// Add a driver's manifest to the loader's search
fn add_driver(icd: Option<String>) {
    let Some(icd) = icd else { return };
    let mut v = std::env::var("VK_ADD_DRIVER_FILES").unwrap_or_default();
    if !v.split(':').any(|p| p == icd) {
        if !v.is_empty() {
            v.push(':');
        }
        v.push_str(&icd);
        // main's first steps, before any other thread starts
        std::env::set_var("VK_ADD_DRIVER_FILES", v);
    }
}

/// auto found no usable device and the loader was not given a lavapipe (`prepare_loader` adds one only for the list and
/// for cpu): mtlvk runs again in the same process (exec: same pid, log and scope) with the lavapipe that comes with
/// x86Sim in the loader's search, so auto takes the CPU device, as `mtlvk --list-gpus` (which loads it) shows auto
/// does. Apple's simulator always gives apps a Metal device; without this a host with no Vulkan GPU driver (WSL 2
/// without x86Sim's Dozen, a server) and no distribution lavapipe booted its phones with Metal off. Returns only when
/// there is no such lavapipe, it was already in the search, or the exec failed.
pub fn auto_on_cpu() {
    let Some(icd) = lavapipe_icd() else { return };
    let mut v = std::env::var("VK_ADD_DRIVER_FILES").unwrap_or_default();
    if v.split(':').any(|p| p == icd) {
        return;
    }
    if !v.is_empty() {
        v.push(':');
    }
    v.push_str(&icd);
    let Ok(exe) = std::env::current_exe() else { return };
    eprintln!("mtlvk: no usable Vulkan GPU for auto: the CPU device ({icd})");
    use std::os::unix::process::CommandExt;
    // the exe's own path, not /proc/self/exe: the process keeps its name (the launcher knows its helper by comm)
    let e = std::process::Command::new(exe).args(std::env::args_os().skip(1)).env("VK_ADD_DRIVER_FILES", v).exec();
    eprintln!("mtlvk: could not run again with lavapipe: {e}");
}

/// The manifests of a GPU's driver, as the loader's VK_LOADER_DRIVERS_SELECT takes them
fn manifest(driver_id: i32) -> Option<&'static str> {
    use ash::vk::DriverId as D;
    Some(match D::from_raw(driver_id) {
        D::NVIDIA_PROPRIETARY => "*nvidia*",
        D::MESA_RADV => "*radeon*",
        D::INTEL_OPEN_SOURCE_MESA => "*intel*",
        D::MESA_NVK => "*nouveau*",
        _ => return None,
    })
}

/// The loader loads every installed driver to list the devices, and they stay for the life of the instance: Mesa's, with
/// LLVM, beside NVIDIA's cost ~20 MB of private memory. So once the GPU is chosen, mtlvk runs again in the same process
/// (as `auto_on_cpu`, before it serves anyone) with that GPU's driver alone; it starts faster than the first time.
/// MTLVK_DRIVER_ONLY says for which device; a run that does not find it there takes that back, and "0" is never.
/// `chosen` None: there is no device, or it could not be created. Returns when there is nothing to change, or the exec failed.
pub fn only_its_driver(chosen: Option<&Gpu>, want: &str) {
    const FOR: &str = "MTLVK_DRIVER_ONLY";
    const SELECT: &str = "VK_LOADER_DRIVERS_SELECT";
    const EGL: &str = "__EGL_VENDOR_LIBRARY_FILENAMES";
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    let Ok(exe) = std::env::current_exe() else { return };
    let mut c = std::process::Command::new(exe);
    c.args(std::env::args_os().skip(1));
    if let Ok(id) = std::env::var(FOR) {
        if id == "0" || chosen.is_some_and(|g| g.uuid == id) {
            return;
        }
        c.env(FOR, "0").env_remove(SELECT).env_remove(EGL);
        eprintln!("mtlvk: {id} is not there with its driver alone: all drivers again");
    } else {
        // MTLVK_DEVICE's number counts every driver's devices; a loader told what to load by the user stays as told
        let Some((g, m)) = chosen.and_then(|g| Some((g, manifest(g.driver_id)?))) else { return };
        if want.starts_with("index:") || [SELECT, "VK_LOADER_DRIVERS_DISABLE", "VK_DRIVER_FILES", "VK_ICD_FILENAMES"].iter().any(|k| set(k)) {
            return;
        }
        c.env(FOR, &g.uuid).env(SELECT, m);
        // NVIDIA's Vulkan driver opens EGL, whose loader takes Mesa's too
        let nvidia = "/usr/share/glvnd/egl_vendor.d/10_nvidia.json";
        if m == "*nvidia*" && !set(EGL) && !set("__EGL_VENDOR_LIBRARY_DIRS") && std::path::Path::new(nvidia).exists() {
            c.env(EGL, nvidia);
        }
    }
    use std::os::unix::process::CommandExt;
    let e = c.exec();
    eprintln!("mtlvk: could not run again with one driver: {e}");
}

/// Every Vulkan device, in the loader's order
pub fn describe(instance: &ash::Instance, physical: &[PhysicalDevice]) -> Vec<Gpu> {
    physical
        .iter()
        .enumerate()
        .map(|(index, p)| {
            let mut id = ash::vk::PhysicalDeviceIDProperties::default();
            let mut driver = ash::vk::PhysicalDeviceDriverProperties::default();
            let mut props = ash::vk::PhysicalDeviceProperties2::default().push_next(&mut id).push_next(&mut driver);
            // SAFETY: a query of the instance's own physical device (Vulkan 1.2 queries; the instance is 1.3)
            unsafe { instance.get_physical_device_properties2(p.raw(), &mut props) };
            let pr = props.properties;
            use ash::vk::PhysicalDeviceType as T;
            let kind = match pr.device_type {
                T::DISCRETE_GPU => "discrete",
                T::INTEGRATED_GPU => "integrated",
                T::VIRTUAL_GPU => "virtual",
                T::CPU => "cpu",
                _ => "other",
            };
            let s = |c: Result<&std::ffi::CStr, _>| c.map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
            let (dn, di) = (s(driver.driver_name_as_c_str()), s(driver.driver_info_as_c_str()));
            let missing: Vec<String> = match p.check() {
                Ok(_) => Vec::new(),
                Err(below) => below.missing.iter().map(ToString::to_string).collect(),
            };
            Gpu {
                index,
                name: s(pr.device_name_as_c_str()),
                vendor_id: pr.vendor_id,
                device_id: pr.device_id,
                kind,
                driver: if di.is_empty() || dn.contains(&di) { dn } else { format!("{dn} {di}") },
                uuid: uuid_str(&id.device_uuid),
                driver_id: driver.driver_id.as_raw(),
                usable: missing.is_empty(),
                missing,
            }
        })
        .collect()
}

/// mtlvk's own pick among the usable, in order: discrete GPUs, then integrated ones, then the rest, a CPU device last
/// (in the loader's order within each), never vrooom. The floor reads only what a device reports; the next is tried
/// when creating the first fails (`main::open_device`).
fn auto(g: &[Gpu]) -> Vec<usize> {
    let rank = |k: &str| match k {
        "discrete" => 0,
        "integrated" => 1,
        "cpu" => 3,
        _ => 2,
    };
    let mut v: Vec<&Gpu> = g.iter().filter(|g| g.usable && !g.only_by_name()).collect();
    v.sort_by_key(|g| (rank(g.kind), g.index));
    v.into_iter().map(|g| g.index).collect()
}

/// The device `want` names among the usable, None when it names none of them
fn named(g: &[Gpu], want: &str) -> Option<usize> {
    let ok = || g.iter().filter(|g| g.usable);
    if want == "cpu" {
        return ok().find(|g| g.kind == "cpu" && !g.only_by_name()).map(|g| g.index);
    }
    if let Some(n) = want.strip_prefix("index:") {
        // MTLVK_DEVICE=<n>: the n-th usable one, in the loader's order (as before)
        return n.parse::<usize>().ok().and_then(|n| ok().nth(n)).map(|g| g.index);
    }
    // each part in turn: "<vendor>:<device>" (hex), else a UUID (dashes and case aside)
    let norm = |s: &str| s.trim().to_ascii_lowercase().replace('-', "");
    want.split(',').map(norm).filter(|w| !w.is_empty()).find_map(|w| {
        let hit = |g: &&Gpu| if w.contains(':') { g.pci() == w } else { norm(&g.uuid) == w };
        ok().find(hit).map(|g| g.index)
    })
}

/// The indexes mtlvk tries to serve on, in order (a device named: only that one; auto: each usable one), and a note
/// when the choice named no usable device (then they are auto's); None when there is none
pub fn pick(g: &[Gpu], want: &str) -> Option<(Vec<usize>, Option<String>)> {
    let (v, note) = match (want, named(g, want)) {
        (_, Some(i)) if want != "auto" => (vec![i], None),
        ("auto", _) => (auto(g), None),
        _ => (auto(g), Some(format!("no usable Vulkan device matches {want}: mtlvk's own pick instead"))),
    };
    (!v.is_empty()).then_some((v, note))
}

/// `mtlvk --list-gpus`: every Vulkan device as a JSON array on stdout (no device is opened)
pub fn list() -> Result<(), String> {
    let mut out = own_stdout();
    prepare_loader(true);
    let instance = metal2vulkan_runtime::Instance::new(&[]).map_err(|e| format!("Vulkan instance: {e}"))?;
    let physical = instance.physical_devices().map_err(|e| format!("physical devices: {e}"))?;
    let g = describe(instance.raw().1, &physical);
    let a = auto(&g).first().copied();
    let rows: Vec<String> = g.iter().map(|x| x.json(Some(x.index) == a)).collect();
    writeln!(out, "[{}]", rows.join(",\n ")).map_err(|e| format!("stdout: {e}"))
}

/// The process's stdout for mtlvk's own answer, with fd 1 sent to stderr from here on: a Vulkan driver loaded in this
/// process may print to stdout (Intel's WDDM library under WSL 2's Dozen prints "dllPath = ..." lines while devices are
/// listed), which would break `--list-gpus`'s JSON for the launcher (core gpu.rs parses all of stdout). Called before
/// the loader or any driver loads; falls back to the plain stdout where the descriptors cannot be moved.
fn own_stdout() -> Box<dyn std::io::Write> {
    use std::os::fd::FromRawFd;
    // SAFETY: dup / dup2 of the process's standard descriptors, before any other thread starts (main's first steps);
    // the duplicate is owned by the File alone
    unsafe {
        let saved = libc::dup(libc::STDOUT_FILENO);
        if saved < 0 {
            return Box::new(std::io::stdout());
        }
        if libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) < 0 {
            libc::close(saved);
            return Box::new(std::io::stdout());
        }
        Box::new(std::fs::File::from_raw_fd(saved))
    }
}

/// `mtlvk --floor`: every Vulkan device and, for one below metal2vulkan-runtime's floor, each item it lacks, one per
/// line (no device is opened). The way to see how far a driver is from the floor (Mesa's Dozen on WSL 2: select it
/// with VK_DRIVER_FILES=<dzn_icd json>, issue #362).
pub fn floor() -> Result<(), String> {
    let mut out = own_stdout();
    prepare_loader(true);
    let instance = metal2vulkan_runtime::Instance::new(&[]).map_err(|e| format!("Vulkan instance: {e}"))?;
    let physical = instance.physical_devices().map_err(|e| format!("physical devices: {e}"))?;
    let g = describe(instance.raw().1, &physical);
    let report = if g.is_empty() { "no Vulkan device\n".to_string() } else { floor_report(&g) };
    out.write_all(report.as_bytes()).map_err(|e| format!("stdout: {e}"))
}

fn floor_report(g: &[Gpu]) -> String {
    let mut o = String::new();
    for x in g {
        o.push_str(&format!("{}: {} ({}, {}, {})
", x.index, x.name, x.kind, x.driver, x.pci()));
        if x.missing.is_empty() {
            o.push_str("   above the floor
");
        } else {
            let n = x.missing.len();
            o.push_str(&format!("   below the floor: lacks {n} item{}
", if n == 1 { "" } else { "s" }));
            for m in &x.missing {
                o.push_str(&format!("   - {m}\n"));
            }
        }
    }
    o
}

/// `<socket>.gpu` (mtlvk.sock -> mtlvk.gpu): the device this mtlvk serves on and what it was asked for, so a boot or
/// the launcher shares it only with phones that want the same GPU
pub fn record(sock: &str, g: &Gpu) {
    let path = std::path::Path::new(sock).with_extension("gpu");
    let body = format!(
        "{{\"want\":{},\"id\":{},\"uuid\":{},\"pci\":{},\"name\":{},\"type\":{},\"driver\":{},\"pid\":{}}}\n",
        json_str(&want()),
        json_str(&g.id()),
        json_str(&g.uuid),
        json_str(&g.pci()),
        json_str(&g.name),
        json_str(g.kind),
        json_str(&g.driver),
        std::process::id()
    );
    let tmp = path.with_extension("gpu.tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn g(index: usize, kind: &'static str, uuid: &str, v: u32, d: u32) -> Gpu {
        Gpu { index, name: format!("g{index}"), vendor_id: v, device_id: d, kind, driver: String::new(), uuid: uuid.into(), driver_id: 0, usable: true, missing: Vec::new() }
    }
    #[test]
    fn names_what_a_device_lacks() {
        let mut dozen = g(1, "discrete", "00000000-0000-0000-0000-000000000001", 0x1002, 0x73df);
        dozen.name = "Microsoft Direct3D12 (AMD Radeon RX 6750 XT)".into();
        dozen.driver = "Dozen".into();
        dozen.usable = false;
        dozen.missing = vec!["Vulkan 1.2.0, below 1.3".into(), "VK_EXT_robustness2".into(), "VkPhysicalDeviceFeatures.logicOp".into()];
        let l = vec![g(0, "cpu", "6d657361-3236-2e32-2e35-000000000000", 0x10005, 0), dozen];
        assert_eq!(
            floor_report(&l),
            "0: g0 (cpu, , 10005:0000)\n   above the floor\n\
             1: Microsoft Direct3D12 (AMD Radeon RX 6750 XT) (discrete, Dozen, 1002:73df)\n   below the floor: lacks 3 items\n\
             \x20  - Vulkan 1.2.0, below 1.3\n   - VK_EXT_robustness2\n   - VkPhysicalDeviceFeatures.logicOp\n"
        );
        assert_eq!(
            l[1].json(false),
            "{\"index\":1,\"id\":\"00000000-0000-0000-0000-000000000001,1002:73df\",\"uuid\":\"00000000-0000-0000-0000-000000000001\",\"pci\":\"1002:73df\",\"name\":\"Microsoft Direct3D12 (AMD Radeon RX 6750 XT)\",\"type\":\"discrete\",\"driver\":\"Dozen\",\"usable\":false,\"auto\":false,\"missing\":[\"Vulkan 1.2.0, below 1.3\",\"VK_EXT_robustness2\",\"VkPhysicalDeviceFeatures.logicOp\"]}"
        );
        assert!(l[0].json(true).ends_with("\"auto\":true,\"missing\":[]}"));
    }
    #[test]
    fn picks() {
        let l = vec![
            g(0, "integrated", "00000000-7a00-0000-0000-000000000000", 0x1002, 0x13c0),
            g(1, "cpu", "6d657361-3236-2e32-2e35-000000000000", 0x10005, 0),
            g(2, "discrete", "db9f2c19-5281-1700-f6e4-7ed08fa734f0", 0x10de, 0x2b85),
        ];
        // auto: every usable device in its order, so one that fails vkCreateDevice gives way to the next (#362)
        assert_eq!(pick(&l, "auto").unwrap(), (vec![2, 0, 1], None));
        // a device named: only that one
        assert_eq!(pick(&l, "cpu").unwrap(), (vec![1], None));
        assert_eq!(pick(&l, "00000000-7a00-0000-0000-000000000000,1002:13c0").unwrap(), (vec![0], None));
        // the UUID changed (another PCI slot): vendor:device
        assert_eq!(pick(&l, "11111111-7a00-0000-0000-000000000000,1002:13c0").unwrap(), (vec![0], None));
        assert_eq!(pick(&l, "DB9F2C1952811700F6E47ED08FA734F0").unwrap(), (vec![2], None));
        assert_eq!(pick(&l, "index:0").unwrap(), (vec![0], None));
        let (v, note) = pick(&l, "ffffffff-0000-0000-0000-000000000000").unwrap();
        assert!(v == [2, 0, 1] && note.is_some());
        assert_eq!(l[2].id(), "db9f2c19-5281-1700-f6e4-7ed08fa734f0,10de:2b85");
    }
    #[test]
    fn vrooom_only_by_name() {
        let vrooom = g(0, "cpu", "56524f4f-4f4d-2d44-4556-2d3030303031", 0x1ae0, 0x5652_0001);
        assert_eq!(vrooom.pci(), VROOOM);
        let id = vrooom.id();
        let mut l = vec![vrooom, g(1, "cpu", "6d657361-3236-2e32-2e35-000000000000", 0x10005, 0)];
        assert_eq!(pick(&l, "auto").unwrap(), (vec![1], None));
        assert_eq!(pick(&l, "cpu").unwrap(), (vec![1], None));
        assert_eq!(pick(&l, &id).unwrap(), (vec![0], None));
        l.pop();
        assert!(pick(&l, "auto").is_none() && pick(&l, "cpu").is_none());
    }
}
