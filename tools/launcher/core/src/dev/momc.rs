//! momc for Swift Build: Core Data models (.xcdatamodel / .xcdatamodeld) compiled to .momd bundles (one NSKeyedArchiver
//! .mom per version plus VersionInfo.plist) as Xcode 27.0's momc (tool version 25249) writes them, with the same archive
//! keys and `note:` / `warning:` lines (bytes as the Python original wrote them: plistlib's layout, pyplist.rs); and
//! `--action generate` classes as Xcode 27.2's momc writes them: Swift, or Objective-C .h/.m when the model's
//! sourceLanguage is Objective-C (--swift-version changes nothing).
use super::py::{repr_f64, repr_str};
use super::pyplist::V;
use super::pypath::abspath;
use super::xmltree::El;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// An index element: (property, ascending)
type IndexPart = (Option<String>, bool);
/// An archive node: (class, fields)
type Node = (&'static str, Vec<(&'static str, B)>);
/// A predicate parser step: the node and the next token
type Parse = fn(&[Tok], usize) -> R<(B, usize)>;

const FULL_NAME: &str = "Joshua Warren"; // Apple's generated header carries the account's full name
const USAGE: &str = "usage: momc --sdkroot=<path> [--appletvos-deployment-target] [--driverkit-deployment-target] [--iphoneos-deployment-target] [--macosx-deployment-target] [--watchos-deployment-target] [--xros-deployment-target] [--action <compile|generate>] [--module <module>] [--swift-version <swift_version>][--print-diagnostic-categories] [--no-warnings] [--no-inverse-relationship-warnings] [--no-max-property-count-warnings] [--no-delete-rule-warnings] [--dump-models] [--dry-run] source destination";

/// NSAttributeType numbers as Xcode 27 momc writes them
const ATTR_TYPES: &str = "Integer 16=100,Integer 32=200,Integer 64=300,Decimal=400,Double=500,Float=600,String=700,Boolean=800,Date=900,Binary=1000,UUID=1100,URI=1200,Transformable=1800";

fn attr_class(t: i64) -> Option<&'static str> {
    Some(match t {
        100 | 200 | 300 | 500 | 600 | 800 => "NSNumber",
        400 => "NSDecimalNumber",
        700 => "NSString",
        900 => "NSDate",
        1000 => "NSData",
        1100 => "NSUUID",
        1200 => "NSURL",
        _ => return None,
    })
}

fn class_chain(kind: &str) -> &'static [&'static str] {
    match kind {
        "model" => &["NSManagedObjectModel", "NSObject"],
        "entity" => &["NSEntityDescription", "NSObject"],
        "attr" => &["NSAttributeDescription", "NSPropertyDescription", "NSObject"],
        "rel" => &["NSRelationshipDescription", "NSPropertyDescription", "NSObject"],
        "fetchrequest" => &["NSFetchRequest", "NSPersistentStoreRequest", "NSObject"],
        "index" => &["NSFetchIndexDescription", "NSObject"],
        "indexel" => &["NSFetchIndexElementDescription", "NSObject"],
        "comp" => &["NSComparisonPredicate", "NSPredicate", "NSObject"],
        "compoundpred" => &["NSCompoundPredicate", "NSPredicate", "NSObject"],
        "eqop" => &["NSEqualityPredicateOperator", "NSPredicateOperator", "NSObject"],
        "cmpop" => &["NSComparisonPredicateOperator", "NSPredicateOperator", "NSObject"],
        "keypath" => &["NSKeyPathExpression", "NSFunctionExpression", "NSExpression", "NSObject"],
        "self" => &["NSSelfExpression", "NSExpression", "NSObject"],
        "keyspec" => &["NSKeyPathSpecifierExpression", "NSExpression", "NSObject"],
        "variable" => &["NSVariableExpression", "NSExpression", "NSObject"],
        "constant" => &["NSConstantValueExpression", "NSExpression", "NSObject"],
        "date" => &["NSDate", "NSObject"],
        "decimal" => &["NSDecimalNumberPlaceholder", "NSDecimalNumber", "NSNumber", "NSValue", "NSObject"],
        "mdict" => &["NSMutableDictionary", "NSDictionary", "NSObject"],
        "dict" => &["NSDictionary", "NSObject"],
        "marray" => &["NSMutableArray", "NSArray", "NSObject"],
        "array" => &["NSArray", "NSObject"],
        _ => &["NSSet", "NSObject"],
    }
}

/// How the tool stops: `error:` (die) or a failure the original did not handle (a traceback)
enum Stop {
    Die(String),
    Crash(String),
}

type R<T> = Result<T, Stop>;

fn die<T>(m: impl Into<String>) -> R<T> {
    Err(Stop::Die(m.into()))
}

fn crash<T>(m: impl Into<String>) -> R<T> {
    Err(Stop::Crash(m.into()))
}

fn s(v: Option<&str>) -> String {
    v.unwrap_or("None").to_string()
}

// ---------------------------------------------------------------- the model

