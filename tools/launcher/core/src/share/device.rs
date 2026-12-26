//! The device page's panels the launcher has (gui/src/phone.rs, devctl_ui.rs), for the browser: the overview and
//! Performance (processes, the GPU helper), Logs (a tail kept per device while someone reads it), Features (the iOS
//! feature set), Simulate (appearance, text size, Increase Contrast, fidelity, the hardware keyboard) and Restart.
//! Server-wide or destructive things (versions, pre-translation, erase, clone, remove, a device's boot settings) stay
//! in the launcher and the CLI: a share link drives a device, it doesn't administer the machine.
use crate::features;
use crate::instance::{self, Instance, Phase, Status};
use crate::logs::Tail;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A request's answer: a JSON body, or an HTTP code and a message
pub type Answer = Result<Value, (u16, String)>;

fn bad(code: u16, msg: impl Into<String>) -> (u16, String) {
    (code, msg.into())
}

struct LogTail {
    tail: Tail,
    /// lines ever added (the newest line's number; the buffer holds the last `tail.lines.len()` of them)
    total: u64,
    boot: Option<f64>,
    used: Instant,
}

struct Polled {
    monitor: instance::Monitor,
    at: Option<Instant>,
    /// the devices of that poll and the status of each, in the same order
    insts: Vec<Instance>,
    statuses: Vec<Status>,
}

pub struct Devices {
    /// CPU is sampled between polls: one monitor for every request, its last poll kept a moment
    monitor: Mutex<Polled>,
    logs: Mutex<HashMap<String, LogTail>>,
    /// the simulated location each device was last given here (locationd has no "what is it now"), by device id
    locations: Mutex<HashMap<String, Value>>,
}

impl Default for Devices {
    fn default() -> Self {
        // its /proc snapshots serve the hub's other polls too (instance::share_scans)
        let monitor = Polled { monitor: instance::Monitor::sharing(), at: None, insts: vec![], statuses: vec![] };
        Devices { monitor: Mutex::new(monitor), logs: Default::default(), locations: Default::default() }
    }
}

impl Devices {
    /// Every device's status (processes, CPU, the GPU helper), at most every 1.5 s
    pub fn statuses(&self) -> Vec<Status> {
        self.polled(|p| p.statuses.clone())
    }

    /// Every device and its status, one for one
    pub fn listed(&self) -> (Vec<Instance>, Vec<Status>) {
        self.polled(|p| (p.insts.clone(), p.statuses.clone()))
    }

    /// The device list changed: the next request reads it again
    pub fn forget(&self) {
        self.monitor.lock().unwrap().at = None;
    }

    fn polled<T>(&self, get: impl FnOnce(&Polled) -> T) -> T {
        let mut p = self.monitor.lock().unwrap();
        if p.at.is_none_or(|t| t.elapsed() > Duration::from_millis(1500)) {
            p.insts = instance::list();
            let Polled { monitor, insts, .. } = &mut *p;
            let st = monitor.poll(insts);
            p.statuses = st;
            p.at = Some(Instant::now());
        }
        get(&p)
    }

    fn status(&self, id: &str) -> Option<Status> {
        self.statuses().into_iter().find(|s| s.id == id)
    }

    /// The overview and Performance: screen, the process table (largest first, 25), the GPU helper, whether settings
    /// changed since the boot
    pub fn detail(&self, inst: &Instance) -> Answer {
        let st = self.status(&inst.id);
        let on = st.as_ref().is_some_and(|s| s.phase != Phase::Off);
        let s = st.as_ref().filter(|_| on);
        let mut procs: Vec<&instance::Proc> = s.map(|s| s.procs.iter().collect()).unwrap_or_default();
        procs.sort_by(|a, b| b.pss_mb.total_cmp(&a.pss_mb));
        Ok(json!({
            "phase": st.as_ref().map(|s| s.phase),
            "screen": [inst.screen.0, inst.screen.1],
            "memory_mb": s.map(|s| s.pss_mb), "cpu_pct": s.map(|s| s.cpu_pct), "uptime_ms": s.and_then(|s| s.uptime_s).map(|u| (u * 1000.0) as u64),
            "processes": s.map(|s| s.procs.len()),
            "procs": procs.iter().take(25).map(|p| json!({"pid": p.pid, "name": p.comm, "memory_mb": p.pss_mb, "cpu_pct": p.cpu_pct})).collect::<Vec<_>>(),
            "gpu": s.and_then(|s| s.gpu.as_ref()).map(|g| json!({"pid": g.pid, "memory_mb": g.pss_mb, "cpu_pct": g.cpu_pct, "users": g.users,
                "name": g.device.as_ref().map(|d| d.label()), "short": g.device.as_ref().map(|d| d.compact()), "driver": g.device.as_ref().map(|d| d.driver.clone()),
                "buffers": g.buffers.as_ref().filter(|b| b.direct + b.udmabuf_buffers + b.mirrored > 0).map(|b| json!({"summary": b.summary(), "copying": b.copying(),
                    "shared": b.direct, "udmabuf": b.udmabuf_buffers, "copied": b.mirrored}))})),
            "needs_restart": instance::needs_restart(inst, st.as_ref()),
        }))
    }

