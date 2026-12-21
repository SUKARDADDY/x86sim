//! ibtool for Swift Build, xtool and the CocoaPods builder: the `--version` probe, xib and storyboard compiles into
//! NIBArchive nibs byte-identical to Apple's ibtool 27.0 (tests/dev/fixtures/ibtool/golden), and `--link`.
//!
//! Only documents whose output is known to match Apple's compile; anything else is refused with an `error:` line (or,
//! when Swift Build is installed, handed to sweetpad's ibtool with a `warning:` line: its nibs load in UIKit but are
//! not Apple's bytes). The object-graph rules come from the golden corpus: objects in first-reference order, per-class
//! value order, geometry as 0x07-tagged little-endian doubles, the class table in first-use order with the NSColor /
//! NSFont superclass entries; the key table is an __NSSetM's order (keyorder.rs). macOS (MacOSX.Cocoa) xibs: mac/.
mod gen;
mod keyorder;
mod mac;
pub mod nib;
pub(crate) mod storyboard;
pub(crate) mod wk;
pub(crate) mod xib;

use super::py::{repr_opt, repr_str};
use super::xmltree::El;
use nib::{Obj, Val};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const VERSION_XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>com.apple.ibtool.version</key><dict>\n<key>bundle-version</key><string>25098</string>\n<key>short-bundle-version</key><string>27.0</string>\n</dict></dict></plist>\n";

/// Why a compile stopped: a document this compiler refuses (sweetpad may take it), or input the original crashed on
/// (no fallback, exit 1)
#[derive(Debug)]
pub enum Fail {
    Refuse(String),
    Crash(String),
}

pub type R<T> = Result<T, Fail>;

macro_rules! refuse {
    ($($t:tt)*) => { return Err($crate::dev::ib::Fail::Refuse(format!($($t)*))) };
}
pub(crate) use refuse;

fn crash<T>(msg: impl Into<String>) -> R<T> {
    Err(Fail::Crash(msg.into()))
}

/// The command line's settings every builder sees
#[derive(Clone, Default)]
pub struct Ctx {
    /// --module: the module of customModuleProvider="target" classes
    pub module: Option<String>,
    /// --minimum-deployment-target; none reads as 17.0 or later
    pub min_deploy: Option<(u64, u64)>,
    /// storyboard compiles into an .lproj wrap user strings in NSLocalizableString
    pub localize: bool,
    /// the first navigation scene's bar centre, for static-table footers
    pub nav_bar_center_y: Option<f64>,
}

/// A Python value in one slot of the original's event tuples, which mixed two orders: (selector, destination id,
/// event type, source) from controls and (selector, source, destination, event type) once a cell remapped them.
/// Kept as the original had them, so the same inputs fail the same way.
#[derive(Clone, Debug)]
pub enum P {
    S(Option<String>),
    O(usize),
}

impl P {
    fn repr(&self) -> String {
        match self {
            P::S(s) => repr_opt(s.as_deref()),
            P::O(_) => "<__main__.Obj object at 0x0>".into(),
        }
    }

    fn obj(&self) -> R<usize> {
        match self {
            P::O(o) => Ok(*o),
            P::S(_) => crash("'str' object has no attribute 'idx'"),
        }
    }

    fn s(v: Option<&str>) -> P {
        P::S(v.map(String::from))
    }
}

pub type Ev = [P; 4];

/// A runtime-attribute pair deferred until after the connections (Apple encodes them there)
#[derive(Clone)]
pub enum Kv<'a> {
    /// a switch's frame, as an NSValue rect
    Rect(usize, String),
    /// an element's userDefinedRuntimeAttributes on a target
    Uda(&'a El, usize),
}

/// The object graph of one nib under construction, with the pools Apple shares objects through
#[derive(Default)]
pub struct B<'a> {
    pub ctx: Ctx,
    pub objs: Vec<Obj>,
    strings: HashMap<String, usize>,
    colors: HashMap<String, usize>,
    fonts: HashMap<String, usize>,
    images: HashMap<String, usize>,
    state_nums: HashMap<i64, usize>,
    pub kv_pairs: Vec<Kv<'a>>,
    /// prototype archives: NSShouldBeArchived between NSConstantV2 and NSConstant, int64 relations
    pub cell_const: bool,
    /// scene nibs: deferred (element, target) runtime-attribute pairs and the shared empty array
    pub pairs: Vec<(Option<&'a El>, usize)>,
    empty: Option<usize>,
}

