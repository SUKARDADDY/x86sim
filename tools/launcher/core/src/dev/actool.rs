//! actool for Swift Build (its ASSETCATALOG_EXEC, set by swbuild-events): the GenerateAssetSymbols step's files as
//! Xcode 27.2's actool writes them, every other call (compiling catalogs, --print-asset-tag-combinations, --version)
//! passed on to x86Sim's actool (tools/dev/actool, built by `x86sim dev setup sdk`). A call with
//! --generate-swift-asset-symbols / --generate-objc-asset-symbols / --generate-asset-symbol-index and a
//! --bundle-identifier only writes those files (Apple's actool compiles nothing then):
//! - GeneratedAssetSymbols.swift: ColorResource / ImageResource members, in DeveloperToolsSupport's types from
//!   iOS / tvOS 17, macOS 14, watchOS 10 (visionOS always), below that in the file's own back-deployed types; the
//!   extensions on NSColor / UIColor / Color / ShapeStyle / NSImage / UIImage
//!   (--generate-swift-asset-symbol-extensions, default YES; a catalog's own generate-swift-asset-symbol-extensions
//!   property, "enabled" / "disabled", decides for its assets and writes the sections even with NO) for the frameworks named by
//!   --generate-asset-symbol-framework-support (each flag one of AppKit, UIKit, SwiftUI; none known: all three);
//!   --generate-asset-symbol-backwards-deployment-support YES forces the back-deployed form, any other value leaves
//!   the file empty where it would be needed;
//! - GeneratedAssetSymbols.h: an NSString constant per asset;
//! - GeneratedAssetSymbols-Index.plist: each asset's catalog, path and two symbols.
//! Assets are color sets, image sets and symbol sets (images in Swift) with content for the platform and its target
//! devices (CarPlay content counts on iOS); folders with provides-namespace, image stacks and their layers are
//! namespaces. An asset missing on some target device, or with on-demand resource tags, is "thinnable" (optional in
//! the extensions, left out of the Swift file without them).
use super::convert::assets::{is_mark, is_number, letter_or_number};
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt::Write;
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

/// Members escaped in backticks (the list in Apple's AssetCatalogFoundation, and the keywords it escapes besides)
const KEYWORDS: &str = "private default public static switch return throws repeat struct deinit import guard while where false catch break defer super class inout throw func Type case else true Self self enum init nil var for let Any try if in do as is associatedtype extension fileprivate internal operator precedencegroup protocol rethrows subscript typealias continue fallthrough";

/// A framework type's own static members: an asset symbol of that name gets no extension member (top level only)
fn sdk_members(ty: &str) -> &'static str {
    match ty {
        "NSColor" => "alternatingContentBackgroundColors black blue brown clear controlAlternatingRowBackgroundColors currentControlTint cyan darkGray gray green ignoresAlpha lightGray magenta orange purple red scrubberTexturedBackground systemBlue systemBrown systemColorsDidChangeNotification systemCyan systemGray systemGreen systemIndigo systemMint systemOrange systemPink systemPurple systemRed systemTeal systemYellow white yellow",
        "UIColor" => "black blue brown buttonFontSize clear cyan darkGray darkText gray green groupTableViewBackground label labelFontSize lightGray lightText link magenta opaqueSeparator orange placeholderText purple quaternaryLabel quaternarySystemFill red secondaryLabel secondarySystemBackground secondarySystemFill secondarySystemGroupedBackground separator smallSystemFontSize systemBackground systemBlue systemBrown systemCyan systemFill systemFontSize systemGray systemGray2 systemGray3 systemGray4 systemGray5 systemGray6 systemGreen systemGroupedBackground systemIndigo systemMint systemOrange systemPink systemPurple systemRed systemTeal systemYellow tertiaryLabel tertiarySystemBackground tertiarySystemFill tertiarySystemGroupedBackground white yellow",
        "Color" | "ShapeStyle" => "black blue brown clear cyan gray green indigo mint orange pink primary purple red secondary teal transferRepresentation white yellow",
        "NSImage" => "addTemplateName advancedName bonjourName cautionName colorPanelName computerName everyoneName folderName folderSmartName followLinkFreestandingTemplateName fontPanelName imageTypes infoName invalidDataFreestandingTemplateName leftFacingTriangleTemplateName mobileMeName networkName refreshFreestandingTemplateName revealFreestandingTemplateName rightFacingTriangleTemplateName statusNoneName statusPartiallyAvailableName stopProgressFreestandingTemplateName touchBarAddDetailTemplateName touchBarAudioInputMuteTemplateName touchBarAudioInputTemplateName touchBarAudioOutputMuteTemplateName touchBarAudioOutputVolumeHighTemplateName touchBarAudioOutputVolumeLowTemplateName touchBarAudioOutputVolumeMediumTemplateName touchBarAudioOutputVolumeOffTemplateName touchBarBookmarksTemplateName touchBarColorPickerStrokeName touchBarCommunicationAudioTemplateName touchBarCommunicationVideoTemplateName touchBarEnterFullScreenTemplateName touchBarExitFullScreenTemplateName touchBarFastForwardTemplateName touchBarFolderCopyToTemplateName touchBarFolderMoveToTemplateName touchBarGoForwardTemplateName touchBarNewFolderTemplateName touchBarNewMessageTemplateName touchBarOpenInBrowserTemplateName touchBarPlayPauseTemplateName touchBarQuickLookTemplateName touchBarRecordStartTemplateName touchBarRecordStopTemplateName touchBarRotateLeftTemplateName touchBarRotateRightTemplateName touchBarSkipAhead15SecondsTemplateName touchBarSkipAhead30SecondsTemplateName touchBarSkipAheadTemplateName touchBarSkipBack15SecondsTemplateName touchBarSkipBack30SecondsTemplateName touchBarSkipToEndTemplateName touchBarSkipToStartTemplateName touchBarSlideshowTemplateName touchBarTextCenterAlignTemplateName touchBarTextItalicTemplateName touchBarTextJustifiedAlignTemplateName touchBarTextLeftAlignTemplateName touchBarTextRightAlignTemplateName touchBarTextStrikethroughTemplateName touchBarTextUnderlineTemplateName touchBarUserGroupTemplateName touchBarVolumeDownTemplateName trashEmptyName trashFullName userGroupName userGuestName userName",
        "UIImage" => "actions add checkmark remove",
        _ => "",
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Color,
    Image,
    Symbol,
}