    /// Restart: stop and start again, on a thread (a stop waits for the device to go down)
    pub fn restart(&self, inst: &Instance) -> Answer {
        let all = self.statuses();
        let st = all.iter().find(|s| s.id == inst.id).cloned();
        let others: Vec<Status> = all.into_iter().filter(|s| s.id != inst.id).collect();
        let inst = inst.clone();
        std::thread::spawn(move || {
            let _ = instance::restart(&inst, st.as_ref(), &others);
        });
        Ok(json!({"restarting": true}))
    }

    /// Log lines after line `after` (0: the last ones), up to 1000, newest last; `group` / `q` filter them as the
    /// launcher's Logs section does. The tail lives while someone reads it (a minute after the last read).
    pub fn logs(&self, inst: &Instance, after: u64, group: &str, q: &str) -> Answer {
        let st = self.status(&inst.id);
        let boot = st.as_ref().and_then(|s| s.boot_time);
        let mut all = self.logs.lock().unwrap();
        all.retain(|_, t| t.used.elapsed() < Duration::from_secs(60));
        let t = all.entry(inst.id.clone()).or_insert_with(|| LogTail { tail: Tail::new(vec![]), total: 0, boot: None, used: Instant::now() });
        // one tail per boot: a restart starts over (the dirs may change)
        if t.tail.srcs.is_empty() || (boot.is_some() && t.boot != boot) {
            t.tail = Tail::new(instance::log_sources(inst, st.as_ref()));
            t.tail.since = boot;
            t.boot = boot;
        }
        t.used = Instant::now();
        t.total += t.tail.poll() as u64;
        let first = t.total - t.tail.lines.len() as u64 + 1;
        let q = q.to_lowercase();
        let lines: Vec<Value> = t
            .tail
            .lines
            .iter()
            .enumerate()
            .map(|(i, l)| (first + i as u64, l))
            .filter(|(n, l)| *n > after && (group.is_empty() || l.group == group) && (q.is_empty() || l.text.to_lowercase().contains(&q) || l.source.to_lowercase().contains(&q)))
            .map(|(n, l)| {
                let (time, msg) = crate::logs::split_time(&l.text);
                json!({"n": n, "group": l.group, "source": l.source, "time": time, "text": msg})
            })
            .collect();
        let skip = lines.len().saturating_sub(1000);
        // a restart restarted the numbering: the page starts over when `last` goes down
        Ok(json!({"last": t.total, "boot": boot, "groups": t.tail.groups(), "lines": &lines[skip..]}))
    }

    /// Features (iPhone and iPad): the preset, each feature and what it costs
    pub fn features(&self, inst: &Instance) -> Answer {
        if inst.platform != "ios" {
            return Err(bad(400, "features are for iPhone and iPad"));
        }
        let prof = features::load(&inst.dir);
        let st = self.status(&inst.id);
        Ok(json!({
            "preset": features::preset_of(&prof),
            "features": features::list(&inst.dir).into_iter().map(|f| json!({"id": f.id, "title": f.title, "desc": f.desc, "tech": f.tech, "enabled": f.enabled, "default": f.default, "cost_mb": f.cost_mb})).collect::<Vec<_>>(),
            "running": st.as_ref().is_some_and(|s| s.phase != Phase::Off),
            "needs_restart": instance::needs_restart(inst, st.as_ref()),
        }))
    }

