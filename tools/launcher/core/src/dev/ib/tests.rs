//! Apple's ibtool 27.0 output (tests/dev/fixtures/ibtool/golden, made by its compile-golden.sh on a Mac): our nibs and
//! storyboardc trees must be byte-identical
use super::nib::Archive;
use super::*;
use crate::dev::testutil::{fixtures, tree};
use std::collections::BTreeMap;

fn ctx(module: Option<&str>) -> Ctx {
    Ctx { module: module.map(String::from), ..Default::default() }
}

#[test]
fn golden_nibs_round_trip_and_key_order() {
    let golden = tree(&fixtures("ibtool").join("golden"));
    let nibs: Vec<_> = golden.iter().filter(|(k, _)| k.ends_with(".nib")).collect();
    assert_eq!(nibs.len(), 77);
    for (name, raw) in nibs {
        let a = Archive::parse(raw).unwrap();
        assert_eq!(&a.encode(b"LNE\0").unwrap(), raw, "round trip {name}");
        assert_eq!(keyorder::key_order(&keyorder::first_use_order(&a)), a.keys, "key order {name}");
    }
}

#[test]
fn cf_string_hash() {
    // CFStringHash values pinned from the Python original
    for (s, h) in [("UIBounds", 16036535914978476561u64), ("NSInlinedValue", 15330385121467368047), ("UINibEncoderEmptyKey", 2186199993844835779), ("a", 1062)] {
        assert_eq!(keyorder::cf_str_hash(s), h, "{s}");
    }
}

#[test]
fn golden_xibs() {
    let (src, golden) = (fixtures("ibtool").join("src"), fixtures("ibtool").join("golden"));
    // the NetNewsWire goldens were compiled with --module NetNewsWire, as Xcode does; Module/Name with --module Module
    for (name, path, module) in [
        ("TinyView", "TinyView.xib", None),
        ("TinyLabel", "TinyLabel.xib", None),
        ("SettingsTableViewCell", "NetNewsWire/SettingsTableViewCell.xib", Some("NetNewsWire")),
        ("SettingsComboTableViewCell", "NetNewsWire/SettingsComboTableViewCell.xib", Some("NetNewsWire")),
        ("ChartsDemo/OwnerModule", "ChartsDemo/OwnerModule.xib", Some("ChartsDemo")),
    ] {
        let out = compile_xib(&ctx(module), src.join(path).to_str().unwrap()).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(out, std::fs::read(golden.join(format!("{name}.nib"))).unwrap(), "{name}");
    }
}

/// Apple's ibtool 27.0 on macOS xibs (golden-mac, compiled without --module): the .lproj ones localized
#[test]
fn golden_mac_xibs() {
    let (src, golden) = (fixtures("ibtool").join("src-mac"), fixtures("ibtool").join("golden-mac"));
    let mut n = 0;
    for dir in [src.clone(), src.join("Base.lproj")] {
        for e in std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "xib")) {
            let name = e.path().file_stem().unwrap().to_string_lossy().into_owned();
            let out = compile_xib(&Ctx::default(), e.path().to_str().unwrap()).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(out, std::fs::read(golden.join(format!("{name}.nib"))).unwrap(), "{name}");
            n += 1;
        }
    }
    assert_eq!(n, 7);
}

