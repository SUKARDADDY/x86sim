//! `x86sim dev setup sdks` (`make sdks`): the SDKs x86Sim's own guest binaries build against, without a Mac, Xcode or
//! an Apple ID.
//!
//! - sdks/MacOSX.sdk: Apple serves the Command Line Tools packages the way `xcode-select --install` fetches them: a
//!   public catalog on swscan.apple.com lists them and swcdn.apple.com serves them without authentication. The SDK is
//!   its own package (CLTools_macOSNMOS_SDK.pkg, ~70 MB: xar, pbzx, cpio, read by xip.rs); only
//!   Library/Developer/CommandLineTools/SDKs/MacOSX<version>.sdk is kept. It is also simhost's SDK (build/linux-env.sh).
//! - sdks/<Platform>Simulator.sdk: a substitute for the C / Objective-C simulator-side binaries. Compiling and linking
//!   needs headers and link stubs, nothing else from the SDK:
//!   - link stubs (.tbd v5) for every library in the runtime's dyld_sim_shared_cache: install name, versions,
//!     re-exported libraries and the export trie (own and re-exported symbols, weak / thread-local, Objective-C
//!     classes, ivars and eh types as Apple's own stubs spell them). They carry the runtime's private symbols too.
//!   - headers: the macOS SDK's, symlinked. Where iOS differs in a way our code sees, a patched copy (IOS_PATCHES) or
//!     a minimal header of our own (IOS_HEADERS).
//!
//!   Against the 27.2 runtime and macOS 27.2 SDK, simhid, simfb, simshim and simaudio come out byte-identical to the
//!   Xcode SDK's builds. Not covered: UIKit / SwiftUI / Swift (tests/apps and the Swift probes need Xcode's SDK).
//! - sdks/iPhoneOS.sdk (`--firmware MODEL`): the same for real iOS, from a prepared retail firmware's shared cache
//!   (x86sim firmware fetch): what a retail device's guest parts build against (host/<part>/arm64-iphoneos,
//!   build/mac-build-arm64-shims.sh with X86SIM_PLATFORM=iphoneos; docs/RETAIL.md).
//!
//! Using them means accepting Apple's macOS SDK and Xcode agreement: nothing downloaded is committed or redistributed.
use super::super::stream;
use super::Say;
use crate::aot::repo_root;
use crate::dev::pypath::relpath;
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const CATALOG: &str = "https://swscan.apple.com/content/catalogs/others/index-27-26-15-14-13-12-10.16-10.15-10.14-10.13-10.12-10.11-10.10-10.9-mountainlion-lion-snowleopard-leopard.merged-1.sucatalog.gz";
/// the newest SDK of a Command Line Tools release (LMOS: the previous macOS's)
const SDK_PKG: &str = "CLTools_macOSNMOS_SDK.pkg";
const SDKS_IN_PKG: &str = "/CommandLineTools/SDKs/";

/// (header relative to the SDK, macOS text, iOS text): iOS headers that differ from macOS in a way our code sees
const IOS_PATCHES: &[(&str, &str, &str)] = &[
    // the ObjC type encoding of methods taking an MTLResourceID ({MTLResourceID=(?=QQ)} on iOS; metalhostd's vkmtl)
    (
        "System/Library/Frameworks/Metal.framework/Headers/MTLTypes.h",
        "typedef struct MTLResourceID\n{\n    uint64_t _impl;\n}",
        "typedef struct MTLResourceID\n{\n    union\n    {\n        uint64_t _impl;\n        uint64_t textureID;\n    };\n}",
    ),
];

/// our own minimal headers for iOS-only headers the shared ones include under TARGET_OS_IPHONE
const IOS_HEADERS: &[(&str, &str)] = &[
    // CoreImage's CIContext.h (via QuartzCore) names EAGLContext in two method declarations
    (
        "System/Library/Frameworks/OpenGLES.framework/Headers/EAGL.h",
        "// x86Sim substitute SDK (x86sim dev setup sdks): what CoreImage/CIContext.h needs on iOS\n#import <Foundation/Foundation.h>\n@class EAGLContext, EAGLSharegroup;\n",
    ),
];

