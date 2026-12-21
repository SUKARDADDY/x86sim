//! Storyboards: a nib per top-level controller (containers hold their children), a nib per controller view, and the
//! .storyboardc's Info.plist
use super::{gen_refuse, view, Conn, Val, G, R};
use crate::dev::ib::{keyorder, Ctx, Fail};
use crate::dev::xmltree::El;
use std::collections::HashMap;

/// Interface Builder's simulated devices: the size a scene's root view takes
const DEVICES: [(&str, (f64, f64)); 22] = [
    ("retina3_5", (320.0, 480.0)),
    ("retina4", (320.0, 568.0)),
    ("retina4_0", (320.0, 568.0)),
    ("retina4_7", (375.0, 667.0)),
    ("retina5_5", (414.0, 736.0)),
    ("retina5_9", (375.0, 812.0)),
    ("retina6_0", (390.0, 844.0)),
    ("retina6_1", (414.0, 896.0)),
    ("retina6_3", (393.0, 852.0)),
    ("retina6_5", (414.0, 896.0)),
    ("retina6_7", (428.0, 926.0)),
    ("retina6_12", (393.0, 852.0)),
    ("retina6_72", (430.0, 932.0)),
    ("retina5_4", (375.0, 812.0)),
    ("ipad9_7", (768.0, 1024.0)),
    ("ipad10_2", (810.0, 1080.0)),
    ("ipad10_5", (834.0, 1112.0)),
    ("ipad10_9rounded", (820.0, 1180.0)),
    ("ipad11_0rounded", (834.0, 1210.0)),
    ("ipad12_9", (1024.0, 1366.0)),
    ("ipad12_9rounded", (1024.0, 1366.0)),
    ("appleTV", (1920.0, 1080.0)),
];

/// Controller elements and the UIKit class each archives as (a storyboard reference: a stand-in for a controller of
/// another storyboard, or of this one by its identifier, named as a plain view controller would be)
const CONTROLLERS: [(&str, &str); 9] = [
    ("viewController", "UIViewController"),
    ("tableViewController", "UITableViewController"),
    ("collectionViewController", "UICollectionViewController"),
    ("navigationController", "UINavigationController"),
    ("tabBarController", "UITabBarController"),
    ("splitViewController", "UISplitViewController"),
    ("pageViewController", "UIPageViewController"),
    ("avPlayerViewController", "AVPlayerViewController"),
    ("viewControllerPlaceholder", "UIViewController"),
];

fn base_class(tag: &str) -> Option<&'static str> {
    CONTROLLERS.iter().find(|(t, _)| *t == tag).map(|(_, c)| *c)
}

/// What the whole storyboard knows: controllers by id, containment, nib names
struct Board<'a> {
    doc: &'a El,
    /// controller id -> element
    vcs: HashMap<&'a str, &'a El>,
    /// child controller id -> container id (relationship segues)
    parent: HashMap<&'a str, &'a str>,
    /// the device's size for root views
    size: Option<(f64, f64)>,
    /// a scene's other top-level objects (extra views), by its controller's id: they live in the controller's nib
    extras: HashMap<&'a str, Vec<&'a El>>,
}

impl<'a> Board<'a> {
    /// The identifier a top-level controller's nib is named by
    fn ident(&self, vc: &El) -> String {
        match vc.get("storyboardIdentifier").filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => format!("{}-{}", base_class(&vc.tag).unwrap_or("UIViewController"), vc.get("id").unwrap_or("")),
        }
    }

    /// Whether a controller has a nib of its own: top-level ones, and contained ones with a storyboard identifier
    fn own_nib(&self, vc: &El) -> bool {
        let id = vc.get("id").unwrap_or("");
        self.top(id) == id || vc.get("storyboardIdentifier").is_some_and(|s| !s.is_empty())
    }

    /// The top-level controller that holds `id` (itself when it is no child)
    fn top(&self, mut id: &'a str) -> &'a str {
        while let Some(p) = self.parent.get(id) {
            id = p;
        }
        id
    }
}

/// The document's simulated device's screen size
pub fn device_size(doc: &El) -> Option<(f64, f64)> {
    let d = doc.find("device")?;
    let (w, h) = DEVICES.iter().find(|(n, _)| Some(*n) == d.get("id")).map(|(_, s)| *s)?;
    Some(if d.get("orientation") == Some("landscape") { (h, w) } else { (w, h) })
}

/// The view nib's name for a controller with a view
fn view_nib_name(vc: &El) -> Option<String> {
    let v = vc.kids.iter().find(|k| k.get("key") == Some("view"))?;
    Some(format!("{}-view-{}", vc.get("id")?, v.get("id")?))
}

