//! CoreMotion's sensors for a device's apps (x86sim motion; host/simmotion, docs/protocols/MOTION.md). Apps read
//! <device>/data/x86sim-motion/state, which libsimmotion checks every 100 ms: a constant sample (set), a recording
//! played at its timestamps (play), or nothing (lying face up, still). This side turns what it is given (an attitude,
//! a gravity, a CSV or JSON recording) into complete samples: the attitude, user acceleration, rotation rate, magnetic
//! field and raw accelerometer, each derived from the others where the input lacks it, so every CMMotionManager API
//! reads values that agree with each other.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// One moment of motion. q: the attitude as a quaternion (w, x, y, z) that turns the device frame into the reference
/// frame, whose x points to magnetic north and z up (CoreMotion's xMagneticNorthZVertical); CMAttitude's roll, pitch
/// and yaw are its Z-X-Y Euler angles. The vectors are in the device frame: user acceleration and the raw accelerometer
/// in g (lying face up the accelerometer reads 0, 0, -1), rotation rate in rad/s, magnetic field in microtesla.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub q: [f64; 4],
    pub ua: [f64; 3],
    pub rr: [f64; 3],
    pub mf: [f64; 3],
    pub acc: [f64; 3],
}

/// The earth's field where the reference frame's x is magnetic north and z up: a mid latitude's (22 uT north, 42 down)
pub const EARTH_FIELD: [f64; 3] = [22.0, 0.0, -42.0];

/// The orientations `set` knows by name (as UIDeviceOrientation's), with their roll, pitch, yaw in degrees
pub const PRESETS: [(&str, [f64; 3]); 6] = [
    ("faceup", [0.0, 0.0, 0.0]),
    ("facedown", [180.0, 0.0, 0.0]),
    ("portrait", [0.0, 90.0, 0.0]),
    ("upsidedown", [0.0, -90.0, 0.0]),
    ("landscapeleft", [-90.0, 0.0, 0.0]),
    ("landscaperight", [90.0, 0.0, 0.0]),
];

fn qmul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ]
}

fn conj(q: [f64; 4]) -> [f64; 4] {
    [q[0], -q[1], -q[2], -q[3]]
}

fn normalized(q: [f64; 4]) -> [f64; 4] {
    let n = q.iter().map(|x| x * x).sum::<f64>().sqrt();
    if n < 1e-12 {
        return [1.0, 0.0, 0.0, 0.0];
    }
    q.map(|x| x / n)
}

/// The attitude of CMAttitude's roll, pitch and yaw (radians): yaw about z, then pitch about x, then roll about y
pub fn from_euler(roll: f64, pitch: f64, yaw: f64) -> [f64; 4] {
    let h = |a: f64| ((a / 2.0).cos(), (a / 2.0).sin());
    let ((cr, sr), (cp, sp), (cy, sy)) = (h(roll), h(pitch), h(yaw));
    qmul(qmul([cy, 0.0, 0.0, sy], [cp, sp, 0.0, 0.0]), [cr, 0.0, sr, 0.0])
}

/// CMAttitude's roll, pitch and yaw (radians) of an attitude: the formulas of -[CMAttitude roll|pitch|yaw]
pub fn euler(q: [f64; 4]) -> [f64; 3] {
    let [w, x, y, z] = q;
    let roll = -(2.0 * (x * z - w * y)).atan2(1.0 - 2.0 * (x * x + y * y));
    let pitch = (2.0 * (w * x + y * z)).clamp(-1.0, 1.0).asin();
    let yaw = -(2.0 * (x * y - w * z)).atan2(1.0 - 2.0 * (x * x + z * z));
    [roll, pitch, yaw]
}

/// A reference-frame vector in the device frame
pub fn to_device(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let r = qmul(qmul(conj(q), [0.0, v[0], v[1], v[2]]), q);
    [r[1], r[2], r[3]]
}

/// CMDeviceMotion's gravity of an attitude (g, device frame): what CoreMotion computes from the quaternion
pub fn gravity(q: [f64; 4]) -> [f64; 3] {
    to_device(q, [0.0, 0.0, -1.0])
}