#[derive(Default)]
pub struct Opts {
    /// ios, tvos, watchos, xros (default: --runtime's platform, else ios)
    pub platform: Option<String>,
    /// runtimes/<dir> (default: devices::DEFAULT_RT, else the newest not limited to some models)
    pub runtime: Option<PathBuf>,
    /// default: sdks/MacOSX.sdk, downloaded when missing
    pub mac_sdk: Option<PathBuf>,
    /// default: sdks/<Platform>Simulator.sdk
    pub out: Option<PathBuf>,
    /// replace existing SDKs (the macOS SDK too)
    pub force: bool,
    /// list the Command Line Tools releases and stop
    pub list: bool,
    pub catalog: Option<String>,
    /// a retail firmware (x86sim firmware list: its model or id), prepared: sdks/iPhoneOS.sdk from it instead
    pub firmware: Option<String>,
}

pub fn install(o: &Opts, say: Say) -> Result<i32> {
    let catalog = o.catalog.as_deref().unwrap_or(CATALOG);
    if o.list {
        for r in releases(catalog)? {
            say(&format!("{} {} {} MB {}", r.date, r.id, r.size >> 20, r.url));
        }
        return Ok(0);
    }
    let mac = o.mac_sdk.clone().unwrap_or_else(|| repo_root().join("sdks/MacOSX.sdk"));
    if lexists(&mac) && !o.force {
        say(&format!("== sdks: {} exists (--force replaces it)", mac.display()));
    } else {
        fetch_macos(catalog, &std::path::absolute(&mac)?, say)?;
    }
    match &o.firmware {
        Some(f) => device(o, &mac, f, say)?,
        None => simulator(o, &mac, say)?,
    }
    Ok(0)
}

struct Release {
    date: String,
    id: String,
    url: String,
    size: u64,
}

/// The Command Line Tools releases with an SDK package, oldest first
fn releases(catalog: &str) -> Result<Vec<Release>> {
    let mut data = crate::runtimefetch::curl(&[catalog])?;
    if data.starts_with(&[0x1f, 0x8b]) {
        let mut d = vec![];
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&data[..]), &mut d).context("the catalog doesn't decompress")?;
        data = d;
    }
    let v = plist::Value::from_reader(std::io::Cursor::new(data)).context("the catalog is not a property list")?;
    let mut out = vec![];
    for (id, p) in v.as_dictionary().and_then(|d| d.get("Products")?.as_dictionary()).into_iter().flatten() {
        let p = p.as_dictionary();
        let date = p.and_then(|p| p.get("PostDate")?.as_date()).map(|d| d.to_xml_format()).unwrap_or_default();
        for pk in p.and_then(|p| p.get("Packages")?.as_array()).into_iter().flatten().filter_map(|pk| pk.as_dictionary()) {
            let url = pk.get("URL").and_then(|u| u.as_string()).unwrap_or("");
            if url.ends_with(&format!("/{SDK_PKG}")) {
                let size = pk.get("Size").and_then(|s| s.as_unsigned_integer()).unwrap_or(0);
                out.push(Release { date: date.clone(), id: id.clone(), url: url.into(), size });
            }
        }
    }
    out.sort_by(|a, b| (&a.date, &a.id).cmp(&(&b.date, &b.id)));
    Ok(out)
}