impl B<'_> {
    pub fn new(ctx: &Ctx) -> Self {
        B { ctx: ctx.clone(), ..Default::default() }
    }

    pub fn new_obj(&mut self, cls: &'static str) -> usize {
        self.objs.push(Obj { cls, values: vec![] });
        self.objs.len() - 1
    }

    pub fn add(&mut self, o: usize, key: &str, v: Val) {
        self.objs[o].values.push((key.into(), v));
    }

    pub fn insert(&mut self, o: usize, at: usize, key: &str, v: Val) {
        self.objs[o].values.insert(at, (key.into(), v));
    }

    pub fn set(&mut self, o: usize, key: &str, v: Val) {
        for slot in self.objs[o].values.iter_mut().filter(|(k, _)| k == key) {
            slot.1 = v.clone();
        }
    }

    pub fn nvals(&self, o: usize) -> usize {
        self.objs[o].values.len()
    }

    pub fn cls(&self, o: usize) -> &'static str {
        self.objs[o].cls
    }

    pub fn add_ref(&mut self, o: usize, key: &str, target: usize) {
        self.add(o, key, Val::Ref(target));
    }

    pub fn add_nil(&mut self, o: usize, key: &str) {
        self.add(o, key, Val::Nil);
    }

    pub fn add_bool(&mut self, o: usize, key: &str, v: bool) {
        self.add(o, key, if v { Val::True } else { Val::False });
    }

    pub fn add_i8(&mut self, o: usize, key: &str, v: i64) {
        self.add(o, key, Val::I8(v));
    }

    pub fn add_f32(&mut self, o: usize, key: &str, v: f64) {
        self.add(o, key, Val::F32(v as f32));
    }

    pub fn add_f64(&mut self, o: usize, key: &str, v: f64) {
        self.add(o, key, Val::F64(v));
    }

    pub fn add_geom(&mut self, o: usize, key: &str, nums: &[f64]) {
        self.add(o, key, geom(nums));
    }

    /// An int8 when it fits, else an int16 (golden event masks: 64 -> int8, 4096 -> int16)
    pub fn add_int_fit(&mut self, o: usize, key: &str, v: i64) {
        self.add(o, key, if (-128..128).contains(&v) { Val::I8(v) } else { Val::I16(v) });
    }

    /// The pooled NSString for a text
    pub fn string(&mut self, text: &str) -> usize {
        if let Some(&o) = self.strings.get(text) {
            return o;
        }
        let o = self.new_obj("NSString");
        self.add(o, "NS.bytes", Val::Data(text.as_bytes().to_vec()));
        self.strings.insert(text.into(), o);
        o
    }

    /// A key whose value is a pooled string
    pub fn add_str(&mut self, o: usize, key: &str, text: &str) {
        let s = self.string(text);
        self.add_ref(o, key, s);
    }

    /// An array (NSArray / NSMutableArray / dictionaries) shell with its items
    pub fn array(&mut self, cls: &'static str, items: &[usize]) -> usize {
        let a = self.new_obj(cls);
        self.fill(a, items);
        a
    }

    pub fn fill(&mut self, a: usize, items: &[usize]) {
        self.add_bool(a, "NSInlinedValue", false);
        for &i in items {
            self.add_ref(a, "UINibEncoderEmptyKey", i);
        }
    }

    pub fn push(&mut self, a: usize, item: usize) {
        self.add_ref(a, "UINibEncoderEmptyKey", item);
    }

    /// The scene's one shared empty NSArray, made on first use
    pub fn empty_array(&mut self) -> usize {
        if let Some(e) = self.empty {
            return e;
        }
        let e = self.array("NSArray", &[]);
        self.empty = Some(e);
        e
    }

    /// A UIImageNibPlaceholder: an SF Symbol (catalog="system") is 0 x 0, a catalog image 1 x 1
    pub fn image_nib(&mut self, name: &str, symbol: bool) -> usize {
        let o = self.new_obj("UIImageNibPlaceholder");
        let side = if symbol { 0.0 } else { 1.0 };
        self.add_f32(o, "UIImageWidth", side);
        self.add_f32(o, "UIImageHeight", side);
        self.add_str(o, "UIResourceName", name);
        if symbol {
            self.add_str(o, "UISystemSymbolResourceName", name);
        } else {
            self.add_nil(o, "UISystemSymbolResourceName");
        }
        self.add_nil(o, "UISymbolImageConfiguration");
        self.add_nil(o, "UIResourceCatalogName");
        o
    }

    /// The pooled UIImageNibPlaceholder of an SF Symbol
    pub fn image_placeholder(&mut self, name: &str) -> usize {
        if let Some(&o) = self.images.get(name) {
            return o;
        }
        let o = self.image_nib(name, true);
        self.images.insert(name.into(), o);
        o
    }

    /// A button state's NSNumber, pooled across all buttons
    pub fn state_num(&mut self, v: i64) -> usize {
        if let Some(&o) = self.state_nums.get(&v) {
            return o;
        }
        let o = self.new_obj("NSNumber");
        self.add_i8(o, "NS.intval", v);
        self.state_nums.insert(v, o);
        o
    }

    pub fn proxy(&mut self, ident: &str) -> usize {
        let p = self.new_obj("UIProxyObject");
        self.add_str(p, "UIProxiedObjectIdentifier", ident);
        p
    }

    /// The nib's root keys after the connections: four shared lists, the key-value pairs and the format version
    pub fn root_tail(&mut self, root: usize, empty: usize, kv: Option<usize>) {
        for key in ["UINibVisibleWindowsKey", "UINibAccessibilityConfigurationsKey", "UINibTraitStorageListsKey"] {
            self.add_ref(root, key, empty);
        }
        self.add_ref(root, "UINibKeyValuePairsKey", kv.unwrap_or(empty));
        self.add_i8(root, "IBUINibLNEVersionKey", 1);
    }

    pub fn finalize(&self) -> R<Vec<u8>> {
        if self.objs.iter().flat_map(|o| &o.values).any(|(_, v)| matches!(v, Val::Ref(r) if *r >= self.objs.len())) {
            return crash("'list' object has no attribute 'idx'");
        }
        nib::finalize(&self.objs, b"LNE\0").map_err(Fail::Crash)
    }
}

