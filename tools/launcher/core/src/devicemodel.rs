//! Xcode's 3D device models, as its DeviceHub draws them: V68.usdz is the iPhone Duo (iPhone19,4). They are Apple's:
//! never committed or shipped with x86Sim. `extract` copies them out of the user's
//! own Xcode.xip (`x86sim account download-xcode`, `x86sim dev setup sdk --xip` do it) into `dir()`, and the launcher's
//! 3D phone (gui duo3d) and the web page's (share/web/duo3d.js, served by `x86sim serve`) draw them when they are
//! there; without them both show the phone flat.
//!
//! The model is read with x86Sim's own USD reader (`usd`: only what these models use) and turned into one skinned mesh in the 3D phone's space
//! (`Model`): inner-screen pixels, x from the hinge (the left half at x < 0), y up, the inner screen at z = 0 facing +z.
//! Its materials are UsdPreviewSurface's inputs (colours, factors, textures and the uv set each reads), its skeleton a
//! chain of links along the hinge. The animation has three clips of 1.5 degrees a frame from flat (bend 0) to closed
//! (bend 180): frames 0..120 the right half folds (the left one holds still, as the 3D phone draws it), 130..250 the
//! left one, 260..380 both; the hub page (web/js/duo3d.js) blends the first clip's frames for a hinge angle. Apple's
//! model puts the outer screen on the left half's back and the cameras on the right half's.
mod usd;

use anyhow::{Context, Result};
use std::collections::HashMap;
use usd::Value;
use std::path::{Path, PathBuf};

/// The iPhone Duo's model file name in `dir()`
pub const DUO: &str = "V68.usdz";
/// Degrees of bend per animation frame, and the first clip's last frame (closed)
const DEG_PER_FRAME: f64 = 1.5;
const CLIP_END: usize = 120;
/// Inner-screen pixels per centimetre of the model: the inner panel is 2853 x 2007 pixels over 15.797 x 11.082 cm
/// (measured from the model's own screen, `load` checks it)
const PX_PER_CM: f64 = 180.75;

/// Where the device models are: $X86SIM_DEVICEMODELS, else $XDG_DATA_HOME/x86sim/devicemodels
pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("X86SIM_DEVICEMODELS") {
        return PathBuf::from(d);
    }
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".local/share"));
    data.join("x86sim/devicemodels")
}

/// Whether this machine has the iPhone Duo's model (a file check, nothing loaded): the web page fetches it only then
pub fn present() -> bool {
    dir().join(DUO).is_file()
}

/// The iPhone Duo's model when this machine has it (extracted from Xcode.xip), loaded once per process
pub fn duo() -> Option<std::sync::Arc<Model>> {
    static M: std::sync::Mutex<Option<(std::time::SystemTime, Option<std::sync::Arc<Model>>)>> = std::sync::Mutex::new(None);
    let p = dir().join(DUO);
    let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
    let mut g = M.lock().unwrap();
    if let Some((t, m)) = g.as_ref() {
        if *t == mtime {
            return m.clone();
        }
    }
    let m = match load(&p) {
        Ok(m) => Some(std::sync::Arc::new(m)),
        Err(e) => {
            eprintln!("devicemodel: {}: {e:#}", p.display());
            None
        }
    };
    *g = Some((mtime, m.clone()));
    m
}

/// The web page's copy of the iPhone Duo's model (`Model::web`), made once per model
pub fn duo_web() -> Option<std::sync::Arc<Vec<u8>>> {
    static W: std::sync::Mutex<Option<(usize, std::sync::Arc<Vec<u8>>)>> = std::sync::Mutex::new(None);
    let m = duo()?;
    let key = std::sync::Arc::as_ptr(&m) as usize;
    let mut g = W.lock().unwrap();
    if let Some((k, b)) = g.as_ref() {
        if *k == key {
            return Some(b.clone());
        }
    }
    let b = std::sync::Arc::new(m.web());
    *g = Some((key, b.clone()));
    Some(b)
}

/// Where Xcode keeps them: DeviceHub's CoreDevicePopDeviceKitExtension, one .usdz per model
const RES: &str = "Contents/SharedFrameworks/DeviceKit.framework/Versions/A/PlugIns/CoreDevicePopDeviceKitExtension.devicekitplugin/Contents/Resources/";