/// The newest Command Line Tools' macOS SDK into OUT
fn fetch_macos(catalog: &str, out: &Path, say: Say) -> Result<()> {
    let rels = releases(catalog)?;
    let r = rels.last().context("no Command Line Tools SDK package in the catalog")?;
    say(&format!("== sdks: macOS SDK from Command Line Tools {} ({}): {}", r.id, r.date, r.url));
    let tmp = out.with_file_name(".macos-sdk.tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let pkg = tmp.join(SDK_PKG);
    let mut c = Command::new("curl");
    c.args(["-fL", "--retry", "3", "--progress-bar", "-o"]).arg(&pkg).arg(&r.url);
    ensure!(stream(c, say)? == 0, "download failed: {}", r.url);
    let got = std::fs::metadata(&pkg)?.len();
    ensure!(r.size == 0 || got == r.size, "{}: got {got} bytes, the catalog says {}", r.url, r.size);
    crate::xip::check_payload(&pkg)?;
    let sdks = tmp.join("SDKs");
    let (mut names, mut links) = (BTreeSet::new(), crate::xip::Links::new());
    crate::xip::walk(&pkg, &mut |e, rd| {
        let Some(rel) = e.name.find(SDKS_IN_PKG).map(|i| &e.name[i + SDKS_IN_PKG.len()..]).filter(|r| !r.is_empty()) else { return Ok(true) };
        ensure!(!rel.starts_with('/') && !rel.split('/').any(|c| c == ".."), "{}: a path out of the SDK: {}", r.url, e.name);
        names.insert(rel.split('/').next().unwrap_or(rel).to_string());
        crate::xip::take(e, rd, &sdks.join(rel), &mut links)?;
        Ok(true)
    })?;
    let ver = |s: &str| s.strip_prefix("MacOSX").and_then(|s| s.strip_suffix(".sdk")).unwrap_or("").split('.').filter_map(|x| x.parse().ok()).collect::<Vec<u32>>();
    let best = names.iter().filter(|s| *s != "MacOSX.sdk" && sdks.join(s).is_dir()).max_by_key(|s| ver(s)).with_context(|| format!("no SDK in the package ({names:?})"))?;
    remove(out)?;
    std::fs::rename(sdks.join(best), out)?;
    std::fs::remove_dir_all(&tmp)?;
    say(&format!("== sdks: {best} -> {}", out.display()));
    Ok(())
}

/// The substitute <Platform>Simulator.sdk from a runtime and the macOS SDK at MAC
fn simulator(o: &Opts, mac: &Path, say: Say) -> Result<()> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let from_rt = o.runtime.as_deref().and_then(|r| crate::sim::PLATFORMS.into_iter().find(|k| name(r).starts_with(&format!("{k}-"))));
    let plat = o.platform.as_deref().or(from_rt).unwrap_or("ios");
    // (device platform, simulator platform, ..., SDK name, canonical name)
    let &(_, platid, _, stem, canon) = crate::devapp::PLATFORMS
        .iter()
        .find(|p| crate::macho::platform_name(p.1) == format!("{plat}simulator"))
        .with_context(|| format!("--platform one of: {}", crate::sim::PLATFORMS.join(", ")))?;
    let out = std::path::absolute(o.out.clone().unwrap_or_else(|| repo_root().join(format!("sdks/{stem}.sdk"))))?;
    if lexists(&out) && !o.force {
        say(&format!("== sdks: {} exists (--force replaces it)", out.display()));
        return Ok(());
    }
    let rt = match &o.runtime {
        Some(r) => r.clone(),
        None => default_runtime(plat)?,
    };
    let rt = rt.canonicalize().with_context(|| rt.display().to_string())?;
    let cache = crate::dyldcache::Cache::open(&rt.join("RuntimeRoot")).with_context(|| format!("no {} in {}", crate::dyldcache::CACHE_NAME, rt.display()))?;
    let ver = runtime_version(&rt);
    let disp = crate::sim::platform_name(plat);
    let sdk = Sdk { out, cache, from: name(&rt), system: rt.join("RuntimeRoot"), ver, plat: plat.into(), platid, canon, environment: "simulator", display: format!("Simulator - {disp}") };
    assemble(sdk, mac, say)
}

/// sdks/iPhoneOS.sdk from a prepared retail firmware (`--firmware`): its shared cache's stubs (arm64: what our guest
/// parts link as; core retail/guest.rs), the macOS SDK's headers
fn device(o: &Opts, mac: &Path, key: &str, say: Say) -> Result<()> {
    let fw = crate::retail::firmware(key).with_context(|| format!("no retail firmware {key:?} (x86sim firmware list)"))?;
    ensure!(fw.ready(), "{} is not prepared: x86sim firmware fetch {}", fw.id(), fw.model_id);
    // (a phone's or an iPad's: the other systems' guest parts are not built yet)
    ensure!(fw.driver == crate::retail::Driver::Phone, "{}: only an iPhone's or iPad's firmware makes iPhoneOS.sdk", fw.model);
    let out = std::path::absolute(o.out.clone().unwrap_or_else(|| repo_root().join("sdks/iPhoneOS.sdk")))?;
    if lexists(&out) && !o.force {
        say(&format!("== sdks: {} exists (--force replaces it)", out.display()));
        return Ok(());
    }
    // the OS cryptex's shared cache, where fwprep puts the System volume's (its PACGA patches change no export)
    let system = fw.root().join("private/preboot/Cryptexes/OS");
    let dir = crate::dyldcache::Cache::cache_dir(&system);
    let cache = crate::dyldcache::Cache::open_named(&dir, crate::dyldcache::DEVICE_CACHE_NAME).with_context(|| format!("no {} in {}", crate::dyldcache::DEVICE_CACHE_NAME, dir.display()))?;
    let ver = fw.version.split('.').take(2).collect::<Vec<_>>().join(".");
    let sdk = Sdk { out, cache, from: fw.id(), system, ver, plat: "ios".into(), platid: 2, canon: "iphoneos", environment: "", display: "iOS".into() };
    assemble(sdk, mac, say)
}