pub fn compile(ctx: &Ctx, doc: &El, path: &str, dir: &str) -> R<String> {
    if !matches!(doc.get("targetRuntime"), Some("iOS.CocoaTouch" | "iOS.CocoaTouch.iPad" | "AppleTV")) {
        gen_refuse!("{path}: targetRuntime {:?} is not iOS or tvOS", doc.get("targetRuntime").unwrap_or(""));
    }
    let scenes = doc.findall("scenes/scene");
    // without a device, Interface Builder's old any-size canvas: 600 x 600
    let size = if doc.find("device").is_none() { Some((600.0, 600.0)) } else { device_size(doc) };
    let mut board = Board { doc, vcs: HashMap::new(), parent: HashMap::new(), size, extras: HashMap::new() };
    for sc in &scenes {
        let objs: Vec<&El> = sc.find("objects").map(|o| o.kids.iter().collect()).unwrap_or_default();
        if let Some(vc) = objs.iter().find(|o| base_class(&o.tag).is_some()) {
            let ex: Vec<&El> = objs.iter().filter(|o| !matches!(o.tag.as_str(), "placeholder" | "exit") && base_class(&o.tag).is_none()).copied().collect();
            board.extras.insert(vc.get("id").unwrap_or(""), ex);
        }
        for o in objs {
            if base_class(&o.tag).is_some() {
                if let Some(id) = o.get("id") {
                    board.vcs.insert(id, o);
                }
                for s in o.findall("connections/segue") {
                    if s.get("kind") == Some("relationship") {
                        if let (Some(d), Some(id)) = (s.get("destination"), o.get("id")) {
                            board.parent.insert(d, id);
                        }
                    }
                }
            }
        }
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let name = name.strip_suffix(".storyboard").unwrap_or(name);
    let sbc = std::path::Path::new(dir).join(format!("{name}.storyboardc"));
    let mut nibs: Vec<(String, Vec<u8>)> = vec![];
    let mut checked: Vec<G> = vec![];
    for sc in &scenes {
        let Some(objs) = sc.find("objects") else { continue };
        let Some(vc) = objs.kids.iter().find(|o| base_class(&o.tag).is_some()) else {
            gen_refuse!("{path}: a scene without a view controller isn't something x86Sim's ibtool compiles yet")
        };
        // a top-level controller's nib; a container's child with an identifier of its own gets one too (as well as its
        // place in the container's nib), so it can be instantiated by that identifier
        if board.own_nib(vc) {
            let (bytes, g) = controller_nib(ctx, &board, vc, path)?;
            checked.push(g);
            nibs.push((board.ident(vc), bytes));
        }
        // every controller with a view gets a view nib; a navigation or tab controller's bar is in its own nib
        if let Some(vn) = view_nib_name(vc) {
            let (bytes, g) = view_nib(ctx, &board, vc, objs, path)?;
            checked.push(g);
            nibs.push((vn, bytes));
        }
    }
    // everything in the document must have been compiled by one nib or another
    let mut all = super::G::new(ctx, path, doc);
    for g in &checked {
        all.absorb(g);
    }
    all.take(doc);
    all.skip(doc, &super::DOC_ATTRS);
    for e in [doc.find("scenes")].into_iter().flatten() {
        all.take(e);
    }
    for sc in &scenes {
        all.take(sc);
        all.skip(sc, &["sceneID"]);
        if let Some(o) = sc.find("objects") {
            all.take(o);
            // first responders and exits: nothing to archive outside a view nib (an unwind segue's template names no
            // destination)
            for ph in o.kids.iter().filter(|k| k.tag == "placeholder") {
                all.take(ph);
                all.skip(ph, &["placeholderIdentifier", "customClass"]);
            }
            for ex in o.kids.iter().filter(|k| k.tag == "exit") {
                all.take(ex);
                all.skip(ex, &["id", "userLabel", "sceneMemberID"]);
            }
        }
    }
    all.check(doc, &|e| matches!(e.tag.as_str(), "device" | "dependencies" | "resources" | "accessibilityOverrides" | "inferredMetricsTieBreakers"))?;
    // write (over anything the byte-identical compiler left before it refused)
    let _ = std::fs::remove_dir_all(&sbc);
    std::fs::create_dir_all(&sbc).map_err(|e| Fail::Crash(super::super::oserror(&e, &sbc.to_string_lossy())))?;
    for (n, b) in &nibs {
        let p = sbc.join(format!("{n}.nib"));
        std::fs::write(&p, b).map_err(|e| Fail::Crash(super::super::oserror(&e, &p.to_string_lossy())))?;
    }
    let entry = doc.get("initialViewController").filter(|e| !e.is_empty()).and_then(|e| board.vcs.get(e)).map(|vc| board.ident(vc));
    let alias = doc.get("initialViewController").and_then(|e| board.vcs.get(e)).is_some_and(|vc| vc.has("storyboardIdentifier"));
    let walk = walk_order(&board, &scenes);
    let order = keyorder::dict_order(&walk.iter().filter(|vc| board.own_nib(vc)).map(|vc| board.ident(vc)).collect::<Vec<_>>());
    let refs: Vec<&El> = walk.iter().copied().filter(|vc| vc.tag == "viewControllerPlaceholder").collect();
    let info = if !refs.is_empty() {
        info_plist_refs(&board, &order, &refs, doc.get("initialViewController").and_then(|e| board.vcs.get(e)).copied())
    } else {
        crate::dev::ib::storyboard::info_plist(&order, entry.clone().map(Some), alias).or_else(|_| Ok::<_, Fail>(info_plist_any(&order, entry.as_deref())))?
    };
    let p = sbc.join("Info.plist");
    std::fs::write(&p, info).map_err(|e| Fail::Crash(super::super::oserror(&e, &p.to_string_lossy())))?;
    Ok(sbc.to_string_lossy().into_owned())
}

/// The order Apple's ibtool adds the identifiers to the Info.plist's maps in (their key order follows from it, see
/// keyorder::dict_order): the controllers in document order, each followed by those its segues lead to (depth first)
fn walk_order<'a>(board: &Board<'a>, scenes: &[&'a El]) -> Vec<&'a El> {
    fn visit<'a>(board: &Board<'a>, id: &'a str, seen: &mut Vec<&'a str>, out: &mut Vec<&'a El>) {
        let Some(vc) = board.vcs.get(id).filter(|_| !seen.contains(&id)) else { return };
        seen.push(id);
        out.push(vc);
        for s in vc.iter().into_iter().filter(|e| e.tag == "segue") {
            if let Some(d) = s.get("destination") {
                visit(board, d, seen, out);
            }
        }
    }
    let (mut seen, mut out) = (vec![], vec![]);
    for sc in scenes {
        for o in sc.find("objects").map(|o| o.kids.as_slice()).unwrap_or_default() {
            if let Some(id) = o.get("id").filter(|_| base_class(&o.tag).is_some()) {
                visit(board, id, &mut seen, &mut out);
            }
        }
    }
    out
}

/// The Info.plist of a storyboard with references: Apple's ibtool adds UIViewControllerIdentifiersToExternal-
/// StoryboardReferences (each reference's identifier -> the storyboard it names, when another, and the controller
/// identifier it names, when any). Its binary plist shares a string object only where ibtool holds one object: the
/// document's attribute values (a storyboard identifier as a map key and as a reference's target, a storyboard name
/// any number of references give) and the constant keys; identifiers it makes and the map's values are new strings.
fn info_plist_refs(board: &Board, order: &[String], refs: &[&El], entry: Option<&El>) -> Vec<u8> {
    use Pv::*;
    let attr = |s: &str| S(s.into(), true);
    let made = |s: &str| S(s.into(), false);
    let nib_key = |k: &str| {
        let named = board.vcs.values().any(|vc| board.own_nib(vc) && vc.get("storyboardIdentifier") == Some(k));
        if named { attr(k) } else { made(k) }
    };
    let nibs = D(order.iter().map(|k| (nib_key(k), made(k))).collect());
    let keys: Vec<String> = refs.iter().map(|r| board.ident(r)).collect();
    let mut ext = vec![];
    for k in keyorder::dict_order(&keys) {
        let r = refs[keys.iter().position(|x| *x == k).unwrap()];
        let mut d = vec![];
        if let Some(n) = r.get("storyboardName") {
            d.push((attr("UIReferencedStoryboardName"), attr(n)));
        }
        if let Some(i) = r.get("referencedIdentifier") {
            d.push((attr("UIReferencedControllerIdentifier"), attr(i)));
        }
        ext.push((made(&k), D(d)));
    }
    let mut top: Vec<(&str, Pv)> = vec![("UIViewControllerIdentifiersToExternalStoryboardReferences", D(ext)), ("UIViewControllerIdentifiersToNibNames", nibs)];
    if let Some(e) = entry {
        let k = board.ident(e);
        top.push(("UIStoryboardDesignatedEntryPointIdentifier", nib_key(&k)));
    }
    top.push(("UIStoryboardVersion", I(1)));
    let names: Vec<String> = top.iter().map(|(k, _)| k.to_string()).collect();
    let mut sorted = vec![];
    for k in keyorder::dict_order(&names) {
        let i = top.iter().position(|(n, _)| *n == k).unwrap();
        let (n, v) = top.remove(i);
        sorted.push((attr(n), v));
    }
    bplist(&D(sorted))
}

/// A binary plist value: a string (shared with equal strings when `true`), an integer, a dictionary
enum Pv {
    S(String, bool),
    I(i64),
    D(Vec<(Pv, Pv)>),
}

/// CoreFoundation's binary plist: objects depth first (a dictionary, its keys, then its values), each shared object
/// once
fn bplist(v: &Pv) -> Vec<u8> {
    use crate::dev::bplist::{self as bp, be, width};
    struct W {
        objs: Vec<Vec<u8>>,
        shared: HashMap<String, usize>,
        /// (dictionary object, key refs, value refs) to encode once the references' size is known
        dicts: Vec<(usize, Vec<usize>, Vec<usize>)>,
    }
    impl W {
        fn add(&mut self, v: &Pv) -> usize {
            match v {
                Pv::S(s, share) => {
                    if *share {
                        if let Some(&i) = self.shared.get(s) {
                            return i;
                        }
                        self.shared.insert(s.clone(), self.objs.len());
                    }
                    let mut o = vec![];
                    bp::string(&mut o, s);
                    self.objs.push(o);
                }
                Pv::I(n) => {
                    let mut o = vec![];
                    bp::int(&mut o, *n);
                    self.objs.push(o);
                }
                Pv::D(kv) => {
                    let me = self.objs.len();
                    self.objs.push(vec![]);
                    let ks: Vec<usize> = kv.iter().map(|(k, _)| self.add(k)).collect();
                    let vs: Vec<usize> = kv.iter().map(|(_, v)| self.add(v)).collect();
                    self.dicts.push((me, ks, vs));
                    return me;
                }
            }
            self.objs.len() - 1
        }
    }
    let mut w = W { objs: vec![], shared: HashMap::new(), dicts: vec![] };
    w.add(v);
    let rs = width(w.objs.len() as u64);
    for (me, ks, vs) in std::mem::take(&mut w.dicts) {
        let mut o = vec![];
        bp::marker(&mut o, 0xD0, ks.len());
        ks.iter().chain(&vs).for_each(|r| o.extend(be(*r as u64, rs)));
        w.objs[me] = o;
    }
    let mut out = b"bplist00".to_vec();
    let mut offsets = vec![];
    for o in &w.objs {
        offsets.push(out.len() as u64);
        out.extend(o);
    }
    bp::finish(&mut out, &offsets, rs);
    out
}

/// An Info.plist too large for the byte-identical writer (more than 15 controllers)
fn info_plist_any(order: &[String], entry: Option<&str>) -> Vec<u8> {
    use crate::dev::pyplist::V;
    let mut top = vec![("UIViewControllerIdentifiersToNibNames".to_string(), V::Dict(order.iter().map(|k| (k.clone(), V::Str(k.clone()))).collect()))];
    if let Some(e) = entry {
        top.push(("UIStoryboardDesignatedEntryPointIdentifier".into(), V::Str(e.into())));
    }
    top.push(("UIStoryboardVersion".into(), V::Int(1)));
    crate::dev::pyplist::binary(&V::Dict(top))
}

// ---------------------------------------------------------------- controller nibs

/// A top-level controller's nib: [files owner, first responder, storyboard placeholder, the controller]
fn controller_nib<'a>(ctx: &Ctx, board: &Board<'a>, vc: &'a El, path: &str) -> R<(Vec<u8>, G<'a>)> {
    let mut g = G::new(ctx, path, board.doc);
    let root = g.obj("NSObject");
    debug_assert_eq!(root, 0);
    let fo = g.proxy("IBFilesOwner");
    let fr = g.proxy("IBFirstResponder");
    let sb = g.proxy("UIStoryboardPlaceholder");
    let c = controller(&mut g, board, vc, None, true, sb)?;
    let mut top: Vec<usize> = std::mem::take(&mut g.child_sb);
    top.extend([fo, fr, sb]);
    top.extend(std::mem::take(&mut g.extra_top));
    top.push(c);
    top.extend(std::mem::take(&mut g.extra_late));
    g.resolve_items()?;
    let (mut conns, mut templates, mut actions) = (vec![], vec![], vec![]);
    for cn in std::mem::take(&mut g.conns) {
        let c = g.connection(&cn)?;
        // segue templates' and then the actions' (bar items', gesture recognizers') connections after the scene's
        match cn {
            Conn::Template(_) => templates.push(c),
            Conn::Action { .. } => actions.push(c),
            _ => conns.push(c),
        }
    }
    let so = g.outlet("sceneViewController", fo, c);
    conns.push(so);
    conns.extend(templates);
    // (the actions by label, as a view nib's are)
    let label = |g: &G, c: usize| g.b.objs[c].values.iter().find(|(k, _)| k == "UILabel").and_then(|(_, v)| if let Val::Ref(r) = v { g.b.objs[*r].values.first().map(|(_, v)| format!("{v:?}")) } else { None }).unwrap_or_default();
    actions.sort_by_cached_key(|&c| label(&g, c));
    conns.extend(actions);
    let objects = g.object_list(&top);
    let access = view::accessibility(&mut g)?;
    let kv = view::runtime_attributes(&mut g)?;
    g.root(&top, objects, conns, access, vec![], kv)?;
    Ok((g.finish_keep()?, g))
}