/// A default value: ('bool', b) / ('string', s) / ('decimal', s) / ('float', f) / ('number', n) / ('date', f)
#[derive(Clone)]
enum Default {
    Bool(bool),
    Str(&'static str, String),
    Float(&'static str, f64),
    Number(i64),
}

impl Default {
    fn repr(&self) -> String {
        match self {
            Default::Bool(b) => format!("('bool', {})", if *b { "True" } else { "False" }),
            Default::Str(k, v) => format!("('{k}', {})", repr_str(v)),
            Default::Float(k, v) => format!("('{k}', {})", repr_f64(*v)),
            Default::Number(n) => format!("('number', {n})"),
        }
    }
}

struct Attr {
    name: Option<String>,
    renaming: Option<String>,
    ty: i64,
    optional: bool,
    transient: bool,
    external: bool,
    /// usesScalarValueType; unset is scalar for numbers and Bool, an object for Date
    scalar: Option<bool>,
    transformer: Option<String>,
    custom_class: Option<String>,
    default: Option<Default>,
}

struct Rel {
    name: Option<String>,
    renaming: Option<String>,
    optional: bool,
    to_many: bool,
    ordered: bool,
    min_count: i64,
    max_count: i64,
    delete_rule: i64,
    dest: Option<String>,
    inverse_name: Option<String>,
    inverse_entity: Option<String>,
}

struct Entity {
    name: Option<String>,
    class_name: Option<String>,
    /// representedClassName is set: code generation writes files only for these
    represented: bool,
    abstract_: bool,
    hash_modifier: Option<String>,
    parent: Option<String>,
    codegen: Option<String>,
    user_info: Vec<(Option<String>, Option<String>)>,
    attrs: Vec<Attr>,
    rels: Vec<Rel>,
    indexes: Vec<(Option<String>, Vec<IndexPart>)>,
    unique: Vec<Vec<Option<String>>>,
}

struct Model {
    name: String,
    dir: PathBuf,
    identifier: String,
    /// sourceLanguage="Objective-C": code generation writes .h/.m (Swift otherwise, whatever --swift-version says)
    objc: bool,
    entities: Vec<Entity>,
    configurations: Vec<(Option<String>, Vec<Option<String>>)>,
    fetch_requests: Vec<(Option<String>, Option<String>, Option<String>)>,
}

fn own(v: Option<&str>) -> Option<String> {
    v.map(String::from)
}

/// A Python dict assignment: an existing key keeps its position and takes the new value
fn put<K: PartialEq, T>(d: &mut Vec<(K, T)>, k: K, v: T) {
    match d.iter_mut().find(|(x, _)| *x == k) {
        Some(slot) => slot.1 = v,
        None => d.push((k, v)),
    }
}

fn int(v: &str) -> R<i64> {
    super::py::int(v).map_or_else(|| crash(format!("invalid literal for int() with base 10: {}", repr_str(v))), Ok)
}

/// An integer attribute's default as Apple's momc reads it (NSString's integer value): leading spaces, a sign, the
/// digits up to the first other character; none is 0 (Moonlight's Integer 32 with defaultValueString="YES": 0)
fn ns_int(v: &str) -> i64 {
    let t = v.trim_start();
    let (neg, body) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let n = body.bytes().take_while(u8::is_ascii_digit).fold(0i64, |n, d| n.saturating_mul(10).saturating_add(i64::from(d - b'0')));
    if neg { -n } else { n }
}

fn attr_of(el: &El) -> R<Attr> {
    let name = own(el.get("name"));
    let Some(ty) = el.get("attributeType").and_then(|t| super::ib::xib::num(ATTR_TYPES, t)) else { return die(format!("{} must have a defined type", s(name.as_deref()))) };
    let mut default = match el.get("defaultValueString") {
        None => None,
        Some(v) => Some(match ty {
            800 => Default::Bool(v == "YES" || v == "true"),
            700 | 1800 => Default::Str("string", v.into()),
            400 => Default::Str("decimal", v.into()),
            500 | 600 => Default::Float("float", super::py::float(v).map_or_else(|| crash(format!("could not convert string to float: {}", repr_str(v))), Ok)?),
            _ => Default::Number(ns_int(v)),
        }),
    };
    if let Some(t) = el.get("defaultDateTimeInterval") {
        default = Some(Default::Float("date", super::py::float(t).map_or_else(|| crash(format!("could not convert string to float: {}", repr_str(t))), Ok)?));
    }
    Ok(Attr {
        renaming: own(el.get("elementID").filter(|e| !e.is_empty())).or(name.clone()),
        name,
        ty,
        optional: el.get("optional") == Some("YES"),
        transient: el.get("transient") == Some("YES"),
        external: el.get("allowsExternalBinaryDataStorage") == Some("YES"),
        scalar: el.get("usesScalarValueType").map(|v| v == "YES"),
        transformer: own(el.get("valueTransformerName")),
        custom_class: own(el.get("customClassName")),
        default,
    })
}

fn rel_of(el: &El) -> R<Rel> {
    let name = own(el.get("name"));
    let to_many = el.get("toMany") == Some("YES");
    let rule = el.get("deletionRule").unwrap_or("Nullify").to_lowercase();
    Ok(Rel {
        renaming: own(el.get("elementID").filter(|e| !e.is_empty())).or(name.clone()),
        name,
        optional: el.get("optional") == Some("YES"),
        to_many,
        ordered: el.get("ordered") == Some("YES"),
        min_count: int(el.get("minCount").unwrap_or("0"))?,
        max_count: int(el.get("maxCount").unwrap_or(if to_many { "0" } else { "1" }))?,
        delete_rule: match rule.as_str() {
            "no action" => 0,
            "cascade" => 2,
            "deny" => 3,
            _ => 1,
        },
        dest: own(el.get("destinationEntity")),
        inverse_name: own(el.get("inverseName")),
        inverse_entity: own(el.get("inverseEntity")),
    })
}

fn entity_of(el: &El) -> R<Entity> {
    let name = own(el.get("name"));
    let mut user_info: Vec<(Option<String>, Option<String>)> = vec![];
    for e in el.findall("userInfo/entry") {
        put(&mut user_info, own(e.get("key")), own(e.get("value")));
    }
    Ok(Entity {
        class_name: own(el.get("representedClassName").filter(|c| !c.is_empty())).or(name.clone()),
        represented: el.get("representedClassName").is_some_and(|c| !c.is_empty()),
        name,
        abstract_: el.get("isAbstract") == Some("YES"),
        hash_modifier: own(el.get("versionHashModifier")),
        parent: own(el.get("parentEntity")),
        codegen: own(el.get("codeGenerationType").filter(|c| !c.is_empty())),
        user_info,
        attrs: el.findall("attribute").into_iter().map(attr_of).collect::<R<_>>()?,
        rels: el.findall("relationship").into_iter().map(rel_of).collect::<R<_>>()?,
        indexes: el
            .findall("fetchIndex")
            .into_iter()
            .map(|i| (own(i.get("name")), i.findall("fetchIndexElement").iter().map(|e| (own(e.get("property")), e.get("order") != Some("descending"))).collect()))
            .collect(),
        unique: el.findall("uniquenessConstraints/uniquenessConstraint").into_iter().map(|u| u.findall("constraint").iter().map(|c| own(c.get("value"))).collect()).collect(),
    })
}

fn model_of(name: String, dir: PathBuf) -> R<Model> {
    let contents = dir.join("contents");
    let bytes = std::fs::read(&contents).map_err(|e| Stop::Crash(format!("{}: {e}", contents.display())))?;
    let root = super::xmltree::parse(&bytes).map_err(|e| Stop::Crash(format!("{e:?}")))?;
    let mut m = Model { name, dir, identifier: root.get("userDefinedModelVersionIdentifier").unwrap_or("").into(), objc: root.get("sourceLanguage") == Some("Objective-C"), entities: vec![], configurations: vec![], fetch_requests: vec![] };
    for el in &root.kids {
        match el.tag.as_str() {
            "entity" => m.entities.push(entity_of(el)?),
            "configuration" => m.configurations.push((own(el.get("name")), el.findall("memberEntity").iter().map(|e| own(e.get("name"))).collect())),
            "fetchRequest" => m.fetch_requests.push((own(el.get("name")), own(el.get("entity")), own(el.get("predicateString")))),
            _ => {}
        }
    }
    Ok(m)
}

/// pathlib's text of a path: empty and "." parts dropped
fn pathlib(p: &str) -> String {
    let abs = p.starts_with('/');
    let parts: Vec<&str> = p.split('/').filter(|x| !x.is_empty() && *x != ".").collect();
    let t = format!("{}{}", if abs { "/" } else { "" }, parts.join("/"));
    if t.is_empty() {
        ".".into()
    } else {
        t
    }
}

fn chop(s: &str, n: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    c[..c.len().saturating_sub(n)].iter().collect()
}

/// (base name, models in directory order, current version name)
fn load_input(path: &str) -> R<(String, Vec<Model>, String)> {
    let p = PathBuf::from(pathlib(path));
    let fname = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let suffix = Path::new(&fname).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    if suffix == ".xcdatamodeld" {
        let mut cur = None;
        let cv = p.join(".xccurrentversion");
        if cv.exists() {
            let v: plist::Value = plist::from_file(&cv).map_err(|e| Stop::Crash(format!("{}: {e}", cv.display())))?;
            cur = v.as_dictionary().and_then(|d| d.get("_XCCurrentVersionName")).and_then(|v| v.as_string()).filter(|c| !c.is_empty()).map(String::from);
        }
        let mut dirs = vec![];
        for e in std::fs::read_dir(&p).map_err(|e| Stop::Crash(format!("{}: {e}", p.display())))?.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir() && Path::new(&n).extension().is_some_and(|x| x == "xcdatamodel") {
                dirs.push((n, e.path()));
            }
        }
        if dirs.is_empty() {
            return die(format!("no model versions found in {path}"));
        }
        let cur = cur.unwrap_or_else(|| dirs[0].0.clone());
        let models = dirs.into_iter().map(|(n, d)| model_of(chop(&n, 12), PathBuf::from(pathlib(&d.to_string_lossy())))).collect::<R<Vec<_>>>()?;
        let cur_name = chop(&cur, 12);
        if !models.iter().any(|m| m.name == cur_name) {
            return die(format!("current version {} not found in {path}", repr_str(&cur)));
        }
        return Ok((chop(&fname, 13), models, cur_name));
    }
    if suffix == ".xcdatamodel" {
        let name = chop(&fname, 12);
        return Ok((name.clone(), vec![model_of(name.clone(), p)?], name));
    }
    die(format!("unknown input type: {path}"))
}

// ---------------------------------------------------------------- the archive

/// A value in an archived object's body, as the Python writer held it
#[derive(Clone)]
enum B {
    None,
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Bytes(Vec<u8>),
    /// a declared object, by key
    Ref(String),
    /// a scalar archived as an object (encodeObject), not inline
    Boxed(Box<B>),
    Node(&'static str, Vec<(&'static str, B)>),
    Arr(Vec<B>, bool),
    Set(Vec<B>),
    Dict(Vec<(B, B)>, bool),
}

fn opt(v: &Option<String>) -> B {
    v.clone().map_or(B::None, B::Str)
}

/// The NSKeyedArchiver writer: objects in the order the original appended them, UIDs shared where it shared the object
#[derive(Default)]
struct Writer {
    objects: Vec<Option<V>>,
    shared: HashMap<String, (u64, usize)>,
    nodes: HashMap<String, Node>,
    order: Vec<String>,
    ident: usize,
}