/// The attitude with this gravity (any length; device frame) and yaw: pitch and roll are what gravity fixes
pub fn from_gravity(g: [f64; 3], yaw: f64) -> Result<[f64; 4]> {
    let n = (g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt();
    if n < 1e-6 {
        bail!("a gravity of zero length has no direction");
    }
    let g = g.map(|x| x / n);
    // (+ 0.0: a -0.0 from z = 0 would make atan2 answer a half turn of roll for an upright device)
    Ok(from_euler(g[0].atan2(-g[2] + 0.0), (-g[1]).clamp(-1.0, 1.0).asin(), yaw))
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

impl Sample {
    /// Held still in this attitude: no user acceleration, no rotation, the earth's field
    pub fn still(q: [f64; 4]) -> Sample {
        let q = normalized(q);
        Sample { q, ua: [0.0; 3], rr: [0.0; 3], mf: to_device(q, EARTH_FIELD), acc: gravity(q) }
    }

    fn json(&self) -> Value {
        json!({"q": self.q, "ua": self.ua, "rr": self.rr, "mf": self.mf, "acc": self.acc})
    }

    fn from_json(v: &Value) -> Option<Sample> {
        let a = |k: &str, n: usize| -> Option<Vec<f64>> { v[k].as_array().filter(|a| a.len() == n)?.iter().map(Value::as_f64).collect() };
        let three = |k: &str| a(k, 3).map(|v| [v[0], v[1], v[2]]);
        let q = a("q", 4)?;
        Some(Sample { q: [q[0], q[1], q[2], q[3]], ua: three("ua")?, rr: three("rr")?, mf: three("mf")?, acc: three("acc")? })
    }

    /// One line: roll, pitch, yaw (degrees), gravity, user acceleration, rotation rate, field
    pub fn describe(&self) -> String {
        let [r, p, y] = euler(self.q).map(f64::to_degrees);
        let v = |a: [f64; 3]| format!("{:.3}, {:.3}, {:.3}", a[0], a[1], a[2]);
        format!(
            "roll {r:.1}, pitch {p:.1}, yaw {y:.1} deg; gravity {} g; user acceleration {} g; rotation rate {} rad/s; magnetic field {} uT",
            v(gravity(self.q)),
            v(self.ua),
            v(self.rr),
            v(self.mf)
        )
    }
}

/// "x,y,z" (or with spaces) -> N numbers
pub fn numbers<const N: usize>(s: &str, what: &str) -> Result<[f64; N]> {
    let v: Vec<f64> = s.split([',', ' ']).filter(|p| !p.is_empty()).map(|p| p.trim().parse::<f64>()).collect::<std::result::Result<_, _>>().with_context(|| format!("{what}: not numbers: {s:?}"))?;
    v.try_into().map_err(|v: Vec<f64>| anyhow::anyhow!("{what}: {N} numbers, not {} ({s:?})", v.len()))
}

/// What `motion set` was given: a named orientation or an attitude / quaternion / gravity, and the motion on top
#[derive(Debug, Default, Clone)]
pub struct SetArgs {
    pub preset: Option<String>,
    /// roll, pitch, yaw in degrees
    pub attitude: Option<[f64; 3]>,
    /// x, y, z, w (CMQuaternion's order)
    pub quaternion: Option<[f64; 4]>,
    pub gravity: Option<[f64; 3]>,
    pub user_acceleration: Option<[f64; 3]>,
    pub rotation_rate: Option<[f64; 3]>,
    pub magnetic_field: Option<[f64; 3]>,
}

impl SetArgs {
    pub fn sample(&self) -> Result<Sample> {
        let given = [self.preset.is_some(), self.attitude.is_some(), self.quaternion.is_some(), self.gravity.is_some()].iter().filter(|b| **b).count();
        if given > 1 {
            bail!("one of a named orientation, --attitude, --quaternion and --gravity");
        }
        let q = if let Some(p) = &self.preset {
            let key: String = p.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
            let key = match key.as_str() {
                "flat" | "still" | "rest" => "faceup",
                "portraitupsidedown" => "upsidedown",
                k => k,
            };
            let Some((_, [r, p, y])) = PRESETS.iter().find(|(n, _)| *n == key) else {
                bail!("{p}: not one of {}", PRESETS.map(|(n, _)| n).join(", "));
            };
            from_euler(r.to_radians(), p.to_radians(), y.to_radians())
        } else if let Some([r, p, y]) = self.attitude {
            from_euler(r.to_radians(), p.to_radians(), y.to_radians())
        } else if let Some([x, y, z, w]) = self.quaternion {
            normalized([w, x, y, z])
        } else if let Some(g) = self.gravity {
            from_gravity(g, 0.0)?
        } else {
            [1.0, 0.0, 0.0, 0.0]
        };
        let mut s = Sample::still(q);
        if let Some(ua) = self.user_acceleration {
            s.ua = ua;
            s.acc = add(gravity(s.q), ua);
        }
        if let Some(rr) = self.rotation_rate {
            s.rr = rr;
        }
        if let Some(mf) = self.magnetic_field {
            s.mf = mf;
        }
        Ok(s)
    }
}

// ---- recordings

/// A column name as compared: lower case, letters and digits only (gravity_x, gravityX and gravity.x are one)
fn key(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

const TIME: [&str; 6] = ["t", "time", "timestamp", "secondselapsed", "seconds", "elapsed"];
const QUAT: [&str; 3] = ["q", "quaternion", "attitudequaternion"];
const GRAVITY: [&str; 1] = ["gravity"];
const USER: [&str; 3] = ["useracceleration", "useraccel", "useracc"];
const RATE: [&str; 4] = ["rotationrate", "gyro", "gyroscope", "rotation"];
const FIELD: [&str; 5] = ["magneticfield", "magneticfieldfield", "magnetometer", "mag", "field"];
const ACCEL: [&str; 4] = ["acceleration", "accelerometer", "accel", "acc"];

fn three(row: &HashMap<String, f64>, names: &[&str]) -> Option<[f64; 3]> {
    names.iter().find_map(|n| Some([*row.get(&format!("{n}x"))?, *row.get(&format!("{n}y"))?, *row.get(&format!("{n}z"))?]))
}

fn quat(row: &HashMap<String, f64>) -> Option<[f64; 4]> {
    QUAT.iter().find_map(|n| Some([*row.get(&format!("{n}w"))?, *row.get(&format!("{n}x"))?, *row.get(&format!("{n}y"))?, *row.get(&format!("{n}z"))?]))
}

fn euler_cols(row: &HashMap<String, f64>) -> Option<[f64; 3]> {
    ["", "attitude"].iter().find_map(|p| Some([*row.get(&format!("{p}roll"))?, *row.get(&format!("{p}pitch"))?, *row.get(&format!("{p}yaw"))?]))
}

/// One recording row's values (column name -> number) as a sample; the rotation rate None when it has none (it is
/// then derived from the attitudes around it)
fn row_sample(row: &HashMap<String, f64>, prev: [f64; 4]) -> Result<(Sample, bool)> {
    let acc = three(row, &ACCEL);
    let q = if let Some(q) = quat(row) {
        normalized(q)
    } else if let Some([r, p, y]) = euler_cols(row) {
        from_euler(r, p, y)
    } else if let Some(g) = three(row, &GRAVITY) {
        from_gravity(g, euler(prev)[2])?
    } else if let Some(a) = acc.filter(|a| a.iter().map(|x| x * x).sum::<f64>() > 0.01) {
        // only the accelerometer: its direction taken for gravity
        from_gravity(a, euler(prev)[2])?
    } else {
        prev
    };
    let g = gravity(q);
    let ua = three(row, &USER).or(acc.map(|a| sub(a, g))).unwrap_or([0.0; 3]);
    let rr = three(row, &RATE);
    Ok((Sample { q, ua, rr: rr.unwrap_or([0.0; 3]), mf: three(row, &FIELD).unwrap_or_else(|| to_device(q, EARTH_FIELD)), acc: acc.unwrap_or_else(|| add(g, ua)) }, rr.is_some()))
}

/// The rotation rate (device frame) that turns attitude a into b in dt seconds
fn rate_between(a: [f64; 4], b: [f64; 4], dt: f64) -> [f64; 3] {
    let mut d = qmul(conj(a), b);
    if d[0] < 0.0 {
        d = d.map(|x| -x);
    }
    let s = (d[1] * d[1] + d[2] * d[2] + d[3] * d[3]).sqrt();
    if s < 1e-12 || dt <= 0.0 {
        return [0.0; 3];
    }
    let angle = 2.0 * s.atan2(d[0]);
    [d[1] / s * angle / dt, d[2] / s * angle / dt, d[3] / s * angle / dt]
}

/// Rows of numbers by column name -> samples at seconds from the first
fn samples(rows: Vec<HashMap<String, f64>>) -> Result<Vec<(f64, Sample)>> {
    let mut out: Vec<(f64, Sample, bool)> = Vec::with_capacity(rows.len());
    let mut prev = [1.0, 0.0, 0.0, 0.0];
    for (i, row) in rows.iter().enumerate() {
        let Some(t) = TIME.iter().find_map(|n| row.get(*n)).copied() else {
            bail!("sample {}: no time (a column or field t / time / timestamp, in seconds)", i + 1);
        };
        let (s, has_rate) = row_sample(row, prev).with_context(|| format!("sample {}", i + 1))?;
        prev = s.q;
        out.push((t, s, has_rate));
    }
    if out.is_empty() {
        bail!("no samples");
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    let t0 = out[0].0;
    for i in 0..out.len() {
        if !out[i].2 {
            let (j, k) = if i + 1 < out.len() { (i, i + 1) } else if i > 0 { (i - 1, i) } else { (i, i) };
            out[i].1.rr = rate_between(out[j].1.q, out[k].1.q, out[k].0 - out[j].0);
        }
    }
    Ok(out.into_iter().map(|(t, s, _)| (t - t0, s)).collect())
}

/// A CSV recording: a header row naming the columns (t or time in seconds; qx qy qz qw or roll pitch yaw in radians;
/// gravity_x...; user_acceleration_x...; rotation_rate_x... or gyro_x...; magnetic_field_x...; acceleration_x...)
pub fn parse_csv(text: &str) -> Result<Vec<(f64, Sample)>> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    let header = lines.next().context("an empty file")?;
    let sep = [',', '\t', ';'].into_iter().max_by_key(|c| header.matches(*c).count()).unwrap_or(',');
    let names: Vec<String> = header.split(sep).map(|h| key(h.trim().trim_matches('"'))).collect();
    let mut rows = vec![];
    for (n, l) in lines.enumerate() {
        let mut row = HashMap::new();
        for (name, v) in names.iter().zip(l.split(sep)) {
            if let Ok(x) = v.trim().trim_matches('"').parse::<f64>() {
                row.insert(name.clone(), x);
            } else if !v.trim().is_empty() {
                bail!("line {}: {name}: not a number: {v:?}", n + 2);
            }
        }
        rows.push(row);
    }
    samples(rows)
}

/// A JSON object's numbers by flattened name ({"gravity": {"x": 1}} and {"gravity": [1, 0, 0]} -> gravityx); a
/// quaternion as an array is x, y, z, w (CMQuaternion's order)
fn flatten(prefix: &str, v: &Value, out: &mut HashMap<String, f64>) {
    match v {
        Value::Number(n) => {
            if let Some(x) = n.as_f64() {
                out.insert(prefix.to_string(), x);
            }
        }
        Value::Object(m) => m.iter().for_each(|(k, v)| flatten(&format!("{prefix}{}", key(k)), v, out)),
        Value::Array(a) if a.len() == 3 || a.len() == 4 => a.iter().zip(["x", "y", "z", "w"]).for_each(|(v, c)| flatten(&format!("{prefix}{c}"), v, out)),
        _ => {}
    }
}

/// A JSON recording: [{...}, ...] or {"samples": [...]}; each sample an object with t (seconds) and CoreMotion's names:
/// attitude {roll, pitch, yaw} (radians) or quaternion {x, y, z, w}, gravity, userAcceleration, rotationRate,
/// magneticField, acceleration (each {x, y, z} or [x, y, z])
pub fn parse_json(text: &str) -> Result<Vec<(f64, Sample)>> {
    let v: Value = serde_json::from_str(text).context("not JSON")?;
    let list = v.as_array().or_else(|| v["samples"].as_array()).context("a list of samples, or {\"samples\": [...]}")?;
    let rows = list
        .iter()
        .map(|s| {
            let mut row = HashMap::new();
            flatten("", s, &mut row);
            row
        })
        .collect();
    samples(rows)
}

/// A recording file, by its extension (.json, else CSV)
pub fn parse_file(path: &Path) -> Result<Vec<(f64, Sample)>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("{}", path.display()))?;
    let json = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) || text.trim_start().starts_with(['[', '{']);
    if json { parse_json(&text) } else { parse_csv(&text) }.with_context(|| format!("{}", path.display()))
}

