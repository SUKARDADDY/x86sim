//! Apple's coremlc (Xcode 27.2) output for the fixture models (tests/dev/fixtures/coremlc: models/ from
//! make_models.py, golden/<model>/<variant>/ from the Mac) against ours.
use super::*;
use crate::dev::testutil::fixtures;
use std::path::Path;

fn models() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(fixtures("coremlc").join("models")).unwrap().flatten().map(|e| e.path()).collect();
    v.sort();
    assert!(v.len() >= 8, "fixture models missing");
    v
}

/// The first differing line of two texts, for the assertion message
fn first_diff(a: &str, b: &str) -> String {
    for (k, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        if x != y {
            return format!("line {}:\n  ours:  {x}\n  apple: {y}", k + 1);
        }
    }
    format!("lengths differ: {} vs {} lines", a.lines().count(), b.lines().count())
}

#[test]
fn swift_matches_apple() {
    let variants = [("swift", false, false, false), ("swift6", true, false, false), ("pub5", false, true, false), ("swiftglob", false, false, true), ("swiftpub", true, true, true)];
    let mut bad = vec![];
    for p in models() {
        let m = spec::load(&p).unwrap();
        let name = stem(&p);
        for (v, swift6, public, global) in variants {
            let g = fixtures("coremlc").join("golden").join(&name).join(v).join("gen").join(format!("{name}.swift"));
            let apple = std::fs::read_to_string(&g).unwrap_or_else(|_| panic!("{}", g.display()));
            let ours = swift::generate(&m, &names::ident(&name), &name, &swift::Opts { swift6, public, global });
            if ours != apple {
                bad.push(format!("{name} {v}: {}", first_diff(&ours, &apple)));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn objc_matches_apple() {
    let mut bad = vec![];
    for p in models() {
        let m = spec::load(&p).unwrap();
        let name = stem(&p);
        let class = names::ident(&name);
        let (h, mm) = objc::generate(&m, &class);
        for (ext, ours) in [("h", h), ("m", mm)] {
            let g = fixtures("coremlc").join("golden").join(&name).join("objc/gen").join(format!("{class}.{ext}"));
            let apple = std::fs::read_to_string(&g).unwrap_or_else(|_| panic!("{}", g.display()));
            if ours != apple {
                bad.push(format!("{name}.{ext}: {}", first_diff(&ours, &apple)));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// metadata.json: the same values, and the same lines (Apple's key order is NSDictionary's: compared without order)
#[test]
fn metadata_matches_apple() {
    let mut bad = vec![];
    for p in models() {
        let name = stem(&p);
        let g = fixtures("coremlc").join("golden").join(&name).join("compile/metadata.json");
        let Ok(apple) = std::fs::read_to_string(&g) else { continue };
        let ours = metadata::json(&spec::load(&p).unwrap(), &name);
        let (a, b): (serde_json::Value, serde_json::Value) = (serde_json::from_str(&ours).unwrap(), serde_json::from_str(&apple).unwrap());
        if a != b {
            for (k, v) in b[0].as_object().unwrap() {
                if a[0].get(k) != Some(v) {
                    bad.push(format!("{name}: {k}: ours {} apple {v}", a[0].get(k).map(|x| x.to_string()).unwrap_or("-".into())));
                }
            }
            for k in a[0].as_object().unwrap().keys() {
                if b[0].get(k).is_none() {
                    bad.push(format!("{name}: {k} is not Apple's"));
                }
            }
        }
        let lines = |s: &str| {
            let mut v: Vec<String> = s.lines().map(|l| l.trim_end_matches(',').to_string()).collect();
            v.sort();
            v
        };
        if lines(&ours) != lines(&apple) {
            bad.push(format!("{name}: the lines differ"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn partial_plist_is_apples() {
    assert_eq!(PARTIAL_PLIST, std::fs::read_to_string(fixtures("coremlc").join("golden/Tiny/compile/partial.plist")).unwrap());
}

/// --dry-run's paths: Swift <name>.swift, Objective-C <class>.h and .m
#[test]
fn dry_run_paths() {
    for p in models() {
        let name = stem(&p);
        let class = names::ident(&name);
        for (v, files) in [("swiftdry", vec![format!("{name}.swift")]), ("objcdry", vec![format!("{class}.h"), format!("{class}.m")])] {
            let apple = std::fs::read_to_string(fixtures("coremlc").join("golden").join(&name).join(v).join("stdout")).unwrap();
            let ours: String = files.iter().map(|f| format!("$OUT/gen/{f}\n")).collect();
            assert_eq!(ours, apple, "{name} {v}");
        }
    }
}

#[test]
fn deployment_target_warning() {
    let m = spec::load(&fixtures("coremlc").join("models/Features.mlmodel")).unwrap();
    for (cmd, v) in [("compile", "compile12"), ("generate", "gen12")] {
        let o = Opts { command: cmd.into(), platform: Some("ios".into()), deployment_target: Some("12.0".into()), ..Default::default() };
        let apple = std::fs::read_to_string(fixtures("coremlc").join("golden/Features").join(v).join("stderr")).unwrap();
        assert_eq!(target_warnings(&o, Some(&m)).join("\n") + "\n", apple);
    }
    let o = Opts { command: "compile".into(), platform: Some("ios".into()), deployment_target: Some("17.0".into()), ..Default::default() };
    assert!(target_warnings(&o, Some(&m)).is_empty());
}

#[test]
fn command_line() {
    let a = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    let o = parse(&a("generate /m/x.mlmodel /o --dry-run yes --deployment-target 27.0 --sdkroot /s --platform ios --output-partial-info-plist /p --container bundle-resources --language Swift --swift-version 5.0 --public-access")).unwrap();
    assert!(o.dry_run && o.public && !o.global);
    assert_eq!((o.language.as_deref(), o.swift_version.as_deref(), o.platform.as_deref()), (Some("Swift"), Some("5.0"), Some("ios")));
    assert_eq!(o.output, PathBuf::from("/o"));
    let bad = std::fs::read_to_string(fixtures("coremlc").join("golden/cli/badcmd/stderr")).unwrap();
    assert_eq!(format!("{}{USAGE}\n", parse(&a("frobnicate /a /b")).unwrap_err()), bad);
    let usage = std::fs::read_to_string(fixtures("coremlc").join("golden/cli/usage/stderr")).unwrap();
    assert_eq!(format!("{}{USAGE}\n", parse(&[]).unwrap_err()), usage);
    assert_eq!(std::fs::read_to_string(fixtures("coremlc").join("golden/cli/version/stdout")).unwrap(), format!("{VERSION}\n"));
    assert_eq!(file_url(Path::new("/a b/m.mlmodel")), "file:///a%20b/m.mlmodel");
}

/// A package's specification is the file its Manifest.json names
#[test]
fn package_spec() {
    let p = fixtures("coremlc").join("models/TinyPackage.mlpackage");
    assert!(spec::spec_path(&p).unwrap().ends_with("Data/com.apple.CoreML/model.mlmodel"));
    assert_eq!(stem(&p), "TinyPackage");
}

/// host/coremlc's prebuilt program is the one its source builds (build/mac-build-arm64-shims.sh coremlc)
#[test]
fn prebuilt_guest_is_current() {
    let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../host/coremlc");
    let src = std::fs::read(d.join("coremlc.m")).unwrap();
    let hash = {
        use sha2::Digest;
        let h = sha2::Sha256::digest(&src);
        h.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>()
    };
    assert!(d.join("arm64/coremlc").is_file());
    assert_eq!(std::fs::read_to_string(d.join("arm64/coremlc.src")).unwrap().trim(), hash, "host/coremlc changed: rebuild arm64/coremlc");
}