impl Writer {
    fn declare(&mut self, key: String, kind: &'static str, body: Vec<(&'static str, B)>) {
        self.nodes.insert(key.clone(), (kind, body));
        self.order.push(key);
    }

    fn fresh(&mut self) -> usize {
        self.ident += 1;
        self.ident
    }

    fn push(&mut self, v: V) -> u64 {
        self.objects.push(Some(v));
        self.objects.len() as u64 - 1
    }

    fn shared_uid(&mut self, key: String, make: impl FnOnce(&mut Self) -> V) -> V {
        if let Some(&(u, id)) = self.shared.get(&key) {
            return V::Uid(u, Some(id));
        }
        let v = make(self);
        let u = self.push(v);
        let id = self.fresh();
        self.shared.insert(key, (u, id));
        V::Uid(u, Some(id))
    }

    fn cls(&mut self, kind: &str) -> V {
        let chain = class_chain(kind);
        self.shared_uid(format!("cls:{kind}"), |_| V::Dict(vec![("$classname".into(), V::Str(chain[0].into())), ("$classes".into(), V::Array(chain.iter().map(|c| V::Str(c.to_string())).collect()))]))
    }

    fn emit(&mut self, mut fields: Vec<(String, V)>, kind: &str) -> V {
        let c = self.cls(kind);
        fields.push(("$class".into(), c));
        let u = self.push(V::Dict(fields));
        V::Uid(u, None)
    }

    fn uid(&mut self, v: &B) -> R<V> {
        Ok(match v {
            B::None => V::Uid(0, None),
            B::Ref(k) => match self.shared.get(&format!("decl:{k}")) {
                Some(&(u, id)) => V::Uid(u, Some(id)),
                None => return crash(format!("KeyError: {}", repr_str(k))),
            },
            B::Boxed(b) => {
                let (key, val) = match &**b {
                    B::Str(t) => (format!("box:str:{t}"), V::Str(t.clone())),
                    B::Int(i) => (format!("box:int:{i}"), V::Int(*i)),
                    B::Float(f) => (format!("box:float:{}", repr_f64(*f)), V::Real(*f)),
                    B::Bool(x) => (format!("box:bool:{x}"), V::Bool(*x)),
                    _ => unreachable!(),
                };
                self.shared_uid(key, |_| val)
            }
            B::Str(t) => self.shared_uid(format!("str:{t}"), |_| V::Str(t.clone())),
            B::Int(i) => V::Int(*i),
            B::Float(f) => V::Real(*f),
            B::Bool(x) => V::Bool(*x),
            B::Bytes(d) => V::Data(d.clone()),
            B::Arr(items, mutable) => {
                let objs = items.iter().map(|x| self.uid(x)).collect::<R<Vec<_>>>()?;
                self.emit(vec![("NS.objects".into(), V::Array(objs))], if *mutable { "marray" } else { "array" })
            }
            B::Set(items) => {
                let objs = items.iter().map(|x| self.uid(x)).collect::<R<Vec<_>>>()?;
                self.emit(vec![("NS.objects".into(), V::Array(objs))], "set")
            }
            B::Dict(items, mutable) => {
                let keys = items.iter().map(|(k, _)| self.uid(k)).collect::<R<Vec<_>>>()?;
                let vals = items.iter().map(|(_, x)| self.uid(x)).collect::<R<Vec<_>>>()?;
                self.emit(vec![("NS.keys".into(), V::Array(keys)), ("NS.objects".into(), V::Array(vals))], if *mutable { "mdict" } else { "dict" })
            }
            B::Node(kind, fields) => {
                let f = self.fields(fields)?;
                self.emit(f, kind)
            }
        })
    }

    /// A body's fields; equal keys keep the first position and the last value (a Python dict)
    fn fields(&mut self, body: &[(&'static str, B)]) -> R<Vec<(String, V)>> {
        let mut out: Vec<(String, V)> = vec![];
        for (k, x) in body {
            let v = self.uid(x)?;
            put(&mut out, k.to_string(), v);
        }
        Ok(out)
    }

    fn dump(mut self, root: &str) -> R<Vec<u8>> {
        self.objects.push(Some(V::Str("$null".into())));
        let order = std::mem::take(&mut self.order);
        let first = self.objects.len();
        for k in &order {
            self.objects.push(None);
            let u = self.objects.len() as u64 - 1;
            let id = self.fresh();
            self.shared.insert(format!("decl:{k}"), (u, id));
        }
        for (slot, k) in (first..).zip(&order) {
            let (kind, body) = self.nodes[k].clone();
            let mut f = self.fields(&body)?;
            let c = self.cls(kind);
            f.push(("$class".into(), c));
            self.objects[slot] = Some(V::Dict(f));
        }
        let top = self.uid(&B::Ref(root.into()))?;
        let doc = V::Dict(vec![
            ("$version".into(), V::Int(100000)),
            ("$archiver".into(), V::Str("NSKeyedArchiver".into())),
            ("$top".into(), V::Dict(vec![("root".into(), top)])),
            ("$objects".into(), V::Array(self.objects.into_iter().map(Option::unwrap).collect())),
        ]);
        Ok(super::pyplist::binary(&doc))
    }
}

fn prop_key(ent: &Option<String>, prop: &Option<String>) -> String {
    format!("prop:{}:{}", s(ent.as_deref()), s(prop.as_deref()))
}

fn ent_key(e: &Option<String>) -> String {
    format!("ent:{}", s(e.as_deref()))
}

fn default_value(a: &Attr) -> R<B> {
    Ok(match &a.default {
        None => B::None,
        Some(Default::Float("date", t)) => B::Node("date", vec![("NS.time", B::Float(*t))]),
        Some(Default::Str("decimal", v)) => {
            let neg = v.starts_with('-');
            let body = v.trim_start_matches(['+', '-']);
            let (whole, frac) = body.split_once('.').unwrap_or((body, ""));
            let frac = frac.trim_end_matches('0');
            let digits = format!("{}{frac}", if whole.is_empty() { "0" } else { whole });
            let mant: u128 = if whole.is_empty() && frac.is_empty() {
                0
            } else {
                match digits.parse::<u128>() {
                    Ok(m) if digits.bytes().all(|c| c.is_ascii_digit()) => m,
                    _ => return crash(format!("invalid literal for int() with base 10: {}", repr_str(&digits))),
                }
            };
            let bits = 128 - mant.leading_zeros() as i64;
            B::Node(
                "decimal",
                vec![
                    ("NS.mantissa", B::Bytes(mant.to_le_bytes().to_vec())),
                    ("NS.negative", B::Bool(neg)),
                    ("NS.exponent", B::Int(-(frac.chars().count() as i64))),
                    ("NS.length", B::Int(((bits + 15) / 16).max(1))),
                    ("NS.compact", B::Bool(true)),
                    ("NS.mantissa.bo", B::Int(1)),
                ],
            )
        }
        // NSNumber / NSString defaults go through encodeObject, like momc
        Some(Default::Bool(b)) => B::Boxed(Box::new(B::Bool(*b))),
        Some(Default::Str(_, v)) => B::Boxed(Box::new(B::Str(v.clone()))),
        Some(Default::Float(_, f)) => B::Boxed(Box::new(B::Float(*f))),
        Some(Default::Number(n)) => B::Boxed(Box::new(B::Int(*n))),
    })
}

fn mom(m: &Model, module: &str) -> R<Vec<u8>> {
    let mut w = Writer::default();
    for e in &m.entities {
        for a in &e.attrs {
            let mut body = vec![
                ("NSDefaultValue", default_value(a)?),
                ("_P", B::Int(241 + if a.optional { 2 } else { 0 } + if a.transient { 8 } else { 0 })),
                ("NSAttributeType", B::Int(a.ty)),
                (
                    "NSAttributeValueClassName",
                    if a.ty == 1800 && a.custom_class.as_deref().is_some_and(|c| !c.is_empty()) { opt(&a.custom_class) } else { attr_class(a.ty).map_or(B::None, |c| B::Str(c.into())) },
                ),
                ("NSEntity", B::Ref(ent_key(&e.name))),
                ("NSValueTransformerName", opt(&a.transformer)),
                ("NSPropertyName", opt(&a.name)),
                ("NSFlagsKey", B::Int(if a.external { 4 } else { 0 })),
                ("NSRenamingIdentifier", opt(&a.renaming)),
            ];
            if a.optional {
                body.push(("NSIsOptional", B::Bool(true)));
            }
            if a.transient {
                body.push(("NSIsTransient", B::Bool(true)));
            }
            w.declare(prop_key(&e.name, &a.name), "attr", body);
        }
        for r in &e.rels {
            let inv = m.entities.iter().filter(|x| x.name == r.inverse_entity).find_map(|x| x.rels.iter().find(|r2| r2.name == r.inverse_name));
            let mut body = vec![
                ("_P", B::Int(241 + if r.optional { 2 } else { 0 } + if r.ordered { 1024 } else { 0 })),
                ("NSDestinationEntity", B::Ref(ent_key(&r.dest))),
                ("NSEntity", B::Ref(ent_key(&e.name))),
                ("NSDeleteRule", B::Int(r.delete_rule)),
                ("NSInverseRelationship", if inv.is_some() { B::Ref(prop_key(&r.inverse_entity, &r.inverse_name)) } else { B::None }),
                ("_NSInverseRelationshipName", opt(&r.inverse_name)),
                ("NSMaxCount", B::Int(r.max_count)),
                ("NSMinCount", B::Int(r.min_count)),
                ("NSPropertyName", opt(&r.name)),
                ("NSRenamingIdentifier", opt(&r.renaming)),
                ("_NSDestinationEntityName", opt(&r.dest)),
            ];
            if r.optional {
                body.push(("NSIsOptional", B::Bool(true)));
            }
            if r.ordered {
                body.push(("NSIsOrdered", B::Bool(true)));
            }
            w.declare(prop_key(&e.name, &r.name), "rel", body);
        }
    }
    for e in &m.entities {
        for (ix, els) in &e.indexes {
            let ik = format!("idx:{}:{}", s(e.name.as_deref()), s(ix.as_deref()));
            for (j, (p, asc)) in els.iter().enumerate() {
                w.declare(
                    format!("idxel:{}:{}:{j}", s(e.name.as_deref()), s(ix.as_deref())),
                    "indexel",
                    vec![("NSPropertyName", opt(p)), ("NSFetchIndexElementType", B::Int(0)), ("NSFetchIndexDescription", B::Ref(ik.clone())), ("NSAscending", B::Bool(*asc))],
                );
            }
            let refs = (0..els.len()).map(|j| B::Ref(format!("idxel:{}:{}:{j}", s(e.name.as_deref()), s(ix.as_deref())))).collect();
            w.declare(ik, "index", vec![("NSIndexName", opt(ix)), ("NSPartialIndexPredicate", B::None), ("NSIndexElements", B::Arr(refs, false)), ("NSEntity", B::Ref(ent_key(&e.name)))]);
        }
    }
    let dict = |items: Vec<(Option<String>, B)>, mutable: bool| {
        let mut out = vec![];
        for (k, v) in items {
            put(&mut out, k, v);
        }
        B::Dict(out.into_iter().map(|(k, v)| (opt(&k), v)).collect(), mutable)
    };
    for e in &m.entities {
        // representedClassName ".X" is the current product module: momc puts --module in front when one is passed
        let Some(cn) = &e.class_name else { return crash("'NoneType' object has no attribute 'startswith'") };
        let cn = if cn.starts_with('.') && !module.is_empty() { format!("{module}{cn}") } else { cn.clone() };
        let mut body = vec![
            ("NSEntityName", opt(&e.name)),
            ("NSClassNameForEntity", B::Str(cn)),
            ("NSUserInfo", dict(e.user_info.iter().map(|(k, v)| (k.clone(), opt(v))).collect(), !e.user_info.is_empty())),
            ("NSSubentities", dict(m.entities.iter().filter(|x| x.parent == e.name).map(|x| (x.name.clone(), B::Ref(ent_key(&x.name)))).collect(), true)),
            ("NSVersionHashModifier", opt(&e.hash_modifier)),
            ("NSProperties", dict(e.attrs.iter().map(|a| &a.name).chain(e.rels.iter().map(|r| &r.name)).map(|n| (n.clone(), B::Ref(prop_key(&e.name, n)))).collect(), true)),
            ("NSRenamingIdentifier", opt(&e.name)),
            ("NSManagedObjectModel", B::Ref("model".into())),
            (
                "NSSuperentity",
                match &e.parent {
                    Some(p) if !p.is_empty() => B::Ref(ent_key(&e.parent.clone())),
                    _ => B::None,
                },
            ),
        ];
        if e.abstract_ {
            body.push(("NSIsAbstract", B::Bool(true)));
        }
        if !e.unique.is_empty() {
            body.push(("NSUniqueTuples", B::Arr(e.unique.iter().map(|t| B::Arr(t.iter().map(opt).collect(), true)).collect(), true)));
        }
        if !e.indexes.is_empty() {
            body.push(("NSFetchIndexDescriptions", B::Arr(e.indexes.iter().map(|(ix, _)| B::Ref(format!("idx:{}:{}", s(e.name.as_deref()), s(ix.as_deref())))).collect(), true)));
            body.push(("NSCompoundIndexes", B::Arr(e.indexes.iter().filter(|(_, els)| els.len() > 1).map(|(_, els)| B::Arr(els.iter().map(|(p, _)| opt(p)).collect(), true)).collect(), true)));
        }
        w.declare(ent_key(&e.name), "entity", body);
    }
    for (name, entity, pred) in &m.fetch_requests {
        let body = vec![
            ("NSSortDescriptors", B::None),
            ("NSValuesToFetch", B::None),
            ("NSPredicate", parse_predicate(pred.as_deref())?),
            ("NSEntity", B::Ref(ent_key(entity))),
            ("NSHasFetchRequestFlags", B::Bool(true)),
            ("NSFetchRequestFlags", B::Int(30)),
            ("NSResultType", B::Int(0)),
            ("NSValuesToGroupBy", B::None),
            ("NSHavingPredicate", B::None),
            ("NSFetchOffset", B::Int(0)),
            ("NSFetchLimit", B::Int(0)),
            ("NSBatchSize", B::Int(0)),
            ("NSRelationshipKeyPathsForPrefetching", B::None),
            ("NSAllocationType", B::Int(0)),
        ];
        w.declare(format!("fr:{}", s(name.as_deref())), "fetchrequest", body);
    }
    let mut body = vec![
        ("NSEntities", dict(m.entities.iter().map(|e| (e.name.clone(), B::Ref(ent_key(&e.name)))).collect(), true)),
        ("CDMCompilerToolVersion", B::Float(25249.0)),
        ("CDMCompilerXcodeVersion", B::Int(270000)),
        // the original's dict display named only the last fetch request (its loop variable)
        ("NSFetchRequestTemplates", m.fetch_requests.last().map_or(B::None, |(n, _, _)| dict(vec![(n.clone(), B::Ref(format!("fr:{}", s(n.as_deref()))))], true))),
        ("NSVersionIdentifiers", B::Set(vec![B::Str(m.identifier.clone())])),
    ];
    if !m.configurations.is_empty() {
        body.push(("NSConfigurations", dict(m.configurations.iter().map(|(n, members)| (n.clone(), B::Set(members.iter().map(|x| B::Ref(ent_key(x))).collect()))).collect(), true)));
    }
    w.declare("model".into(), "model", body);
    w.dump("model")
}

// ---------------------------------------------------------------- predicates

#[derive(Clone, PartialEq)]
enum Tok {
    Str(String),
    Var(String),
    Num(String),
    Op(String),
    Word(String),
    Lp,
    Rp,
}

impl Tok {
    fn text(&self) -> String {
        match self {
            Tok::Str(t) | Tok::Var(t) | Tok::Num(t) | Tok::Op(t) | Tok::Word(t) => t.clone(),
            Tok::Lp => "(".into(),
            Tok::Rp => ")".into(),
        }
    }
}

fn tokens(text: &str) -> R<Vec<Tok>> {
    static TOKEN: std::sync::LazyLock<regex_lite::Regex> =
        std::sync::LazyLock::new(|| regex_lite::Regex::new(r"^\s*(?:('(?:[^'\\]|\\.)*')|(\$[A-Za-z_]\w*)|(-?\d+(?:\.\d+)?)|(<=|>=|!=|==|<|>)|([A-Za-z_][A-Za-z0-9_]*)|(\()|(\)))").unwrap());
    let (mut pos, mut out) = (0, vec![]);
    while pos < text.len() {
        let Some(m) = TOKEN.captures(&text[pos..]) else {
            if !text[pos..].trim().is_empty() {
                return die(format!("unsupported predicate syntax near {}", repr_str(&text[pos..].chars().take(20).collect::<String>())));
            }
            break;
        };
        pos += m.get(0).unwrap().end();
        let g = |i: usize| m.get(i).map(|x| x.as_str().to_string());
        out.push(match (g(1), g(2), g(3), g(4), g(5), g(6)) {
            (Some(t), ..) => Tok::Str(t),
            (_, Some(t), ..) => Tok::Var(t),
            (_, _, Some(t), ..) => Tok::Num(t),
            (_, _, _, Some(t), ..) => Tok::Op(t),
            (_, _, _, _, Some(t), _) => Tok::Word(t),
            (_, _, _, _, _, Some(_)) => Tok::Lp,
            _ => Tok::Rp,
        });
    }
    Ok(out)
}

fn at(toks: &[Tok], i: usize) -> R<&Tok> {
    toks.get(i).map_or_else(|| crash("list index out of range"), Ok)
}

fn compound(kind: i64, parts: Vec<B>) -> B {
    B::Node("compoundpred", vec![("NSCompoundPredicateType", B::Int(kind)), ("NSSubpredicates", B::Arr(parts, false))])
}

fn parse_join(toks: &[Tok], i: usize, word: &str, kind: i64, next: Parse) -> R<(B, usize)> {
    let (node, mut i) = next(toks, i)?;
    let mut parts = vec![node];
    while toks.get(i) == Some(&Tok::Word(word.into())) {
        let (n2, j) = next(toks, i + 1)?;
        parts.push(n2);
        i = j;
    }
    Ok((if parts.len() == 1 { parts.pop().unwrap() } else { compound(kind, parts) }, i))
}

fn parse_or(toks: &[Tok], i: usize) -> R<(B, usize)> {
    parse_join(toks, i, "OR", 2, parse_and)
}

fn parse_and(toks: &[Tok], i: usize) -> R<(B, usize)> {
    parse_join(toks, i, "AND", 1, parse_not)
}

fn parse_not(toks: &[Tok], i: usize) -> R<(B, usize)> {
    if *at(toks, i)? == Tok::Word("NOT".into()) {
        let (inner, i) = parse_atom(toks, i + 1)?;
        return Ok((compound(0, vec![inner]), i));
    }
    parse_atom(toks, i)
}

fn parse_atom(toks: &[Tok], i: usize) -> R<(B, usize)> {
    if *at(toks, i)? == Tok::Lp {
        let (node, i) = parse_or(toks, i + 1)?;
        if *at(toks, i)? != Tok::Rp {
            return die("missing ) in predicate");
        }
        return Ok((node, i + 1));
    }
    let Tok::Word(val) = at(toks, i)? else { return die(format!("expected key path, got {}", repr_str(&toks[i].text()))) };
    let Some(Tok::Op(op)) = toks.get(i + 1) else { return die(format!("expected comparison operator after {}", repr_str(val))) };
    let rhs_tok = at(toks, i + 2)?;
    let lhs = B::Node(
        "keypath",
        vec![
            ("NSOperand", B::Node("self", vec![("NSExpressionType", B::Int(1))])),
            ("NSSelectorName", B::Str("valueForKey:".into())),
            ("NSExpressionType", B::Int(3)),
            ("NSArguments", B::Arr(vec![B::Node("keyspec", vec![("NSExpressionType", B::Int(10)), ("NSKeyPath", B::Str(val.clone()))])], true)),
        ],
    );
    let constant = |v: B| B::Node("constant", vec![("NSConstantValue", v), ("NSExpressionType", B::Int(0))]);
    let rhs = match rhs_tok {
        Tok::Var(v) => B::Node("variable", vec![("NSVariable", B::Str(v[1..].into())), ("NSExpressionType", B::Int(2))]),
        Tok::Str(v) => {
            let inner: Vec<char> = v.chars().collect();
            let (mut out, mut k) = (String::new(), 1);
            while k < inner.len() - 1 {
                if inner[k] == '\\' && k + 1 < inner.len() - 1 && inner[k + 1] != '\n' {
                    out.push(inner[k + 1]);
                    k += 2;
                } else {
                    out.push(inner[k]);
                    k += 1;
                }
            }
            constant(B::Str(out))
        }
        Tok::Num(n) if n.contains('.') => constant(B::Float(n.parse().unwrap())),
        Tok::Num(n) => constant(B::Int(n.parse().map_err(|_| Stop::Crash(format!("integer {n} out of range")))?)),
        t => match t.text().as_str() {
            "YES" | "true" | "TRUE" => constant(B::Bool(true)),
            "NO" | "false" | "FALSE" => constant(B::Bool(false)),
            "NIL" | "nil" | "NULL" | "null" => B::Node("constant", vec![("NSConstantValue", B::None), ("NSConstantValueClassName", B::None), ("NSExpressionType", B::Int(0))]),
            x => return die(format!("unsupported predicate constant {}", repr_str(x))),
        },
    };
    let (kind, fields): (&'static str, Vec<(&'static str, B)>) = match op.as_str() {
        "==" => ("eqop", vec![("NSModifier", B::Int(0)), ("NSNegate", B::Bool(false)), ("NSOptions", B::Int(0)), ("NSOperatorType", B::Int(4))]),
        "!=" => ("eqop", vec![("NSModifier", B::Int(0)), ("NSNegate", B::Bool(true)), ("NSOptions", B::Int(0)), ("NSOperatorType", B::Int(5))]),
        o => {
            let n = ["<", "<=", ">", ">="].iter().position(|x| *x == o).unwrap() as i64;
            ("cmpop", vec![("NSModifier", B::Int(0)), ("NSVariant", B::Int(n)), ("NSOptions", B::Int(0)), ("NSOperatorType", B::Int(n))])
        }
    };
    Ok((B::Node("comp", vec![("NSLeftExpression", lhs), ("NSRightExpression", rhs), ("NSPredicateOperator", B::Node(kind, fields))]), i + 3))
}