// ---- the device's state

/// The folder apps read (`X86SIM_MOTION_DIR` inside the device)
pub fn dir(dev: &Path) -> PathBuf {
    dev.join("data/x86sim-motion")
}


/// The state file, replaced in one rename (an app reading it sees the old one or the new one); play files no longer
/// named go
fn write_state(dev: &Path, state: Option<&Value>) -> Result<()> {
    let d = dir(dev);
    std::fs::create_dir_all(&d).with_context(|| d.display().to_string())?;
    let keep = state.and_then(|s| s["file"].as_str()).map(String::from);
    match state {
        Some(s) => {
            let tmp = d.join(format!(".state.{}", std::process::id()));
            std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
            std::fs::rename(&tmp, d.join("state"))?;
        }
        None => match std::fs::remove_file(d.join("state")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        },
    }
    for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with("play-") && n.ends_with(".bin") && keep.as_deref() != Some(n.as_str()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok(())
}

/// From now on apps read this sample, held
pub fn set(dev: &Path, s: &Sample) -> Result<()> {
    write_state(dev, Some(&json!({"mode": "set", "since": crate::clock::date(dev), "sample": s.json()})))
}

/// Plays a recording from now: each app reads the sample at its time (rate: speed; looped: from the start again)
pub fn play(dev: &Path, rec: &[(f64, Sample)], rate: f64, looped: bool) -> Result<Value> {
    if rec.is_empty() {
        bail!("no samples");
    }
    if !(rate > 0.0 && rate.is_finite()) {
        bail!("--rate: a speed above 0, not {rate}");
    }
    let d = dir(dev);
    std::fs::create_dir_all(&d)?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let name = format!("play-{}-{nanos}.bin", std::process::id());
    // little-endian doubles, 17 a sample: t, q (w x y z), user acceleration, rotation rate, field, accelerometer
    let mut b = Vec::with_capacity(rec.len() * 17 * 8);
    for (t, s) in rec {
        for x in std::iter::once(*t).chain(s.q).chain(s.ua).chain(s.rr).chain(s.mf).chain(s.acc) {
            b.extend_from_slice(&x.to_le_bytes());
        }
    }
    std::fs::write(d.join(&name), b)?;
    let duration = rec.last().map_or(0.0, |r| r.0);
    let state = json!({"mode": "play", "file": name, "start": crate::clock::date(dev), "rate": rate, "loop": looped, "samples": rec.len(), "duration": duration});
    write_state(dev, Some(&state))?;
    Ok(state)
}

/// Back to no motion source: lying face up, still
pub fn stop(dev: &Path) -> Result<()> {
    write_state(dev, None)
}

/// What apps read now, as text
pub fn status(dev: &Path) -> Result<String> {
    let p = dir(dev).join("state");
    let Ok(t) = std::fs::read(&p) else { return Ok(format!("no motion set: apps read lying face up, still ({})", Sample::still([1.0, 0.0, 0.0, 0.0]).describe())) };
    let v: Value = serde_json::from_slice(&t).with_context(|| p.display().to_string())?;
    Ok(match v["mode"].as_str() {
        Some("set") => format!("set: {}", Sample::from_json(&v["sample"]).map_or("?".into(), |s| s.describe())),
        Some("play") => {
            let (dur, rate) = (v["duration"].as_f64().unwrap_or(0.0), v["rate"].as_f64().unwrap_or(1.0));
            let at = (crate::clock::date(dev) - v["start"].as_f64().unwrap_or(0.0)) * rate;
            let pos = if v["loop"].as_bool() == Some(true) && dur > 0.0 {
                format!("looping, at {:.1} s", at % dur)
            } else if at >= dur {
                "over: resting in its last attitude".into()
            } else {
                format!("at {at:.1} s")
            };
            format!("play: {} samples over {dur:.1} s at {rate}x, {pos}", v["samples"])
        }
        _ => format!("unknown state in {}", p.display()),
    })
}

/// `set`'s options taken out of the arguments
pub fn set_args(args: &[String]) -> Result<SetArgs> {
    let mut s = SetArgs::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (name, inline) = a.split_once('=').map_or((a.as_str(), None), |(n, v)| (n, Some(v.to_string())));
        let mut val = || inline.clone().or_else(|| it.next().cloned()).with_context(|| format!("{name} needs a value"));
        match name {
            "--attitude" => s.attitude = Some(numbers::<3>(&val()?, name)?),
            "--quaternion" => s.quaternion = Some(numbers::<4>(&val()?, name)?),
            "--gravity" => s.gravity = Some(numbers::<3>(&val()?, name)?),
            "--user-acceleration" => s.user_acceleration = Some(numbers::<3>(&val()?, name)?),
            "--rotation-rate" => s.rotation_rate = Some(numbers::<3>(&val()?, name)?),
            "--magnetic-field" => s.magnetic_field = Some(numbers::<3>(&val()?, name)?),
            p if !p.starts_with("--") && s.preset.is_none() => s.preset = Some(p.to_string()),
            x => bail!("motion set: unknown {x}"),
        }
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &[f64], b: &[f64]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
    }

    #[test]
    fn presets_give_apples_gravity() {
        // UIDeviceOrientation's accelerometer readings: face up 0,0,-1; portrait 0,-1,0; landscape left -1,0,0
        let want = [("faceup", [0.0, 0.0, -1.0]), ("facedown", [0.0, 0.0, 1.0]), ("portrait", [0.0, -1.0, 0.0]), ("upsidedown", [0.0, 1.0, 0.0]), ("landscapeleft", [-1.0, 0.0, 0.0]), ("landscaperight", [1.0, 0.0, 0.0])];
        for (p, g) in want {
            let s = SetArgs { preset: Some(p.into()), ..Default::default() }.sample().unwrap();
            assert!(close(&gravity(s.q), &g), "{p}: {:?}", gravity(s.q));
            assert!(close(&s.acc, &g), "{p}");
        }
    }

    #[test]
    fn euler_round_trips_with_apples_formulas() {
        for (r, p, y) in [(0.3, -0.2, 1.1), (-1.0, 0.7, -2.5), (0.0, 0.0, 0.0)] {
            let e = euler(from_euler(r, p, y));
            assert!(close(&e, &[r, p, y]), "{e:?}");
        }
        // pitch up 30 degrees: the top rises, gravity moves to -y
        let g = gravity(from_euler(0.0, 30f64.to_radians(), 0.0));
        assert!(close(&g, &[0.0, -0.5, -(3f64.sqrt() / 2.0)]), "{g:?}");
        // gravity back to the attitude
        let q = from_gravity([0.2, -0.5, -0.8], 0.0).unwrap();
        let n = (0.04f64 + 0.25 + 0.64).sqrt();
        assert!(close(&gravity(q), &[0.2 / n, -0.5 / n, -0.8 / n]));
    }

    #[test]
    fn set_options() {
        let a: Vec<String> = ["--gravity", "0,-1,0", "--user-acceleration=0.1,0,0", "--rotation-rate", "0 0 1"].map(String::from).to_vec();
        let s = set_args(&a).unwrap().sample().unwrap();
        assert!(close(&gravity(s.q), &[0.0, -1.0, 0.0]));
        assert!(close(&s.acc, &[0.1, -1.0, 0.0]) && close(&s.rr, &[0.0, 0.0, 1.0]));
        // the field turns with the device: standing upright its downward part is along -y
        assert!(close(&s.mf, &[22.0, -42.0, 0.0]), "{:?}", s.mf);
        assert!(set_args(&["portrait".into(), "--gravity".into(), "0,0,-1".into()]).unwrap().sample().is_err());
        assert!(set_args(&["sideways".into()]).unwrap().sample().is_err());
        let q = set_args(&["--quaternion".into(), "0,0,0,2".into()]).unwrap().sample().unwrap().q;
        assert!(close(&q, &[1.0, 0.0, 0.0, 0.0]));
    }

    #[test]
    fn csv_with_attitude_derives_the_rest() {
        // a turn about z at 1 rad/s, 10 Hz, given as Euler angles only
        let mut t = String::from("time,roll,pitch,yaw\n");
        for i in 0..5 {
            t += &format!("{},0,0,{}\n", 100.0 + i as f64 * 0.1, i as f64 * 0.1);
        }
        let r = parse_csv(&t).unwrap();
        assert_eq!(r.len(), 5);
        assert!(r[0].0 == 0.0 && (r[4].0 - 0.4).abs() < 1e-9);
        for (_, s) in &r {
            assert!((s.rr[2] - 1.0).abs() < 1e-6 && s.rr[0].abs() < 1e-9, "{:?}", s.rr);
            assert!(close(&s.acc, &[0.0, 0.0, -1.0]));
        }
    }

    #[test]
    fn csv_with_accelerometer_only() {
        let r = parse_csv("t;accel_x;accel_y;accel_z\n0;0;-1;0\n0.5;0;-1.2;0\n").unwrap();
        assert!(close(&gravity(r[1].1.q), &[0.0, -1.0, 0.0]));
        assert!(close(&r[1].1.ua, &[0.0, -0.2, 0.0]) && close(&r[1].1.acc, &[0.0, -1.2, 0.0]));
        assert!(parse_csv("x,y\n1,2\n").is_err());
        assert!(parse_csv("t,gravity_x,gravity_y,gravity_z\n0,a,0,0\n").is_err());
    }

    #[test]
    fn json_with_coremotion_names() {
        let r = parse_json(r#"{"samples": [{"t": 1, "gravity": {"x": 0, "y": 0, "z": -1}, "rotationRate": [0, 0, 0.5]},
            {"t": 2, "quaternion": [0, 0, 0, 1], "magneticField": {"x": 1, "y": 2, "z": 3}, "userAcceleration": [0.1, 0, 0]}]}"#)
        .unwrap();
        assert_eq!(r[0].0, 0.0);
        assert!(close(&r[0].1.rr, &[0.0, 0.0, 0.5]));
        assert!(close(&r[1].1.mf, &[1.0, 2.0, 3.0]) && close(&r[1].1.acc, &[0.1, 0.0, -1.0]));
        assert!(parse_json(r#"[{"gravity": [0, 0, -1]}]"#).is_err());
    }

    #[test]
    fn state_files() {
        let d = std::env::temp_dir().join(format!("x86sim-motion-test-{}", std::process::id()));
        std::fs::create_dir_all(d.join("data")).unwrap();
        assert!(status(&d).unwrap().starts_with("no motion set"));
        set(&d, &Sample::still(from_euler(0.0, 1.0, 0.0))).unwrap();
        let v: Value = serde_json::from_slice(&std::fs::read(dir(&d).join("state")).unwrap()).unwrap();
        assert_eq!(v["mode"], "set");
        assert!(Sample::from_json(&v["sample"]).is_some());
        let rec = parse_csv("t,gravity_x,gravity_y,gravity_z\n0,0,0,-1\n1,0,-1,0\n").unwrap();
        let st = play(&d, &rec, 2.0, false).unwrap();
        let bin = std::fs::read(dir(&d).join(st["file"].as_str().unwrap())).unwrap();
        assert_eq!(bin.len(), 2 * 17 * 8);
        assert_eq!(f64::from_le_bytes(bin[17 * 8..17 * 8 + 8].try_into().unwrap()), 1.0);
        assert!(status(&d).unwrap().starts_with("play: 2 samples"));
        // a new play replaces the old file; stop leaves nothing
        let st2 = play(&d, &rec, 1.0, true).unwrap();
        assert!(!dir(&d).join(st["file"].as_str().unwrap()).exists() && dir(&d).join(st2["file"].as_str().unwrap()).exists());
        stop(&d).unwrap();
        assert_eq!(std::fs::read_dir(dir(&d)).unwrap().count(), 0);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