/// Copies the models out of an Xcode.xip (read as a stream) or an Xcode.app into `out`; returns their paths
pub fn extract_into(src: &Path, out: &Path, say: &mut dyn FnMut(&str)) -> Result<Vec<PathBuf>> {
    let mut got = vec![];
    let mut write = |name: &str, r: &mut dyn std::io::Read| -> Result<()> {
        std::fs::create_dir_all(out)?;
        let (part, dst) = (out.join(format!("{name}.part")), out.join(name));
        std::io::copy(r, &mut std::fs::File::create(&part)?)?;
        std::fs::rename(&part, &dst)?;
        got.push(dst);
        Ok(())
    };
    if src.is_dir() {
        let res = src.join(RES);
        let mut names: Vec<String> =
            std::fs::read_dir(&res).with_context(|| format!("{}: no {RES}", src.display()))?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".usdz")).collect();
        names.sort();
        for n in names {
            write(&n, &mut std::fs::File::open(res.join(&n))?)?;
        }
    } else {
        say(&format!("reading {} (the archive is streamed until DeviceKit's models)", src.display()));
        // the Resources' files come together: once past them, stop
        let mut inside = false;
        crate::xip::walk(src, &mut |e, r| {
            let Some(rel) = e.name.strip_prefix(RES) else { return Ok(!inside) };
            if let Some(name) = rel.rsplit('/').next().filter(|n| n.ends_with(".usdz")) {
                inside = true;
                write(name, r)?;
            }
            Ok(true)
        })?;
    }
    anyhow::ensure!(!got.is_empty(), "{}: no device models in it", src.display());
    Ok(got)
}

/// Copies them into `dir()`
pub fn extract(src: &Path, say: &mut dyn FnMut(&str)) -> Result<()> {
    for p in extract_into(src, &dir(), say)? {
        say(&p.display().to_string());
    }
    Ok(())
}

/// A vertex: position, normal (i16 normalised), the two uv sets (st: colour / screens, st1: detail maps), four joints
/// and their weights (u8, normalised), the material. 48 bytes, the layout both renderers bind.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Vtx {
    pub p: [f32; 3],
    pub n: [i16; 4],
    pub uv: [f32; 2],
    pub uv1: [f32; 2],
    pub j: [u8; 4],
    pub w: [u8; 4],
    pub m: u16,
    pub _pad: u16,
}

/// A texture slot of a material: which image, which uv set (0 st, 1 st1), which channel (0..3, 4 rgb), and the
/// UsdUVTexture's scale and bias (a normal map's 2, -1)
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Tex {
    pub image: usize,
    pub uv: u8,
    pub channel: u8,
    pub scale: [f32; 4],
    pub bias: [f32; 4],
}

/// UsdPreviewSurface's inputs; `screen` 1 the inner screen, 2 the outer one (their emissive placeholder becomes the
/// phone's picture)
#[derive(Clone, Debug, Default)]
pub struct Mat {
    pub name: String,
    pub base: [f32; 3],
    pub base_tex: Option<Tex>,
    pub metallic: f32,
    pub metallic_tex: Option<Tex>,
    pub roughness: f32,
    pub roughness_tex: Option<Tex>,
    pub occlusion_tex: Option<Tex>,
    pub normal_tex: Option<Tex>,
    pub opacity: f32,
    pub opacity_tex: Option<Tex>,
    pub clearcoat: f32,
    pub clearcoat_roughness: f32,
    pub screen: u8,
}

impl Mat {
    /// drawn blended (after the opaque ones, no depth writes)
    pub fn blended(&self) -> bool {
        self.opacity < 0.999 || self.opacity_tex.is_some()
    }
    /// hides what is behind it for a touch
    fn occludes(&self) -> bool {
        self.screen > 0 || (self.opacity > 0.5 && self.opacity_tex.is_none())
    }
}

/// An image of the package: its file name and bytes (JPEG / PNG as stored)
#[derive(Clone, Debug)]
pub struct Image {
    pub name: String,
    pub bytes: Vec<u8>,
}

impl Image {
    pub fn mime(&self) -> &'static str {
        if self.bytes.starts_with(b"\x89PNG") {
            "image/png"
        } else {
            "image/jpeg"
        }
    }
}

/// A run of indices drawn with one material
#[derive(Clone, Debug)]
pub struct Group {
    pub mat: usize,
    pub start: usize,
    pub count: usize,
}

/// The whole phone, ready to draw: vertices in the 3D phone's space at rest (flat), indices grouped by material (the
/// opaque ones first, then the blended ones, the screens last of the opaque), and each animation frame's joint
/// matrices (column-major, the same space)
pub struct Model {
    pub v: Vec<Vtx>,
    pub i: Vec<u32>,
    pub groups: Vec<Group>,
    /// groups [..opaque] are opaque
    pub opaque: usize,
    pub mats: Vec<Mat>,
    pub images: Vec<Image>,
    pub joints: usize,
    /// frames[f][j]: joint j's matrix at frame f (bend f * 1.5 degrees), column-major
    pub frames: Vec<Vec<[f32; 16]>>,
}