#[test]
fn golden_storyboards() {
    let (src, golden) = (fixtures("ibtool").join("src"), fixtures("ibtool").join("golden"));
    let tmp = std::env::temp_dir().join(format!("x86sim-ibtool-test-{}", std::process::id()));
    let golden_tree = tree(&golden);
    for (src_rel, golden_rel) in [
        ("NetNewsWire/Base.lproj/LaunchScreenPhone.storyboard", "Base.lproj/LaunchScreenPhone.storyboardc"),
        ("NetNewsWire/Base.lproj/LaunchScreenPad.storyboard", "Base.lproj/LaunchScreenPad.storyboardc"),
        ("Mastodon/Base.lproj/Main.storyboard", "Mastodon/Base.lproj/Main.storyboardc"),
        ("ShareActionExtension/Base.lproj/MainInterface.storyboard", "ShareActionExtension/Base.lproj/MainInterface.storyboardc"),
        ("NetNewsWire/Base.lproj/Main.storyboard", "Base.lproj/Main.storyboardc"),
        ("NetNewsWire/Settings.storyboard", "Settings.storyboardc"),
        ("NetNewsWire/Inspector.storyboard", "Inspector.storyboardc"),
        // Flutter's template storyboards: legacy layout guides, calibratedWhite, frameless views
        ("Runner/Base.lproj/Main.storyboard", "Runner/Base.lproj/Main.storyboardc"),
        ("Runner/Base.lproj/LaunchScreen.storyboard", "Runner/Base.lproj/LaunchScreen.storyboardc"),
        ("Runner/Base.lproj/white-third.storyboard", "Runner/Base.lproj/white-third.storyboardc"),
        ("Runner/Base.lproj/white-twothirds-half.storyboard", "Runner/Base.lproj/white-twothirds-half.storyboardc"),
        ("Runner/Base.lproj/white-quarter-tenth.storyboard", "Runner/Base.lproj/white-quarter-tenth.storyboardc"),
        // React Native's, .NET's, RDVTabBarController's, Shimmer's (iPad-only) and MAUI's launch screens
        ("HelloWorld/LaunchScreen.storyboard", "HelloWorld/LaunchScreen.storyboardc"),
        ("HelloNet/LaunchScreen.storyboard", "HelloNet/LaunchScreen.storyboardc"),
        ("RDVTabBar/Base.lproj/LaunchScreen.storyboard", "RDVTabBar/Base.lproj/LaunchScreen.storyboardc"),
        ("ShimmerLogo/Base.lproj/Main_iPad.storyboard", "ShimmerLogo/Base.lproj/Main_iPad.storyboardc"),
        ("HelloMaui/MauiSplash.storyboard", "HelloMaui/MauiSplash.storyboardc"),
    ] {
        let _ = std::fs::remove_dir_all(&tmp);
        let dirpart = Path::new(golden_rel).parent().unwrap().to_str().unwrap();
        // the module segment: Mastodon/Base.lproj -> Mastodon; NetNewsWire's Base.lproj or top level -> none
        let top = dirpart.split('/').next().unwrap();
        let module = if !top.is_empty() && !top.ends_with(".lproj") { top } else { "" };
        let c = ctx(src_rel.starts_with("NetNewsWire/").then_some("NetNewsWire"));
        let sbc = compile_storyboard(&c, src.join(src_rel).to_str().unwrap(), tmp.join("stage").join(dirpart).to_str().unwrap()).unwrap_or_else(|e| panic!("{src_rel}: {e:?}"));
        let out = tmp.join("out").join(module);
        link_storyboards(out.to_str().unwrap(), &[sbc]).unwrap();
        let cut = if module.is_empty() { 0 } else { module.len() + 1 };
        let want: BTreeMap<_, _> = golden_tree.iter().filter(|(k, _)| k.starts_with(&format!("{golden_rel}/"))).map(|(k, v)| (k[cut..].to_string(), v.clone())).collect();
        assert_eq!(tree(&out), want, "{src_rel}");
    }
    // below iOS 17 a frameless scene view takes the default device's size (golden-pre17, --minimum-deployment-target 16.6)
    let _ = std::fs::remove_dir_all(&tmp);
    let c = Ctx { min_deploy: Some((16, 6)), ..Default::default() };
    let sbc = compile_storyboard(&c, src.join("Runner/Base.lproj/LaunchScreen.storyboard").to_str().unwrap(), tmp.to_str().unwrap()).unwrap();
    let nib = "01J-lp-oVM-view-Ze5-6b-2t3.nib";
    assert_eq!(std::fs::read(Path::new(&sbc).join(nib)).unwrap(), std::fs::read(fixtures("ibtool").join("golden-pre17/Runner/Base.lproj/LaunchScreen.storyboardc").join(nib)).unwrap());
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn command_line() {
    assert_eq!(swift_module("Pkg_My-Target", &["a/Intermediates.noindex/Pkg.build/Debug-iphonesimulator/Pkg_My-Target.build/x".into(), "y".into()]), "My_Target");
    assert_eq!(swift_module("Pkg_1x", &["Intermediates.noindex/Pkg.build/Debug/Pkg_1x-b.build/x".into()]), "_1x");
    assert_eq!(swift_module("Other", &["Intermediates.noindex/Pkg.build/Debug/Other.build/x".into()]), "Other");
    // an Xcode project's target whose module starts with the project name
    let pomosh = "D/Build/Intermediates.noindex/Pomosh.build/Debug-watchsimulator/Pomosh Watch.build/Base.lproj";
    assert_eq!(swift_module("Pomosh_Watch_Extension", &["--compilation-directory".into(), pomosh.into()]), "Pomosh_Watch_Extension");
    assert_eq!(deployment_target("16.6"), Some((16, 6)));
    assert_eq!(deployment_target("17"), Some((17, 0)));
    assert_eq!(deployment_target("x"), None);
    assert_eq!(deployment_target(""), None);
}

/// Refusals keep their exact `error:` text (Swift Build shows it); documents outside the byte-identical compiler's
/// shapes go to the general compiler (gen/), which refuses only what it does not know
#[test]
fn refusals() {
    let tmp = std::env::temp_dir().join(format!("x86sim-ibtool-refuse-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let xib = |objects: &str, runtime: &str| {
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<document type=\"com.apple.InterfaceBuilder3.CocoaTouch.XIB\" version=\"3.0\" targetRuntime=\"{runtime}\"><objects>{objects}</objects></document>")
    };
    let ph = "<placeholder placeholderIdentifier=\"IBFilesOwner\" id=\"-1\"/><placeholder placeholderIdentifier=\"IBFirstResponder\" id=\"-2\"/>";
    for (doc, want) in [
        (xib(ph, "AppleTV.CocoaTouch"), Some("T.xib: targetRuntime \"AppleTV.CocoaTouch\" is not iOS or tvOS")),
        (xib(&format!("{ph}<button id=\"b\" frobnicate=\"YES\"/>"), "iOS.CocoaTouch"), Some("T.xib: <button> frobnicate=\"YES\" isn't something x86Sim's ibtool compiles yet")),
        (xib(&format!("{ph}<mapView id=\"b\"/>"), "iOS.CocoaTouch"), Some("T.xib: <mapView> isn't an object x86Sim's ibtool compiles yet")),
        ("<document targetRuntime=\"iOS.CocoaTouch\"/>".into(), Some("T.xib: no <objects>")),
        ("<document".into(), Some("unclosed token: line 1, column 0")),
        // the general compiler's: placeholders only, a bare button
        (xib(ph, "iOS.CocoaTouch"), None),
        (xib(&format!("{ph}<button id=\"b\"/>"), "iOS.CocoaTouch"), None),
    ] {
        let p = tmp.join("t.xib");
        std::fs::write(&p, &doc).unwrap();
        let path = p.to_str().unwrap();
        match (compile_xib(&Ctx::default(), path), want) {
            (Err(Fail::Refuse(m)), Some(want)) => assert_eq!(m.replace(path, "T.xib"), want),
            (Ok(_), None) => {}
            (r, want) => panic!("{want:?}: {r:?}"),
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// An archive as a multiset of object signatures: each object's class and values, references as the class they point
/// at (an array's items as the multiset of theirs), floats to 1e-3, so object order, key order and identity aside
fn signatures(raw: &[u8]) -> BTreeMap<String, i64> {
    let a = Archive::parse(raw).unwrap();
    let mut out = BTreeMap::new();
    let class = |o: usize| a.class_of(o);
    let leaf = |o: usize| -> Option<String> {
        let vals = &a.values[a.objects[o].values.clone()];
        match (class(o).as_str(), vals) {
            ("NSString" | "NSMutableString" | "NSLocalizableString", [v, ..]) => Some(format!("{:?}", v.val)),
            ("NSNumber", [v]) => Some(format!("{:?}", v.val)),
            _ => None,
        }
    };
    let val = |v: &Val| match v {
        Val::F32(f) => format!("f{:.3}", f),
        Val::F64(f) => format!("f{:.3}", f),
        Val::Ref(r) => leaf(*r).unwrap_or_else(|| format!("->{}", class(*r))),
        // embedded nibs (prototype cells) compare by their own signatures
        Val::Data(d) if d.starts_with(b"NIBArchive") => format!("{:?}", signatures(d)),
        v => format!("{v:?}"),
    };
    for o in 0..a.objects.len() {
        let vals = &a.values[a.objects[o].values.clone()];
        let mut items: Vec<String> = vals.iter().filter(|v| a.keys[v.key] == "UINibEncoderEmptyKey").map(|v| val(&v.val)).collect();
        items.sort();
        let mut kv: Vec<String> = vals.iter().filter(|v| a.keys[v.key] != "UINibEncoderEmptyKey").map(|v| format!("{}={}", a.keys[v.key], val(&v.val))).collect();
        kv.sort();
        *out.entry(format!("{} {:?} {:?}", class(o), kv, items)).or_insert(0) += 1;
    }
    out
}

/// The general compiler on probe documents (tests/dev/fixtures/ibtool/gen/src; golden: Apple's ibtool 27.2 with
/// Swift Build's arguments, --module Probe): Apple's objects and values, order and identity aside. What is known not
/// to match is listed in `known`: ColorSync's float32 rounding of converted colors (to 1e-3 it matches), trait storage
/// lists' duplicates and set order.
#[test]
fn gen_probes() {
    let base = fixtures("ibtool").join("gen");
    let (src, golden) = (base.join("src"), base.join("golden"));
    let tmp = std::env::temp_dir().join(format!("x86sim-ibtool-gen-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("Base.lproj")).unwrap();
    let c = Ctx { module: Some("Probe".into()), min_deploy: Some((16, 0)), ..Default::default() };
    let mut pairs: Vec<(String, Vec<u8>, Vec<u8>)> = vec![];
    for x in ["Controls", "Cell", "Lists"] {
        let ours = compile_xib(&c, src.join(format!("{x}.xib")).to_str().unwrap()).unwrap_or_else(|e| panic!("{x}: {e:?}"));
        pairs.push((x.into(), ours, std::fs::read(golden.join(format!("{x}.nib"))).unwrap()));
    }
    let sbc = compile_storyboard(&c, src.join("Base.lproj/Scenes.storyboard").to_str().unwrap(), tmp.join("Base.lproj").to_str().unwrap()).unwrap();
    let want = tree(&golden.join("Base.lproj/Scenes.storyboardc"));
    let got = tree(Path::new(&sbc));
    assert_eq!(got.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>());
    for (k, v) in &want {
        if k.ends_with(".nib") {
            pairs.push((k.clone(), got[k].clone(), v.clone()));
        }
    }
    // Pocket Casts' shapes: a tab bar controller, a plain table with prototype cells, a storyboard's float32 color
    let tabs = compile_storyboard(&c, src.join("Tabs.storyboard").to_str().unwrap(), tmp.to_str().unwrap()).unwrap();
    let want = tree(&golden.join("Tabs.storyboardc"));
    let got = tree(Path::new(&tabs));
    assert_eq!(got.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>());
    for (k, v) in &want {
        if k.ends_with(".nib") {
            pairs.push((format!("Tabs/{k}"), got[k].clone(), v.clone()));
        }
    }
    let known = ["NSSet ", "NSOrderedSet ", "UITraitCollection ", "_NSLayoutConstraintConstant ", "UIColor "];
    for (name, ours, apple) in pairs {
        let (o, a) = (signatures(&ours), signatures(&apple));

        let diff: Vec<String> = a.keys().chain(o.keys()).filter(|k| a.get(*k) != o.get(*k)).filter(|k| !known.iter().any(|p| k.starts_with(p)) && !k.contains("TraitStorage")).cloned().collect();
        assert!(diff.is_empty(), "{name}: {} differences, e.g.\n{}", diff.len(), diff.iter().take(6).cloned().collect::<Vec<_>>().join("\n"));
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// The general compiler, byte for byte (tests/dev/fixtures/ibtool/gen/src; golden: Apple's ibtool 27.2, --module Probe,
/// iOS 16.0): Pickers.xib, date pickers (compact, inline and automatic styles, the time mode, a minute interval,
/// alignments), a momentary segmented control and a symbol configuration of a weight alone; Wheels.xib, picker views
/// (in a table cell with a priority constraint and data source / delegate outlets, and a top-level one)
#[test]
fn gen_pickers() {
    let base = fixtures("ibtool").join("gen");
    let c = Ctx { module: Some("Probe".into()), min_deploy: Some((16, 0)), ..Default::default() };
    for name in ["Pickers", "Wheels"] {
        let ours = compile_xib(&c, base.join(format!("src/{name}.xib")).to_str().unwrap()).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(ours == std::fs::read(base.join(format!("golden/{name}.nib"))).unwrap(), "{name} differs from Apple's");
    }
}

/// The general compiler, byte for byte, on two probe storyboards in the shapes of an older app's (tests/dev/fixtures/
/// ibtool/gen/src/{Legacy,TV}.storyboard; golden: Apple's ibtool 27.2, --module Probe): an iPad document without safe
/// areas (push and custom segues, a bare navigation controller, an old-form collection cell, fixed-frame controls,
/// segmented controls, a slider) and a tvOS one (an untranslucent bar, tvOS activity indicators); and Cells.storyboard:
/// a navigation root and a rootless navigation controller with identifiers of their own, legacy layout guides without
/// safe areas, runtime attributes NO and 0.0, prototype cells in a table inside a view (each selection style, outlets,
/// actions out of event order, a placeholder constraint, a size-class constant, baseline and priority constraints);
/// Gestures.storyboard: long press and tap gesture recognizers of a scene, attached to its views and handled by its
/// controller, with a safe area; Strip.storyboard: a horizontal collection view (always bouncing, flow layout with
/// header and footer sizes) with an old-form cell and section header and footer views; Unwind.storyboard: unwind
/// segues to a scene's exit, from a button and from the controller (one with a segue class of its own); Bars.storyboard:
/// a navigation item with left and right bar button item lists (an action, an outlet); Shapes.storyboard: a blur view
/// holding vibrancy views, SF Symbol image references with and without a scale, a flow layout whose items size
/// themselves, scrolling and page-curl page view controllers, a navigation controller's hidden toolbar; Static.storyboard:
/// a static inset grouped table (titled sections, a switch and a text view the controller holds, styled cells, a cell
/// whose segue shows a scene) and a prototype cell whose segue shows another storyboard's scene; Bits.storyboard: a
/// black large-title bar keeping its superview's margins, a grouped static table dismissing the keyboard interactively
/// with a list content configuration cell, a popover content size, a tap that delays touches in a contained
/// controller's scene; Paging.storyboard (golden: ibtool 27.3): page controls (a fixed-frame default one, one with
/// every value and an action), a wheels date picker, a scene's custom objects (with a module, with runtime attributes
/// and an outlet of their own, without a class) held by its controller and, in another scene, the data source of a
/// table view controller's table; Objects.storyboard (ibtool 27.3): custom objects and a gesture recognizer of a scene,
/// their ids out of document order; Steppers.storyboard (ibtool 27.3): Interface Builder's default stepper and one with
/// every value and flag set; Fields.storyboard (ibtool 27.3): text fields of each border style, WebDriverAgent's
/// rounded-rect shapes (one clearing on edit, one with size constraints), the others no constraint names. The
/// Info.plists too.
#[test]
fn gen_storyboards_byte_identical() {
    let base = fixtures("ibtool").join("gen");
    let tmp = std::env::temp_dir().join(format!("x86sim-ibtool-gen-sb-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let c = Ctx { module: Some("Probe".into()), min_deploy: Some((16, 0)), ..Default::default() };
    for name in ["Legacy", "TV", "Cells", "Gestures", "Strip", "Unwind", "Bars", "Shapes", "Static", "Bits", "Paging", "Objects", "Steppers", "Fields"] {
        let sbc = compile_storyboard(&c, base.join(format!("src/{name}.storyboard")).to_str().unwrap(), tmp.to_str().unwrap()).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let (got, want) = (tree(Path::new(&sbc)), tree(&base.join(format!("golden/{name}.storyboardc"))));
        assert_eq!(got.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>(), "{name}");
        for (k, v) in &want {
            assert!(got[k] == *v, "{name}/{k} differs from Apple's");
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Storyboard references, byte for byte with the Info.plists (tests/dev/fixtures/ibtool/gen/src/Refs{,Other}.storyboard;
/// golden: Apple's ibtool 27.2, --module Probe, iOS 16.0): a navigation controller rooted in another storyboard's scene
/// (with a navigation item), its entry presented by a custom segue, a scene of it embedded, a scene of the same
/// storyboard shown by its identifier, a second navigation controller with an identifier rooted in a reference, and a
/// reference back. Each reference that is no container's child gets a stub nib; the Info.plist maps every reference to
/// what it names.
#[test]
fn gen_storyboard_references() {
    let base = fixtures("ibtool").join("gen");
    let tmp = std::env::temp_dir().join(format!("x86sim-ibtool-refs-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let c = Ctx { module: Some("Probe".into()), min_deploy: Some((16, 0)), ..Default::default() };
    for name in ["Refs", "RefsOther"] {
        let sbc = compile_storyboard(&c, base.join(format!("src/{name}.storyboard")).to_str().unwrap(), tmp.to_str().unwrap()).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let (got, want) = (tree(Path::new(&sbc)), tree(&base.join(format!("golden/{name}.storyboardc"))));
        assert_eq!(got.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>(), "{name}");
        let differ: Vec<&String> = want.iter().filter(|(k, v)| got[*k] != **v).map(|(k, _)| k).collect();
        assert!(differ.is_empty(), "{name}: {differ:?} differ from Apple's");
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// --companion-strings-file: Xcode 27.2's ibtool writes StringsFiles.plist into the .storyboardc (this content, for
/// two regions), and its --link copies each strings file into <out>/<region>.lproj under its own name
#[test]
fn companion_strings_files() {
    let apple = "62706c6973743030d201020304577a682d48616e735266725f10332f55736572732f626f6262792f736372617463682f63732f7a682d48616e732e6c70726f6a2f4f746865722e737472696e67735f10322f55736572732f626f6262792f736372617463682f63732f7a682d48616e732e6c70726f6a2f4d61696e2e737472696e6773080d15184e0000000000000101000000000000000500000000000000000000000000000083";
    let apple: Vec<u8> = (0..apple.len()).step_by(2).map(|i| u8::from_str_radix(&apple[i..i + 2], 16).unwrap()).collect();
    let d = std::env::temp_dir().join(format!("x86sim-ibcs-{}", std::process::id()));
    let sbc = d.join("out/Main.storyboardc");
    std::fs::create_dir_all(&sbc).unwrap();
    std::fs::write(sbc.join("Info.plist"), b"x").unwrap();
    let argv: Vec<String> = ["--companion-strings-file", "zh-Hans:/Users/bobby/scratch/cs/zh-Hans.lproj/Other.strings", "--companion-strings-file", "fr:/Users/bobby/scratch/cs/zh-Hans.lproj/Main.strings", "Main.storyboard"].map(String::from).to_vec();
    super::companion_strings(&argv, "Base.lproj/Main.storyboard", d.join("out").to_str().unwrap()).unwrap();
    let ours = plist::Value::from_file(sbc.join("StringsFiles.plist")).unwrap();
    assert_eq!(ours, plist::Value::from_reader(std::io::Cursor::new(apple)).unwrap());
    // the link, with strings files that exist here
    let strings = d.join("zh-Hans.lproj/Other.strings");
    std::fs::create_dir_all(strings.parent().unwrap()).unwrap();
    std::fs::write(&strings, "\"a\" = \"b\";\n").unwrap();
    let argv: Vec<String> = ["--companion-strings-file".into(), format!("zh-Hans:{}", strings.display()), "Main.storyboard".into()].to_vec();
    super::companion_strings(&argv, "Main.storyboard", d.join("out").to_str().unwrap()).unwrap();
    super::link_storyboards(d.join("link").to_str().unwrap(), &[sbc.display().to_string()]).unwrap();
    assert_eq!(std::fs::read(d.join("link/zh-Hans.lproj/Other.strings")).unwrap(), b"\"a\" = \"b\";\n");
    assert!(d.join("link/Main.storyboardc/Info.plist").is_file());
    assert!(!d.join("link/Main.storyboardc/StringsFiles.plist").exists());
    std::fs::remove_dir_all(&d).unwrap();
}