pub fn geom(nums: &[f64]) -> Val {
    let mut d = vec![7u8];
    nums.iter().for_each(|n| d.extend(n.to_le_bytes()));
    Val::Data(d)
}

/// `float()` of an attribute, failing as the original did on a missing or malformed value
pub fn pf(v: Option<&str>) -> R<f64> {
    match v {
        None => crash("float() argument must be a string or a real number, not 'NoneType'"),
        Some(s) => super::py::float(s).map_or_else(|| crash(format!("could not convert string to float: {}", repr_str(s))), Ok),
    }
}

pub fn pi(v: Option<&str>) -> R<i64> {
    match v {
        None => crash("int() argument must be a string, a bytes-like object or a real number, not 'NoneType'"),
        Some(s) => super::py::int(s).map_or_else(|| crash(format!("invalid literal for int() with base 10: {}", repr_str(s))), Ok),
    }
}

/// Python's `sorted(items, key=...)` where the key may be None: comparing None raises
fn sort_by_opt<T: Clone>(items: &[T], key: impl Fn(&T) -> Option<String>) -> R<Vec<T>> {
    if items.len() > 1 && items.iter().any(|i| key(i).is_none()) {
        return crash("'<' not supported between instances of 'NoneType' and 'str'");
    }
    let mut v = items.to_vec();
    v.sort_by_key(|i| key(i));
    Ok(v)
}

/// `sorted()` of (text, object) tuples: equal texts with different objects cannot be ordered
fn sort_pairs<T: Clone>(items: &[(String, T)], same: impl Fn(&T, &T) -> bool) -> R<Vec<(String, T)>> {
    let mut v = items.to_vec();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    if v.windows(2).any(|w| w[0].0 == w[1].0 && !same(&w[0].1, &w[1].1)) {
        return crash("'<' not supported between instances of 'Obj' and 'Obj'");
    }
    Ok(v)
}

/// The runtime class name of a customClass, mangled with its module as Apple's ibtool does
pub fn swift_class(ctx: &Ctx, el: &El) -> Option<String> {
    let cls = el.get("customClass").filter(|c| !c.is_empty())?;
    let module = if el.get("customModuleProvider") == Some("target") && ctx.module.as_deref().is_some_and(|m| !m.is_empty()) { ctx.module.as_deref() } else { el.get("customModule") };
    Some(match module.filter(|m| !m.is_empty()) {
        Some(m) => format!("_TtC{}{m}{}{cls}", m.chars().count(), cls.chars().count()),
        None => cls.into(),
    })
}