/// A controller object (top-level: always a class swapper) with its navigation item, bar items, segue templates and
/// contained children
fn controller<'a>(g: &mut G<'a>, board: &Board<'a>, vc: &'a El, parent: Option<usize>, top: bool, sb: usize) -> R<usize> {
    if vc.tag == "viewControllerPlaceholder" {
        return reference(g, board, vc, parent);
    }
    g.take(vc);
    let base = base_class(&vc.tag).unwrap();
    g.a(vc, "customClass");
    let cls = super::super::swift_class(&g.ctx, vc);
    // a top-level controller is a class swapper when it has a storyboard identifier or is the entry (and any
    // controller with a class of its own is)
    let entry = top && (vc.get("storyboardIdentifier").is_some_and(|s| !s.is_empty()) || g.doc.get("initialViewController") == vc.get("id"));
    let swap = entry || cls.as_deref().is_some_and(|c| c != base);
    let o = g.obj(if swap { "UIClassSwapper" } else { base });
    let id = vc.get("id").unwrap_or("");
    g.ids.insert(id.into(), o);
    if let Some(t) = g.a(vc, "title") {
        let s = g.text(t, &format!("{id}.title"));
        g.r(o, "UITitle", s);
    }
    if let Some(n) = g.keyed(vc, "navigationItem", "navigationItem") {
        let ni = nav_item(g, n)?;
        g.r(o, "UINavigationItem", ni);
    }
    if let Some(t) = vc.kids.iter().find(|k| k.tag == "tabBarItem" && k.get("key") == Some("tabBarItem")) {
        let ti = super::controller::bar_item(g, t)?;
        g.r(o, "UITabBarItem", ti);
    }
    if let Some(tb) = g.kid(vc, "toolbarItems") {
        let mut items = vec![];
        for i in g.kids(tb, "barButtonItem") {
            items.push(super::controller::bar_item(g, i)?);
        }
        if !items.is_empty() {
            let a = g.array("NSArray", &items);
            g.r(o, "UIToolbarItems", a);
        }
    }
    // the view nib: its name and the upstream objects it reaches into this nib through
    if let Some(vn) = view_nib_name(vc) {
        let up = upstream_names(board, vc);
        // filled in below, once the segue templates and the scene's other objects exist; controllers whose view
        // reaches nothing share one empty table
        let d = match g.empty_ext.filter(|_| up.is_empty()) {
            Some(d) => d,
            None => g.dict("NSDictionary", &[]),
        };
        if up.is_empty() {
            g.empty_ext = Some(d);
        }
        g.r(o, "UIExternalObjectsTableForViewLoading", d);
        g.s(o, "UINibName", &vn);
        g.pending_ext.push((d, up, vc));
    }
    // the scene's extra top-level objects: kept alive by the controller, in this nib (their connections after the
    // controller's outlets; a contained controller's after its container in the top-level objects)
    let extras = board.extras.get(id).cloned().unwrap_or_default();
    let n0 = g.conns.len();
    if !extras.is_empty() {
        let mut objs = vec![];
        for e in &extras {
            objs.push(view::object(g, e)?);
        }
        let a = g.array("NSArray", &objs);
        g.r(o, "UITopLevelObjectsToKeepAliveFromStoryboard", a);
        // ibtool 27.3 lists the custom objects first among the nib's top-level objects, last one first, then the rest
        // (gesture recognizers) in document order; the keep-alive list is in document order
        let custom = |x: &(&&El, &usize)| x.0.tag == "customObject";
        let (c, rest): (Vec<_>, Vec<_>) = extras.iter().zip(&objs).partition(custom);
        let top: Vec<usize> = c.into_iter().rev().chain(rest).map(|(_, &o)| o).collect();
        if parent.is_some() { g.extra_late.extend(top) } else { g.extra_top.extend(top) }
    }
    let extra_conns: Vec<Conn> = g.conns.drain(n0..).collect();
    if let Some(si) = g.a(vc, "storyboardIdentifier") {
        g.s(o, "UIStoryboardIdentifier", si);
        if g.yes(vc, "useStoryboardIdentifierAsRestorationIdentifier") {
            g.s(o, "UIRestorationIdentifier", si);
        }
    }
    if let Some(r) = g.a(vc, "restorationIdentifier") {
        g.s(o, "UIRestorationIdentifier", r);
    }
    if let Some(p) = parent {
        g.r(o, "UIParentViewController", p);
    }
    if g.no(vc, "automaticallyAdjustsScrollViewInsets") {
        g.i(o, "UIKeyAutomaticallyAdjustsScrollViewInsets", 0);
    }
    if g.yes(vc, "extendedLayoutIncludesOpaqueBars") {
        g.i(o, "UIKeyExtendedLayoutIncludesOpaqueBars", 1);
    }
    if let Some(e) = g.keyed(vc, "extendedEdge", "edgesForExtendedLayout") {
        let mut v = 0;
        for (k, bit) in [("top", 1), ("left", 2), ("bottom", 4), ("right", 8)] {
            if g.yes(e, k) {
                v |= bit;
            }
        }
        g.i(o, "UIKeyEdgesForExtendedLayout", v);
    }
    if let Some(v) = g.enum_attr(vc, "modalTransitionStyle", &[("coverVertical", 0), ("flipHorizontal", 1), ("crossDissolve", 2), ("partialCurl", 3)])? {
        g.i(o, "UIModalTransitionStyle", v);
    }
    if let Some(v) = g.enum_attr(vc, "modalPresentationStyle", &MODAL_STYLES)? {
        g.i(o, "UIModalPresentationStyle", v);
    }
    if g.yes(vc, "definesPresentationContext") {
        g.flag(o, "UIDefinesPresentationContext", true);
    }
    if g.yes(vc, "providesPresentationContextTransitionStyle") {
        g.flag(o, "UIProvidesPresentationContextTransitionStyle", true);
    }
    if g.no(vc, "autoresizesArchivedViewToFullSize") {
        g.flag(o, "UIAutoresizesArchivedViewToFullSize", false);
    }
    if g.no(vc, "clearsSelectionOnViewWillAppear") {
        g.flag(o, "UIClearsSelectionOnViewWillAppear", false);
    }
    // a popover's content size: the preferred content size
    if let Some(v) = g.keyed(vc, "value", "contentSizeForViewInPopover") {
        if g.a(v, "type") != Some("size") {
            gen_refuse!("{}: a contentSizeForViewInPopover that is no size", g.path);
        }
        let (w, h) = (g.num(v, "width")?.unwrap_or(0.0), g.num(v, "height")?.unwrap_or(0.0));
        g.geom(o, "UIPreferredContentSize", &[w, h]);
    }
    if let Some(sz) = g.keyed(vc, "size", "freeformSize") {
        g.skip(sz, &["width", "height"]);
    }
    if vc.tag == "pageViewController" {
        let t = g.enum_attr(vc, "transitionStyle", &[("pageCurl", 0), ("scroll", 1)])?.unwrap_or(0);
        g.i(o, "UITransitionStyle", t);
        let n = g.enum_attr(vc, "navigationOrientation", &[("horizontal", 0), ("vertical", 1)])?.unwrap_or(0);
        g.i(o, "UINavigationOrientation", n);
        let s = g.enum_attr(vc, "spineLocation", &[("none", 0), ("min", 1), ("mid", 2), ("max", 3)])?.unwrap_or(0);
        g.i(o, "UISpineLocation", s);
        g.i(o, "UIPageSpacing", 0);
    }
    if vc.tag == "avPlayerViewController" {
        g.flag(o, "AVShowsPlaybackControls", !g.no(vc, "showsPlaybackControls"));
        let grav = match g.a(vc, "videoGravity") {
            None | Some("AVLayerVideoGravityResizeAspect") => "AVLayerVideoGravityResizeAspect",
            Some(v) => v,
        };
        g.s(o, "AVVideoLayerGravity", grav);
    }
    // segues: relationships contain children, the others become templates
    let mut children = vec![];
    let mut templates = vec![];
    if let Some(cs) = vc.kids.iter().find(|k| k.tag == "connections") {
        for s in cs.kids.iter().filter(|k| k.tag == "segue") {
            g.take(s);
            if g.a(s, "kind") == Some("relationship") {
                let rel = g.a(s, "relationship").unwrap_or("");
                let Some(d) = g.a(s, "destination").and_then(|d| board.vcs.get(d)) else { gen_refuse!("{}: relationship segue to a missing controller", g.path) };
                children.push((rel, *d));
            } else {
                let t = segue_template(g, board, s)?;
                templates.push(t);
            }
        }
    }
    // segues the view's controls and cells or the bar items trigger: their templates live here too (the view nib
    // reaches them upstream)
    let own: Vec<*const El> = vc.kids.iter().filter(|k| k.tag == "connections").flat_map(|c| c.kids.iter()).map(|e| e as *const El).collect();
    for s in vc.iter().into_iter().filter(|e| e.tag == "segue" && !own.contains(&(*e as *const El))) {
        templates.push(segue_template(g, board, s)?);
    }
    // children, in relationship order
    let mut kids = vec![];
    for (rel, d) in &children {
        if !matches!(*rel, "rootViewController" | "viewControllers") {
            gen_refuse!("{}: the {rel} relationship isn't something x86Sim's ibtool compiles yet", g.path);
        }
        // each contained controller has its own storyboard placeholder
        let csb = g.proxy("UIStoryboardPlaceholder");
        g.child_sb.push(csb);
        let c = controller(g, board, d, Some(o), false, csb)?;
        kids.push(c);
    }
    match vc.tag.as_str() {
        "navigationController" => {
            // (a navigation controller without a root: no controller lists)
            if !kids.is_empty() {
                let ch = g.array("NSMutableArray", &kids);
                g.r(o, "UIChildViewControllers", ch);
                let vcs = g.array("NSMutableArray", &kids);
                g.r(o, "UIViewControllers", vcs);
            }
            if let Some(bar) = vc.kids.iter().find(|k| k.tag == "navigationBar" && k.get("key") == Some("navigationBar")) {
                let b = nav_bar(g, bar, o, &kids)?;
                g.r(o, "UINavigationBar", b);
            }
            if let Some(t) = g.keyed(vc, "toolbar", "toolbar") {
                let tb = nav_toolbar(g, t)?;
                g.r(o, "UIToolbar", tb);
            }
        }
        "tabBarController" => {
            if !kids.is_empty() {
                let ch = g.array("NSMutableArray", &kids);
                g.r(o, "UIChildViewControllers", ch);
            }
            let vcs = g.array("NSMutableArray", &kids);
            g.r(o, "UIViewControllers", vcs);
            let cvcs = g.array("NSMutableArray", &kids);
            g.r(o, "UICustomizableViewControllers", cvcs);
            if let Some(bar) = vc.kids.iter().find(|k| k.tag == "tabBar" && k.get("key") == Some("tabBar")) {
                // like a navigation bar: zero wide, 54 pt tall at the frame's y
                let y = g.frame_of(bar).map_or(0.0, |f| f[1]);
                let b = view::view(g, bar, Some((0.0, 54.0)))?;
                // that size and flexible width and top margin whatever the document says (a frame or none)
                g.b.objs[b].values.retain(|(k, _)| !matches!(k.as_str(), "UIBounds" | "UICenter" | "UIAutoresizingMask"));
                g.geom(b, "UIBounds", &[0.0, 0.0, 0.0, 54.0]);
                g.geom(b, "UICenter", &[0.0, y + 27.0]);
                g.i(b, "UIAutoresizingMask", 10);
                g.r(b, "UIDelegate", o);
                // the bar's items: the children's tab bar items
                let items: Vec<usize> = kids.iter().filter_map(|&k| bar_item_of(g, k, "UITabBarItem")).collect();
                let arr = g.b.objs[b].values.iter().find(|(k, _)| k == "UIItems").and_then(|(_, v)| if let Val::Ref(r) = v { Some(*r) } else { None });
                if let Some(arr) = arr {
                    items.iter().for_each(|&i| g.b.push(arr, i));
                }
                g.r(o, "UITabBar", b);
            }
        }
        _ if !kids.is_empty() => gen_refuse!("{}: <{}> with child controllers isn't something x86Sim's ibtool compiles yet", g.path, vc.tag),
        _ => {}
    }
    if !templates.is_empty() {
        let a = g.array("NSArray", &templates);
        g.r(o, "UIStoryboardSegueTemplates", a);
        // (Apple connects them last template first, embed templates before the others)
        let mut order: Vec<usize> = templates.iter().rev().copied().collect();
        order.sort_by_key(|&t| g.b.objs[t].cls != "UIStoryboardEmbedSegueTemplate");
        for t in order {
            let c = g.outlet("viewController", t, o);
            g.conns.push(Conn::Template(c));
        }
    }
    for (d, up, _) in std::mem::take(&mut g.pending_ext) {
        for (name, what) in up {
            let t = match what {
                Up::Controller => o,
                Up::Segue(id) | Up::Object(id) => g.ids[&id],
            };
            let k = g.string(&name);
            g.b.push(d, k);
            g.b.push(d, t);
        }
    }
    if swap {
        g.s(o, "UIClassName", cls.as_deref().unwrap_or(base));
        g.s(o, "UIOriginalClassName", base);
    }
    // the controller's outlets into this nib (bar items); the rest are the view nib's
    if let Some(cs) = vc.kids.iter().find(|k| k.tag == "connections") {
        g.take(cs);
        for k in &cs.kids {
            if k.tag == "outlet" && k.get("destination").is_some_and(|d| in_controller_nib(board, vc, d)) {
                g.take(k);
                g.conns.push(Conn::Outlet { src: o, el: k });
            }
        }
    }
    g.conns.extend(extra_conns);
    let sbo = g.outlet("storyboard", o, sb);
    g.conns.insert(0, Conn::Made(sbo));
    if vc.find("userDefinedRuntimeAttributes").is_some() {
        g.kv.push((o, vc));
    }
    // in document order: the controller's own items and bars, then its children, then its segues
    let mut tree = vec![];
    for k in ["UINavigationItem", "UITabBarItem", "UINavigationBar", "UIToolbar", "UITabBar"] {
        if let Some((_, Val::Ref(r))) = g.b.objs[o].values.iter().find(|(kk, _)| kk == k) {
            tree.push(*r);
        }
    }
    tree.extend(kids.iter().copied());
    tree.extend(templates.iter().copied());
    // a contained controller's legacy top / bottom layout guides in a document with safe areas: a stand-in guide in
    // the object list
    if !top && vc.find("layoutGuides").is_some() && g.doc.get("useSafeAreas") == Some("YES") {
        tree.push(guide_stand_in(g));
    }
    g.tree.push((o, tree));
    Ok(o)
}