    /// `{"preset": "full" | "lean" | "minimal"}` or `{"id": …, "on": bool}`
    pub fn set_feature(&self, inst: &Instance, b: &Value) -> Answer {
        if inst.platform != "ios" {
            return Err(bad(400, "features are for iPhone and iPad"));
        }
        let r = if let Some(p) = b["preset"].as_str() {
            if !["full", "lean", "minimal"].contains(&p) {
                return Err(bad(400, "preset: full, lean or minimal"));
            }
            features::apply_preset(&inst.dir, p)
        } else {
            let id = b["id"].as_str().ok_or_else(|| bad(400, "id: a feature"))?;
            if !features::defs().features.iter().any(|f| f.id == id) {
                return Err(bad(404, "no such feature"));
            }
            features::set(&inst.dir, id, b["on"].as_bool().unwrap_or(true))
        };
        r.map_err(|e| bad(500, format!("{e:#}")))?;
        self.features(inst)
    }

    /// GPU: the device's setting (BootSettings::gpu), the choices, the GPU it renders on now; restart to apply
    pub fn gpu(&self, inst: &Instance) -> Answer {
        // no GPU list (mtlvk not built or no Vulkan): the choices are Auto and CPU
        let l = crate::gpu::list().unwrap_or_default();
        let st = self.status(&inst.id);
        let set = instance::load_settings(&inst.dir);
        let now = st.as_ref().filter(|s| s.phase != Phase::Off).and_then(|s| s.gpu.as_ref()).and_then(|g| g.device.as_ref()).map(|d| d.label());
        Ok(json!({
            "gpu": if set.gpu.is_empty() { "auto".to_string() } else { set.gpu.clone() },
            "label": crate::gpu::setting_label(&set.gpu, &l),
            "choices": crate::gpu::choices(&l).into_iter().map(|(v, l)| json!({"value": v, "label": l})).collect::<Vec<_>>(),
            "metal": set.metal != "0",
            "renders_on": now,
            "running": st.as_ref().is_some_and(|s| s.phase != Phase::Off),
            "needs_restart": instance::needs_restart(inst, st.as_ref()),
        }))
    }

    /// `{"gpu": "auto" | "cpu" | an id | part of a name}`
    pub fn set_gpu(&self, inst: &Instance, b: &Value) -> Answer {
        let w = b["gpu"].as_str().ok_or_else(|| bad(400, "gpu: auto, cpu or a GPU"))?;
        crate::gpu::set(&inst.dir, w).map_err(|e| bad(400, format!("{e:#}")))?;
        self.gpu(inst)
    }

    /// Simulate: what `x86sim ui` and `x86sim fidelity` say, and the hardware keyboard
    pub fn simulate(&self, inst: &Instance) -> Answer {
        let (mut appearance, mut content_size, mut contrast) = (String::new(), String::new(), String::new());
        if let Ok(t) = cli(inst, &["ui"]) {
            for l in t.lines() {
                match l.split_once(": ") {
                    Some(("appearance", v)) => appearance = v.into(),
                    Some(("content_size", v)) => content_size = v.into(),
                    Some(("increase_contrast", v)) => contrast = v.into(),
                    _ => {}
                }
            }
        }
        let fidelity = cli(inst, &["fidelity"]).map(|t| t.split_whitespace().next().unwrap_or("high").to_string()).unwrap_or_else(|_| "high".into());
        let phase = self.status(&inst.id).map(|s| s.phase).unwrap_or(Phase::Off);
        Ok(json!({
            "phase": phase,
            "appearance": appearance, "content_size": content_size, "increase_contrast": contrast == "enabled",
            "fidelity": fidelity, "hw_keyboard": crate::ax::hw_keyboard_connected(inst),
        }))
    }