fn parse_predicate(text: Option<&str>) -> R<B> {
    let Some(text) = text.filter(|t| !t.is_empty()) else { return Ok(B::None) };
    let toks = tokens(text)?;
    let (node, rest) = parse_or(&toks, 0)?;
    if rest != toks.len() {
        return die(format!("unsupported predicate: {}", repr_str(text)));
    }
    Ok(node)
}

// ---------------------------------------------------------------- version hashes

/// An entity's version hash: computed the same way from the same inputs as the Core Data runtime recomputes it
fn entity_hash(m: &Model, e: &Entity, depth: usize) -> R<[u8; 32]> {
    if depth > 900 {
        return crash("maximum recursion depth exceeded");
    }
    let flag = |b: bool| if b { "1" } else { "0" };
    let mut parts = vec![s(e.name.as_deref()), s(e.class_name.as_deref()), flag(e.abstract_).into(), e.hash_modifier.clone().filter(|h| !h.is_empty()).unwrap_or_default(), s(e.name.as_deref())];
    let mut subs: Vec<Option<&String>> = m.entities.iter().filter(|x| x.parent == e.name).map(|x| x.name.as_ref()).collect();
    if subs.len() > 1 && subs.iter().any(Option::is_none) {
        return crash("'<' not supported between instances of 'NoneType' and 'str'");
    }
    subs.sort();
    for sub in subs {
        let child = m.entities.iter().rev().find(|x| x.name.as_ref() == sub).unwrap();
        parts.push(format!("subentity:{}:{}", s(sub.map(String::as_str)), crate::hex(&entity_hash(m, child, depth + 1)?)));
    }
    let or = |v: &Option<String>| v.clone().filter(|x| !x.is_empty()).unwrap_or_default();
    for a in &e.attrs {
        parts.push(format!(
            "attr:{}:{}:{}:{}:{}:{}:{}:{}",
            s(a.name.as_deref()),
            a.ty,
            flag(a.optional),
            flag(a.transient),
            flag(a.external),
            a.default.as_ref().map_or("None".into(), Default::repr),
            or(&a.transformer),
            or(&a.custom_class)
        ));
    }
    for r in &e.rels {
        parts.push(format!(
            "rel:{}:{}:{}.{}:{}:{}:{}:{}:{}:{}",
            s(r.name.as_deref()),
            s(r.dest.as_deref()),
            s(r.inverse_entity.as_deref()),
            or(&r.inverse_name),
            flag(r.to_many),
            flag(r.ordered),
            r.min_count,
            r.max_count,
            r.delete_rule,
            flag(r.optional)
        ));
    }
    for t in &e.unique {
        let Some(t) = t.iter().cloned().collect::<Option<Vec<_>>>() else { return crash("sequence item: expected str instance, NoneType found") };
        parts.push(format!("unique:{}", t.join(",")));
    }
    Ok(Sha256::digest(parts.join("\n").as_bytes()).into())
}