/// A storyboard reference (<viewControllerPlaceholder>): a UIStoryboardViewControllerPlaceholder named by its
/// identifier (the Info.plist maps that to the storyboard and controller it stands for), in its container when it is
/// contained, else alone in a nib of its own. Its navigation and tab bar items are its container's bars' items only.
fn reference<'a>(g: &mut G<'a>, board: &Board<'a>, vc: &'a El, parent: Option<usize>) -> R<usize> {
    g.take(vc);
    g.skip(vc, &["storyboardName", "referencedIdentifier"]);
    let o = g.obj("UIStoryboardViewControllerPlaceholder");
    g.ids.insert(vc.get("id").unwrap_or("").into(), o);
    g.s(o, "UIStoryboardIdentifier", &board.ident(vc));
    if let Some(p) = parent {
        g.r(o, "UIParentViewController", p);
    }
    let mut items = vec![];
    if let Some(n) = g.keyed(vc, "navigationItem", "navigationItem") {
        items.push(("UINavigationItem", nav_item(g, n)?));
    }
    if let Some(t) = g.keyed(vc, "tabBarItem", "tabBarItem") {
        items.push(("UITabBarItem", super::controller::bar_item(g, t)?));
    }
    g.tree.push((o, items.iter().map(|(_, i)| *i).collect()));
    g.ref_items.insert(o, items);
    Ok(o)
}