// ---- small matrix helpers: USD's row-vector convention (p' = p * M), row-major [f64; 16]
type M4 = [f64; 16];
const ID: M4 = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
fn mul(a: &M4, b: &M4) -> M4 {
    let mut o = [0.0; 16];
    for r in 0..4 {
        for c in 0..4 {
            o[r * 4 + c] = (0..4).map(|k| a[r * 4 + k] * b[k * 4 + c]).sum();
        }
    }
    o
}
fn xform(p: [f64; 3], m: &M4) -> [f64; 3] {
    let mut o = [0.0; 3];
    for c in 0..3 {
        o[c] = p[0] * m[c] + p[1] * m[4 + c] + p[2] * m[8 + c] + m[12 + c];
    }
    o
}
fn xdir(p: [f64; 3], m: &M4) -> [f64; 3] {
    let mut o = [0.0; 3];
    for c in 0..3 {
        o[c] = p[0] * m[c] + p[1] * m[4 + c] + p[2] * m[8 + c];
    }
    o
}
/// the inverse of a rigid transform with a uniform scale (rotation * s, translation)
fn inv_rigid(m: &M4) -> M4 {
    let s2 = m[0] * m[0] + m[1] * m[1] + m[2] * m[2];
    let mut o = ID;
    for r in 0..3 {
        for c in 0..3 {
            o[r * 4 + c] = m[c * 4 + r] / s2;
        }
    }
    let t = [m[12], m[13], m[14]];
    for c in 0..3 {
        o[12 + c] = -(t[0] * o[c] + t[1] * o[4 + c] + t[2] * o[8 + c]);
    }
    o
}
/// translation * rotation (quaternion w, x, y, z) * scale, row-vector form (scale first)
fn trs(t: [f64; 3], q: [f64; 4], s: [f64; 3]) -> M4 {
    let [w, x, y, z] = q;
    // the column-vector rotation matrix, transposed for row vectors
    let r = [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - w * z), 2.0 * (x * z + w * y)],
        [2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - w * x)],
        [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), 1.0 - 2.0 * (x * x + y * y)],
    ];
    let mut m = ID;
    for row in 0..3 {
        for col in 0..3 {
            m[row * 4 + col] = r[col][row] * s[row];
        }
    }
    m[12] = t[0];
    m[13] = t[1];
    m[14] = t[2];
    m
}

// ---- reading values (`usd` widens numbers to f64 exactly; these narrow them as the model keeps them)
fn f3s(v: Option<Value>) -> Vec<[f64; 3]> {
    match v {
        Some(Value::Vecs(3, a)) => a.chunks_exact(3).map(|q| [q[0], q[1], q[2]]).collect(),
        _ => vec![],
    }
}
fn f2s(v: Option<Value>) -> Vec<[f32; 2]> {
    match v {
        Some(Value::Vecs(2, a)) => a.chunks_exact(2).map(|q| [q[0] as f32, q[1] as f32]).collect(),
        _ => vec![],
    }
}
fn ints(v: Option<Value>) -> Vec<i32> {
    match v {
        Some(Value::Ints(a)) => a,
        _ => vec![],
    }
}
fn floats(v: Option<Value>) -> Vec<f32> {
    match v {
        Some(Value::Nums(a)) => a.iter().map(|x| *x as f32).collect(),
        _ => vec![],
    }
}
fn toks(v: Option<Value>) -> Vec<String> {
    match v {
        Some(Value::Texts(a)) => a,
        _ => vec![],
    }
}
fn mats(v: Option<Value>) -> Vec<M4> {
    match v {
        Some(Value::Matrices(a)) => a,
        _ => vec![],
    }
}
fn mat4(v: Option<Value>) -> Option<M4> {
    match v {
        Some(Value::Matrix(m)) => Some(m),
        _ => None,
    }
}
fn quats(v: Option<Value>) -> Vec<[f64; 4]> {
    match v {
        Some(Value::Quats(a)) => a,
        _ => vec![],
    }
}
fn scalar(v: &Value) -> Option<f32> {
    match v {
        Value::Num(x) => Some(*x as f32),
        Value::Int(x) => Some(*x as f32),
        _ => None,
    }
}
fn vec3(v: &Value) -> Option<[f32; 3]> {
    match v {
        Value::Vec(q) if q.len() == 3 => Some([q[0] as f32, q[1] as f32, q[2] as f32]),
        _ => None,
    }
}
fn vec4(v: Option<Value>) -> Option<[f32; 4]> {
    match v {
        Some(Value::Vec(q)) if q.len() == 4 => Some([q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]),
        _ => None,
    }
}
fn interp(p: &usd::Prim, name: &str) -> String {
    match p.meta(name, "interpolation") {
        Some(Value::Text(t)) => t,
        _ => String::new(),
    }
}
fn element_size(p: &usd::Prim, name: &str) -> usize {
    match p.meta(name, "elementSize") {
        Some(Value::Int(n)) => n.max(1) as usize,
        _ => 1,
    }
}
/// the last element of a joint path ("/a/b" -> "b"): joints are matched by their whole path
fn joint_key(s: &str) -> String {
    s.trim_start_matches('/').to_string()
}