    /// One change: `{"appearance": "light"}`, `{"content_size": "large"}`, `{"increase_contrast": true}`,
    /// `{"fidelity": "fast"}` or `{"hw_keyboard": false}`
    pub fn set_simulate(&self, inst: &Instance, b: &Value) -> Answer {
        use crate::devctl::SIZES;
        let phase = self.status(&inst.id).map(|s| s.phase).unwrap_or(Phase::Off);
        if matches!(phase, Phase::Starting | Phase::Stopping) {
            return Err(bad(409, "wait until the device has started or stopped"));
        }
        let r = if let Some(v) = b["appearance"].as_str() {
            if !["light", "dark"].contains(&v) {
                return Err(bad(400, "appearance: light or dark"));
            }
            cli(inst, &["ui", "appearance", v])
        } else if let Some(v) = b["content_size"].as_str() {
            if !SIZES.contains(&v) {
                return Err(bad(400, "unknown text size"));
            }
            cli(inst, &["ui", "content_size", v])
        } else if let Some(on) = b["increase_contrast"].as_bool() {
            cli(inst, &["ui", "increase_contrast", if on { "enabled" } else { "disabled" }])
        } else if let Some(v) = b["fidelity"].as_str() {
            if !["fast", "high"].contains(&v) {
                return Err(bad(400, "fidelity: fast or high"));
            }
            cli(inst, &["fidelity", v])
        } else if let Some(on) = b["hw_keyboard"].as_bool() {
            crate::ax::keyboard(inst, "hardware", if on { "connect" } else { "disconnect" }, crate::ax::After::None).map(|o| o.did).map_err(|e| format!("{e:#}"))
        } else {
            return Err(bad(400, "nothing to change"));
        };
        r.map_err(|e| bad(500, e.lines().last().unwrap_or(&e).to_string()))?;
        self.simulate(inst)
    }
}

impl Devices {
    /// Location: the built-in scenarios (City Run, Freeway Drive, ...) and what this hub last set
    pub fn location(&self, inst: &Instance) -> Answer {
        let dev = crate::simctl::Dev::of(inst);
        let running = dev.running();
        // a device still starting may not answer yet: the fold still sets a place or a route
        let scenarios: Vec<String> = if running { crate::simctl::location_scenarios(&dev).map(|v| v.into_iter().map(|s| s.0).collect()).unwrap_or_default() } else { vec![] };
        let mut m = self.locations.lock().unwrap();
        if !running {
            m.remove(&inst.id); // a stopped device has lost what was set
        }
        let current = m.get(&inst.id).cloned().unwrap_or(Value::Null);
        drop(m);
        Ok(json!({"running": running, "scenarios": scenarios, "current": current}))
    }

    /// One change, as `x86sim location` (CLSimulationManager -> locationd): `{"point": "30.0444, 31.2357"}` (also a
    /// map link with the place in it), `{"clear": true}`, `{"scenario": "City Run"}`, or `{"route": "lat,lon\nlat,lon
    /// ...", "speed": 20}` (m/s, waypoints one per line or separated by `;`)
    pub fn set_location(&self, inst: &Instance, b: &Value) -> Answer {
        use crate::simctl::Location;
        let dev = crate::simctl::Dev::of(inst);
        if !dev.running() {
            return Err(bad(409, format!("{} is not running", inst.name)));
        }
        let (l, current) = if b["clear"] == true {
            (Location::Clear, Value::Null)
        } else if let Some(p) = b["point"].as_str() {
            let [lat, lon] = point(p).ok_or_else(|| bad(400, "a place: lat, lon (or a map link with them)"))?;
            (Location::Set(lat, lon), json!({"kind": "point", "lat": lat, "lon": lon}))
        } else if let Some(n) = b["scenario"].as_str().filter(|n| !n.is_empty()) {
            (Location::Scenario(n.to_string()), json!({"kind": "scenario", "name": n}))
        } else if let Some(r) = b["route"].as_str() {
            let points: Vec<[f64; 2]> = r.split(['\n', ';']).map(str::trim).filter(|l| !l.is_empty()).map(|l| point(l).ok_or_else(|| bad(400, format!("not a place: {l}")))).collect::<Result<_, _>>()?;
            if points.len() < 2 {
                return Err(bad(400, "a route needs at least two places"));
            }
            let speed = match &b["speed"] {
                Value::Null => 20.0,
                v => v.as_f64().filter(|v| *v > 0.0 && *v <= 1000.0).ok_or_else(|| bad(400, "a speed in m/s, above 0 and at most 1000"))?,
            };
            (Location::Route { points: points.clone(), opts: vec![("speed".into(), speed)] }, json!({"kind": "route", "points": points, "speed": speed}))
        } else {
            return Err(bad(400, "nothing to change"));
        };
        crate::simctl::location(&dev, &l).map_err(|e| bad(500, format!("{e:#}")))?;
        let mut m = self.locations.lock().unwrap();
        if current.is_null() {
            m.remove(&inst.id);
        } else {
            m.insert(inst.id.clone(), current);
        }
        drop(m);
        self.location(inst)
    }
}