/// A contained controller's navigation or tab bar item (`key`), a storyboard reference's included
fn bar_item_of(g: &G, kid: usize, key: &str) -> Option<usize> {
    let own = g.b.objs[kid].values.iter().find(|(k, _)| k == key).and_then(|(_, v)| if let Val::Ref(r) = v { Some(*r) } else { None });
    own.or_else(|| g.ref_items.get(&kid)?.iter().find(|(k, _)| *k == key).map(|(_, i)| *i))
}

/// Whether an object id lives in a controller's own nib (its navigation item, bar items, the scene's extra objects)
fn in_controller_nib(board: &Board, vc: &El, id: &str) -> bool {
    let extra = board.extras.get(vc.get("id").unwrap_or("")).is_some_and(|ex| ex.iter().any(|e| e.iter().iter().any(|x| x.get("id") == Some(id))));
    extra || vc.kids.iter().filter(|k| !matches!(k.get("key"), Some("view" | "refreshControl"))).any(|k| k.iter().iter().any(|e| e.get("id") == Some(id)))
}

const MODAL_STYLES: [(&str, i64); 9] = [
    ("fullScreen", 0),
    ("pageSheet", 1),
    ("formSheet", 2),
    ("currentContext", 3),
    ("custom", 4),
    ("overFullScreen", 5),
    ("overCurrentContext", 6),
    ("popover", 7),
    ("automatic", -2),
];