/// A primvar read per face corner: values and, per corner, the value's index
fn primvar(p: &usd::Prim, name: &str, fvi: &[i32]) -> (Vec<[f32; 2]>, Vec<usize>) {
    let vals = f2s(p.get(&format!("primvars:{name}")));
    if vals.is_empty() {
        return (vec![[0.0, 0.0]], vec![0; fvi.len()]);
    }
    let idx = ints(p.get(&format!("primvars:{name}:indices")));
    let fv = interp(p, &format!("primvars:{name}")) != "vertex" && (vals.len() != fvi.iter().map(|&i| i as usize + 1).max().unwrap_or(0) || !idx.is_empty() || vals.len() == fvi.len());
    let per: Vec<usize> = if !idx.is_empty() {
        if idx.len() == fvi.len() {
            idx.iter().map(|&i| i as usize).collect()
        } else {
            fvi.iter().map(|&v| idx.get(v as usize).copied().unwrap_or(0) as usize).collect()
        }
    } else if fv {
        (0..fvi.len()).collect()
    } else {
        fvi.iter().map(|&v| v as usize).collect()
    };
    let per = per.into_iter().map(|i| i.min(vals.len() - 1)).collect();
    (vals, per)
}

/// The texture a shader input is connected to (a UsdUVTexture), with its uv set and channel
fn texture(stage: &usd::Stage, shader: &usd::Prim, input: &str, images: &mut Vec<Image>, pkg: &mut usd::Package) -> Option<Tex> {
    let src = shader.connections(input).into_iter().next()?;
    let (prim_path, prop) = usd::split_property(&src)?;
    let channel = match prop.trim_start_matches("outputs:") {
        "r" => 0,
        "g" => 1,
        "b" => 2,
        "a" => 3,
        _ => 4,
    };
    let sh = stage.prim(prim_path)?;
    // the path inside the package: resolved against the layer that holds it, else the authored one matched by its end
    let Some(Value::Asset(authored, resolved)) = sh.get("inputs:file") else { return None };
    let name = resolved.or_else(|| pkg.find(authored.trim_start_matches("./"))).unwrap_or(authored);
    let image = match images.iter().position(|i| i.name == name) {
        Some(i) => i,
        None => {
            let bytes = pkg.read(&name)?;
            images.push(Image { name, bytes });
            images.len() - 1
        }
    };
    // the uv set: the st input's primvar reader's varname
    let mut uv = 0;
    if let Some(st) = sh.connections("inputs:st").into_iter().next() {
        if let Some(reader) = usd::split_property(&st).and_then(|(p, _)| stage.prim(p)) {
            uv = u8::from(matches!(reader.get("inputs:varname"), Some(Value::Text(v)) if v == "st1"));
        }
    }
    Some(Tex { image, uv, channel, scale: vec4(sh.get("inputs:scale")).unwrap_or([1.0; 4]), bias: vec4(sh.get("inputs:bias")).unwrap_or([0.0; 4]) })
}

/// A material prim's UsdPreviewSurface
fn material(stage: &usd::Stage, path: &str, images: &mut Vec<Image>, pkg: &mut usd::Package) -> Mat {
    let name = path.rsplit('/').next().unwrap_or_default().to_string();
    let mut m = Mat { name, base: [0.18; 3], metallic: 0.0, roughness: 0.5, opacity: 1.0, clearcoat_roughness: 0.01, ..Default::default() };
    let Some(prim) = stage.prim(path) else { return m };
    let Some(surf) = prim.children().find(|c| matches!(c.get("info:id"), Some(Value::Text(t)) if t == "UsdPreviewSurface")) else { return m };
    let mut emissive = false;
    for (name, slot) in [("diffuseColor", 0), ("metallic", 1), ("roughness", 2), ("occlusion", 3), ("normal", 4), ("opacity", 5), ("clearcoat", 6), ("clearcoatRoughness", 7), ("emissiveColor", 8)] {
        let a = format!("inputs:{name}");
        let tex = texture(stage, &surf, &a, images, pkg);
        let v = surf.get(&a);
        match slot {
            0 => {
                if let Some(c) = v.as_ref().and_then(vec3) {
                    m.base = c;
                }
                if tex.is_some() {
                    m.base = [1.0; 3];
                }
                m.base_tex = tex;
            }
            1 => {
                m.metallic = v.as_ref().and_then(scalar).unwrap_or(0.0);
                m.metallic_tex = tex;
            }
            2 => {
                m.roughness = v.as_ref().and_then(scalar).unwrap_or(0.5);
                m.roughness_tex = tex;
            }
            3 => m.occlusion_tex = tex,
            4 => m.normal_tex = tex,
            5 => {
                m.opacity = v.as_ref().and_then(scalar).unwrap_or(1.0);
                m.opacity_tex = tex;
            }
            6 => m.clearcoat = v.as_ref().and_then(scalar).unwrap_or(0.0),
            7 => m.clearcoat_roughness = v.as_ref().and_then(scalar).unwrap_or(0.01),
            _ => emissive = tex.is_some(),
        }
    }
    // the screens: the only emissive materials (a placeholder picture), told apart by `load`
    if emissive {
        m.screen = 255;
    }
    m
}

