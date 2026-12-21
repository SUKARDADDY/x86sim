//! Apple's ibtool 27.2 on WatchKit storyboards (tests/dev/fixtures/ibtool/wk, made by its compile-golden.sh on a
//! Mac with --module M_Ext --target-device watch --minimum-deployment-target 9.0): the compile's plists and the
//! link's must be byte-identical. Two orders differ between Apple's own runs, so each golden says which it got: the
//! size classes (`sizes`, the ibtoold session's; none = order::SIZES) and the controllers (its "controllers" keys)
use super::*;
use crate::dev::testutil::fixtures;

fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap())).collect();
    v.sort();
    v
}

/// An insertion order of a golden's `table` keys that comes out of `rounds` mutable hash tables in Apple's order
fn insertion(plist_path: &Path, table: &str, rounds: usize) -> Vec<String> {
    let Ok(data) = std::fs::read(plist_path) else { return vec![] };
    let Some(V::Dict(t, _)) = plist::read(&data, 0).unwrap().get(table).cloned() else { return vec![] };
    let apple: Vec<String> = t.iter().map(|(k, _)| if let V::Str(s, _) = k { s.clone() } else { String::new() }).collect();
    let through = |keys: &[String]| -> Vec<String> {
        let mut k = keys.to_vec();
        for _ in 0..rounds {
            k = plist::hash_order(&k.iter().map(|s| s.as_str()).collect::<Vec<_>>(), false, &[]).into_iter().map(|i| k[i].clone()).collect();
        }
        k
    };
    // Heap's algorithm over the keys
    let (mut p, mut c) = (apple.clone(), vec![0; apple.len()]);
    if through(&p) == apple {
        return p;
    }
    let mut i = 0;
    while i < p.len() {
        if c[i] < i {
            p.swap(if i % 2 == 0 { 0 } else { c[i] }, i);
            if through(&p) == apple {
                return p;
            }
            c[i] += 1;
            i = 0;
        } else {
            c[i] = 0;
            i += 1;
        }
    }
    panic!("{}: no insertion order gives Apple's {table}", plist_path.display())
}

#[test]
fn golden_watchkit_storyboards() {
    let ctx = Ctx { module: Some("M_Ext".into()), ..Default::default() };
    let tmp = std::env::temp_dir().join(format!("wk-golden-{}", std::process::id()));
    let mut bad = vec![];
    let mut n = 0;
    let mut docs: Vec<_> = std::fs::read_dir(fixtures("ibtool/wk")).unwrap().flatten().filter(|e| e.path().is_dir()).map(|e| e.path()).collect();
    docs.sort();
    for d in docs {
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        let out = tmp.join(&name).join("Base.lproj");
        let src = d.join("Interface.storyboard");
        let doc = crate::dev::xmltree::parse(&std::fs::read(&src).unwrap()).unwrap();
        let sizes = match std::fs::read_to_string(d.join("sizes")) {
            Ok(t) => t.split_whitespace().map(|q| DEVICES.iter().position(|(_, x)| *x == q).unwrap()).collect::<Vec<_>>().try_into().unwrap(),
            Err(_) => order::SIZES,
        };
        let mut hint = insertion(&d.join("out/Interface.plist"), "controllers", 1);
        hint.extend(insertion(&d.join("out/Interface-notification.plist"), "categories", 2));
        let sbc = match compile_sized(&ctx, &doc, src.to_str().unwrap(), out.to_str().unwrap(), sizes, &hint) {
            Ok(s) => s,
            Err(e) => {
                bad.push(format!("{name}: {e:?}"));
                continue;
            }
        };
        if files(Path::new(&sbc)) != files(&d.join("out")) {
            bad.push(format!("{name} (compile)"));
        }
        let linked = tmp.join(&name).join("link");
        link(&linked, &[Path::new(&sbc)]).unwrap();
        if files(&linked.join("Base.lproj")) != files(&d.join("link")) {
            bad.push(format!("{name} (link)"));
        }
        // the link of Apple's own compile
        let alink = tmp.join(&name).join("alink");
        link(&alink, &[&d.join("out")]).unwrap();
        if files(&alink.join("Base.lproj")) != files(&d.join("link")) {
            bad.push(format!("{name} (link of Apple's compile)"));
        }
        n += 1;
    }
    assert_eq!(n, 16);
    if bad.is_empty() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    assert!(bad.is_empty(), "differ from Apple's (ours in {}): {bad:?}", tmp.display());
}

#[test]
fn tagged_strings() {
    for (s, t) in [("label", true), ("textLabel", true), ("footnote", true), ("spacing-430h", false), ("detailTextLabel", false), ("–", false), ("height-394h", false), ("text-430h", true)] {
        assert_eq!(plist::tagged(s), t, "{s}");
    }
}