/// A <navigationItem>
fn nav_item<'a>(g: &mut G<'a>, el: &'a El) -> R<usize> {
    let o = g.obj("UINavigationItem");
    if let Some(id) = el.get("id") {
        g.ids.insert(id.into(), o);
    }
    let id = el.get("id").unwrap_or("");
    if let Some(t) = g.a(el, "title") {
        let s = g.text(t, &format!("{id}.title"));
        g.r(o, "UITitle", s);
        let at = g.obj("NSAttributedString");
        g.r(at, "NSString", s);
        let attrs = g.dict("NSDictionary", &[]);
        g.r(at, "NSAttributes", attrs);
        g.r(o, "UIAttributedTitle", at);
    }
    if let Some(p) = g.a(el, "prompt") {
        g.s(o, "UIPrompt", p);
    }
    if let Some(b) = g.a(el, "backButtonTitle") {
        g.s(o, "UIBackButtonTitle", b);
    }
    let mut items = vec![];
    if let Some(l) = el.kids.iter().find(|k| k.tag == "barButtonItem" && k.get("key") == Some("leftBarButtonItem")) {
        let b = super::controller::bar_item(g, l)?;
        g.r(o, "UILeftBarButtonItem", b);
        let a = g.array("NSArray", &[b]);
        g.r(o, "UILeftBarButtonItems", a);
        items.push(b);
    }
    let mut right = vec![];
    if let Some(r) = el.kids.iter().find(|k| k.tag == "barButtonItem" && k.get("key") == Some("rightBarButtonItem")) {
        right.push(super::controller::bar_item(g, r)?);
    }
    // (Interface Builder writes these lists without a key)
    if let Some(rs) = g.kid(el, "rightBarButtonItems") {
        g.a(rs, "key");
        for r in g.kids(rs, "barButtonItem") {
            right.push(super::controller::bar_item(g, r)?);
        }
    }
    if let Some(ls) = g.kid(el, "leftBarButtonItems") {
        g.a(ls, "key");
        let mut left = vec![];
        for l in g.kids(ls, "barButtonItem") {
            left.push(super::controller::bar_item(g, l)?);
        }
        if let Some(&f) = left.first() {
            g.r(o, "UILeftBarButtonItem", f);
            let a = g.array("NSArray", &left);
            g.r(o, "UILeftBarButtonItems", a);
            items.extend(left);
        }
    }
    if let Some(&f) = right.first() {
        g.r(o, "UIRightBarButtonItem", f);
        let a = g.array("NSArray", &right);
        g.r(o, "UIRightBarButtonItems", a);
        items.extend(right.iter().copied());
    }
    if let Some(tv) = el.kids.iter().find(|k| k.get("key") == Some("titleView")) {
        let v = view::view(g, tv, None)?;
        g.r(o, "UITitleView", v);
        items.push(v);
    }
    let e = g.empty();
    g.r(o, "UICenterItemGroups", e);
    let mode = g.enum_attr(el, "largeTitleDisplayMode", &[("automatic", 0), ("always", 1), ("never", 2)])?.unwrap_or(0);
    g.i(o, "UILargeTitleDisplayMode", mode);
    g.take(el);
    g.a(el, "key");
    g.tree.push((o, items.clone()));
    if el.find("userDefinedRuntimeAttributes").is_some() {
        g.kv.push((o, el));
    }
    Ok(o)
}

/// A navigation controller's bar: zero wide and 54 pt tall at the frame's y (Apple ignores the document's size)
fn nav_bar<'a>(g: &mut G<'a>, el: &'a El, nav: usize, kids: &[usize]) -> R<usize> {
    g.take(el);
    g.a(el, "key");
    let swap = g.class_of(el, "UINavigationBar");
    let o = g.obj(if swap.is_some() { "UIClassSwapper" } else { "UINavigationBar" });
    if let Some(id) = el.get("id") {
        g.ids.insert(id.into(), o);
    }
    let y = g.frame(el)?.map_or(0.0, |f| f[1]);
    g.geom(o, "UIBounds", &[0.0, 0.0, 0.0, 54.0]);
    g.geom(o, "UICenter", &[0.0, y + 27.0]);
    if let Some(c) = g.color_key(el, "backgroundColor")? {
        g.r(o, "UIBackgroundColor", c);
    }
    g.flag(o, "UIDeepDrawRect", true);
    g.a(el, "opaque");
    // an untranslucent bar is opaque
    if g.no(el, "translucent") {
        g.flag(o, "UIOpaque", true);
    }
    g.flag(o, "UIAutoresizeSubviews", true);
    if let Some(m) = g.keyed(el, "autoresizingMask", "autoresizingMask") {
        g.skip(m, &["widthSizable", "flexibleMaxY"]);
    }
    g.i(o, "UIAutoresizingMask", 2);
    g.a(el, "contentMode");
    if let Some(c) = g.color_key(el, "tintColor")? {
        g.r(o, "UITintColor", c);
    }
    g.s(o, "UIViewContentHuggingPriority", "{250, 250}");
    if !g.tv() {
        g.geom(o, "UIViewLayoutMargins", &[0.0; 4]);
        g.flag(o, "UIViewLayoutMarginsAreDirectional", true);
    }
    if g.yes(el, "preservesSuperviewLayoutMargins") {
        g.flag(o, "UIViewPreservesSuperviewMargins", true);
        g.i(o, "UIViewPreservesSpecificSuperviewMargins", 15);
    }
    if g.yes(el, "largeTitles") {
        g.flag(o, "UIBarPrefersLargeTitles", true);
    }
    if g.no(el, "insetsLayoutMarginsFromSafeArea") {
        g.i(o, "UIViewInsetsLayoutMarginsFromSafeArea", 0);
    }
    g.set(o, "UIViewSemanticContentAttribute", Val::I8(0));
    g.nil(o, "UIViewLargeContentStoredProperties");
    match g.a(el, "barStyle") {
        None | Some("default") => {}
        Some("black") => g.i(o, "UIBarStyle", 1),
        Some(v) => gen_refuse!("{}: navigationBar barStyle {v:?} isn't something x86Sim's ibtool compiles yet", g.path),
    }
    g.flag(o, "UIIsLocked", true);
    if let Some(c) = g.color_key(el, "barTintColor")? {
        g.r(o, "UIBarTintColor", c);
    }
    // the bar's items: the root controller's navigation item
    let items: Vec<usize> = kids.iter().filter_map(|&k| bar_item_of(g, k, "UINavigationItem")).collect();
    for &i in &items {
        g.r(i, "UINavigationBar", o);
    }
    if !items.is_empty() {
        let a = g.array("NSMutableArray", &items);
        g.r(o, "UIItems", a);
    }
    g.r(o, "UIDelegate", nav);
    if let Some(ta) = g.keyed(el, "textAttributes", "titleTextAttributes") {
        let d = text_attributes(g, ta)?;
        g.r(o, "UITitleTextAttributes", d);
    }
    if let Some(ta) = g.keyed(el, "textAttributes", "largeTitleTextAttributes") {
        let d = text_attributes(g, ta)?;
        g.r(o, "UIBarLargeTitleTextAttributes", d);
    }
    g.i(o, "UIBarPosition", 2);
    g.i(o, "UIBarTranslucence", if g.no(el, "translucent") { 2 } else { 1 });
    if let Some(c) = swap {
        g.s(o, "UIClassName", &c);
        g.s(o, "UIOriginalClassName", "UINavigationBar");
    }
    g.tree.push((o, vec![]));
    Ok(o)
}

/// A navigation controller's toolbar: like its bar, zero wide and 54 pt tall at the frame's y, no items of its own
fn nav_toolbar<'a>(g: &mut G<'a>, el: &'a El) -> R<usize> {
    let o = g.obj("UIToolbar");
    if let Some(id) = el.get("id") {
        g.ids.insert(id.into(), o);
    }
    let y = g.frame(el)?.map_or(0.0, |f| f[1]);
    g.geom(o, "UIBounds", &[0.0, 0.0, 0.0, 54.0]);
    g.geom(o, "UICenter", &[0.0, y + 27.0]);
    g.flag(o, "UIDeepDrawRect", true);
    g.flag(o, "UIAutoresizeSubviews", true);
    if let Some(m) = g.keyed(el, "autoresizingMask", "autoresizingMask") {
        g.skip(m, &["widthSizable", "flexibleMinY"]);
    }
    g.i(o, "UIAutoresizingMask", 10);
    if g.no(el, "clearsContextBeforeDrawing") {
        g.flag(o, "UIClearsContextBeforeDrawing", false);
    }
    // (an opaque="NO" toolbar archives nothing for it)
    g.a(el, "opaque");
    g.a(el, "contentMode");
    g.s(o, "UIViewContentHuggingPriority", "{250, 250}");
    g.set(o, "UIViewSemanticContentAttribute", Val::I8(0));
    g.nil(o, "UIViewLargeContentStoredProperties");
    let e = g.empty();
    g.r(o, "UIItems", e);
    g.i(o, "UIBarPosition", 1);
    g.i(o, "UIBarTranslucence", 1);
    g.tree.push((o, vec![]));
    Ok(o)
}