fn read_doc(path: &str) -> R<El> {
    let bytes = std::fs::read(path).map_err(|e| Fail::Crash(oserror(&e, path)))?;
    super::xmltree::parse(&bytes).map_err(|e| match e {
        super::xmltree::XmlErr::Parse(m) => Fail::Refuse(m),
        super::xmltree::XmlErr::Lookup(m) => Fail::Crash(m),
    })
}

/// Python's OSError text: [Errno N] message: 'path'
fn oserror(e: &std::io::Error, path: &str) -> String {
    let msg = e.to_string();
    let msg = msg.split(" (os error").next().unwrap_or(&msg);
    format!("[Errno {}] {msg}: {}", e.raw_os_error().unwrap_or(0), repr_str(path))
}

/// Compiles one xib to nib bytes (MacOSX.Cocoa documents: mac/)
pub fn compile_xib(ctx: &Ctx, path: &str) -> R<Vec<u8>> {
    let doc = read_doc(path)?;
    if doc.get("targetRuntime") == Some("MacOSX.Cocoa") {
        return mac::compile(ctx, &doc, path);
    }
    match xib::compile(ctx, &doc, path) {
        // outside the byte-identical compiler's shapes: the general compiler
        Err(Fail::Refuse(strict)) => gen::compile_xib(ctx, &doc, path).map_err(|e| match e {
            Fail::Refuse(m) if std::env::var_os("X86SIM_IBTOOL_DEBUG").is_some() => Fail::Refuse(format!("{m} (strict: {strict})")),
            e => e,
        }),
        r => r,
    }
}

/// A .storyboard's .storyboardc in `dir` (Xcode's CompileStoryboard); user strings are localizable when the output
/// lands in an .lproj and the storyboard is no launch screen
pub fn compile_storyboard(ctx: &Ctx, path: &str, dir: &str) -> R<String> {
    let doc = read_doc(path)?;
    if doc.get("targetRuntime") == Some("watchKit") {
        return wk::compile(ctx, &doc, path, dir);
    }
    let mut ctx = ctx.clone();
    ctx.localize = doc.get("launchScreen") != Some("YES") && absolute(dir).components().any(|c| c.as_os_str().to_string_lossy().ends_with(".lproj"));
    match storyboard::compile(&mut ctx, &doc, path, dir) {
        // outside the byte-identical compiler's shapes: the general compiler
        Err(Fail::Refuse(strict)) => gen::compile_storyboard(&ctx, &doc, path, dir).map_err(|e| match e {
            Fail::Refuse(m) if std::env::var_os("X86SIM_IBTOOL_DEBUG").is_some() => Fail::Refuse(format!("{m} (strict: {strict})")),
            e => e,
        }),
        r => r,
    }
}

fn absolute(p: &str) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p))
}

/// A localized storyboard's strings files (`--companion-strings-file REGION:PATH`, Swift Build's
/// IBSC_REGIONS_AND_STRINGS_FILES), as ibtool records them in the .storyboardc for the link: StringsFiles.plist, a
/// binary {region: path}. Apple's key order is CFDictionary's hash order; the file is the link's input only (no app
/// gets it), so its content is Apple's and its key order sorted
fn companion_strings(argv: &[String], storyboard: &str, dir: &str) -> std::io::Result<()> {
    let pairs: Vec<(String, super::pyplist::V)> = argv
        .windows(2)
        .filter(|w| w[0] == "--companion-strings-file")
        .filter_map(|w| w[1].split_once(':').map(|(r, p)| (r.to_string(), super::pyplist::V::Str(p.to_string()))))
        .collect();
    if pairs.is_empty() {
        return Ok(());
    }
    let stem = Path::new(storyboard).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    std::fs::write(Path::new(dir).join(format!("{stem}.storyboardc")).join(STRINGS_FILES), super::pyplist::binary(&super::pyplist::V::Dict(pairs)))
}

const STRINGS_FILES: &str = "StringsFiles.plist";