impl Kind {
    fn word(self) -> &'static str {
        if self == Kind::Color { "color" } else { "image" }
    }
}

#[derive(Debug)]
struct Asset {
    kind: Kind,
    /// "Icons/arrow"
    name: String,
    /// the namespaces' names, then the asset's ("Icons", "arrow")
    path: Vec<String>,
    catalog: String,
    /// "./Icons/arrow.imageset"
    rel: String,
    thin: bool,
    /// in the extensions: its catalog's generate-swift-asset-symbol-extensions property, else the flag
    ext: bool,
}

impl Asset {
    fn leaf(&self) -> &str {
        self.path.last().unwrap()
    }
}

/// The deployment the symbols are for
struct Target {
    /// iphone, appletv, watch, xr, macosx (the --platform without os / simulator)
    platform: String,
    devices: Vec<String>,
}

// ------------------------------------------------------------------------------------------------ names

/// An asset name's words: runs of letters and numbers, split where letters meet numbers, before an uppercase letter
/// after a lowercase one, and before the last of several uppercase letters a lowercase one follows ("HTMLAnd" ->
/// HTML, And)
fn words(s: &str) -> Vec<String> {
    let mut out: Vec<Vec<char>> = vec![];
    let mut w: Vec<char> = vec![];
    // (number, uppercase) of the word's last character
    let class = |c: char| (is_number(c), c.is_uppercase());
    for c in s.chars() {
        if is_mark(c) && !w.is_empty() {
            w.push(c);
            continue;
        }
        if !letter_or_number(c) {
            if !w.is_empty() {
                out.push(std::mem::take(&mut w));
            }
            continue;
        }
        if let Some(&p) = w.iter().rev().find(|c| !is_mark(**c)) {
            let ((pn, pu), (n, u)) = (class(p), class(c));
            if pn != n || (!pn && !pu && u) {
                out.push(std::mem::take(&mut w));
            } else if !n && pu && !u && w.len() >= 2 && w[w.len() - 2].is_uppercase() {
                let last = w.pop().unwrap();
                out.push(std::mem::replace(&mut w, vec![last]));
            }
        }
        w.push(c);
    }
    if !w.is_empty() {
        out.push(w);
    }
    out.into_iter().map(|w| w.into_iter().collect()).collect()
}

fn capitalized(w: &str) -> String {
    let mut c = w.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn all_caps(w: &[String]) -> bool {
    !w.iter().any(|x| x.chars().any(char::is_lowercase))
}

/// A Swift symbol: a member (lowerCamelCase) or a namespace's enum (UpperCamelCase). Trailing "Color" / "Image"
/// words go; a name without lowercase letters keeps its case, its words joined by "_"; "_" before a number. Empty
/// when the name has no letters or numbers
fn swift_symbol(name: &str, member: bool) -> String {
    let mut w = words(name);
    while w.len() > 1 && matches!(w.last().unwrap().to_lowercase().as_str(), "color" | "image") {
        w.pop();
    }
    if w.is_empty() {
        return String::new();
    }
    let s = if all_caps(&w) {
        w.join("_")
    } else if member {
        w[0].to_lowercase() + &w[1..].iter().map(|x| capitalized(x)).collect::<String>()
    } else {
        w.iter().map(|x| capitalized(x)).collect()
    };
    if s.chars().next().is_some_and(is_number) { format!("_{s}") } else { s }
}

fn escaped(sym: &str) -> String {
    if KEYWORDS.split(' ').any(|k| k == sym) { format!("`{sym}`") } else { sym.into() }
}

/// The Objective-C constant: the prefix and every word capitalized (all-caps names: "_" and the words joined by
/// "_"), ASCII only. None when the name has no words
fn objc_symbol(prefix: &str, name: &str) -> Option<String> {
    let w = words(name);
    if w.is_empty() {
        return None;
    }
    let s = if all_caps(&w) && w.len() > 1 { format!("_{}", w.join("_")) } else { w.iter().map(|x| capitalized(x)).collect() };
    Some(format!("{prefix}{}", s.chars().filter(char::is_ascii).collect::<String>()))
}

/// Swift's String order (composed scalars)
fn swift_order(a: &str, b: &str) -> std::cmp::Ordering {
    a.nfc().cmp(b.nfc())
}

/// NSString's compare: (decomposed UTF-16)
fn objc_order(a: &str, b: &str) -> std::cmp::Ordering {
    a.nfd().collect::<String>().encode_utf16().cmp(b.nfd().collect::<String>().encode_utf16())
}

fn prefix(k: Kind) -> &'static str {
    if k == Kind::Color { "ACColorName" } else { "ACImageName" }
}

// ------------------------------------------------------------------------------------------------ catalogs