/// <textAttributes>: an attributes dictionary (NSColor, NSFont)
fn text_attributes<'a>(g: &mut G<'a>, el: &'a El) -> R<usize> {
    let mut pairs = vec![];
    if let Some(c) = g.color_key(el, "textColor")? {
        let k = g.string("NSColor");
        pairs.push((k, c));
    }
    if let Some(f) = g.keyed(el, "fontDescription", "textFont") {
        let fo = g.font(f)?;
        let k = g.string("NSFont");
        pairs.push((k, fo));
    }
    // a shadow color or offset: an NSShadow (Apple archives only its color)
    let sc = g.color_key(el, "textShadowColor")?;
    let ow = g.keyed(el, "offsetWrapper", "textShadowOffset");
    if let Some(ow) = ow {
        g.skip(ow, &["horizontal", "vertical"]);
    }
    if sc.is_some() || ow.is_some() {
        let sh = g.obj("NSShadow");
        match sc {
            Some(c) => g.r(sh, "NSShadowColor", c),
            None => g.nil(sh, "NSShadowColor"),
        }
        let k = g.string("NSShadow");
        pairs.push((k, sh));
    }
    Ok(g.dict("NSDictionary", &pairs))
}

/// A non-relationship segue's template in its source controller's nib
fn segue_template<'a>(g: &mut G<'a>, board: &Board<'a>, s: &'a El) -> R<usize> {
    let kind = g.a(s, "kind").unwrap_or("");
    // an unwind to the scene's exit: the action that finds its destination at run time
    if kind == "unwind" {
        let o = g.obj("UIStoryboardUnwindSegueTemplate");
        g.a(s, "destination");
        if let Some(i) = g.a(s, "identifier") {
            g.s(o, "UIIdentifier", i);
        }
        if let Some(c) = g.class_of(s, "UIStoryboardSegue") {
            g.s(o, "UISegueClassName", &c);
        }
        g.nil(o, "UIDestinationViewControllerIdentifier");
        let Some(a) = g.a(s, "unwindAction") else { gen_refuse!("{}: an unwind segue without an unwindAction", g.path) };
        g.s(o, "UIAction", a);
        if let Some(id) = s.get("id") {
            g.ids.insert(id.into(), o);
        }
        return Ok(o);
    }
    let Some(dest) = g.a(s, "destination").and_then(|d| board.vcs.get(d)) else { gen_refuse!("{}: a segue to a missing controller", g.path) };
    let dest_top = board.vcs[board.top(dest.get("id").unwrap_or(""))];
    let dest_ident = board.ident(dest_top);
    let ident = g.a(s, "identifier");
    let o = match kind {
        "show" | "showDetail" => {
            let o = g.obj("UIStoryboardShowSegueTemplate");
            g.s(o, "UIActionName", if kind == "show" { "showViewController:sender:" } else { "showDetailViewController:sender:" });
            o
        }
        "push" => {
            let o = g.obj("UIStoryboardPushSegueTemplate");
            g.i(o, "UIDestinationContainmentContext", 0);
            g.i(o, "UISplitViewControllerIndex", 0);
            o
        }
        "custom" => {
            let o = g.obj("UIStoryboardSegueTemplate");
            let c = g.class_of(s, "UIStoryboardSegue").unwrap_or_else(|| "UIStoryboardSegue".into());
            g.s(o, "UISegueClassName", &c);
            o
        }
        "embed" => {
            let o = g.obj("UIStoryboardEmbedSegueTemplate");
            g.flag(o, "UIPerformOnViewLoad", true);
            g.nil(o, "UIContainerView");
            o
        }
        "presentation" | "modal" => {
            let o = g.obj("UIStoryboardPresentationSegueTemplate");
            if let Some(v) = g.enum_attr(s, "modalPresentationStyle", &MODAL_STYLES)? {
                g.i(o, "UIModalPresentationStyle", v);
            }
            // (written only when off)
            if g.no(s, "animates") {
                g.flag(o, "UIAnimates", false);
            }
            o
        }
        _ => gen_refuse!("{}: unsupported segue kind {kind:?}", g.path),
    };
    // a segue class of its own on the other kinds too
    if kind != "custom" {
        if let Some(c) = g.class_of(s, "UIStoryboardSegue") {
            g.s(o, "UISegueClassName", &c);
        }
    }
    if let Some(i) = ident {
        g.s(o, "UIIdentifier", i);
    }
    g.s(o, "UIDestinationViewControllerIdentifier", &dest_ident);
    if let Some(id) = s.get("id") {
        g.ids.insert(id.into(), o);
    }
    Ok(o)
}

// ---------------------------------------------------------------- view nibs

/// What a view nib reaches into its controller's nib for
pub enum Up {
    Controller,
    Segue(String),
    /// one of the scene's other objects (a gesture recognizer)
    Object(String),
}

/// The upstream placeholders of a controller's view nib, in Apple's numbering: the controller, the segues its views
/// trigger and the scene's other objects they connect to, in the order they first take part in the view nib's
/// connections as Apple sorts them (outlet collections, outlets, actions, each by label; see view_nib); segues triggered
/// elsewhere in the view (its prototype cells) after those
fn upstream_names(board: &Board, vc: &El) -> Vec<(String, Up)> {
    let id = vc.get("id").unwrap_or("");
    let Some(view) = vc.kids.iter().find(|k| k.get("key") == Some("view")) else { return vec![] };
    // what the view nib holds: the view's tree and a table controller's refresh control
    let mut els = view.iter();
    if let Some(rc) = vc.kids.iter().find(|k| k.tag == "refreshControl") {
        els.extend(rc.iter());
    }
    let in_view = |d: &str| els.iter().any(|e| e.get("id") == Some(d));
    let extras: Vec<&str> = board.extras.get(id).map(|ex| ex.iter().filter_map(|e| e.get("id")).collect()).unwrap_or_default();
    // the view nib's connections (event?, label, source id, destination id), in the order the nib is built: the
    // controller's outlets into the view, then each object's own after its subviews' (prototype cells have nibs of
    // their own)
    let mut conns: Vec<(u8, &str, &str, &str)> = vec![];
    for o in vc.findall("connections/outlet").into_iter().chain(vc.findall("connections/outletCollection")) {
        if o.get("property") != Some("view") && o.get("destination").is_some_and(|d| in_view(d)) {
            conns.push((if o.tag == "outlet" { 1 } else { 0 }, o.get("property").unwrap_or(""), id, o.get("destination").unwrap_or("")));
        }
    }
    fn walk<'e>(e: &'e El, out: &mut Vec<(u8, &'e str, &'e str, &'e str)>) {
        // (a static table section's cells are in the view nib; prototype cells have nibs of their own)
        for k in e.kids.iter().filter(|k| !matches!(k.tag.as_str(), "connections" | "prototypes") && (k.tag != "cells" || e.tag == "tableViewSection")) {
            walk(k, out);
        }
        let cell = matches!(e.tag.as_str(), "tableViewCell" | "collectionViewCell");
        let src = e.get("id").unwrap_or("");
        for c in e.kids.iter().filter(|k| k.tag == "connections").flat_map(|c| c.kids.iter()) {
            let (p, d) = (c.get("property").unwrap_or(""), c.get("destination").unwrap_or(""));
            match c.tag.as_str() {
                "outletCollection" => out.push((0, p, src, d)),
                "outlet" => out.push((1, p, src, d)),
                "action" => out.push((2, c.get("selector").unwrap_or(""), src, d)),
                // (an embed segue's placeholder is numbered with the actions', in document order, though its
                // connection is the container view outlet)
                "segue" if c.get("kind") == Some("embed") => out.push((2, "perform:", c.get("id").unwrap_or(""), src)),
                "segue" if cell && c.get("kind") != Some("relationship") => out.push((1, "selectionSegueTemplate", src, c.get("id").unwrap_or(""))),
                "segue" if c.get("kind") != Some("relationship") => out.push((2, "perform:", src, c.get("id").unwrap_or(""))),
                _ => {}
            }
        }
    }
    walk(view, &mut conns);
    if let Some(rc) = vc.kids.iter().find(|k| k.tag == "refreshControl") {
        walk(rc, &mut conns);
    }
    conns.sort_by_key(|&(ev, label, _, _)| (ev, label != "staticDataSource", label));
    let segues: Vec<&El> = view.iter().into_iter().filter(|e| e.tag == "segue").collect();
    let mut out: Vec<(String, Up)> = vec![];
    let add = |what: Up, out: &mut Vec<(String, Up)>| {
        let same = |u: &Up| match (u, &what) {
            (Up::Controller, Up::Controller) => true,
            (Up::Segue(a), Up::Segue(b)) | (Up::Object(a), Up::Object(b)) => a == b,
            _ => false,
        };
        if !out.iter().any(|(_, u)| same(u)) {
            out.push((format!("UpstreamPlaceholder-{}", out.len() + 1), what));
        }
    };
    for (_, _, src, dst) in conns {
        for x in [src, dst] {
            if x == id {
                add(Up::Controller, &mut out);
            } else if extras.contains(&x) {
                add(Up::Object(x.to_string()), &mut out);
            } else if segues.iter().any(|s| s.get("id") == Some(x)) {
                add(Up::Segue(x.to_string()), &mut out);
            }
        }
    }
    for s in segues {
        add(Up::Segue(s.get("id").unwrap_or("").to_string()), &mut out);
    }
    out
}