/// Xcode's LinkStoryboards: each .storyboardc copied into `out`, keeping its .lproj parent; the strings files its
/// StringsFiles.plist names copied into `out`/<region>.lproj (the list itself stays behind). WatchKit .storyboardcs
/// are merged into the .lproj instead (wk::link).
pub fn link_storyboards(out: &str, sources: &[String]) -> std::io::Result<()> {
    let (watch, sources): (Vec<&String>, Vec<&String>) = sources.iter().partition(|s| wk::is_watch(Path::new(s.as_str())));
    if !watch.is_empty() {
        wk::link(Path::new(out), &watch.iter().map(|s| Path::new(s.trim_end_matches('/'))).collect::<Vec<_>>())?;
    }
    for src in sources {
        let parent = absolute(src).parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let dest_dir = if parent.ends_with(".lproj") { Path::new(out).join(parent) } else { PathBuf::from(out) };
        let base = if src.ends_with('/') { "" } else { src.rsplit('/').next().unwrap_or("") };
        std::fs::create_dir_all(&dest_dir)?;
        copy(Path::new(src), &dest_dir.join(base), &[STRINGS_FILES])?;
        let list = Path::new(src).join(STRINGS_FILES);
        if let Ok(plist::Value::Dictionary(d)) = plist::Value::from_file(&list) {
            for (region, path) in d.iter().filter_map(|(r, p)| Some((r, Path::new(p.as_string()?)))) {
                let to = Path::new(out).join(format!("{region}.lproj"));
                std::fs::create_dir_all(&to)?;
                copy(path, &to.join(path.file_name().unwrap_or_default()), &[])?;
            }
        }
    }
    Ok(())
}

/// Links followed (ibtool reads through them), modes and times kept
fn copy(src: &Path, dest: &Path, skip: &[&str]) -> std::io::Result<()> {
    crate::fsx::copy_tree(src, dest, crate::fsx::How { follow: true, skip, ..Default::default() }).map(drop).map_err(std::io::Error::other)
}

/// SwiftPM compiles a target's IB files into its resource bundle, whose module is `<package>_<target>`; the classes
/// live in the target's own module. Swift Build's intermediate paths (…/Intermediates.noindex/<package>.build/
/// <config>/<bundle target>.build/…) name the package, and the bundle target is the module. An Xcode project's
/// module can start with "<project>_" too (Pomosh_Watch_Extension in Pomosh.build), but its build directory is its
/// target's ("Pomosh Watch.build"): left alone.
fn swift_module(module: &str, argv: &[String]) -> String {
    for a in argv {
        let parts: Vec<&str> = a.split('/').collect();
        let Some(i) = parts[..parts.len() - 1].iter().position(|p| *p == "Intermediates.noindex") else { continue };
        let pkg = parts[i + 1].strip_suffix(".build").unwrap_or(parts[i + 1]);
        let bundle = parts.get(i + 3).and_then(|t| t.strip_prefix(module)).is_some_and(|rest| rest.starts_with(['.', '-']));
        if let Some(target) = module.strip_prefix(&format!("{pkg}_")).filter(|_| bundle) {
            let m: String = target.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
            return if m.starts_with(|c: char| c.is_ascii_digit()) { format!("_{m}") } else { m };
        }
    }
    module.into()
}

fn deployment_target(text: &str) -> Option<(u64, u64)> {
    let parts: Vec<&str> = text.split('.').collect();
    if !parts.iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit())) {
        return None;
    }
    Some((parts[0].parse().ok()?, parts.get(1).map_or(Some(0), |p| p.parse().ok())?))
}

const VALUE_FLAGS: [&str; 7] = ["--module", "--output-partial-info-plist", "--minimum-deployment-target", "--output-format", "--compilation-directory", "--target-device", "--companion-strings-file"];
const BARE_FLAGS: [&str; 6] = ["--errors", "--warnings", "--notices", "--auto-activate-custom-fonts", "--compile", "--link"];

/// What sweetpad's ibtool makes of a refused compile, when Swift Build is installed (not in strict mode)
fn fallback(argv: &[String], err: &str) -> Option<i32> {
    if std::env::var("X86SIM_IBTOOL_STRICT").as_deref() == Ok("1") {
        return None;
    }
    let note = format!("warning: ibtool: {err}; compiled with sweetpad's ibtool instead (loads in UIKit, not byte-identical to Apple's ibtool)");
    super::tools::sweetpad("ibtool", argv, &note)
}