/// One SDK to make: link stubs from `cache`, the macOS SDK's headers, SDKSettings.json
struct Sdk {
    out: PathBuf,
    cache: crate::dyldcache::Cache,
    /// the runtime or firmware it is made from (SDKSettings' x86SimSubstitute)
    from: String,
    /// that system's root: the frameworks' Metal libraries are copied from it
    system: PathBuf,
    ver: String,
    plat: String,
    platid: u32,
    canon: &'static str,
    /// "simulator", or "" for the device
    environment: &'static str,
    display: String,
}

fn assemble(sdk: Sdk, mac: &Path, say: Say) -> Result<()> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Sdk { out, cache, from, system, ver, plat, platid, canon, environment, display } = sdk;
    let mac = mac.canonicalize().ok().filter(|m| m.join("usr/include").is_dir()).with_context(|| format!("no macOS SDK at {}", mac.display()))?;
    let tmp = PathBuf::from(format!("{}.tmp", out.display()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    say(&format!("== sdks: stubs from {from}"));
    let triple = if environment.is_empty() { format!("arm64-{plat}") } else { format!("arm64-{plat}-{environment}") };
    let n = write_stubs(&cache, &tmp, &triple, say)?;
    say(&format!("sdks: {n} stubs from {} images", cache.images.len()));
    say(&format!("== sdks: headers from {}", name(&mac)));
    link_headers(&mac, &tmp, environment.is_empty(), say)?;
    let fws = tmp.join("System/Library/Frameworks");
    for fw in std::fs::read_dir(&fws).into_iter().flatten().flatten().map(|e| e.path()) {
        let Some(n) = name(&fw).strip_suffix(".framework").map(str::to_string) else { continue };
        // Platforms 1: frameworks that are private on this platform but public on macOS (watchOS: SystemConfiguration;
        // the runtime's Frameworks/X.framework is a link to PrivateFrameworks/X.framework): -framework X finds the
        // private stub
        let private = tmp.join(format!("System/Library/PrivateFrameworks/{n}.framework/{n}.tbd"));
        if !lexists(&fw.join(format!("{n}.tbd"))) && private.exists() {
            symlink(&private, &fw.join(format!("{n}.tbd")))?;
        }
        // a framework's Metal library (CoreImage.metallib: what `metal -framework CoreImage` links stitchable kernels
        // against), as Xcode's SDK has it: the runtime's copy is the same file
        let lib = system.join(format!("System/Library/Frameworks/{n}.framework/{n}.metallib"));
        if lib.is_file() {
            std::fs::copy(&lib, fw.join(format!("{n}.metallib")))?;
        }
    }
    let family = crate::sim::platform_name(&plat);
    let max = format!("{ver}.99");
    let target = Target {
        archs: ["arm64"],
        vendor: "apple",
        sys: plat.clone(),
        environment,
        platform_id: platid.to_string(),
        runtime_platform: if environment.is_empty() { plat.clone() } else { format!("{plat}sim") },
        family,
        // Platforms 2: visionOS starts at 1.0
        min: if plat == "xros" { "1.0" } else { "12.0" },
        max: max.clone(),
        default: ver.clone(),
    };
    let settings = Settings {
        canonical_name: format!("{canon}{ver}"),
        display_name: format!("{display} {ver} (x86Sim substitute)"),
        version: ver.clone(),
        max,
        default: ver.clone(),
        base: "YES",
        substitute: Substitute { runtime: from.clone(), mac_sdk: name(&mac) },
        targets: BTreeMap::from([(canon, target)]),
        // Platforms 2: clang infers visionOS availability from the headers' iOS annotations through the VersionMap
        // (iOS_xrOS ...); without it every API was "not available on visionOS". The map is Xcode's (versions only).
        version_map: (plat == "xros").then(|| serde_json::from_str(include_str!("xros-versionmap.json")).expect("xros-versionmap.json")),
    };
    let mut json = vec![];
    settings.serialize(&mut serde_json::Serializer::with_formatter(&mut json, serde_json::ser::PrettyFormatter::with_indent(b" ")))?;
    std::fs::write(tmp.join("SDKSettings.json"), json)?;
    remove(&out)?;
    std::fs::rename(&tmp, &out)?;
    say(&format!("== sdks: {display} {ver} substitute SDK ({from} + {}) -> {}", name(&mac), out.display()));
    Ok(())
}

#[derive(Serialize)]
struct Settings {
    #[serde(rename = "CanonicalName")]
    canonical_name: String,
    #[serde(rename = "DisplayName")]
    display_name: String,
    #[serde(rename = "Version")]
    version: String,
    #[serde(rename = "MaximumDeploymentTarget")]
    max: String,
    #[serde(rename = "DefaultDeploymentTarget")]
    default: String,
    #[serde(rename = "IsBaseSDK")]
    base: &'static str,
    #[serde(rename = "x86SimSubstitute")]
    substitute: Substitute,
    #[serde(rename = "SupportedTargets")]
    targets: BTreeMap<&'static str, Target>,
    #[serde(rename = "VersionMap", skip_serializing_if = "Option::is_none")]
    version_map: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct Substitute {
    /// the runtime, or the retail firmware (its id), it was made from
    runtime: String,
    #[serde(rename = "macSDK")]
    mac_sdk: String,
}

#[derive(Serialize)]
struct Target {
    #[serde(rename = "Archs")]
    archs: [&'static str; 1],
    #[serde(rename = "LLVMTargetTripleVendor")]
    vendor: &'static str,
    #[serde(rename = "LLVMTargetTripleSys")]
    sys: String,
    #[serde(rename = "LLVMTargetTripleEnvironment")]
    environment: &'static str,
    #[serde(rename = "BuildVersionPlatformID")]
    platform_id: String,
    #[serde(rename = "ClangRuntimeLibraryPlatformName")]
    runtime_platform: String,
    #[serde(rename = "PlatformFamilyName")]
    family: &'static str,
    #[serde(rename = "MinimumDeploymentTarget")]
    min: &'static str,
    #[serde(rename = "MaximumDeploymentTarget")]
    max: String,
    #[serde(rename = "DefaultDeploymentTarget")]
    default: String,
}

/// The platform's runtime: devices::DEFAULT_RT for iOS when installed, else the newest not limited to some models
fn default_runtime(plat: &str) -> Result<PathBuf> {
    let rts = repo_root().join("runtimes");
    if plat == "ios" && rts.join(crate::devices::DEFAULT_RT).is_dir() {
        return Ok(rts.join(crate::devices::DEFAULT_RT));
    }
    crate::devices::runtimes(plat)
        .into_iter()
        .filter(|r| crate::sim::runtime_restricted_to(&r.root()).is_empty())
        .max_by_key(|r| crate::devices::vkey(&r.version))
        .map(|r| rts.join(r.dir))
        .with_context(|| format!("no {plat} runtime in runtimes/ (download one first: x86sim runtime fetch)"))
}

/// The runtime's ProductVersion, else the version in its dir name
fn runtime_version(rt: &Path) -> String {
    let plist = rt.join("RuntimeRoot/System/Library/CoreServices/SystemVersion.plist");
    let from_plist = plist::Value::from_file(plist).ok().and_then(|v| v.as_dictionary()?.get("ProductVersion")?.as_string().map(str::to_string));
    let dir = rt.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    from_plist.or_else(|| dir.split('-').nth(1).filter(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit() || c == b'.')).map(str::to_string)).unwrap_or_else(|| "0.0".into())
}

/// A .tbd per image of the cache (and the names -framework / -l look for); the number written
fn write_stubs(cache: &crate::dyldcache::Cache, out: &Path, target: &str, say: Say) -> Result<usize> {
    let mut n = 0;
    for img in &cache.images {
        let tbd = cache.header(img).ok_or("no Mach-O header").and_then(|h| image_tbd(&h, cache, target));
        let (name, tbd) = match tbd {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(e) => {
                say(&format!("sdks: skipped the image at {:#x} ({}): {e}", img.addr, img.path));
                continue;
            }
        };
        let dst = out.join(name.trim_start_matches('/'));
        let dst = dst.to_string_lossy();
        let dst = PathBuf::from(format!("{}.tbd", dst.strip_suffix(".dylib").unwrap_or(&dst)));
        std::fs::create_dir_all(dst.parent().context("a stub without a dir")?)?;
        std::fs::write(&dst, serde_json::to_vec(&tbd)?)?;
        // what -framework / -l look for: Foo.framework/Versions/A/Foo -> Foo.framework/Foo.tbd, libfoo.A -> libfoo.tbd
        let (s, b) = (dst.to_string_lossy(), dst.file_name().unwrap_or_default().to_string_lossy());
        let alias = match s.find("/Versions/") {
            Some(i) => Some(PathBuf::from(format!("{}/{b}", &s[..i]))),
            None if b.starts_with("lib") && b.matches('.').count() > 1 => Some(dst.with_file_name(format!("{}.tbd", b.split('.').next().unwrap_or("")))),
            None => None,
        };
        if let Some(a) = alias.filter(|a| !lexists(a)) {
            symlink(&dst, &a)?;
        }
        n += 1;
    }
    Ok(n)
}

#[derive(Serialize)]
struct Tbd {
    tapi_tbd_version: u32,
    main_library: Library,
}

#[derive(Serialize)]
struct Library {
    install_names: [serde_json::Value; 1],
    current_versions: [serde_json::Value; 1],
    compatibility_versions: [serde_json::Value; 1],
    target_info: [serde_json::Value; 1],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reexported_libraries: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    exported_symbols: Vec<Text>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reexported_symbols: Vec<Text>,
}

/// (a struct, not json!: a JSON map would sort the kinds)
#[derive(Serialize)]
struct Text {
    text: Symbols,
}

/// tbd v5 symbol kinds, in the order Apple's stubs list them
#[derive(Serialize, Default)]
struct Symbols {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    global: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    objc_class: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    objc_ivar: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    objc_eh_type: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    weak: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    thread_local: Vec<String>,
}

/// Symbol names -> tbd v5 kinds, Objective-C ones as Apple's stubs spell them (a class is one with its metaclass)
fn objc_kinds(names: Vec<String>) -> Symbols {
    let set: HashSet<&str> = names.iter().map(String::as_str).collect();
    let mut s = Symbols::default();
    for n in &names {
        let paired = |a: &str, b: &str| n.strip_prefix(a).filter(|c| set.contains(format!("{b}{c}").as_str())).map(str::to_string);
        if let Some(c) = paired("_OBJC_CLASS_$_", "_OBJC_METACLASS_$_") {
            s.objc_class.push(c);
        } else if paired("_OBJC_METACLASS_$_", "_OBJC_CLASS_$_").is_some() {
        } else if let Some(c) = n.strip_prefix("_OBJC_IVAR_$_") {
            s.objc_ivar.push(c.into());
        } else if let Some(c) = n.strip_prefix("_OBJC_EHTYPE_$_") {
            s.objc_eh_type.push(c.into());
        } else {
            s.global.push(n.clone());
        }
    }
    for v in [&mut s.global, &mut s.objc_class, &mut s.objc_ivar, &mut s.objc_eh_type] {
        v.sort();
    }
    s
}

/// A packed dylib version as a .tbd spells it: 1, 1.2, 1.2.3
fn tbd_version(v: u32) -> String {
    let (a, b, c) = (v >> 16, (v >> 8) & 0xff, v & 0xff);
    match (b, c) {
        (_, c) if c != 0 => format!("{a}.{b}.{c}"),
        (0, _) => format!("{a}"),
        _ => format!("{a}.{b}"),
    }
}

/// (install name, .tbd) of an image; None for one without LC_ID_DYLIB
fn image_tbd(h: &crate::macho::Header, mem: &dyn crate::macho::AddrSpace, target: &str) -> Result<Option<(String, Tbd)>, &'static str> {
    use serde_json::json;
    let Some((name, cur, compat)) = h.id.clone() else { return Ok(None) };
    let (mut own, mut weak, mut tlv, mut rex) = (vec![], vec![], vec![], vec![]);
    if let Some((off, size)) = h.exports_trie.filter(|t| t.1 != 0) {
        let t = h.linkedit_addr(off as u64).and_then(|a| mem.read(a, size as usize)).ok_or("the export trie is not in the cache")?;
        for (sym, flags) in crate::macho::exports(t).ok_or("a damaged export trie")? {
            match flags {
                f if f & 0x08 != 0 => rex.push(sym), // EXPORT_SYMBOL_FLAGS_REEXPORT
                f if f & 0x04 != 0 => weak.push(sym), // WEAK_DEFINITION
                f if f & 0x03 == 0x01 => tlv.push(sym), // KIND_THREAD_LOCAL
                _ => own.push(sym),
            }
        }
    }
    let mut syms = objc_kinds(own);
    (syms.weak, syms.thread_local) = (weak, tlv);
    syms.weak.sort();
    syms.thread_local.sort();
    let any = [&syms.global, &syms.objc_class, &syms.objc_ivar, &syms.objc_eh_type, &syms.weak, &syms.thread_local].iter().any(|v| !v.is_empty());
    let lib = Library {
        install_names: [json!({ "name": name })],
        current_versions: [json!({ "version": tbd_version(cur) })],
        compatibility_versions: [json!({ "version": tbd_version(compat) })],
        target_info: [json!({ "target": target })],
        reexported_libraries: if h.reexports.is_empty() { vec![] } else { vec![json!({ "names": h.reexports })] },
        exported_symbols: if any { vec![Text { text: syms }] } else { vec![] },
        reexported_symbols: if rex.is_empty() { vec![] } else { vec![Text { text: objc_kinds(rex) }] },
    };
    Ok(Some((name, Tbd { tapi_tbd_version: 5, main_library: lib })))
}

/// usr/include and every framework's Headers / PrivateHeaders / Modules from the macOS SDK, as relative symlinks,
/// then IOS_PATCHES and IOS_HEADERS. For a device SDK (`ios`) first the frameworks of its System/iOSSupport, Mac
/// Catalyst's: their iOS headers, UIKit's and WebKit's among them (what simax needs; the simulator SDKs leave them out:
/// their builds stay those of Xcode's SDK)
fn link_headers(mac: &Path, out: &Path, ios: bool, say: Say) -> Result<()> {
    let ln = |src: &Path, dst: &Path| -> Result<()> {
        std::fs::create_dir_all(dst.parent().context("no parent")?)?;
        if !lexists(dst) {
            symlink(src, dst)?;
        }
        Ok(())
    };
    ln(&mac.join("usr/include"), &out.join("usr/include"))?;
    let bases: &[&str] = if ios { &["System/iOSSupport/System/Library", "System/Library"] } else { &["System/Library"] };
    // (SubFrameworks: the 27 SDKs' frameworks under the public ones, UIKit's UIUtilities among them)
    for (base, kind) in bases.iter().flat_map(|b| ["Frameworks", "PrivateFrameworks", "SubFrameworks"].map(|k| (b, k))) {
        let mut fws: Vec<PathBuf> = std::fs::read_dir(mac.join(base).join(kind)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "framework")).collect();
        fws.sort();
        for fw in fws {
            for sub in ["Headers", "PrivateHeaders", "Modules"] {
                if let Some(src) = fw.join(sub).canonicalize().ok().filter(|s| s.is_dir()) {
                    ln(&src, &out.join("System/Library").join(kind).join(fw.file_name().unwrap_or_default()).join(sub))?;
                }
            }
        }
    }
    for (rel, old, new) in IOS_PATCHES {
        let p = out.join(rel);
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        if !text.contains(old) {
            say(&format!("sdks: warning: {rel} changed, not patched for iOS"));
            continue;
        }
        // the Headers dir becomes a real dir: symlinks to the macOS headers plus the patched copy
        let d = p.parent().context("no parent")?;
        if d.is_symlink() {
            let src = d.canonicalize()?;
            std::fs::remove_file(d)?;
            std::fs::create_dir(d)?;
            for e in std::fs::read_dir(&src)? {
                let e = e?;
                symlink(&e.path(), &d.join(e.file_name()))?;
            }
        }
        std::fs::remove_file(&p)?;
        std::fs::write(&p, text.replace(old, new))?;
    }
    for (rel, text) in IOS_HEADERS {
        let p = out.join(rel);
        if !lexists(&p) {
            std::fs::create_dir_all(p.parent().context("no parent")?)?;
            std::fs::write(&p, text)?;
        }
    }
    Ok(())
}