fn checksum(m: &Model) -> R<String> {
    let mut lines = vec![];
    for e in &m.entities {
        lines.push(format!("{}:{}", s(e.name.as_deref()), crate::hex(&entity_hash(m, e, 0)?)));
    }
    let payload = format!("{}\n{}\n{}", m.name, m.identifier, lines.join("\n"));
    Ok(base64::engine::general_purpose::STANDARD.encode(Sha256::digest(payload.as_bytes())))
}

// ---------------------------------------------------------------- command line

struct Opts {
    action: String,
    module: String,
    dry_run: bool,
    no_warnings: bool,
    input: String,
    dest: String,
}

/// The options; Err is the exit status after usage or help
fn parse_args(argv: &[String]) -> Result<Opts, i32> {
    let mut o = Opts { action: "compile".into(), module: String::new(), dry_run: false, no_warnings: false, input: String::new(), dest: String::new() };
    let mut pos = vec![];
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--help" {
            println!("{USAGE}");
            return Err(0);
        }
        if a == "--version" || a == "-version" {
            eprintln!("{USAGE}"); // Apple's momc prints its usage and exits 1
            return Err(1);
        }
        if ["--action", "--module", "--swift-version", "--sdkroot"].contains(&a) || (a.starts_with("--") && a.ends_with("-deployment-target")) {
            let val = match a.split_once('=') {
                Some((_, v)) => v.to_string(),
                None => {
                    let Some(v) = argv.get(i + 1) else {
                        eprintln!("{USAGE}");
                        return Err(1);
                    };
                    i += 1;
                    v.clone()
                }
            };
            match a {
                "--action" => o.action = val,
                "--module" => o.module = val,
                _ => {}
            }
        } else if a == "--dry-run" {
            o.dry_run = true;
        } else if a == "--no-warnings" {
            o.no_warnings = true;
        } else if !a.starts_with('-') {
            pos.push(a.to_string());
        }
        i += 1;
    }
    let [input, dest] = &pos[..] else {
        eprintln!("{USAGE}");
        return Err(1);
    };
    (o.input, o.dest) = (input.clone(), dest.clone());
    Ok(o)
}

fn write(p: &Path, data: &[u8]) -> R<()> {
    std::fs::write(p, data).map_err(|e| Stop::Crash(format!("{}: {e}", p.display())))
}