/// A controller's view nib: [files owner, first responder, upstream placeholders, the view, other scene objects]
fn view_nib<'a>(ctx: &Ctx, board: &Board<'a>, vc: &'a El, objs: &'a El, path: &str) -> R<(Vec<u8>, G<'a>)> {
    let mut g = G::new(ctx, path, board.doc);
    let root = g.obj("NSObject");
    debug_assert_eq!(root, 0);
    let fo = g.proxy("IBFilesOwner");
    let fr = g.proxy("IBFirstResponder");
    let mut top = vec![fo, fr];
    let vc_id = vc.get("id").unwrap_or("");
    let mut vc_proxy = fo;
    for (name, what) in upstream_names(board, vc) {
        let p = g.proxy(&name);
        top.push(p);
        match what {
            Up::Controller => vc_proxy = p,
            Up::Segue(id) | Up::Object(id) => {
                g.ids.insert(id, p);
            }
        }
    }
    g.ids.insert(vc_id.into(), vc_proxy);
    for ph in objs.kids.iter().filter(|o| o.tag == "placeholder") {
        g.take(ph);
        g.skip(ph, &["placeholderIdentifier", "customClass"]);
        if let Some(id) = ph.get("id") {
            if ph.get("placeholderIdentifier") == Some("IBFirstResponder") {
                g.ids.insert(id.into(), fr);
            }
        }
    }
    let view_el = vc.kids.iter().find(|k| k.get("key") == Some("view")).unwrap();
    // the root view takes the device's size unless the scene has a free-form size
    let free = vc.kids.iter().any(|k| k.tag == "freeformSimulatedSizeMetrics") || vc.kids.iter().any(|k| k.tag == "size" && k.get("key") == Some("freeformSize"));
    let size = if free { None } else { board.size };
    let legacy: Vec<&El> = vc.findall("layoutGuides/viewControllerLayoutGuide");
    g.legacy = legacy.iter().map(|e| (*e, 0)).collect();
    let v = view::view(&mut g, view_el, size)?;
    top.push(v);
    // a static table's data source: a top-level object the controller holds
    let static_ds = g.static_ds.take();
    if let Some(ds) = static_ds {
        top.push(ds);
    }
    // a table view controller's refresh control lives on its table
    if let Some(rc) = vc.kids.iter().find(|k| k.tag == "refreshControl" && k.get("key") == Some("refreshControl")) {
        let r = view::view(&mut g, rc, None)?;
        g.r(v, "UIRefreshControl", r);
        if let Some(t) = g.tree.iter_mut().find(|(o, _)| *o == v) {
            t.1.push(r);
        }
    }
    let _ = objs;
    if let Some(lg) = vc.find("layoutGuides") {
        g.take(lg);
        // a contained controller's legacy guides in a document with safe areas: a stand-in in the object list
        if board.parent.contains_key(vc_id) && board.doc.get("useSafeAreas") == Some("YES") {
            let ph = guide_stand_in(&mut g);
            if let Some(t) = g.tree.iter_mut().find(|(o, _)| *o == v) {
                t.1.push(ph);
            }
        }
    }
    g.resolve_items()?;
    // the controller's outlets to its view's objects, then the view's own connections
    let mut view_outlet = None;
    let mut first = vec![];
    if let Some(cs) = vc.kids.iter().find(|k| k.tag == "connections") {
        for k in cs.kids.iter().filter(|k| k.tag == "outlet" || k.tag == "outletCollection") {
            if k.get("destination").is_some_and(|d| in_controller_nib(board, vc, d)) {
                continue;
            }
            g.take(k);
            if k.get("property") == Some("view") {
                g.skip(k, &["property", "destination"]);
                view_outlet = Some(g.outlet("view", fo, v));
                continue;
            }
            first.push(if k.tag == "outlet" { Conn::Outlet { src: vc_proxy, el: k } } else { Conn::Collection { src: vc_proxy, el: k } });
        }
    }
    if let Some(ds) = static_ds {
        let c = g.outlet("staticDataSource", fo, ds);
        first.insert(0, Conn::Made(c));
    }
    let rest = std::mem::take(&mut g.conns);
    g.conns = first.into_iter().chain(rest).collect();
    let mut conns = g.resolve_connections()?;
    conns.push(view_outlet.unwrap_or_else(|| g.outlet("view", fo, v)));
    // Apple's order: outlet collections, outlets (a static table's data source first), then actions, each by label
    let key = |g: &G, c: usize| {
        let o = &g.b.objs[c];
        let label = o.values.iter().find(|(k, _)| k == "UILabel").and_then(|(_, v)| if let Val::Ref(r) = v { g.b.objs[*r].values.first() } else { None });
        let label = match label {
            Some((_, Val::Data(d))) => d.clone(),
            _ => vec![],
        };
        let rank = match o.cls {
            "UIRuntimeOutletCollectionConnection" => 0,
            "UIRuntimeEventConnection" => 2,
            _ => 1,
        };
        (rank, label != b"staticDataSource", label)
    };
    let mut keyed: Vec<_> = conns.iter().map(|&c| (key(&g, c), c)).collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let conns: Vec<usize> = keyed.into_iter().map(|(_, c)| c).collect();
    let objects = g.object_list(&top);
    let access = view::accessibility(&mut g)?;
    let kv = view::runtime_attributes(&mut g)?;
    let traits = super::layout::trait_storage(&mut g)?;
    g.root(&top, objects, conns, access, traits, kv)?;
    Ok((g.finish_keep()?, g))
}

/// The layout guide stand-in Apple lists among a scene's objects for its legacy layout guides
fn guide_stand_in(g: &mut G) -> usize {
    super::layout::guide_stand_in(g)
}