/// A relative symlink at DST to SRC (both absolute)
fn symlink(src: &Path, dst: &Path) -> Result<()> {
    let dir = dst.parent().context("no parent")?;
    std::os::unix::fs::symlink(relpath(&src.to_string_lossy(), &dir.to_string_lossy()), dst).with_context(|| dst.display().to_string())
}

fn lexists(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}

/// Removes a file, link or dir tree if there is one
fn remove(p: &Path) -> Result<()> {
    match p.symlink_metadata() {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(p)?,
        Ok(_) => std::fs::remove_file(p)?,
        Err(_) => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objc_kinds_and_versions() {
        let names = ["_OBJC_CLASS_$_A", "_OBJC_METACLASS_$_A", "_OBJC_CLASS_$_B", "_OBJC_IVAR_$_A._x", "_OBJC_EHTYPE_$_E", "_f"];
        let s = objc_kinds(names.iter().map(|s| s.to_string()).collect());
        assert_eq!(s.objc_class, ["A"]);
        // a class without its metaclass stays a plain symbol
        assert_eq!(s.global, ["_OBJC_CLASS_$_B", "_f"]);
        assert_eq!((s.objc_ivar, s.objc_eh_type), (vec!["A._x".to_string()], vec!["E".to_string()]));
        assert_eq!([tbd_version(0x10000), tbd_version(0x10200), tbd_version(0x10203), tbd_version(0x10003)], ["1", "1.2", "1.2.3", "1.0.3"]);
    }

    #[test]
    fn tbd_of_an_image() {
        // an export trie: "_a" (plain), "_b" (weak), "_c" (re-exported)
        let trie = [
            0, 1, b'_', 0, 5, // root: no terminal, one edge "_" -> 5
            0, 3, b'a', 0, 16, b'b', 0, 19, b'c', 0, 22, // "_": three edges
            1, 0, 0, // "_a": flags 0, no children
            1, 4, 0, // "_b": weak
            3, 8, 0, 0, 0, // "_c": re-export (ordinal 0, empty name)
        ];
        let mut e = crate::macho::exports(&trie).unwrap();
        e.sort();
        assert_eq!(e, [("_a".to_string(), 0), ("_b".to_string(), 4), ("_c".to_string(), 8)]);
        // a loop or a cut-off trie is refused
        assert!(crate::macho::exports(&[0, 1, b'_', 0, 0]).is_none());
        assert!(crate::macho::exports(&trie[..10]).is_none());
        struct Mem(Vec<u8>);
        impl crate::macho::AddrSpace for Mem {
            fn read(&self, a: u64, n: usize) -> Option<&[u8]> {
                self.0.get(a as usize..a as usize + n)
            }
        }
        let h = crate::macho::Header {
            id: Some(("/usr/lib/libx.1.dylib".into(), 0x10200, 0x10000)),
            reexports: vec!["/usr/lib/liby.dylib".into()],
            exports_trie: Some((0, trie.len() as u32)),
            segments: vec![crate::macho::Segment { name: "__LINKEDIT".into(), vmaddr: 0, filesize: 64, ..Default::default() }],
            ..Default::default()
        };
        let (name, tbd) = image_tbd(&h, &Mem(trie.to_vec()), "arm64-ios-simulator").unwrap().unwrap();
        assert_eq!(name, "/usr/lib/libx.1.dylib");
        assert_eq!(
            serde_json::to_string(&tbd).unwrap(),
            r#"{"tapi_tbd_version":5,"main_library":{"install_names":[{"name":"/usr/lib/libx.1.dylib"}],"current_versions":[{"version":"1.2"}],"compatibility_versions":[{"version":"1"}],"target_info":[{"target":"arm64-ios-simulator"}],"reexported_libraries":[{"names":["/usr/lib/liby.dylib"]}],"exported_symbols":[{"text":{"global":["_a"],"weak":["_b"]}}],"reexported_symbols":[{"text":{"global":["_c"]}}]}}"#
        );
    }
}