fn compile(o: &Opts) -> R<()> {
    let (name, models, cur) = load_input(&o.input)?;
    // a destination named .momd is the bundle itself (CocoaPods' resource script: `momc X.xcdatamodeld
    // App.app/X.momd`), in a folder that must exist; any other is the folder the bundle goes in (Xcode 27.2's momc)
    let bundle = o.dest.ends_with(".momd");
    let (folder, file) = if bundle {
        let p = Path::new(&o.dest);
        let parent = p.parent().filter(|x| !x.as_os_str().is_empty()).unwrap_or(Path::new("."));
        (parent.to_path_buf(), p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
    } else {
        (Path::new(&o.dest).to_path_buf(), format!("{name}.momd"))
    };
    if !folder.is_dir() {
        eprintln!(
            "{}: error: Could not create bundle folder at '{}' (Error Domain=NSCocoaErrorDomain Code=4 The file \u{201c}{file}\u{201d} doesn\u{2019}t exist.) [0]",
            o.input,
            abspath(&folder.join(&file).to_string_lossy())
        );
        return Err(Stop::Die(String::new()));
    }
    let outdir = folder.join(&file);
    if !outdir.is_dir() {
        std::fs::create_dir(&outdir).map_err(|e| Stop::Crash(format!("{}: {e}", outdir.display())))?;
    }
    let (mut hashes, mut sums) = (vec![], vec![]);
    let mut warned: Vec<String> = vec![];
    for m in &models {
        write(&outdir.join(format!("{}.mom", m.name)), &mom(m, &o.module)?)?;
        let mut h = vec![];
        for e in &m.entities {
            put(&mut h, s(e.name.as_deref()), V::Data(entity_hash(m, e, 0)?.to_vec()));
        }
        put(&mut hashes, m.name.clone(), V::Dict(h));
        let sum = checksum(m)?;
        eprintln!("{}: note: Model {} version checksum: {sum}", o.input, m.name);
        put(&mut sums, m.name.clone(), V::Str(sum));
        // momc emits each distinct warning once per compile
        let vd = m.dir.to_string_lossy().into_owned();
        let mut warn = |prop: String, msg: String| {
            if !o.no_warnings && !warned.contains(&msg) {
                eprintln!("{vd}:{prop}: warning: {msg} [2]");
                warned.push(msg);
            }
        };
        for e in &m.entities {
            let en = s(e.name.as_deref());
            for a in &e.attrs {
                if a.ty == 1800 && a.transformer.as_deref().is_none_or(str::is_empty) {
                    let p = format!("{en}.{}", s(a.name.as_deref()));
                    warn(p.clone(), format!("{p} is using a nil or insecure value transformer. Please switch to NSSecureUnarchiveFromDataTransformerName or a custom NSValueTransformer subclass of NSSecureUnarchiveFromDataTransformer"));
                }
            }
            for r in &e.rels {
                if r.inverse_name.as_deref().is_none_or(str::is_empty) {
                    let p = format!("{en}.{}", s(r.name.as_deref()));
                    warn(p.clone(), format!("{p} should have an inverse"));
                }
            }
        }
    }
    let info = V::Dict(vec![
        ("NSManagedObjectModel_VersionChecksums".into(), V::Dict(sums)),
        ("NSManagedObjectModel_VersionHashes".into(), V::Dict(hashes)),
        ("NSManagedObjectModel_CurrentVersionName".into(), V::Str(cur)),
    ]);
    write(&outdir.join("VersionInfo.plist"), &super::pyplist::binary(&info))
}

// ---------------------------------------------------------------- code generation

/// A number or Bool is a scalar unless usesScalarValueType="NO"; a Date only with "YES"
fn num_scalar(a: &Attr) -> bool {
    a.scalar != Some(false)
}

fn date_scalar(a: &Attr) -> bool {
    a.scalar == Some(true)
}

/// A Transformable's customClassName as written, NSObject without one
fn tf_raw(a: &Attr) -> String {
    a.custom_class.clone().filter(|c| !c.is_empty()).unwrap_or("NSObject".into())
}

/// A Transformable's class in generated code: without its module (`Tm.T`: `T`)
fn tf_class(a: &Attr) -> String {
    tf_raw(a).rsplit('.').next().unwrap().to_string()
}

fn swift_type(a: &Attr) -> String {
    let opt_num = |t: &str| if num_scalar(a) { t.to_string() } else { "NSNumber?".into() };
    match a.ty {
        700 => "String?".into(),
        800 => opt_num("Bool"),
        100 => opt_num("Int16"),
        200 => opt_num("Int32"),
        300 => opt_num("Int64"),
        600 => opt_num("Float"),
        500 => opt_num("Double"),
        400 => "NSDecimalNumber?".into(),
        900 => (if date_scalar(a) { "TimeInterval" } else { "Date?" }).into(),
        1000 => "Data?".into(),
        1100 => "UUID?".into(),
        1200 => "URL?".into(),
        _ => format!("{}?", tf_class(a)),
    }
}

/// An attribute's ObjC property declaration
fn objc_property(a: &Attr) -> String {
    let scalar = match a.ty {
        100 => "int16_t",
        200 => "int32_t",
        300 => "int64_t",
        500 => "double",
        600 => "float",
        800 => "BOOL",
        900 => "NSTimeInterval",
        _ => "",
    };
    let name = s(a.name.as_deref());
    if !scalar.is_empty() && if a.ty == 900 { date_scalar(a) } else { num_scalar(a) } {
        return format!("@property (nonatomic) {scalar} {name};");
    }
    let (attr, class) = match a.ty {
        100 | 200 | 300 | 500 | 600 | 800 => ("copy", "NSNumber".into()),
        900 => ("copy", "NSDate".into()),
        400 => ("copy", "NSDecimalNumber".into()),
        700 => ("copy", "NSString".into()),
        1000 => ("retain", "NSData".into()),
        1100 => ("copy", "NSUUID".into()),
        1200 => ("copy", "NSURL".into()),
        _ => ("retain", tf_class(a)),
    };
    format!("@property (nullable, nonatomic, {attr}) {class} *{name};")
}

/// The class's name without its module (`Mod.Dotted`, `.Mod`); generated file names use it
fn short_class(e: &Entity) -> String {
    s(e.class_name.as_deref()).rsplit('.').next().unwrap().to_string()
}

fn header(fname: &str) -> String {
    let t = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!(
        "//\n//  {fname}\n//  \n//\n//  Created by {FULL_NAME} on {}/{}/{:02}.\n//\n//  This file was automatically generated and should not be edited.\n//\n\n",
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_year % 100
    )
}

fn by_name<'m>(m: &'m Model, name: &Option<String>) -> R<&'m Entity> {
    m.entities.iter().rev().find(|e| e.name == *name).map_or_else(|| crash(format!("KeyError: {}", s(name.as_deref()))), Ok)
}

/// A relationship's destination class: NSManagedObject for an entity without representedClassName
fn dest_class(m: &Model, r: &Rel) -> R<String> {
    let d = by_name(m, &r.dest)?;
    Ok(if d.represented { short_class(d) } else { "NSManagedObject".into() })
}

/// A to-many relationship's name with its first letter upper-cased (accessor names)
fn cap_name(r: &Rel) -> R<String> {
    let Some(name) = r.name.clone().filter(|n| !n.is_empty()) else { return crash("'NoneType' object is not subscriptable") };
    let mut ch = name.chars();
    Ok(ch.next().map(|c| c.to_uppercase().collect::<String>() + ch.as_str()).unwrap_or_default())
}