fn failed(argv: &[String], e: Fail) -> i32 {
    match e {
        Fail::Refuse(m) => fallback(argv, &m).unwrap_or_else(|| {
            eprintln!("error: ibtool: {m}");
            1
        }),
        Fail::Crash(m) => {
            eprintln!("ibtool: {m}");
            1
        }
    }
}

/// The empty partial Info.plist Xcode's build expects, for every --output-partial-info-plist
fn partial_plists(argv: &[String]) -> R<()> {
    for (j, a) in argv.iter().enumerate().filter(|(_, a)| *a == "--output-partial-info-plist") {
        let Some(p) = argv.get(j + 1) else { return crash("list index out of range") };
        let _ = a;
        let w = || -> std::io::Result<()> {
            if let Some(d) = absolute(p).parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(p, super::pyplist::xml(&super::pyplist::V::Dict(vec![])).unwrap())
        };
        w().map_err(|e| Fail::Crash(oserror(&e, p)))?;
    }
    Ok(())
}

/// `x86sim tool ibtool ARGS`
pub fn run(args: Vec<std::ffi::OsString>) -> anyhow::Result<i32> {
    Ok(main(&args.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()))
}

/// ibtool's exit status
pub fn main(argv: &[String]) -> i32 {
    if argv.iter().any(|a| a == "--version") {
        print!("{VERSION_XML}");
        return 0;
    }
    let mut ctx = Ctx::default();
    let lookup = |flag: &str| argv[..argv.len().saturating_sub(1)].iter().position(|a| a == flag).map(|i| argv[i + 1].as_str());
    if let Some(m) = lookup("--module") {
        ctx.module = Some(swift_module(m, argv));
    }
    if let Some(t) = lookup("--minimum-deployment-target") {
        ctx.min_deploy = deployment_target(t);
    }
    let (mut action, mut action_args, mut positional) = (None, &argv[..0], vec![]);
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--compile" || a == "--link" {
            action = Some(a);
            action_args = &argv[i + 1..];
            break;
        }
        if VALUE_FLAGS.contains(&a) {
            i += 2;
        } else if BARE_FLAGS.contains(&a) {
            i += 1;
        } else if a.ends_with(".storyboard") {
            positional.push(a);
            i += 1;
        } else {
            eprintln!("error: ibtool: unknown argument {}", repr_str(a));
            return fallback(argv, "an option it does not handle").unwrap_or(2);
        }
    }
    let comp_dir = || argv.iter().position(|a| a == "--compilation-directory").map(|j| argv.get(j + 1));
    match action {
        None if !positional.is_empty() => {
            let dir = match comp_dir() {
                Some(Some(d)) if positional.len() == 1 && !d.is_empty() => d,
                Some(None) if positional.len() == 1 => return failed(argv, Fail::Crash("list index out of range".into())),
                _ => {
                    eprintln!("error: ibtool: storyboard compile needs one .storyboard and --compilation-directory");
                    return 2;
                }
            };
            let strings = |sbc: String| companion_strings(argv, positional[0], dir).map(|_| sbc).map_err(|e| Fail::Crash(oserror(&e, dir)));
            match compile_storyboard(&ctx, positional[0], dir).and_then(strings).and_then(|sbc| partial_plists(argv).map(|_| sbc)) {
                Ok(sbc) => {
                    eprintln!("/* {sbc} */");
                    0
                }
                Err(e) => failed(argv, e),
            }
        }
        Some("--compile") => {
            let [out, xib] = action_args else {
                eprintln!("error: ibtool: --compile needs OUT.nib and IN.xib");
                return 2;
            };
            let r = compile_xib(&ctx, xib).and_then(|data| {
                partial_plists(argv)?;
                let tmp = format!("{out}.tmp-nibarchive");
                std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, out)).map_err(|e| Fail::Crash(oserror(&e, &tmp)))
            });
            r.map_or_else(|e| failed(argv, e), |_| 0)
        }
        Some(_) => {
            if action_args.len() < 2 {
                eprintln!("error: ibtool: --link needs OUT and at least one .storyboardc");
                return 2;
            }
            match link_storyboards(&action_args[0], &action_args[1..]) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("error: ibtool: {}", oserror(&e, &action_args[1]));
                    1
                }
            }
        }
        None => {
            eprintln!("error: ibtool: no action given (expected --compile, --link, a .storyboard input, or --version)");
            2
        }
    }
}

#[cfg(test)]
mod tests;