fn contents(dir: &Path) -> serde_json::Value {
    std::fs::read(dir.join("Contents.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// None when the set has no content for the deployment; else whether it is thinnable. Content the platform has no
/// slot for does not count: CarPlay, watch and Vision Pro images at 1x, iPad device subtypes, dark appearances on
/// watchOS, display gamuts on tvOS, memory and graphics classes on macOS
fn present(set: &serde_json::Value, list: &str, key: &str, t: &Target) -> Option<bool> {
    let mut covered: HashSet<&str> = HashSet::new();
    for e in set[list].as_array().into_iter().flatten().filter(|e| !e[key].is_null()) {
        let idiom = e["idiom"].as_str().unwrap_or("universal");
        let image = list == "images";
        // an explicit 1x (an image without a scale is single-scale and counts: openHAB's watch complication icon)
        let at1x = image && e["scale"].as_str() == Some("1x");
        let has = |k: &str| !e[k].is_null();
        let ok = match idiom {
            "universal" => true,
            "car" => t.platform == "iphone" && !at1x,
            d => t.devices.iter().any(|x| x == d) && !(matches!(d, "watch" | "vision") && at1x),
        } && !(image && has("subtype"))
            && !(t.platform == "watch" && has("appearances"))
            && !(t.platform == "appletv" && has("display-gamut"))
            && !(t.platform == "macosx" && (has("memory") || has("graphics-feature-set")));
        if ok {
            covered.insert(idiom);
        }
    }
    if covered.is_empty() {
        return None;
    }
    let tags = set["properties"]["on-demand-resource-tags"].as_array().is_some_and(|a| !a.is_empty());
    Some(tags || !(covered.contains("universal") || t.devices.iter().all(|d| covered.contains(d.as_str()))))
}

fn walk(dir: &Path, rel: &str, ns: &[String], atlas: bool, catalog: &str, t: &Target, out: &mut Vec<Asset>) {
    let mut names: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| !n.starts_with('.')).collect();
    names.sort();
    for child in names {
        let p = dir.join(&child);
        if !p.is_dir() {
            continue;
        }
        let (base, ext) = child.rsplit_once('.').map_or((child.as_str(), ""), |(b, e)| (b, e));
        let r = format!("{rel}/{child}");
        let set = |kind: Kind, list: &str, key: &str, out: &mut Vec<Asset>| {
            if let Some(thin) = present(&contents(&p), list, key, t) {
                let path: Vec<String> = ns.iter().cloned().chain([base.to_string()]).collect();
                out.push(Asset { kind, name: path.join("/"), path, catalog: catalog.into(), rel: r.clone(), thin, ext: false });
            }
        };
        let inner = |namespace: bool, atlas: bool, out: &mut Vec<Asset>| {
            let ns: Vec<String> = ns.iter().cloned().chain(namespace.then(|| base.to_string())).collect();
            walk(&p, &r, &ns, atlas, catalog, t, out);
        };
        let provides = || contents(&p)["properties"]["provides-namespace"].as_bool() == Some(true);
        match ext {
            "colorset" => set(Kind::Color, "colors", "color", out),
            "imageset" => set(Kind::Image, "images", "filename", out),
            "symbolset" => set(Kind::Symbol, "symbols", "filename", out),
            "imagestack" | "imagestacklayer" => inner(true, false, out),
            "spriteatlas" => inner(provides(), true, out),
            "" if !atlas => inner(provides(), false, out),
            _ => {}
        }
    }
}

// ------------------------------------------------------------------------------------------------ Swift

/// A resolved entry of a Swift scope
enum Item<'a> {
    /// (text, a namespace's: repeated in the extensions)
    Warn(String, bool),
    Member { a: &'a Asset, sym: String },
    Enum { name: String, sym: String, items: Vec<Item<'a>> },
}

/// A scope's assets and namespaces by name (a namespace replaces an asset of its name; a later asset an earlier one)
enum Node<'a> {
    Asset(&'a Asset),
    Ns(String, Vec<(String, Node<'a>)>),
}

fn insert<'a>(scope: &mut Vec<(String, Node<'a>)>, a: &'a Asset, depth: usize) {
    let key = &a.path[depth];
    let i = scope.iter().position(|(k, _)| k == key);
    if depth + 1 == a.path.len() {
        match i {
            Some(i) if matches!(scope[i].1, Node::Ns(..)) => {}
            Some(i) => scope[i].1 = Node::Asset(a),
            None => scope.push((key.clone(), Node::Asset(a))),
        }
        return;
    }
    let i = match i {
        Some(i) if matches!(scope[i].1, Node::Ns(..)) => i,
        Some(i) => {
            scope[i].1 = Node::Ns(a.path[..=depth].join("/"), vec![]);
            i
        }
        None => {
            scope.push((key.clone(), Node::Ns(a.path[..=depth].join("/"), vec![])));
            scope.len() - 1
        }
    };
    if let Node::Ns(_, s) = &mut scope[i].1 {
        insert(s, a, depth + 1);
    }
}

fn resolve(mut scope: Vec<(String, Node<'_>)>) -> Vec<Item<'_>> {
    scope.sort_by(|a, b| swift_order(&a.0, &b.0));
    let mut taken = HashSet::new();
    let mut out = vec![];
    for (key, node) in scope {
        match node {
            Node::Asset(a) => {
                let sym = swift_symbol(&key, true);
                let k = a.kind.word();
                if sym.is_empty() {
                    out.push(Item::Warn(format!("The \"{}\" {k} asset name resolves to an empty symbol. Try renaming the asset.", a.name), false));
                } else if !taken.insert(sym.clone()) {
                    out.push(Item::Warn(format!("The \"{}\" {k} asset name resolves to the symbol \"{sym}\" which already exists. Try renaming the asset.", a.name), false));
                } else {
                    out.push(Item::Member { a, sym });
                }
            }
            Node::Ns(name, s) => {
                let sym = swift_symbol(&key, false);
                if sym.is_empty() {
                    out.push(Item::Warn(format!("The \"{name}\" namespace resolves to an empty symbol. Try renaming the namespace."), true));
                } else if !taken.insert(sym.clone()) {
                    out.push(Item::Warn(format!("The \"{name}\" namespace resolves to the symbol \"{sym}\" which already exists. Try renaming the namespace."), true));
                } else {
                    out.push(Item::Enum { name, sym, items: resolve(s) });
                }
            }
        }
    }
    out
}

fn tree<'a>(assets: impl Iterator<Item = &'a Asset>) -> Vec<Item<'a>> {
    let mut scope = vec![];
    for a in assets {
        insert(&mut scope, a, 0);
    }
    resolve(scope)
}

/// The availability attributes and resource types of one form (DeveloperToolsSupport's, or back-deployed)
struct Form {
    color_ty: &'static str,
    image_ty: &'static str,
    res_color: &'static str,
    res_image: &'static str,
    appkit_color: &'static str,
    appkit_image: &'static str,
    uikit: &'static str,
    swiftui: &'static str,
}

const NEW: Form = Form {
    color_ty: "DeveloperToolsSupport.ColorResource",
    image_ty: "DeveloperToolsSupport.ImageResource",
    res_color: "@available(iOS 17.0, macOS 14.0, tvOS 17.0, watchOS 10.0, *)",
    res_image: "@available(iOS 17.0, macOS 14.0, tvOS 17.0, watchOS 10.0, *)",
    appkit_color: "@available(macOS 14.0, *)",
    appkit_image: "@available(macOS 14.0, *)",
    uikit: "@available(iOS 17.0, tvOS 17.0, *)",
    swiftui: "@available(iOS 17.0, macOS 14.0, tvOS 17.0, watchOS 10.0, *)",
};

const BACK: Form = Form {
    color_ty: "ColorResource",
    image_ty: "ImageResource",
    res_color: "@available(iOS 11.0, macOS 10.13, tvOS 11.0, *)",
    res_image: "@available(iOS 11.0, macOS 10.7, tvOS 11.0, *)",
    appkit_color: "@available(macOS 10.13, *)",
    appkit_image: "@available(macOS 10.7, *)",
    uikit: "@available(iOS 11.0, tvOS 11.0, *)",
    swiftui: "@available(iOS 13.0, macOS 10.15, tvOS 13.0, watchOS 6.0, *)",
};

fn warn(o: &mut String, ind: &str, text: &str) {
    let _ = write!(o, "{ind}#warning(\"{}\")\n\n", text.replace('"', "\\\""));
}

fn resource_items(o: &mut String, items: &[Item], ty: &str, ind: &str) {
    for it in items {
        match it {
            Item::Warn(w, _) => warn(o, ind, w),
            Item::Member { a, sym } => {
                let _ = writeln!(o, "{ind}/// The \"{}\" asset catalog {} resource.", a.name, a.kind.word());
                if a.thin {
                    let _ = writeln!(o, "{ind}@available(watchOS, unavailable)");
                }
                let arg = if a.thin { "thinnableName" } else { "name" };
                let _ = write!(o, "{ind}static let {} = {ty}({arg}: \"{}\", bundle: resourceBundle)\n\n", escaped(sym), a.name);
            }
            Item::Enum { name, sym, items } => {
                let _ = write!(o, "{ind}/// The \"{name}\" asset catalog resource namespace.\n{ind}enum {} {{\n\n", escaped(sym));
                resource_items(o, items, ty, &format!("{ind}    "));
                let _ = write!(o, "{ind}}}\n\n");
            }
        }
    }
}

/// One framework type's members: (type as written, the clash list's and warnings' name, #if guard of the body)
fn extension_items(o: &mut String, items: &[Item], ty: &str, short: &str, guard: Option<&str>, path: &[String], ind: &str) {
    for it in items {
        match it {
            Item::Warn(w, ns) => {
                if *ns && short != "ShapeStyle" {
                    warn(o, ind, w);
                }
            }
            Item::Member { a, sym } => {
                if path.is_empty() && sdk_members(short).split(' ').any(|m| m == sym) {
                    if short != "ShapeStyle" {
                        warn(o, ind, &format!("The \"{}\" {} asset name resolves to a conflicting {short} symbol \"{sym}\". Try renaming the asset.", a.name, a.kind.word()));
                    }
                    continue;
                }
                let m = escaped(sym);
                let r = path.iter().map(|p| escaped(p) + ".").collect::<String>() + &m;
                let (q, init) = if a.thin { ("?", "thinnableResource: ") } else { ("", "") };
                let _ = writeln!(o, "{ind}/// The \"{}\" asset catalog {}.", a.name, a.kind.word());
                match guard {
                    Some(g) => {
                        let res = if a.thin { "thinnableResource" } else { "resource" };
                        let _ = write!(o, "{ind}static var {m}: {ty}{q} {{\n{g}\n{ind}    .init({res}: .{r})\n#else\n{ind}    .init()\n#endif\n{ind}}}\n\n");
                    }
                    None => {
                        if a.thin {
                            let _ = writeln!(o, "{ind}@available(watchOS, unavailable)");
                        }
                        let _ = write!(o, "{ind}static var {m}: {ty}{q} {{ .init({init}.{r}) }}\n\n");
                    }
                }
            }
            Item::Enum { name, sym, items } => {
                if short == "ShapeStyle" {
                    continue;
                }
                let _ = write!(o, "{ind}/// The \"{name}\" asset catalog resource namespace.\n{ind}enum {} {{\n\n", escaped(sym));
                let p: Vec<String> = path.iter().cloned().chain([sym.clone()]).collect();
                extension_items(o, items, ty, short, guard, &p, &format!("{ind}    "));
                let _ = write!(o, "{ind}}}\n\n");
            }
        }
    }
}

const MAC_GUARD: &str = "#if !targetEnvironment(macCatalyst)";
const WATCH_GUARD: &str = "#if !os(watchOS)";

/// The frameworks the symbols are for
#[derive(Clone, Copy)]
struct Kits {
    appkit: bool,
    uikit: bool,
    swiftui: bool,
}

fn thinnable_name(o: &mut String, avail: &str, ty: &str, k: Kits, appkit_check: &str, uikit_check: &str) {
    let _ = write!(o, "{avail}\n@available(watchOS, unavailable)\nextension {ty} {{\n\n    private init?(thinnableName: Swift.String, bundle: Foundation.Bundle) {{\n");
    let branch = |o: &mut String, cond: &str, check: &str| {
        let _ = write!(o, "{cond}\n        if {check} != nil {{\n            self.init(name: thinnableName, bundle: bundle)\n        }} else {{\n            return nil\n        }}\n");
    };
    match (k.appkit, k.uikit) {
        (false, false) => o.push_str("        return nil\n"),
        (a, u) => {
            if a {
                branch(o, "#if canImport(AppKit) && os(macOS)", appkit_check);
            }
            if u {
                branch(o, if a { "#elseif canImport(UIKit) && !os(watchOS)" } else { "#if canImport(UIKit) && !os(watchOS)" }, uikit_check);
            }
            o.push_str("#else\n        return nil\n#endif\n");
        }
    }
    o.push_str("    }\n\n}\n\n");
}

fn thinnable_resource(o: &mut String, head: &str, ty: &str, guard: &str) {
    let _ = write!(o, "{head} {{\n\n    private convenience init?(thinnableResource: {ty}?) {{\n{guard}\n        if let resource = thinnableResource {{\n            self.init(resource: resource)\n        }} else {{\n            return nil\n        }}\n#else\n        return nil\n#endif\n    }}\n\n}}\n#endif\n\n");
}

fn swiftui_thinnable(head: &str, ty: &str) -> String {
    format!("{head} {{\n\n    private init?(thinnableResource: {ty}?) {{\n        if let resource = thinnableResource {{\n            self.init(resource)\n        }} else {{\n            return nil\n        }}\n    }}\n\n}}")
}

const BACK_TYPES: &str = "/// A color resource.
struct ColorResource: Swift.Hashable, Swift.Sendable {

    /// An asset catalog color resource name.
    fileprivate let name: Swift.String

    /// An asset catalog color resource bundle.
    fileprivate let bundle: Foundation.Bundle

    /// Initialize a `ColorResource` with `name` and `bundle`.
    init(name: Swift.String, bundle: Foundation.Bundle) {
        self.name = name
        self.bundle = bundle
    }

}

/// An image resource.
struct ImageResource: Swift.Hashable, Swift.Sendable {

    /// An asset catalog image resource name.
    fileprivate let name: Swift.String

    /// An asset catalog image resource bundle.
    fileprivate let bundle: Foundation.Bundle

    /// Initialize an `ImageResource` with `name` and `bundle`.
    init(name: Swift.String, bundle: Foundation.Bundle) {
        self.name = name
        self.bundle = bundle
    }

}";

const BACK_APPKIT: &str = "#if canImport(AppKit)
@available(macOS 10.13, *)
@available(macCatalyst, unavailable)
extension AppKit.NSColor {

    /// Initialize a `NSColor` with a color resource.
    convenience init(resource: ColorResource) {
        self.init(named: NSColor.Name(resource.name), bundle: resource.bundle)!
    }

}

protocol _ACResourceInitProtocol {}
extension AppKit.NSImage: _ACResourceInitProtocol {}

@available(macOS 10.7, *)
@available(macCatalyst, unavailable)
extension _ACResourceInitProtocol {

    /// Initialize a `NSImage` with an image resource.
    init(resource: ImageResource) {
        self = resource.bundle.image(forResource: NSImage.Name(resource.name))! as! Self
    }

}
#endif";

const BACK_UIKIT: &str = "#if canImport(UIKit)
@available(iOS 11.0, tvOS 11.0, *)
@available(watchOS, unavailable)
extension UIKit.UIColor {

    /// Initialize a `UIColor` with a color resource.
    convenience init(resource: ColorResource) {
#if !os(watchOS)
        self.init(named: resource.name, in: resource.bundle, compatibleWith: nil)!
#else
        self.init()
#endif
    }

}

@available(iOS 11.0, tvOS 11.0, *)
@available(watchOS, unavailable)
extension UIKit.UIImage {

    /// Initialize a `UIImage` with an image resource.
    convenience init(resource: ImageResource) {
#if !os(watchOS)
        self.init(named: resource.name, in: resource.bundle, compatibleWith: nil)!
#else
        self.init()
#endif
    }

}
#endif";

const BACK_SWIFTUI: &str = "#if canImport(SwiftUI)
@available(iOS 13.0, macOS 10.15, tvOS 13.0, watchOS 6.0, *)
extension SwiftUI.Color {

    /// Initialize a `Color` with a color resource.
    init(_ resource: ColorResource) {
        self.init(resource.name, bundle: resource.bundle)
    }

}

@available(iOS 13.0, macOS 10.15, tvOS 13.0, watchOS 6.0, *)
extension SwiftUI.Image {

    /// Initialize an `Image` with an image resource.
    init(_ resource: ImageResource) {
        self.init(resource.name, bundle: resource.bundle)
    }

}
#endif";

/// `flag`: --generate-swift-asset-symbol-extensions; without it a section of extensions is written only for the
/// assets of catalogs that turn them on
fn swift_file(assets: &[Asset], back: bool, flag: bool, k: Kits) -> String {
    let f = if back { &BACK } else { &NEW };
    // without the extensions, thinnable assets have no initializer to use
    let shown = |kinds: &[Kind], extension: bool| tree(assets.iter().filter(|a| kinds.contains(&a.kind) && if extension { a.ext } else { a.ext || !a.thin }));
    let (colors, images) = (shown(&[Kind::Color], false), shown(&[Kind::Image, Kind::Symbol], false));
    let ext = flag || assets.iter().any(|a| a.ext);
    let mut o = String::from("import Foundation\n");
    for (on, kit) in [(k.appkit, "AppKit"), (k.uikit, "UIKit"), (k.swiftui, "SwiftUI")] {
        if on && (ext || back) {
            let _ = writeln!(o, "#if canImport({kit})\nimport {kit}\n#endif");
        }
    }
    o.push_str("#if canImport(DeveloperToolsSupport)\nimport DeveloperToolsSupport\n#endif\n\n#if SWIFT_PACKAGE\nprivate let resourceBundle = Foundation.Bundle.module\n#else\nprivate class ResourceBundleClass {}\nprivate let resourceBundle = Foundation.Bundle(for: ResourceBundleClass.self)\n#endif\n\n");
    for (mark, avail, ty, items) in [("Color", f.res_color, f.color_ty, &colors), ("Image", f.res_image, f.image_ty, &images)] {
        let _ = write!(o, "// MARK: - {mark} Symbols -\n\n{avail}\nextension {ty} {{\n\n");
        resource_items(&mut o, items, ty, "    ");
        o.push_str("}\n\n");
    }
    if ext {
        let (ext_colors, ext_images) = (shown(&[Kind::Color], true), shown(&[Kind::Image, Kind::Symbol], true));
        let (with_colors, with_images) = (flag || !ext_colors.is_empty(), flag || !ext_images.is_empty());
        if with_colors {
            o.push_str("// MARK: - Color Symbol Extensions -\n\n");
        }
        if k.appkit && with_colors {
            let _ = write!(o, "#if canImport(AppKit)\n{}\n@available(macCatalyst, unavailable)\nextension AppKit.NSColor {{\n\n", f.appkit_color);
            extension_items(&mut o, &ext_colors, "AppKit.NSColor", "NSColor", Some(MAC_GUARD), &[], "    ");
            o.push_str("}\n#endif\n\n");
        }
        if k.uikit && with_colors {
            let _ = write!(o, "#if canImport(UIKit)\n{}\n@available(watchOS, unavailable)\nextension UIKit.UIColor {{\n\n", f.uikit);
            extension_items(&mut o, &ext_colors, "UIKit.UIColor", "UIColor", Some(WATCH_GUARD), &[], "    ");
            o.push_str("}\n#endif\n\n");
        }
        if k.swiftui && with_colors {
            let _ = write!(o, "#if canImport(SwiftUI)\n{}\nextension SwiftUI.Color {{\n\n", f.swiftui);
            extension_items(&mut o, &ext_colors, "SwiftUI.Color", "Color", None, &[], "    ");
            let _ = write!(o, "}}\n\n{}\nextension SwiftUI.ShapeStyle where Self == SwiftUI.Color {{\n\n", f.swiftui);
            extension_items(&mut o, &ext_colors, "SwiftUI.Color", "ShapeStyle", None, &[], "    ");
            o.push_str("}\n#endif\n\n");
        }
        if with_images {
            o.push_str("// MARK: - Image Symbol Extensions -\n\n");
        }
        if k.appkit && with_images {
            let _ = write!(o, "#if canImport(AppKit)\n{}\n@available(macCatalyst, unavailable)\nextension AppKit.NSImage {{\n\n", f.appkit_image);
            extension_items(&mut o, &ext_images, "AppKit.NSImage", "NSImage", Some(MAC_GUARD), &[], "    ");
            o.push_str("}\n#endif\n\n");
        }
        if k.uikit && with_images {
            let _ = write!(o, "#if canImport(UIKit)\n{}\n@available(watchOS, unavailable)\nextension UIKit.UIImage {{\n\n", f.uikit);
            extension_items(&mut o, &ext_images, "UIKit.UIImage", "UIImage", Some(WATCH_GUARD), &[], "    ");
            o.push_str("}\n#endif\n\n");
        }
        o.push_str("// MARK: - Thinnable Asset Support -\n\n");
        let color_check = ("AppKit.NSColor(named: NSColor.Name(thinnableName), bundle: bundle)", "UIKit.UIColor(named: thinnableName, in: bundle, compatibleWith: nil)");
        thinnable_name(&mut o, f.res_color, f.color_ty, k, color_check.0, color_check.1);
        if k.appkit && !colors.is_empty() {
            thinnable_resource(&mut o, &format!("#if canImport(AppKit)\n{}\n@available(macCatalyst, unavailable)\nextension AppKit.NSColor", f.appkit_color), f.color_ty, MAC_GUARD);
        }
        if k.uikit {
            thinnable_resource(&mut o, &format!("#if canImport(UIKit)\n{}\n@available(watchOS, unavailable)\nextension UIKit.UIColor", f.uikit), f.color_ty, WATCH_GUARD);
        }
        if k.swiftui {
            let a = swiftui_thinnable(&format!("{}\nextension SwiftUI.Color", f.swiftui), f.color_ty);
            let b = swiftui_thinnable(&format!("{}\nextension SwiftUI.ShapeStyle where Self == SwiftUI.Color", f.swiftui), f.color_ty);
            let _ = write!(o, "#if canImport(SwiftUI)\n{a}\n\n{b}\n#endif\n\n");
        }
        let image_check = ("bundle.image(forResource: NSImage.Name(thinnableName))", "UIKit.UIImage(named: thinnableName, in: bundle, compatibleWith: nil)");
        thinnable_name(&mut o, f.res_image, f.image_ty, k, image_check.0, image_check.1);
        if k.appkit && !images.is_empty() {
            thinnable_resource(&mut o, &format!("#if canImport(AppKit)\n{}\n@available(macCatalyst, unavailable)\nextension AppKit.NSImage", f.appkit_image), f.image_ty, MAC_GUARD);
        }
        if k.uikit {
            thinnable_resource(&mut o, &format!("#if canImport(UIKit)\n{}\n@available(watchOS, unavailable)\nextension UIKit.UIImage", f.uikit), f.image_ty, WATCH_GUARD);
        }
    }
    if back {
        let mut blocks = vec!["// MARK: - Backwards Deployment Support -", BACK_TYPES];
        for (on, b) in [(k.appkit, BACK_APPKIT), (k.uikit, BACK_UIKIT), (k.swiftui, BACK_SWIFTUI)] {
            if on {
                blocks.push(b);
            }
        }
        o.push_str(&blocks.join("\n\n"));
    }
    o
}

// ------------------------------------------------------------------------------------------------ Objective-C, index

/// The assets in Objective-C's order: colors, images, symbol images, each by name (NSString order, the last path
/// component)
fn objc_list(assets: &[Asset]) -> Vec<&Asset> {
    let mut out = vec![];
    for k in [Kind::Color, Kind::Image, Kind::Symbol] {
        let mut v: Vec<&Asset> = assets.iter().filter(|a| a.kind == k).collect();
        v.sort_by(|a, b| objc_order(a.leaf(), b.leaf()));
        out.extend(v);
    }
    out
}

fn objc_file(assets: &[Asset], bundle: &str) -> String {
    let mut o = String::from("#import <Foundation/Foundation.h>\n\n#if __has_attribute(swift_private)\n#define AC_SWIFT_PRIVATE __attribute__((swift_private))\n#else\n#define AC_SWIFT_PRIVATE\n#endif\n\n");
    // (only with colors)
    if assets.iter().any(|a| a.kind == Kind::Color) {
        let _ = write!(o, "/// The resource bundle ID.\nstatic NSString * const ACBundleID AC_SWIFT_PRIVATE = @\"{bundle}\";\n\n");
    }
    let mut taken = HashSet::new();
    for a in objc_list(assets) {
        let k = a.kind.word();
        match objc_symbol(prefix(a.kind), &a.name) {
            None => {
                let _ = write!(o, "#warning The \"{}\" {k} asset name resolves to an empty symbol. Try renaming the asset.\n\n", a.name);
            }
            Some(s) if !taken.insert(s.clone()) => {
                let _ = write!(o, "#warning The \"{}\" {k} asset name resolves to the symbol \"{s}\" which already exists. Try renaming the asset.\n\n", a.name);
            }
            Some(s) => {
                let _ = write!(o, "/// The \"{}\" asset catalog {k} resource.\nstatic NSString * const {s} AC_SWIFT_PRIVATE = @\"{}\";\n\n", a.name, a.name);
            }
        }
    }
    o.push_str("#undef AC_SWIFT_PRIVATE\n");
    o
}

/// The symbol index plist (plistlib's layout)
fn index_file(assets: &[Asset]) -> String {
    use super::pyplist::V;
    let list = objc_list(assets);
    let top = [("colors", Kind::Color), ("images", Kind::Image), ("symbols", Kind::Symbol)].map(|(key, kind)| {
        let entries = list.iter().filter(|a| a.kind == kind).filter_map(|a| {
            let objc = objc_symbol(prefix(a.kind), a.leaf())?;
            let fields = [("catalogPath", a.catalog.clone()), ("objcSymbol", objc), ("relativePath", a.rel.clone()), ("swiftSymbol", escaped(&swift_symbol(a.leaf(), true)))];
            Some(V::Dict(fields.into_iter().map(|(k, v)| (k.to_string(), V::Str(v))).collect()))
        });
        (key.to_string(), V::Array(entries.collect()))
    });
    String::from_utf8(super::pyplist::xml(&V::Dict(top.into())).unwrap_or_default()).unwrap_or_default()
}

// ------------------------------------------------------------------------------------------------ the tool

/// actool's options that take no value (the rest take one; a word that is no option's is an input)
const FLAGS: &[&str] = &["--notices", "--warnings", "--errors", "--compress-pngs", "--include-all-app-icons", "--skip-app-store-deployment", "--include-sticker-content"];

/// The symbol files of a GenerateAssetSymbols call; None for any other call (tools/dev/actool runs it)
fn generate(args: &[String]) -> Result<Option<String>> {
    let (mut inputs, mut opts): (Vec<&str>, Vec<(&str, &str)>) = (vec![], vec![]);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a.starts_with("--") && !FLAGS.contains(&a) {
            opts.push((a, args.get(i + 1).map_or("", |s| s.as_str())));
            i += 1;
        } else if !a.starts_with("--") {
            inputs.push(a);
        }
        i += 1;
    }
    let opt = |k: &str| opts.iter().find(|(o, _)| *o == k).map(|(_, v)| *v);
    let outs = ["--generate-asset-symbol-index", "--generate-objc-asset-symbols", "--generate-swift-asset-symbols"].map(opt);
    let Some(bundle) = opt("--bundle-identifier").filter(|_| outs.iter().any(Option::is_some)) else { return Ok(None) };
    let plat = opt("--platform").unwrap_or_default();
    let platform = ["iphone", "appletv", "watch", "xr", "macosx"].into_iter().find(|p| plat.starts_with(p)).with_context(|| format!("actool: unknown --platform {plat:?}"))?;
    let t = Target { platform: platform.into(), devices: opts.iter().filter(|(o, _)| *o == "--target-device").map(|(_, v)| v.to_string()).collect() };
    // a name in two catalogs: the first catalog's by path
    let mut catalogs: Vec<&str> = inputs.into_iter().filter(|c| c.ends_with(".xcassets")).collect();
    catalogs.sort();
    let mut assets: Vec<Asset> = vec![];
    let flag = opt("--generate-swift-asset-symbol-extensions") != Some("NO");
    for c in catalogs {
        let mut found = vec![];
        walk(Path::new(c), ".", &[], false, c, &t, &mut found);
        // a catalog's own setting wins over the flag (a folder's is ignored)
        let own = match contents(Path::new(c))["properties"]["generate-swift-asset-symbol-extensions"].as_str() {
            Some("enabled") => true,
            Some("disabled") => false,
            _ => flag,
        };
        found.iter_mut().for_each(|a| a.ext = own);
        found.retain(|a| !assets.iter().any(|b| b.kind == a.kind && b.name == a.name));
        assets.extend(found);
    }
    let version: Vec<u32> = opt("--minimum-deployment-target").unwrap_or("0").split('.').map(|p| p.parse().unwrap_or(0)).collect();
    let first = match platform {
        "iphone" | "appletv" => 17,
        "watch" => 10,
        "macosx" => 14,
        _ => 0,
    };
    let needs_back = version.first().copied().unwrap_or(0) < first;
    let back = match opt("--generate-asset-symbol-backwards-deployment-support") {
        None => Some(needs_back),
        Some("YES") => Some(true),
        Some(_) => (!needs_back).then_some(false),
    };
    let kits: Vec<&str> = opts.iter().filter(|(o, _)| *o == "--generate-asset-symbol-framework-support").map(|(_, v)| *v).collect();
    let has = |k: &str| kits.contains(&k);
    let any = ["AppKit", "UIKit", "SwiftUI"].iter().any(|k| has(k));
    let k = Kits { appkit: !any || has("AppKit"), uikit: !any || has("UIKit"), swiftui: !any || has("SwiftUI") };
    let texts = [index_file(&assets), objc_file(&assets, bundle), back.map(|b| swift_file(&assets, b, flag, k)).unwrap_or_default()];
    let mut written = vec![];
    for (path, text) in outs.iter().zip(texts) {
        if let Some(p) = path {
            std::fs::write(p, text).with_context(|| format!("actool: {p}"))?;
            written.push(*p);
        }
    }
    written.sort();
    Ok(Some(format!("/* com.apple.actool.compilation-results */\n{}\n", written.iter().map(|p| format!("{p}\n")).collect::<String>())))
}

/// `x86sim tool actool`
pub fn run(argv: Vec<OsString>) -> Result<i32> {
    let args = super::tools::strings(argv.clone());
    if let Some(out) = generate(&args)? {
        print!("{out}");
        return Ok(0);
    }
    use std::os::unix::process::CommandExt;
    let actool = super::setup::sdk::actool_bin();
    anyhow::ensure!(actool.is_file(), "actool: {} is not built (x86sim dev setup sdk)", actool.display());
    let e = std::process::Command::new(&actool).args(argv).exec();
    anyhow::bail!("{}: {e}", actool.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Xcode 27.2's actool on the Mac (symbols for watchsimulator / iphonesimulator / xrsimulator): a watch, CarPlay or
    /// Vision Pro image at an explicit 1x gets no symbol, one without a scale (single-scale) does
    #[test]
    fn single_scale_images_count() {
        let t = |platform: &str, device: &str| Target { platform: platform.into(), devices: vec![device.into()] };
        let set = |idiom: &str, scale: Option<&str>| {
            let mut e = serde_json::json!({"filename": "a.png", "idiom": idiom});
            if let Some(s) = scale {
                e["scale"] = s.into();
            }
            serde_json::json!({"images": [e]})
        };
        for (target, idiom) in [(t("watch", "watch"), "watch"), (t("iphone", "iphone"), "car"), (t("xr", "vision"), "vision")] {
            assert!(present(&set(idiom, None), "images", "filename", &target).is_some(), "{idiom} without a scale");
            assert!(present(&set(idiom, Some("1x")), "images", "filename", &target).is_none(), "{idiom} at 1x");
        }
        assert!(present(&set("watch", Some("2x")), "images", "filename", &t("watch", "watch")).is_some());
    }

    #[test]
    fn names() {
        for (name, swift, objc) in [
            ("PDF2PNG", "PDF_2_PNG", "ACColorName_PDF_2_PNG"),
            ("1stColor", "_1St", "ACColorName1StColor"),
            ("IDs", "iDs", "ACColorNameIDs"),
            ("HTTPSImage", "HTTPS", "ACColorNameHTTPSImage"),
            ("accentColorColor", "accent", "ACColorNameAccentColorColor"),
            ("MiXeD cAsE", "miXeDCAsE", "ACColorNameMiXeDCAsE"),
            ("3DModel", "_3DModel", "ACColorName3DModel"),
            ("Ünïcödé", "ünïcödé", "ACColorNamencd"),
        ] {
            assert_eq!(swift_symbol(name, true), swift, "{name}");
            assert_eq!(objc_symbol("ACColorName", name).unwrap(), objc, "{name}");
        }
        assert_eq!(swift_symbol("my space-ns", false), "MySpaceNs");
        assert_eq!(swift_symbol("123ns", false), "_123Ns");
        assert_eq!(swift_symbol("_", true), "");
    }

    /// Every case Xcode 27.2's actool ran on the Mac (fixtures/assetsym/mac: the probe catalogs, cases.txt), byte
    /// for byte: GeneratedAssetSymbols.swift, .h and -Index.plist
    #[test]
    fn apple_goldens() {
        let fx = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/dev/fixtures/assetsym");
        let probe = std::env::temp_dir().join(format!("x86sim-actool-{}/probe", std::process::id()));
        for line in std::fs::read_to_string(fx.join("catalogs.txt")).unwrap().lines() {
            let (dir, json) = line.split_once('\t').unwrap();
            std::fs::create_dir_all(probe.join(dir)).unwrap();
            std::fs::write(probe.join(dir).join("Contents.json"), json).unwrap();
        }
        let cases = std::fs::read_to_string(fx.join("mac/cases.txt")).unwrap();
        let mut failed = vec![];
        for row in std::fs::read_to_string(fx.join("golden.txt")).unwrap().lines() {
            let g: Vec<&str> = row.split(' ').collect();
            let case = cases.lines().find(|l| l.split('|').next() == Some(g[0])).unwrap();
            let f: Vec<&str> = case.split('|').collect();
            let out = probe.parent().unwrap().join(g[0]);
            std::fs::create_dir_all(&out).unwrap();
            let mut a: Vec<String> = f[7].split(' ').map(|c| format!("{}/{c}.xcassets", probe.display())).collect();
            a.extend(["--platform", f[1], "--minimum-deployment-target", f[3], "--bundle-identifier", "com.example.probe"].map(String::from));
            a.extend(f[2].split(' ').flat_map(|d| ["--target-device".to_string(), d.into()]));
            if f[4] != "-" {
                a.extend(["--generate-swift-asset-symbol-extensions".into(), f[4].into()]);
            }
            if f[5] != "-" {
                a.extend(f[5].split('+').flat_map(|k| ["--generate-asset-symbol-framework-support".to_string(), k.into()]));
            }
            if f[6] != "-" {
                a.extend(["--generate-asset-symbol-backwards-deployment-support".into(), f[6].into()]);
            }
            let files = ["GeneratedAssetSymbols.swift", "GeneratedAssetSymbols.h", "GeneratedAssetSymbols-Index.plist"];
            for (flag, file) in ["--generate-swift-asset-symbols", "--generate-objc-asset-symbols", "--generate-asset-symbol-index"].iter().zip(files) {
                a.extend([flag.to_string(), out.join(file).display().to_string()]);
            }
            generate(&a).unwrap().unwrap();
            for (file, golden) in files.iter().zip(&g[1..]) {
                let got = std::fs::read_to_string(out.join(file)).unwrap().replace(&probe.display().to_string(), "@PROBE@");
                if got != std::fs::read_to_string(fx.join("golden").join(golden)).unwrap() {
                    failed.push(format!("{} {file} (golden/{golden})", g[0]));
                }
            }
        }
        assert!(failed.is_empty(), "differ from Xcode's actool (outputs in {}):\n{}", probe.parent().unwrap().display(), failed.join("\n"));
        let _ = std::fs::remove_dir_all(probe.parent().unwrap());
    }
}