fn swift_properties(m: &Model, e: &Entity) -> R<String> {
    let n = short_class(e);
    // the modules of module-qualified destination and Transformable classes
    let mut classes: Vec<String> = e.attrs.iter().filter(|a| a.ty == 1800).map(tf_raw).collect();
    for r in &e.rels {
        let d = by_name(m, &r.dest)?;
        if d.represented {
            classes.push(s(d.class_name.as_deref()));
        }
    }
    let mut modules: Vec<&str> = classes.iter().filter_map(|c| c.split_once('.')).map(|(m, _)| m).filter(|m| !m.is_empty()).collect();
    modules.sort();
    modules.dedup();
    let imports = if modules.is_empty() { "\n".into() } else { modules.iter().map(|m| format!("import {m}\n")).collect::<String>() };
    let mut out = format!("public import Foundation\npublic import CoreData\n{imports}\npublic typealias {n}CoreDataPropertiesSet = NSSet\n\nextension {n} {{\n\n    @nonobjc public class func fetchRequest() -> NSFetchRequest<{n}> {{\n        return NSFetchRequest<{n}>(entityName: \"{}\")\n    }}\n\n", s(e.name.as_deref()));
    for a in &e.attrs {
        let _ = writeln!(out, "    @NSManaged nonisolated public var {}: {}", s(a.name.as_deref()), swift_type(a));
    }
    for r in &e.rels {
        let t = match (r.to_many, r.ordered) {
            (true, true) => "NSOrderedSet?".into(),
            (true, false) => "NSSet?".into(),
            _ => format!("{}?", dest_class(m, r)?),
        };
        let _ = writeln!(out, "    @NSManaged nonisolated public var {}: {t}", s(r.name.as_deref()));
    }
    out += "\n}\n";
    for r in e.rels.iter().filter(|r| r.to_many) {
        let (cap, dn) = (cap_name(r)?, dest_class(m, r)?);
        let _ = write!(out, "\n// MARK: Generated accessors for {}\nextension {n} {{\n\n", s(r.name.as_deref()));
        let mut pairs = vec![];
        if r.ordered {
            pairs.extend([
                (format!("insertObject:in{cap}AtIndex:"), format!("insertInto{cap}(_ value: {dn}, at idx: Int)")),
                (format!("removeObjectFrom{cap}AtIndex:"), format!("removeFrom{cap}(at idx: Int)")),
                (format!("insert{cap}:atIndexes:"), format!("insertInto{cap}(_ values: [{dn}], at indexes: NSIndexSet)")),
                (format!("remove{cap}AtIndexes:"), format!("removeFrom{cap}(at indexes: NSIndexSet)")),
                (format!("replaceObjectIn{cap}AtIndex:withObject:"), format!("replace{cap}(at idx: Int, with value: {dn})")),
                (format!("replace{cap}AtIndexes:with{cap}:"), format!("replace{cap}(at indexes: NSIndexSet, with values: [{dn}])")),
            ]);
        }
        let set = if r.ordered { "NSOrderedSet" } else { "NSSet" };
        pairs.extend([
            (format!("add{cap}Object:"), format!("addTo{cap}(_ value: {dn})")),
            (format!("remove{cap}Object:"), format!("removeFrom{cap}(_ value: {dn})")),
            (format!("add{cap}:"), format!("addTo{cap}(_ values: {set})")),
            (format!("remove{cap}:"), format!("removeFrom{cap}(_ values: {set})")),
        ]);
        for (sel, func) in &pairs {
            let _ = write!(out, "    @objc({sel})\n    @NSManaged nonisolated public func {func}\n\n");
        }
        out += "}\n";
    }
    Ok(out)
}

/// `<Class>+CoreDataProperties.h`
fn objc_properties_h(m: &Model, e: &Entity) -> R<String> {
    let n = short_class(e);
    // the class's own header; a module-qualified class keeps its module in the name, as Apple's momc writes it
    let raw = s(e.class_name.as_deref());
    let own = if e.codegen.as_deref() == Some("class") { format!("{raw}+CoreDataClass.h") } else { format!("{raw}.h") };
    // NS_SWIFT_NAME only where no subentity inherits the class method
    let swift_name = if m.entities.iter().any(|x| x.parent.is_some() && x.parent == e.name) { "" } else { " NS_SWIFT_NAME(fetchRequest())" };
    let mut out = format!("#import \"{own}\"\n\n\nNS_ASSUME_NONNULL_BEGIN\n\n@interface {n} (CoreDataProperties)\n\n+ (NSFetchRequest<{n} *> *)fetchRequest{swift_name};\n\n");
    for a in &e.attrs {
        let _ = writeln!(out, "{}", objc_property(a));
    }
    let mut groups = vec![];
    for r in &e.rels {
        let dn = dest_class(m, r)?;
        let set = if r.ordered { "NSOrderedSet" } else { "NSSet" };
        let t = if r.to_many { format!("{set}<{dn} *>") } else { dn.clone() };
        let _ = writeln!(out, "@property (nullable, nonatomic, retain) {t} *{};", s(r.name.as_deref()));
        if !r.to_many {
            continue;
        }
        let cap = cap_name(r)?;
        let mut g = String::new();
        if r.ordered {
            let _ = write!(
                g,
                "- (void)insertObject:({dn} *)value in{cap}AtIndex:(NSUInteger)idx;\n- (void)removeObjectFrom{cap}AtIndex:(NSUInteger)idx;\n- (void)insert{cap}:(NSArray<{dn} *> *)value atIndexes:(NSIndexSet *)indexes;\n- (void)remove{cap}AtIndexes:(NSIndexSet *)indexes;\n- (void)replaceObjectIn{cap}AtIndex:(NSUInteger)idx withObject:({dn} *)value;\n- (void)replace{cap}AtIndexes:(NSIndexSet *)indexes with{cap}:(NSArray<{dn} *> *)values;\n"
            );
        }
        let _ = write!(g, "- (void)add{cap}Object:({dn} *)value;\n- (void)remove{cap}Object:({dn} *)value;\n- (void)add{cap}:({t} *)values;\n- (void)remove{cap}:({t} *)values;\n");
        groups.push(g);
    }
    out += "\n@end\n";
    if !groups.is_empty() {
        let _ = write!(out, "\n@interface {n} (CoreDataGeneratedAccessors)\n\n{}\n@end\n", groups.join("\n"));
    }
    Ok(out + "\nNS_ASSUME_NONNULL_END\n")
}

/// `<Class>+CoreDataProperties.m`
fn objc_properties_m(e: &Entity) -> String {
    let n = short_class(e);
    let mut out = format!(
        "#import \"{n}+CoreDataProperties.h\"\n\n@implementation {n} (CoreDataProperties)\n\n+ (NSFetchRequest<{n} *> *)fetchRequest {{\n\treturn [NSFetchRequest fetchRequestWithEntityName:@\"{}\"];\n}}\n\n",
        s(e.name.as_deref())
    );
    for p in e.attrs.iter().map(|a| &a.name).chain(e.rels.iter().map(|r| &r.name)) {
        let _ = writeln!(out, "@dynamic {};", s(p.as_deref()));
    }
    out + "\n@end\n"
}

/// `<Class>+CoreDataClass.h`: the superclass's header and the classes the properties name (@class)
fn objc_class_h(m: &Model, e: &Entity) -> R<String> {
    let n = short_class(e);
    let (import, sup) = match &e.parent {
        Some(p) if !p.is_empty() => {
            let pe = by_name(m, &e.parent)?;
            let pn = short_class(pe);
            (if pe.codegen.as_deref() == Some("category") { format!("\"{pn}.h\"") } else { format!("\"{pn}+CoreDataClass.h\"") }, pn)
        }
        _ => ("<CoreData/CoreData.h>".into(), "NSManagedObject".into()),
    };
    let mut classes: Vec<String> = e.attrs.iter().filter(|a| a.ty == 1800).map(tf_class).collect();
    for r in &e.rels {
        classes.push(dest_class(m, r)?);
    }
    classes.retain(|c| *c != n && c != "NSManagedObject");
    classes.sort();
    classes.dedup();
    let fwd = if classes.is_empty() { String::new() } else { format!("@class {};\n\n", classes.join(", ")) };
    Ok(format!("#import <Foundation/Foundation.h>\n#import {import}\n\n{fwd}NS_ASSUME_NONNULL_BEGIN\n\n@interface {n} : {sup}\n\n@end\n\nNS_ASSUME_NONNULL_END\n\n#import \"{n}+CoreDataProperties.h\"\n"))
}

/// The generated files (name, text) for the current version, in the order Apple's momc lists them
fn codegen_files(m: &Model, base: &str) -> R<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = vec![];
    let mut umbrella = vec![];
    for e in m.entities.iter().filter(|e| e.represented) {
        let n = short_class(e);
        let class = match e.codegen.as_deref() {
            Some("class") => true,
            Some("category") => false,
            _ => continue,
        };
        if m.objc {
            if class {
                out.push((format!("{n}+CoreDataClass.h"), objc_class_h(m, e)?));
                out.push((format!("{n}+CoreDataClass.m"), format!("#import \"{n}+CoreDataClass.h\"\n\n@implementation {n}\n\n@end\n")));
            }
            out.push((format!("{n}+CoreDataProperties.h"), objc_properties_h(m, e)?));
            out.push((format!("{n}+CoreDataProperties.m"), objc_properties_m(e)));
            umbrella.push((s(e.class_name.as_deref()), if class { "CoreDataClass" } else { "CoreDataProperties" }));
            continue;
        }
        if class {
            let sup = match &e.parent {
                Some(p) if !p.is_empty() => short_class(by_name(m, &e.parent)?),
                _ => "NSManagedObject".into(),
            };
            // a module-qualified class has no @objc name
            let objc = if s(e.class_name.as_deref()).contains('.') { String::new() } else { format!("@objc({n})") };
            out.push((format!("{n}+CoreDataClass.swift"), format!("public import Foundation\npublic import CoreData\n\npublic typealias {n}CoreDataClassSet = NSSet\n\n{objc}\npublic class {n}: {sup} {{\n\n}}\n")));
        }
        out.push((format!("{n}+CoreDataProperties.swift"), swift_properties(m, e)?));
    }
    if out.is_empty() {
        return Ok(out);
    }
    if m.objc {
        umbrella.sort();
        let imports: String = umbrella.iter().map(|(c, kind)| format!("#import \"{c}+{kind}.h\"\n")).collect();
        out.push((format!("{base}+CoreDataModel.h"), format!("#import <Foundation/Foundation.h>\n#import <CoreData/CoreData.h>\n\n{imports}\n\n\n\n")));
        out.push((format!("{base}+CoreDataModel.m"), format!("#import \"{base}+CoreDataModel.h\"\n\n\n")));
    } else {
        out.push((format!("{base}+CoreDataModel.swift"), format!("public import Foundation\npublic import CoreData\n\npublic typealias {base}FoundationFrameworkSet = NSSet\npublic typealias {base}CoreDataFrameworkManagedObject = NSManagedObject\n\n\n")));
    }
    Ok(out.into_iter().map(|(f, text)| (f.clone(), header(&f) + &text)).collect())
}