/// Reads a .usdz into a `Model`
pub fn load(path: &Path) -> Result<Model> {
    let mut pkg = usd::Package::open(path)?;
    let stage = usd::Stage::open(&mut pkg)?;
    let prims: Vec<(usd::Prim, String)> = stage.prims().map(|p| (p, p.type_name())).collect();
    let of_type = |t: &'static str| prims.iter().filter(move |(_, k)| k == t).map(|(p, _)| *p);

    // the skeleton and its animation
    let skel = of_type("Skeleton").next().context("no Skeleton")?;
    let joints: Vec<String> = toks(skel.get("joints")).iter().map(|j| joint_key(j)).collect();
    // the shaders hold 32 joint matrices (WebGL 2 promises 256 vertex uniform vectors)
    anyhow::ensure!(!joints.is_empty() && joints.len() <= 32, "{} joints", joints.len());
    let bind = mats(skel.get("bindTransforms"));
    let rest = mats(skel.get("restTransforms"));
    anyhow::ensure!(bind.len() == joints.len(), "bindTransforms");
    let parent: Vec<Option<usize>> = joints.iter().map(|j| j.rsplit_once('/').and_then(|(par, _)| joints.iter().position(|k| k == par))).collect();
    let anim = of_type("SkelAnimation").next().context("no SkelAnimation")?;
    let anim_joints: Vec<Option<usize>> = toks(anim.get("joints")).iter().map(|j| joints.iter().position(|k| *k == joint_key(j))).collect();

    // the 3D phone's space from the model's: the model has the thickness along +y (the inner screen's side), the height
    // along z (its top at -z) and the width along x; ours is (x, -z, y - screen) in pixels. Found from the inner screen.
    let meshes: Vec<usd::Prim> = of_type("Mesh").collect();
    // materials, in order of first use
    let mut mat_list: Vec<Mat> = vec![];
    let mut mat_of: HashMap<String, usize> = HashMap::new();
    let mut images = vec![];
    struct Raw {
        mat: usize,
        corners: Vec<(usize, [f64; 3], usize, usize)>, // point, normal, st index, st1 index
        tris: Vec<[usize; 3]>,
        points: Vec<[f64; 3]>,
        st: Vec<[f32; 2]>,
        st1: Vec<[f32; 2]>,
        infl: Vec<Vec<(usize, f32)>>,
        gbind: M4,
    }
    let mut raws = vec![];
    for m in &meshes {
        let points = f3s(m.get("points"));
        let fvc = ints(m.get("faceVertexCounts"));
        let fvi = ints(m.get("faceVertexIndices"));
        if points.is_empty() || fvi.is_empty() {
            continue;
        }
        let mpath = m.targets("material:binding").into_iter().next();
        let key = mpath.clone().unwrap_or_default();
        let mat = match mat_of.get(&key) {
            Some(&i) => i,
            None => {
                let mm = match &mpath {
                    Some(p) => material(&stage, p, &mut images, &mut pkg),
                    None => Mat { name: "none".into(), base: [0.1; 3], roughness: 0.5, opacity: 1.0, ..Default::default() },
                };
                mat_list.push(mm);
                mat_of.insert(key, mat_list.len() - 1);
                mat_list.len() - 1
            }
        };
        let normals = f3s(m.get("normals"));
        let n_fv = normals.len() == fvi.len() && interp(m, "normals") != "vertex";
        let (st, st_i) = primvar(m, "st", &fvi);
        let (st1, st1_i) = primvar(m, "st1", &fvi);
        // the skin: per point, its joints in the skeleton's order and weights
        let mj: Vec<Option<usize>> = toks(m.get("skel:joints")).iter().map(|j| joints.iter().position(|k| *k == joint_key(j))).collect();
        let ji = ints(m.get("primvars:skel:jointIndices"));
        let jw = floats(m.get("primvars:skel:jointWeights"));
        let es = element_size(m, "primvars:skel:jointIndices");
        let constant = interp(m, "primvars:skel:jointIndices") == "constant";
        let mut infl = vec![];
        for pi in 0..points.len() {
            let base = if constant { 0 } else { pi * es };
            let mut v = vec![];
            for k in 0..es {
                let (Some(&j), Some(&w)) = (ji.get(base + k), jw.get(base + k)) else { break };
                if w <= 0.0 {
                    continue;
                }
                let sj = if mj.is_empty() { Some(j as usize) } else { mj.get(j as usize).copied().flatten() };
                if let Some(sj) = sj {
                    v.push((sj, w));
                }
            }
            if v.is_empty() {
                v.push((0, 1.0));
            }
            infl.push(v);
        }
        // corners and the fan triangles of each face
        let mut corners = vec![];
        let mut tris = vec![];
        let mut at = 0usize;
        for &c in &fvc {
            let c = c as usize;
            if at + c > fvi.len() {
                break;
            }
            for k in 0..c {
                let ci = at + k;
                let pi = fvi[ci] as usize;
                let n = if n_fv { normals[ci] } else { normals.get(pi).copied().unwrap_or([0.0, 1.0, 0.0]) };
                corners.push((pi.min(points.len() - 1), n, st_i[ci], st1_i[ci]));
            }
            for k in 1..c.saturating_sub(1) {
                tris.push([at, at + k, at + k + 1]);
            }
            at += c;
        }
        let gbind = mat4(m.get("primvars:skel:geomBindTransform")).unwrap_or(ID);
        raws.push(Raw { mat, corners, tris, points, st, st1, infl, gbind });
    }
    anyhow::ensure!(!raws.is_empty(), "no meshes");

    // which emissive material is which screen: the inner screen spans both halves (x < 0 and x > 0)
    for (mi, m) in mat_list.iter_mut().enumerate() {
        if m.screen == 255 {
            let (mut lo, mut hi) = (f64::MAX, f64::MIN);
            for r in raws.iter().filter(|r| r.mat == mi) {
                for c in &r.corners {
                    let p = r.points[c.0];
                    lo = lo.min(p[0]);
                    hi = hi.max(p[0]);
                }
            }
            m.screen = if lo < -0.5 && hi > 0.5 { 1 } else { 2 };
        }
    }
    let inner = mat_list.iter().position(|m| m.screen == 1).context("no inner screen")?;
    // its plane (the model's y) and size give the mapping
    let (mut y, mut n, mut w) = (0.0, 0.0, (f64::MAX, f64::MIN));
    for r in raws.iter().filter(|r| r.mat == inner) {
        for c in &r.corners {
            let p = xform(r.points[c.0], &r.gbind);
            y += p[1];
            n += 1.0;
            w = (w.0.min(p[0]), w.1.max(p[0]));
        }
    }
    let screen_y = y / n;
    let k = PX_PER_CM;
    let scale_check = 2853.0 / (w.1 - w.0);
    anyhow::ensure!((scale_check / k - 1.0).abs() < 0.03, "the inner screen is {:.3} cm wide: not the iPhone Duo's model", w.1 - w.0);
    // C: model -> ours (row-vector): x' = k x, y' = -k z, z' = k (y - screen_y)
    let c: M4 = [k, 0.0, 0.0, 0.0, 0.0, 0.0, k, 0.0, 0.0, -k, 0.0, 0.0, 0.0, 0.0, -k * screen_y, 1.0];
    let c_inv = inv_rigid(&c);

    // vertices (deduplicated per mesh), indices per material
    let mut v: Vec<Vtx> = vec![];
    let mut per_mat: Vec<Vec<u32>> = vec![vec![]; mat_list.len()];
    for r in &raws {
        let mut seen: HashMap<(usize, [i64; 3], usize, usize), u32> = HashMap::new();
        let ids: Vec<u32> = r
            .corners
            .iter()
            .map(|&(pi, nrm, si, s1)| {
                let qn = [(nrm[0] * 1e4) as i64, (nrm[1] * 1e4) as i64, (nrm[2] * 1e4) as i64];
                *seen.entry((pi, qn, si, s1)).or_insert_with(|| {
                    let p = xform(xform(r.points[pi], &r.gbind), &c);
                    let nn = xdir(xdir(nrm, &r.gbind), &c);
                    let l = (nn[0] * nn[0] + nn[1] * nn[1] + nn[2] * nn[2]).sqrt().max(1e-12);
                    let q = |x: f64| (x / l * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
                    // the four strongest influences, weights summing to 255
                    let mut inf = r.infl[pi].clone();
                    inf.sort_by(|a, b| b.1.total_cmp(&a.1));
                    inf.truncate(4);
                    let tot: f32 = inf.iter().map(|x| x.1).sum::<f32>().max(1e-9);
                    let mut j = [0u8; 4];
                    let mut wt = [0u8; 4];
                    let mut left = 255i32;
                    for (s, (jj, ww)) in inf.iter().enumerate() {
                        j[s] = *jj as u8;
                        let b = if s + 1 == inf.len() { left } else { ((ww / tot) * 255.0).round() as i32 };
                        let b = b.clamp(0, left);
                        wt[s] = b as u8;
                        left -= b;
                    }
                    let stv = r.st[si.min(r.st.len() - 1)];
                    let st1v = r.st1[s1.min(r.st1.len() - 1)];
                    v.push(Vtx { p: [p[0] as f32, p[1] as f32, p[2] as f32], n: [q(nn[0]), q(nn[1]), q(nn[2]), 0], uv: stv, uv1: st1v, j, w: wt, m: r.mat as u16, _pad: 0 });
                    (v.len() - 1) as u32
                })
            })
            .collect();
        for t in &r.tris {
            per_mat[r.mat].extend_from_slice(&[ids[t[0]], ids[t[1]], ids[t[2]]]);
        }
    }
    anyhow::ensure!(v.len() < u32::MAX as usize, "too many vertices");
    // groups: opaque non-screens, the screens, then the blended ones
    let mut order: Vec<usize> = (0..mat_list.len()).filter(|&m| !per_mat[m].is_empty()).collect();
    let rank = |m: &Mat| {
        if m.blended() && m.screen == 0 {
            2
        } else if m.screen > 0 {
            1
        } else {
            0
        }
    };
    order.sort_by_key(|&m| rank(&mat_list[m]));
    let mut i = vec![];
    let mut groups = vec![];
    let mut opaque = 0;
    for m in order {
        if mat_list[m].opacity <= 0.001 && mat_list[m].opacity_tex.is_none() && mat_list[m].clearcoat <= 0.0 {
            continue;
        }
        groups.push(Group { mat: m, start: i.len(), count: per_mat[m].len() });
        i.extend_from_slice(&per_mat[m]);
        if rank(&mat_list[m]) < 2 {
            opaque = groups.len();
        }
    }

    // joint matrices per frame of the first clip, in our space: C^-1 * inverse(bind) * world * C
    let bind_inv: Vec<M4> = bind.iter().map(inv_rigid).collect();
    let mut frames = vec![];
    for f in 0..=CLIP_END {
        let t = f as f64;
        let tr = f3s(anim.get_at("translations", t));
        let ro = quats(anim.get_at("rotations", t));
        let sc = f3s(anim.get_at("scales", t));
        let mut local: Vec<M4> = rest.iter().copied().chain(std::iter::repeat(ID)).take(joints.len()).collect();
        for (ai, j) in anim_joints.iter().enumerate() {
            let Some(j) = *j else { continue };
            let (Some(tt), Some(qq)) = (tr.get(ai), ro.get(ai)) else { continue };
            local[j] = trs(*tt, *qq, sc.get(ai).copied().unwrap_or([1.0; 3]));
        }
        let mut world = vec![ID; joints.len()];
        for j in 0..joints.len() {
            // joints are listed parents first
            world[j] = match parent[j] {
                Some(p) => mul(&local[j], &world[p]),
                None => local[j],
            };
        }
        frames.push(
            (0..joints.len())
                .map(|j| {
                    let m = mul(&mul(&c_inv, &mul(&bind_inv[j], &world[j])), &c);
                    // row-major row-vector == column-major column-vector
                    let mut o = [0f32; 16];
                    for (x, y) in o.iter_mut().zip(m.iter()) {
                        *x = *y as f32;
                    }
                    o
                })
                .collect(),
        );
    }
    Ok(Model { v, i, groups, opaque, mats: mat_list, images, joints: joints.len(), frames })
}

impl Model {
    /// The web page's copy (`/devicemodel/<name>`): "X86M", a u32 header length, the JSON header, then the vertex
    /// bytes, the u32 indices, the joint matrices (f32, frames x joints x 16) and the images, each at a 4-byte aligned
    /// offset the header gives
    pub fn web(&self) -> Vec<u8> {
        let mut body: Vec<u8> = vec![];
        let mut put = |b: &[u8]| {
            while !body.len().is_multiple_of(4) {
                body.push(0);
            }
            let at = body.len();
            body.extend_from_slice(b);
            (at, b.len())
        };
        let mut vb = Vec::with_capacity(self.v.len() * 48);
        for v in &self.v {
            for x in v.p {
                vb.extend_from_slice(&x.to_le_bytes());
            }
            for x in v.n {
                vb.extend_from_slice(&x.to_le_bytes());
            }
            for x in v.uv.iter().chain(&v.uv1) {
                vb.extend_from_slice(&x.to_le_bytes());
            }
            vb.extend_from_slice(&v.j);
            vb.extend_from_slice(&v.w);
            vb.extend_from_slice(&v.m.to_le_bytes());
            vb.extend_from_slice(&[0, 0]);
        }
        let verts = put(&vb);
        let ib: Vec<u8> = self.i.iter().flat_map(|x| x.to_le_bytes()).collect();
        let idx = put(&ib);
        let fb: Vec<u8> = self.frames.iter().flatten().flatten().flat_map(|x| x.to_le_bytes()).collect();
        let frames = put(&fb);
        let images: Vec<serde_json::Value> = self
            .images
            .iter()
            .map(|im| {
                let (at, len) = put(&im.bytes);
                serde_json::json!({"at": at, "len": len, "mime": im.mime()})
            })
            .collect();
        let tex = |t: &Option<Tex>| t.as_ref().map(|t| serde_json::json!({"image": t.image, "uv": t.uv, "channel": t.channel, "scale": t.scale, "bias": t.bias}));
        let mats: Vec<serde_json::Value> = self
            .mats
            .iter()
            .map(|m| {
                serde_json::json!({
                    "base": m.base, "baseTex": tex(&m.base_tex), "metallic": m.metallic, "metallicTex": tex(&m.metallic_tex),
                    "roughness": m.roughness, "roughnessTex": tex(&m.roughness_tex), "occlusionTex": tex(&m.occlusion_tex),
                    "normalTex": tex(&m.normal_tex), "opacity": m.opacity, "opacityTex": tex(&m.opacity_tex), "clearcoat": m.clearcoat,
                    "clearcoatRoughness": m.clearcoat_roughness, "screen": m.screen, "blended": m.blended(), "occludes": m.occludes(),
                })
            })
            .collect();
        let groups: Vec<serde_json::Value> = self.groups.iter().map(|g| serde_json::json!([g.mat, g.start, g.count])).collect();
        let head = serde_json::json!({
            "verts": [verts.0, self.v.len()], "indices": [idx.0, self.i.len()], "frames": [frames.0, self.frames.len()],
            "joints": self.joints, "degPerFrame": DEG_PER_FRAME, "groups": groups, "opaque": self.opaque, "mats": mats, "images": images,
        })
        .to_string();
        let mut out = b"X86M".to_vec();
        let mut h = head.into_bytes();
        while !(8 + h.len()).is_multiple_of(4) {
            h.push(b' ');
        }
        out.extend_from_slice(&(h.len() as u32).to_le_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(&body);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rigid_inverse_and_trs() {
        let m = trs([1.0, 2.0, 3.0], [0.9238795, 0.0, 0.3826834, 0.0], [1.0; 3]);
        let p = xform(xform([0.3, -0.2, 5.0], &m), &inv_rigid(&m));
        assert!((p[0] - 0.3).abs() < 1e-6 && (p[1] + 0.2).abs() < 1e-6 && (p[2] - 5.0).abs() < 1e-6, "{p:?}");
        // a quarter turn about z takes x to y (column-vector sense)
        let r = trs([0.0; 3], [std::f64::consts::FRAC_1_SQRT_2, 0.0, 0.0, std::f64::consts::FRAC_1_SQRT_2], [1.0; 3]);
        let q = xform([1.0, 0.0, 0.0], &r);
        assert!(q[0].abs() < 1e-9 && (q[1] - 1.0).abs() < 1e-9, "{q:?}");
    }

    /// The real model when this machine has it (extracted from Xcode.xip): both screens found, the web page's copy
    #[test]
    fn duo_model_when_present() {
        let p = dir().join(DUO);
        if !p.exists() {
            eprintln!("no {}: skipped", p.display());
            return;
        }
        let m = load(&p).unwrap();
        assert!(m.mats.iter().any(|x| x.screen == 1) && m.mats.iter().any(|x| x.screen == 2));
        let web = m.web();
        assert_eq!(&web[..4], b"X86M");
        eprintln!(
            "{} vertices, {} triangles, {} groups ({} opaque), {} materials, {} images, web {} bytes",
            m.v.len(),
            m.i.len() / 3,
            m.groups.len(),
            m.opaque,
            m.mats.len(),
            m.images.len(),
            web.len()
        );
    }
}