/// A place: "lat, lon" (space, comma or both between them), or the first such pair in a map link
/// (`.../@30.0444,31.2357,15z`, `?q=30.04,31.23`, `?ll=…`, `#map=15/30.04/31.23`)
fn point(s: &str) -> Option<[f64; 2]> {
    let ok = |a: f64, b: f64| ((-90.0..=90.0).contains(&a) && (-180.0..=180.0).contains(&b)).then_some([a, b]);
    let nums = |t: &str| -> Vec<f64> { t.split([',', ' ', '/', '&', '=', '@', '?', '#']).filter(|x| !x.is_empty()).filter_map(|x| x.parse::<f64>().ok()).collect() };
    let t = s.trim();
    // just the two numbers (a link's other numbers, a zoom or a house number, are not a place)
    if !t.chars().any(|c| c.is_ascii_alphabetic()) {
        return if let [a, b] = nums(t)[..] { ok(a, b) } else { None };
    }
    // a link: the place follows "@", "q=", "ll=", "query=", "destination=", "geo:" or "map=<zoom>/"
    for key in ["@", "q=", "ll=", "query=", "destination=", "geo:"] {
        if let Some(i) = t.find(key) {
            let rest = &t[i + key.len()..];
            let end = rest.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | ',' | '+'))).unwrap_or(rest.len());
            if let [a, b, ..] = nums(&rest[..end].replace('+', ""))[..] {
                return ok(a, b);
            }
        }
    }
    if let Some(i) = t.find("map=") {
        let v: Vec<f64> = t[i + 4..].split(['/', '&']).filter_map(|x| x.parse().ok()).collect();
        if let [_, a, b, ..] = v[..] {
            return ok(a, b);
        }
    }
    None
}

#[cfg(test)]
mod location_tests {
    use super::point;

    #[test]
    fn places_from_text_and_links() {
        assert_eq!(point("30.0444, 31.2357"), Some([30.0444, 31.2357]));
        assert_eq!(point("30.0444 31.2357"), Some([30.0444, 31.2357]));
        assert_eq!(point("-33.86,151.21"), Some([-33.86, 151.21]));
        assert_eq!(point("https://www.google.com/maps/@30.0444,31.2357,15z"), Some([30.0444, 31.2357]));
        assert_eq!(point("https://maps.google.com/?q=30.0444,31.2357"), Some([30.0444, 31.2357]));
        assert_eq!(point("https://maps.apple.com/?ll=30.0444,31.2357&z=10"), Some([30.0444, 31.2357]));
        assert_eq!(point("https://www.openstreetmap.org/#map=15/30.0444/31.2357"), Some([30.0444, 31.2357]));
        assert_eq!(point("geo:30.0444,31.2357"), Some([30.0444, 31.2357]));
        assert_eq!(point("https://www.google.com/maps/place/Cairo/@30.0444,31.2357,12z/data=!3m1!4b1"), Some([30.0444, 31.2357]));
        assert_eq!(point("https://maps.apple.com/?address=10%20Main%20St&z=10"), None);
        assert_eq!(point("NaN, 1"), None);
        assert_eq!(point("1, 2, 3"), None);
        assert_eq!(point("91, 10"), None);
        assert_eq!(point("Cairo"), None);
        assert_eq!(point(""), None);
    }
}

/// `x86sim <cmd> <device> <args…>` in-process (core devctl.rs): its output, trimmed
pub(super) fn cli(inst: &Instance, args: &[&str]) -> Result<String, String> {
    let rest: Vec<String> = args[1..].iter().map(|s| s.to_string()).collect();
    crate::devctl::run_captured(&inst.dir, args[0], &rest, &|| false).map(|t| t.trim().to_string()).map_err(|e| e.to_string())
}