fn codegen(o: &Opts) -> R<()> {
    let (name, models, cur) = load_input(&o.input)?;
    let m = models.iter().find(|m| m.name == cur).unwrap();
    let files = codegen_files(m, &name)?;
    if o.dry_run {
        for (f, _) in &files {
            println!("{}", abspath(&format!("{}/{f}", o.dest)));
        }
        return Ok(());
    }
    std::fs::create_dir_all(&o.dest).map_err(|e| Stop::Crash(format!("{}: {e}", o.dest)))?;
    for (f, text) in files {
        write(&Path::new(&o.dest).join(f), text.as_bytes())?;
    }
    Ok(())
}

/// `x86sim tool momc ARGS`
pub fn run(args: Vec<std::ffi::OsString>) -> anyhow::Result<i32> {
    Ok(main(&args.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()))
}

/// momc's exit status
pub fn main(argv: &[String]) -> i32 {
    let o = match parse_args(argv) {
        Ok(o) => o,
        Err(rc) => return rc,
    };
    match if o.action == "compile" { compile(&o) } else { codegen(&o) } {
        Ok(()) => 0,
        Err(Stop::Die(m)) => {
            if !m.is_empty() {
                eprintln!("error: {m}");
            }
            1
        }
        Err(Stop::Crash(m)) => {
            eprintln!("momc: {m}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::testutil::fixtures;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// Integer defaults as Apple's momc 27 stores them (checked on a Mac: Moonlight's defaultValueString="YES" on an
    /// Integer 32 is 0)
    #[test]
    fn integer_default_like_nsstring() {
        for (v, n) in [("YES", 0), ("0", 0), ("10000", 10000), (" 42", 42), ("-7", -7), ("+3", 3), ("12abc", 12), ("", 0), ("1.9", 1)] {
            assert_eq!(ns_int(v), n, "{v:?}");
        }
    }

    /// The Python original's .momd (generated classes: Xcode 27.2's) for a model with every attribute type, defaults (decimal, date, boxed numbers and
    /// strings), relationships, indexes, uniqueness constraints, configurations, fetch requests and two versions
    #[test]
    /// A destination named .momd is the bundle (CocoaPods' `momc X.xcdatamodeld App.app/X.momd`), its folder must
    /// exist; another destination is a folder that must exist (Xcode 27.2's momc, checked on the Mac)
    fn bundle_destination() {
        let (src, golden) = (fixtures("momc").join("Model.xcdatamodeld"), fixtures("momc").join("golden"));
        let out = std::env::temp_dir().join(format!("x86sim-momc-dest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(out.join("App.app")).unwrap();
        let run = |d: &Path| main(&argv(&["--module", "Mod", src.to_str().unwrap(), d.to_str().unwrap()]));
        assert_eq!(run(&out.join("App.app/Other.momd")), 0);
        for f in ["Model 2.mom", "Model.mom", "VersionInfo.plist"] {
            assert_eq!(std::fs::read(out.join("App.app/Other.momd").join(f)).unwrap(), std::fs::read(golden.join("Model.momd").join(f)).unwrap(), "{f}");
        }
        assert_ne!(run(&out.join("new/X.momd")), 0);
        assert_ne!(run(&out.join("plain")), 0);
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn golden_model() {
        let (src, golden) = (fixtures("momc").join("Model.xcdatamodeld"), fixtures("momc").join("golden"));
        let out = std::env::temp_dir().join(format!("x86sim-momc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        assert_eq!(main(&argv(&["--module", "Mod", src.to_str().unwrap(), out.to_str().unwrap()])), 0);
        for f in ["Model 2.mom", "Model.mom", "VersionInfo.plist"] {
            assert_eq!(std::fs::read(out.join("Model.momd").join(f)).unwrap(), std::fs::read(golden.join("Model.momd").join(f)).unwrap(), "{f}");
        }
        let gen = out.join("gen");
        assert_eq!(main(&argv(&["--action", "generate", "--swift-version", "5", src.to_str().unwrap(), gen.to_str().unwrap()])), 0);
        // the header carries today's date
        let undated = |t: String| t.lines().filter(|l| !l.starts_with("//  Created by")).collect::<Vec<_>>().join("\n");
        for f in ["E+CoreDataClass.swift", "E+CoreDataProperties.swift", "K+CoreDataProperties.swift", "Model+CoreDataModel.swift"] {
            assert_eq!(undated(std::fs::read_to_string(gen.join(f)).unwrap()), undated(std::fs::read_to_string(golden.join("gen").join(f)).unwrap()), "{f}");
        }
        let (_, models, _) = load_input(src.to_str().unwrap()).ok().unwrap();
        let notes = std::fs::read_to_string(fixtures("momc").join("compile.stderr")).unwrap();
        for m in &models {
            assert!(notes.contains(&format!("Model {} version checksum: {}\n", m.name, checksum(m).ok().unwrap())), "{}", m.name);
        }
        let _ = std::fs::remove_dir_all(&out);
    }

    /// Xcode 27.2's momc output (made on a Mac) for one model as Objective-C and as Swift (sourceLanguage unset): every
    /// attribute type with and without usesScalarValueType, to-one / to-many / ordered relationships, parent entities
    /// (class, category and manual codegen), custom and module-qualified class names, a destination without a class,
    /// a fetched property (nothing generated) and the umbrella files; Swift's imports of other classes' modules (a bare
    /// .xcdatamodel); and the --dry-run listing
    #[test]
    fn golden_codegen() {
        let dir = fixtures("momc").join("codegen");
        let undated = |t: String| t.lines().filter(|l| !l.starts_with("//  Created by")).collect::<Vec<_>>().join("\n");
        for (lang, src) in [("ObjC", "ObjC.xcdatamodeld"), ("Swift", "Swift.xcdatamodeld"), ("Imports", "Imports.xcdatamodel"), ("ImportsObjC", "ImportsObjC.xcdatamodel")] {
            let src = dir.join(src);
            let golden = dir.join("golden").join(lang);
            let out = std::env::temp_dir().join(format!("x86sim-momc-gen-{lang}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&out);
            assert_eq!(main(&argv(&["--action", "generate", "--module", "Mymod", src.to_str().unwrap(), out.to_str().unwrap()])), 0);
            let mut want: Vec<_> = std::fs::read_dir(&golden).unwrap().map(|e| e.unwrap().file_name()).collect();
            let mut got: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name()).collect();
            (want.sort(), got.sort());
            assert_eq!(got, want, "{lang}");
            for f in &want {
                assert_eq!(undated(std::fs::read_to_string(out.join(f)).unwrap()), undated(std::fs::read_to_string(golden.join(f)).unwrap()), "{lang}/{f:?}");
            }
            let (_, models, cur) = load_input(src.to_str().unwrap()).ok().unwrap();
            let m = models.iter().find(|m| m.name == cur).unwrap();
            let listed: String = codegen_files(m, lang).ok().unwrap().iter().map(|(f, _)| format!("/OUT/{f}\n")).collect();
            assert_eq!(listed, std::fs::read_to_string(dir.join("golden").join(format!("{lang}.dry"))).unwrap(), "{lang} --dry-run");
            let _ = std::fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn predicates() {
        let ok = |p: &str| parse_predicate(Some(p)).is_ok();
        assert!(ok("s == $S AND n > 1"));
        assert!(ok("NOT (s != 'a\\'b' OR n <= -2.5) AND b == YES AND u == nil"));
        for (p, err) in [
            ("a = 1", "unsupported predicate syntax near ' = 1'"),
            ("(a == 1", ""),
            ("a LIKE 'x'", "expected comparison operator after 'a'"),
            ("1 == a", "expected key path, got '1'"),
            ("a == (", "unsupported predicate constant '('"),
        ] {
            match parse_predicate(Some(p)) {
                Err(Stop::Die(m)) => assert_eq!(m, err, "{p}"),
                Err(Stop::Crash(_)) => assert!(err.is_empty(), "{p}"),
                Ok(_) => panic!("{p}"),
            }
        }
    }
}
