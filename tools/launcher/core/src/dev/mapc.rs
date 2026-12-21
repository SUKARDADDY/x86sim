//! mapc for Swift Build: Core Data mapping models (.xcmappingmodel) compiled to the .cdm Xcode 27.2's mapc writes.
//!
//! The input is xcmapping.xml, Core Data's XML store of Xcode's mapping editor: entity mappings (by mapping number)
//! with their attribute and relationship mappings, and both models as Xcode keeps them (an archived XDPMModel:
//! entities and properties with their settings as UML stereotype values). The output is the NSMappingModel as
//! NSKeyedArchiver writes it, measured on the Mac:
//! - entity version hashes as Core Data computes them (NSEntityDescription.versionHash: SHA-256 over the name, the
//!   abstract flag, each stored property's own hash in name order, the version hash modifier and the uniqueness
//!   constraints, each joined with "." and sorted)
//! - mapping types, source fetch expressions and `$source.x` / destinationInstancesForEntityMappingNamed:sourceInstances:
//!   value expressions as mapc infers them; custom value expressions re-archived
//! - Foundation's encode order per class, NSKeyedArchiver's object sharing and CFBinaryPlist's layout (wk/plist.rs)
//!
//! Where Apple's bytes depend on the Mac and not on the input: Foundation hands out the shared cache's constant string
//! for a new string equal to one (`creationDate`, `displayName`, ... on macOS 27), so on the Mac such a name is one
//! archived object wherever it is used, here one per use as for any other name. Core Data reads both the same.
//! Input this compiler doesn't model (entity inheritance, unknown classes or settings) goes to sweetpad's mapc.
//! `--print-result` (mapc's debug dump of the archive it wrote) is accepted and prints nothing.
use super::ib::wk::plist::{binary, tagged, Who, V};
use super::xmltree::{self, El};
use base64::Engine;
use plist::{Dictionary, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const USAGE: &str = "mapc error - usage: mapc source_path output_path [--mapc-no-warnings] [--print-result] \n source - path of source Core Data Mapping Model (.xcmappingmodel) \n destination - destination path of output cdm file \n";
const CATEGORIES: &str =
    "0,Uncategorized\n1,Misconfigured Entity Mapping\n2,Misconfigured Property Mapping\n3,Unsupported Feature\n4,Naming Conflict\n5,Consistency Error\n";

/// Strings Foundation makes its constant objects whatever macOS runs mapc (its own literal)
const INTERNED: &[&str] = &["valueForKeyPath:"];
/// Class names NSKeyedArchiver writes as one constant object; the others are two objects ($classname and $classes[0])
const CONST_CLASSES: &[&str] = &[
    "NSExpression",
    "NSMutableArray",
    "NSDictionary",
    "NSMutableDictionary",
    "NSConstantValueExpression",
    "NSFunctionExpression",
    "NSKeyPathExpression",
    "NSKeyPathSpecifierExpression",
];

/// The stereotype settings read (the ones not in a version hash are known so that an unknown one is noticed)
const KNOWN: &[&str] = &[
    "XDPMUniquenessConstraints",
    "XDPMCompoundIndexes",
    "XD_PSK_classMapping",
    "XD_PSK_elementID",
    "XD_PSK_entityClassName",
    "XD_PSK_fetchRequestsArray",
    "XD_PSK_isAbstract",
    "XD_PSK_userInfo",
    "XD_PSK_versionHashModifier",
    "XD_PPSK_isStoredInTruthFile",
    "XD_PPSK_versionHashModifier",
    "XD_PPSK_userInfo",
    "XD_PPSK_isIndexed",
    "XD_PPSK_isOptional",
    "XD_PPSK_isSpotlightIndexed",
    "XD_PPSK_elementID",
    "XD_PPSK_isTransient",
    "XD_PAttK_allowsExternalBinaryDataStorage",
    "XD_PAttK_attributeType",
    "XD_PAttK_defaultValueAsString",
    "XD_PAttK_maxValueString",
    "XD_PAttK_minValueString",
    "XD_PAttK_regularExpressionString",
    "XD_PAttK_valueTransformerName",
    "XD_PAttK_preservesValueInHistoryOnDeletion",
    "XD_PRK_deleteRule",
    "XD_PRK_destination",
    "XD_PRK_inverseRelationship",
    "XD_PRK_isToMany",
    "XD_PRK_maxCount",
    "XD_PRK_minCount",
    "XD_PRK_ordered",
];

/// Why a compile stopped: input this compiler doesn't model (sweetpad's mapc may take it), or bad input
enum Stop {
    Refuse(String),
    Bad(String),
}
type R<T> = Result<T, Stop>;

fn refuse<T>(m: impl Into<String>) -> R<T> {
    Err(Stop::Refuse(m.into()))
}

fn bad<T>(m: impl Into<String>) -> R<T> {
    Err(Stop::Bad(m.into()))
}

// ---------------------------------------------------------------- the models

enum Kind {
    Attr { ty: i64, external: bool, history: bool },
    Rel { dest: String, inverse: Option<String>, max: i64, min: i64, ordered: bool },
}

struct Prop {
    name: String,
    optional: bool,
    transient: bool,
    vhm: Option<String>,
    kind: Kind,
}

struct Entity {
    name: String,
    abstract_: bool,
    props: Vec<Prop>,
    vhm: Option<String>,
    unique: Vec<Vec<String>>,
}

/// A keyed archive read back: its objects and root
struct Archive {
    objs: Vec<Value>,
    root: Value,
}

impl Archive {
    fn read(b: &[u8]) -> R<Archive> {
        let v = Value::from_reader(std::io::Cursor::new(b)).or_else(|e| bad(format!("an archive does not read: {e}")))?;
        let d = v.as_dictionary().ok_or_else(|| Stop::Bad("an archive is not a dictionary".into()))?;
        let objs = d.get("$objects").and_then(Value::as_array).cloned().unwrap_or_default();
        let root = d.get("$top").and_then(Value::as_dictionary).and_then(|t| t.get("root")).cloned().unwrap_or(Value::Uid(plist::Uid::new(0)));
        Ok(Archive { objs, root })
    }

    /// The value a field holds (an object's, through its UID); None for nil
    fn get<'a>(&'a self, v: &'a Value) -> Option<&'a Value> {
        match v {
            Value::Uid(u) if u.get() == 0 => None,
            Value::Uid(u) => self.objs.get(u.get() as usize),
            v => Some(v),
        }
    }

    fn class<'a>(&'a self, d: &'a Dictionary) -> &'a str {
        d.get("$class").and_then(|c| self.get(c)).and_then(Value::as_dictionary).and_then(|c| c.get("$classname")).and_then(Value::as_string).unwrap_or("")
    }

    fn string(&self, v: &Value) -> Option<String> {
        match self.get(v)? {
            Value::String(s) => Some(s.clone()),
            Value::Dictionary(d) => d.get("NS.string").and_then(Value::as_string).map(str::to_string),
            _ => None,
        }
    }

    fn list<'a>(&'a self, v: &'a Value) -> Vec<&'a Value> {
        self.get(v).and_then(Value::as_dictionary).and_then(|d| d.get("NS.objects")).and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default()
    }

    fn map<'a>(&'a self, v: &'a Value) -> Vec<(String, &'a Value)> {
        let Some(d) = self.get(v).and_then(Value::as_dictionary) else {
            return vec![];
        };
        let (Some(k), Some(o)) = (d.get("NS.keys").and_then(Value::as_array), d.get("NS.objects").and_then(Value::as_array)) else {
            return vec![];
        };
        k.iter().zip(o).map(|(k, v)| (self.string(k).unwrap_or_default(), v)).collect()
    }

    fn flag(&self, v: Option<&Value>) -> bool {
        match v.and_then(|v| self.get(v)) {
            Some(Value::Boolean(b)) => *b,
            Some(Value::Integer(i)) => i.as_signed() != Some(0),
            _ => false,
        }
    }

    fn int(&self, v: Option<&Value>) -> i64 {
        v.and_then(|v| self.get(v)).and_then(Value::as_signed_integer).unwrap_or(0)
    }

    /// An element's stereotype settings (setting -> its value, nil left out)
    fn settings<'a>(&'a self, el: &'a Dictionary) -> R<HashMap<String, &'a Value>> {
        let mut out = HashMap::new();
        for (_, st) in self.map(el.get("XDBucketForStereotypesstorage").unwrap_or(&Value::Boolean(false))) {
            let Some(st) = self.get(st).and_then(Value::as_dictionary) else {
                continue;
            };
            for (k, p) in self.map(st.get("XDBucketForOwnedAttributesstorage").unwrap_or(&Value::Boolean(false))) {
                let Some(v) = self.get(p).and_then(Value::as_dictionary).and_then(|p| p.get("_default")).and_then(|v| self.get(v)) else {
                    continue;
                };
                if !KNOWN.contains(&k.as_str()) && !matches!(v, Value::Boolean(false)) {
                    return refuse(format!("model setting {k} is not supported"));
                }
                out.insert(k, v);
            }
        }
        Ok(out)
    }

    fn name_of(&self, v: Option<&&Value>) -> Option<String> {
        self.get(v?).and_then(Value::as_dictionary).and_then(|d| self.string(d.get("_name")?))
    }
}

fn b64(text: &str) -> R<Vec<u8>> {
    let t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD.decode(t).or_else(|e| bad(format!("bad base64 data: {e}")))
}

/// The entities of a model Xcode archived in the mapping model
fn model(data: &[u8]) -> R<Vec<Entity>> {
    let a = Archive::read(data)?;
    let mut out = vec![];
    for o in &a.objs {
        let Some(d) = o.as_dictionary() else { continue };
        if a.class(d) != "XDPMEntity" {
            continue;
        }
        let name = a.string(d.get("_name").unwrap_or(&Value::Boolean(false))).unwrap_or_default();
        if !a.list(d.get("XDBucketForGeneralizationsstorage").unwrap_or(&Value::Boolean(false))).is_empty() {
            return refuse(format!("entity inheritance ({name}) is not supported"));
        }
        let st = a.settings(d)?;
        let s = |k: &str| st.get(k).and_then(|v| a.string(v)).filter(|s| !s.is_empty());
        let unique = st
            .get("XDPMUniquenessConstraints")
            .map(|v| a.list(v).into_iter().map(|c| a.list(c).into_iter().filter_map(|x| a.string(x)).collect()).collect())
            .unwrap_or_default();
        let mut props = vec![];
        for (pname, p) in a.map(d.get("XDBucketForOwnedAttributesstorage").unwrap_or(&Value::Boolean(false))) {
            let Some(pd) = a.get(p).and_then(Value::as_dictionary) else {
                continue;
            };
            let ps = a.settings(pd)?;
            let kind = match a.class(pd) {
                "XDPMAttribute" => Kind::Attr {
                    ty: a.int(ps.get("XD_PAttK_attributeType").copied()),
                    external: a.flag(ps.get("XD_PAttK_allowsExternalBinaryDataStorage").copied()),
                    history: a.flag(ps.get("XD_PAttK_preservesValueInHistoryOnDeletion").copied()),
                },
                "XDPMRelationship" => {
                    let many = a.flag(ps.get("XD_PRK_isToMany").copied());
                    Kind::Rel {
                        dest: a.name_of(ps.get("XD_PRK_destination")).unwrap_or_default(),
                        inverse: a.name_of(ps.get("XD_PRK_inverseRelationship")),
                        max: if many { a.int(ps.get("XD_PRK_maxCount").copied()) } else { 1 },
                        min: a.int(ps.get("XD_PRK_minCount").copied()),
                        ordered: many && a.flag(ps.get("XD_PRK_ordered").copied()),
                    }
                }
                c => return refuse(format!("{c} properties ({name}.{pname}) are not supported")),
            };
            let vhm = ps.get("XD_PPSK_versionHashModifier").and_then(|v| a.string(v)).filter(|s| !s.is_empty());
            props.push(Prop {
                name: pname,
                optional: a.flag(ps.get("XD_PPSK_isOptional").copied()),
                transient: a.flag(ps.get("XD_PPSK_isTransient").copied()),
                vhm,
                kind,
            });
        }
        let abstract_ = a.flag(st.get("XD_PSK_isAbstract").copied());
        out.push(Entity { name, abstract_, props, vhm: s("XD_PSK_versionHashModifier"), unique });
    }
    Ok(out)
}

// ---------------------------------------------------------------- version hashes

fn prop_hash(p: &Prop) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(p.name.as_bytes());
    h.update([p.optional as u8, p.transient as u8]);
    if let Some(m) = &p.vhm {
        h.update(m.as_bytes());
    }
    let base = h.finalize();
    let mut h = Sha256::new();
    h.update(base);
    match &p.kind {
        Kind::Attr { ty, external, history } => {
            h.update((*ty as i32).to_le_bytes());
            h.update(&[1u8][..(*external as usize)]);
            h.update(&[1u8][..(*history as usize)]);
        }
        Kind::Rel { dest, inverse, max, min, ordered } => {
            h.update(dest.as_bytes());
            if let Some(i) = inverse {
                h.update(i.as_bytes());
            }
            h.update((*max as i32).to_le_bytes());
            h.update((*min as i32).to_le_bytes());
            if *ordered {
                h.update([1, 0]);
            }
        }
    }
    h.finalize().into()
}

/// The NSString compare: order (UTF-16 code units)
fn utf16_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn entity_hash(e: &Entity) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(e.name.as_bytes());
    h.update([e.abstract_ as u8]);
    let mut props: Vec<&Prop> = e.props.iter().filter(|p| !p.transient).collect();
    props.sort_by(|a, b| utf16_cmp(&a.name, &b.name));
    props.iter().for_each(|p| h.update(prop_hash(p)));
    if let Some(m) = &e.vhm {
        h.update(m.as_bytes());
    }
    let mut unique: Vec<String> = e.unique.iter().map(|c| c.join(".")).collect();
    unique.sort_by(|a, b| utf16_cmp(a, b));
    unique.iter().for_each(|c| h.update(c.as_bytes()));
    h.finalize().to_vec()
}

// ---------------------------------------------------------------- the archive's objects

type Id = usize;

/// A field: an object (nil), or a number or flag stored in the object's own dictionary
enum F {
    R(Option<Id>),
    I(i64),
    /// encodeInt: (a 32-bit CFNumber)
    I32(i64),
    B(bool),
}

enum N {
    Str(String),
    Data(Vec<u8>),
    Int(i64),
    Real(f64),
    Obj(&'static [&'static str], Vec<(&'static str, F)>),
    Array(bool, Vec<Id>),
    Dict(Vec<(Id, Id)>),
}

/// mapc's object graph: each node one Objective-C object (one archived object)
#[derive(Default)]
struct G {
    ns: Vec<N>,
    shared: HashMap<String, Id>,
    lits: HashMap<&'static str, Id>,
}

const FETCH: &[&str] = &["NSFetchRequestExpression", "NSExpression", "NSObject"];
const FUNCTION: &[&str] = &["NSFunctionExpression", "NSExpression", "NSObject"];
const KEYPATH: &[&str] = &["NSKeyPathExpression", "NSFunctionExpression", "NSExpression", "NSObject"];
const VARIABLE: &[&str] = &["NSVariableExpression", "NSExpression", "NSObject"];
const CONSTANT: &[&str] = &["NSConstantValueExpression", "NSExpression", "NSObject"];
const SPECIFIER: &[&str] = &["NSKeyPathSpecifierExpression", "NSExpression", "NSObject"];
const SELF: &[&str] = &["NSSelfExpression", "NSExpression", "NSObject"];

/// The expression classes a custom value expression may use: (chain, fields in encode order)
const EXPRESSIONS: &[(&[&str], &[&str])] = &[
    (FUNCTION, &["NSExpressionType", "NSSelectorName", "NSOperand", "NSArguments"]),
    (KEYPATH, &["NSExpressionType", "NSSelectorName", "NSOperand", "NSArguments"]),
    (VARIABLE, &["NSExpressionType", "NSVariable"]),
    (CONSTANT, &["NSExpressionType", "NSConstantValue"]),
    (SPECIFIER, &["NSExpressionType", "NSKeyPath"]),
    (SELF, &["NSExpressionType"]),
];

impl G {
    fn add(&mut self, n: N) -> Id {
        // an empty immutable array is Foundation's one __NSArray0
        if matches!(&n, N::Array(false, a) if a.is_empty()) {
            if let Some(i) = self.ns.iter().position(|x| matches!(x, N::Array(false, a) if a.is_empty())) {
                return i;
            }
        }
        self.ns.push(n);
        self.ns.len() - 1
    }

    /// A string made at run time: tagged pointers and Foundation's constants are one object per value
    fn s(&mut self, s: &str) -> Id {
        if tagged(s) || INTERNED.contains(&s) {
            if let Some(&i) = self.shared.get(s) {
                return i;
            }
            let i = self.add(N::Str(s.into()));
            self.shared.insert(s.into(), i);
            return i;
        }
        self.add(N::Str(s.into()))
    }

    /// A literal of mapc's: one object
    fn lit(&mut self, s: &'static str) -> Id {
        if INTERNED.contains(&s) {
            return self.s(s);
        }
        if let Some(&i) = self.lits.get(s) {
            return i;
        }
        let i = self.add(N::Str(s.into()));
        self.lits.insert(s, i);
        i
    }

    fn obj(&mut self, chain: &'static [&'static str], fields: Vec<(&'static str, F)>) -> Id {
        self.add(N::Obj(chain, fields))
    }

    fn var(&mut self, name: &str) -> Id {
        let v = self.s(name);
        self.obj(VARIABLE, vec![("NSExpressionType", F::I(2)), ("NSVariable", F::R(Some(v)))])
    }

    fn function(&mut self, chain: &'static [&'static str], selector: Id, operand: Id, mutable: bool, args: Vec<Id>) -> Id {
        let args = self.add(N::Array(mutable, args));
        self.obj(
            chain,
            vec![
                ("NSExpressionType", F::I(4)),
                ("NSSelectorName", F::R(Some(selector))),
                ("NSOperand", F::R(Some(operand))),
                ("NSArguments", F::R(Some(args))),
            ],
        )
    }

    /// `$variable.path` (a parse of the format: every string its own)
    fn keypath(&mut self, variable: &str, path: &str) -> Id {
        let p = self.s(path);
        let spec = self.obj(SPECIFIER, vec![("NSExpressionType", F::I(10)), ("NSKeyPath", F::R(Some(p)))]);
        let sel = self.lit("valueForKeyPath:");
        let op = self.var(variable);
        self.function(KEYPATH, sel, op, true, vec![spec])
    }

    fn constant(&mut self, v: Id) -> Id {
        self.obj(CONSTANT, vec![("NSExpressionType", F::I(0)), ("NSConstantValue", F::R(Some(v)))])
    }

    /// FETCH(FUNCTION($manager, "fetchRequestForSourceEntityNamed:predicateString:", name, "TRUEPREDICATE"), $manager.sourceContext, NO)
    fn fetch(&mut self, name: Id) -> Id {
        let sel = self.lit("fetchRequestForSourceEntityNamed:predicateString:");
        let op = self.var("manager");
        let (n, t) = (self.constant(name), self.lit("TRUEPREDICATE"));
        let t = self.constant(t);
        let fr = self.function(FUNCTION, sel, op, false, vec![n, t]);
        let moc = self.keypath("manager", "sourceContext");
        self.obj(
            FETCH,
            vec![("NSExpressionType", F::I(50)), ("NSFRExpression", F::R(Some(fr))), ("NSMOCExpression", F::R(Some(moc))), ("NSCountOnlyFlag", F::B(false))],
        )
    }

    /// A custom value expression as NSKeyedUnarchiver gives it back (argument lists mutable)
    fn decoded(&mut self, data: &[u8]) -> R<Id> {
        let a = Archive::read(data)?;
        let mut memo = HashMap::new();
        let root = a.root.clone();
        self.value(&a, &root, &mut memo, 0)?.ok_or_else(|| Stop::Bad("an empty value expression".into()))
    }

    fn value(&mut self, a: &Archive, v: &Value, memo: &mut HashMap<u64, Id>, depth: usize) -> R<Option<Id>> {
        let key = match v {
            Value::Uid(u) if u.get() == 0 => return Ok(None),
            Value::Uid(u) => Some(u.get()),
            _ => None,
        };
        if let Some(i) = key.and_then(|k| memo.get(&k)) {
            return Ok(Some(*i));
        }
        if depth > 64 {
            return bad("a value expression nests too deep");
        }
        let id = match a.get(v) {
            None => return Ok(None),
            Some(Value::String(s)) => self.s(s),
            Some(Value::Integer(i)) => self.add(N::Int(i.as_signed().unwrap_or(0))),
            Some(Value::Real(r)) => self.add(N::Real(*r)),
            Some(Value::Dictionary(d)) => {
                let class = a.class(d);
                match class {
                    "NSArray" | "NSMutableArray" => {
                        let mut items = vec![];
                        for x in a.list(v) {
                            items.push(self.value(a, x, memo, depth + 1)?.ok_or_else(|| Stop::Bad("nil in an array".into()))?);
                        }
                        self.add(N::Array(true, items))
                    }
                    "NSString" | "NSMutableString" => self.s(&a.string(v).unwrap_or_default()),
                    _ => {
                        let Some((chain, keys)) = EXPRESSIONS.iter().find(|(c, _)| c[0] == class) else {
                            return refuse(format!("{class} in a value expression is not supported"));
                        };
                        if let Some(k) = d.keys().find(|k| *k != "$class" && !keys.contains(&k.as_str())) {
                            return refuse(format!("{class}.{k} in a value expression is not supported"));
                        }
                        let mut fields = vec![];
                        for k in keys.iter() {
                            let f = match d.get(*k) {
                                Some(Value::Integer(i)) => F::I(i.as_signed().unwrap_or(0)),
                                Some(Value::Boolean(b)) => F::B(*b),
                                Some(x) => F::R(self.value(a, x, memo, depth + 1)?),
                                None => F::R(None),
                            };
                            fields.push((*k, f));
                        }
                        self.obj(chain, fields)
                    }
                }
            }
            Some(_) => return refuse("a value expression constant of this type is not supported"),
        };
        if let Some(k) = key {
            memo.insert(k, id);
        }
        Ok(Some(id))
    }
}

/// NSKeyedArchiver over `g` from `root`: the archive's bytes
fn archive(g: &G, root: Id) -> Vec<u8> {
    struct Enc<'a> {
        g: &'a G,
        objs: Vec<V>,
        uid: HashMap<Id, u64>,
        classes: HashMap<&'static str, u64>,
    }
    impl Enc<'_> {
        fn class(&mut self, chain: &'static [&'static str]) -> V {
            if let Some(&u) = self.classes.get(chain[0]) {
                return V::Uid(u);
            }
            let name = |s: &str, first: bool| V::Str(s.into(), if !tagged(s) && (CONST_CLASSES.contains(&s) || !first) { Who::Const } else { Who::New });
            let names = chain.iter().enumerate().map(|(i, c)| name(c, i == 0)).collect();
            self.objs.push(V::dict(vec![(V::c("$classname"), name(chain[0], true)), (V::c("$classes"), V::Array(names))]));
            let u = self.objs.len() as u64 - 1;
            self.classes.insert(chain[0], u);
            V::Uid(u)
        }

        fn enc(&mut self, id: Id) -> u64 {
            if let Some(&u) = self.uid.get(&id) {
                return u;
            }
            let u = self.objs.len() as u64;
            self.uid.insert(id, u);
            self.objs.push(V::Gone);
            let (chain, mut d): (&'static [&'static str], Vec<(V, V)>) = match &self.g.ns[id] {
                N::Str(s) => {
                    self.objs[u as usize] = V::s(s);
                    return u;
                }
                N::Data(b) => {
                    self.objs[u as usize] = V::Data(b.clone());
                    return u;
                }
                N::Int(i) => {
                    self.objs[u as usize] = V::Num(*i, 64);
                    return u;
                }
                N::Real(r) => {
                    self.objs[u as usize] = V::real(*r);
                    return u;
                }
                N::Obj(chain, fields) => {
                    let mut d = vec![];
                    for (k, f) in fields {
                        let v = match f {
                            F::R(None) => V::Uid(0),
                            F::R(Some(x)) => V::Uid(self.enc(*x)),
                            F::I(i) => V::Num(*i, 64),
                            F::I32(i) => V::Num(*i, 32),
                            F::B(b) => V::Bool(*b),
                        };
                        d.push((V::c(k), v));
                    }
                    (chain, d)
                }
                N::Array(mutable, items) => {
                    let us = items.iter().map(|x| V::Uid(self.enc(*x))).collect();
                    (if *mutable { &["NSMutableArray", "NSArray", "NSObject"] } else { &["NSArray", "NSObject"] }, vec![(V::c("NS.objects"), V::Array(us))])
                }
                N::Dict(kv) => {
                    let ks = kv.iter().map(|(k, _)| V::Uid(self.enc(*k))).collect();
                    let vs = kv.iter().map(|(_, v)| V::Uid(self.enc(*v))).collect();
                    (&["NSMutableDictionary", "NSDictionary", "NSObject"], vec![(V::c("NS.keys"), V::Array(ks)), (V::c("NS.objects"), V::Array(vs))])
                }
            };
            d.push((V::c("$class"), self.class(chain)));
            self.objs[u as usize] = V::dict(d);
            u
        }
    }
    let mut e = Enc { g, objs: vec![V::c("$null")], uid: HashMap::new(), classes: HashMap::new() };
    let top = e.enc(root);
    binary(&V::Fixed(vec![
        (V::c("$version"), V::Num(100000, 64)),
        (V::c("$archiver"), V::c("NSKeyedArchiver")),
        (V::c("$top"), V::dict(vec![(V::c("root"), V::Uid(top))])),
        (V::c("$objects"), V::Array(e.objs)),
    ]))
}

// ---------------------------------------------------------------- the mapping model

/// An object of the XML store: its attributes (name -> text) and relationships (name -> object ids)
struct Rec<'a> {
    kind: &'a str,
    attrs: HashMap<&'a str, String>,
    rels: HashMap<&'a str, Vec<&'a str>>,
}

fn records(root: &El) -> HashMap<&str, Rec<'_>> {
    root.findall("object")
        .into_iter()
        .filter_map(|o| {
            let attrs = o.findall("attribute").into_iter().filter_map(|a| Some((a.get("name")?, a.text.clone().unwrap_or_default()))).collect();
            let rels = o
                .findall("relationship")
                .into_iter()
                .filter_map(|r| Some((r.get("name")?, r.get("idrefs").unwrap_or("").split_whitespace().collect())))
                .collect();
            Some((o.get("id")?, Rec { kind: o.get("type").unwrap_or(""), attrs, rels }))
        })
        .collect()
}

const ENTITY_MAPPING_KEYS: &[&str] =
    &["sourcename", "destinationname", "name", "mappingtypename", "mappingnumber", "autogenerateexpression", "migrationpolicyclassname"];

/// The compile: the .cdm's bytes and the warnings
fn compile(xml: &[u8], input: &str) -> R<(Vec<u8>, Vec<String>)> {
    let root = xmltree::parse(xml).or_else(|e| bad(format!("{input}: {e:?}")))?;
    let recs = records(&root);
    let Some(mm) = recs.values().find(|r| r.kind == "XDDEVMAPPINGMODEL") else {
        return bad(format!("{input}: no mapping model"));
    };
    let data = |k: &str| mm.attrs.get(k).map(|t| b64(t)).transpose();
    let (src, dst) = (model(&data("sourcemodeldata")?.unwrap_or_default())?, model(&data("destinationmodeldata")?.unwrap_or_default())?);
    let mut ems: Vec<&Rec> = mm.rels.get("entitymappings").into_iter().flatten().filter_map(|id| recs.get(id)).collect();
    let number = |r: &Rec| r.attrs.get("mappingnumber").and_then(|n| n.trim().parse::<i64>().ok()).unwrap_or(0);
    ems.sort_by_key(|r| number(r));
    // names first: relationship mappings name the mapping of their destination entity
    let mut names = vec![];
    for r in &ems {
        if let Some(k) = r.attrs.keys().find(|k| !ENTITY_MAPPING_KEYS.contains(k)) {
            return refuse(format!("entity mapping setting {k} is not supported"));
        }
        let (s, d) = (r.attrs.get("sourcename"), r.attrs.get("destinationname"));
        names.push(match (r.attrs.get("name"), s, d) {
            (Some(n), _, _) => n.clone(),
            (None, Some(s), Some(d)) => format!("{s}To{d}"),
            (None, None, Some(n)) | (None, Some(n), None) => n.clone(),
            (None, None, None) => String::new(),
        });
    }
    let mut g = G::default();
    let mut warnings = vec![];
    let mut mappings = vec![];
    for (r, name) in ems.iter().zip(&names) {
        let (sname, dname) = (r.attrs.get("sourcename"), r.attrs.get("destinationname"));
        let find = |m: &'_ [Entity], n: Option<&String>| n.and_then(|n| m.iter().position(|e| &e.name == n));
        let se = find(&src, sname).map(|i| &src[i]);
        let de = find(&dst, dname).map(|i| &dst[i]);
        if sname.is_some() != se.is_some() || dname.is_some() != de.is_some() {
            return bad(format!("{input}: entity mapping {name} names an entity its model doesn't have"));
        }
        let sid = sname.map(|s| g.s(s));
        let did = dname.map(|d| g.s(d));
        let nid = match (r.attrs.contains_key("name"), sid, did) {
            (false, None, Some(d)) => d,
            (false, Some(s), None) => s,
            _ => g.s(name),
        };
        let policy = r.attrs.get("migrationpolicyclassname").filter(|p| !p.is_empty());
        let ty = match (se, de) {
            (None, None) => 0,
            (None, Some(_)) => 2,
            (Some(_), None) => 3,
            _ if policy.is_some() => 1,
            (Some(s), Some(d)) => {
                let same = s.props.iter().all(|p| d.props.iter().any(|q| q.name == p.name && prop_hash(q) == prop_hash(p)));
                if same {
                    4
                } else {
                    5
                }
            }
        };
        let auto = r.attrs.get("autogenerateexpression").is_none_or(|v| v.trim() == "1");
        let source_has = |n: &str, attr: bool| se.is_some_and(|e| e.props.iter().any(|p| p.name == n && matches!(p.kind, Kind::Attr { .. }) == attr));
        let props = |key: &str, attr: bool, g: &mut G, warnings: &mut Vec<String>| -> R<Id> {
            let mut pms: Vec<&Rec> = r.rels.get(key).into_iter().flatten().filter_map(|id| recs.get(id)).collect();
            pms.sort_by(|a, b| utf16_cmp(a.attrs.get("name").map_or("", |s| s), b.attrs.get("name").map_or("", |s| s)));
            let mut ids = vec![];
            for pm in pms {
                let pname = pm.attrs.get("name").cloned().unwrap_or_default();
                if let Some(k) = pm.attrs.keys().find(|k| !["name", "valueexpressiondata", "autogenerateexpression"].contains(k)) {
                    return refuse(format!("property mapping setting {k} is not supported"));
                }
                let pid = g.s(&pname);
                // expressions follow the entity mapping's autogenerate setting; a relationship mapping's own one only warns
                let off = !attr && pm.attrs.get("autogenerateexpression").is_some_and(|v| v.trim() != "1");
                if off && !pm.attrs.contains_key("valueexpressiondata") {
                    warnings.push(format!("{input}: warning: Relationship Mapping \"{name}\".{pname} -- relationship mapping has nil value expression, during migration this will mean setting destination object to nil [2]"));
                }
                let pauto = auto;
                let value = match pm.attrs.get("valueexpressiondata") {
                    Some(t) => Some(g.decoded(&b64(t)?)?),
                    None if pauto && source_has(&pname, attr) && attr => Some(g.keypath("source", &pname)),
                    None if pauto && source_has(&pname, attr) => {
                        // the mapping of the relationship's destination entity
                        let target = de.and_then(|d| d.props.iter().find(|p| p.name == pname)).and_then(|p| match &p.kind {
                            Kind::Rel { dest, .. } => Some(dest.clone()),
                            Kind::Attr { .. } => None,
                        });
                        match target.and_then(|t| ems.iter().position(|m| m.attrs.get("destinationname") == Some(&t))) {
                            Some(i) => {
                                let sel = g.lit("destinationInstancesForEntityMappingNamed:sourceInstances:");
                                let op = g.var("manager");
                                let n = g.s(&names[i]);
                                let n = g.constant(n);
                                let kp = g.keypath("source", &pname);
                                Some(g.function(FUNCTION, sel, op, true, vec![n, kp]))
                            }
                            None => None,
                        }
                    }
                    None => None,
                };
                ids.push(g.obj(
                    &["NSPropertyMapping", "NSObject"],
                    vec![
                        ("NSDestinationPropertyName", F::R(Some(pid))),
                        ("NSValueExpression", F::R(value)),
                        ("NSUserInfo", F::R(None)),
                        ("NSPropertyTransforms", F::R(None)),
                    ],
                ));
            }
            Ok(g.add(N::Array(false, ids)))
        };
        let hash = |e: Option<&Entity>, g: &mut G| e.map(|e| g.add(N::Data(entity_hash(e))));
        let (sh, dh) = (hash(se, &mut g), hash(de, &mut g));
        let fetch = sid.map(|s| g.fetch(s));
        let pid = policy.map(|p| g.s(p));
        let attrs = props("attributemappings", true, &mut g, &mut warnings)?;
        let rels = props("relationshipmappings", false, &mut g, &mut warnings)?;
        mappings.push((
            nid,
            g.obj(
                &["NSEntityMapping", "NSObject"],
                vec![
                    ("NSMappingName", F::R(Some(nid))),
                    ("NSMappingType", F::I32(ty)),
                    ("NSSourceEntityName", F::R(sid)),
                    ("NSSourceEntityVersionHash", F::R(sh)),
                    ("NSDestinationEntityName", F::R(did)),
                    ("NSDestinationEntityVersionHash", F::R(dh)),
                    ("NSSourceExpression", F::R(fetch)),
                    ("NSUserInfo", F::R(None)),
                    ("NSEntityMigrationPolicyClassName", F::R(pid)),
                    ("NSAttributeMappings", F::R(Some(attrs))),
                    ("NSRelationshipMappings", F::R(Some(rels))),
                ],
            ),
        ));
    }
    let list = g.add(N::Array(false, mappings.iter().map(|(_, m)| *m).collect()));
    // by name, in the dictionary's own order
    let keys: Vec<&str> = mappings
        .iter()
        .map(|(n, _)| match &g.ns[*n] {
            N::Str(s) => s.as_str(),
            _ => "",
        })
        .collect();
    let order = super::ib::wk::plist::hash_order(&keys, false, &[]);
    let by_name = g.add(N::Dict(order.iter().map(|&i| mappings[i]).collect()));
    let root = g.obj(&["NSMappingModel", "NSObject"], vec![("NSEntityMappings", F::R(Some(list))), ("NSEntityMappingsByName", F::R(Some(by_name)))]);
    Ok((archive(&g, root), warnings))
}

// ---------------------------------------------------------------- command line

pub fn run(args: Vec<std::ffi::OsString>) -> anyhow::Result<i32> {
    Ok(main(&super::tools::strings(args)))
}

/// mapc's exit status
pub fn main(argv: &[String]) -> i32 {
    let (mut pos, mut quiet, mut i) = (vec![], false, 0);
    while i < argv.len() {
        match argv[i].as_str() {
            "--print-diagnostic-categories" => {
                print!("{CATEGORIES}");
                return 0;
            }
            "--mapc-no-warnings" => quiet = true,
            "--print-result" => {}
            // Swift Build's --sdkroot, --<platform>-deployment-target and --module, each with its value
            a if a.starts_with("--") => i += 1,
            a => pos.push(a),
        }
        i += 1;
    }
    let [input, output] = pos[..] else {
        print!("{USAGE}");
        return 1;
    };
    let xml = match std::fs::read(std::path::Path::new(input).join("xcmapping.xml")) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("error: mapc: {input}: {e}");
            return 1;
        }
    };
    match compile(&xml, input) {
        Ok((cdm, warnings)) => {
            if !quiet {
                warnings.iter().for_each(|w| eprintln!("{w}"));
            }
            if let Err(e) = std::fs::write(output, cdm) {
                let why = if e.kind() == std::io::ErrorKind::NotFound { "The folder doesn’t exist.".to_string() } else { e.to_string() };
                print!("mapc error - mapc failed to write result to {output}: {why}");
            }
            0
        }
        Err(Stop::Refuse(m)) => {
            super::tools::sweetpad("mapc", argv, &format!("warning: mapc: {m}; compiled with sweetpad's mapc instead")).unwrap_or_else(|| {
                eprintln!("error: mapc: {m}");
                1
            })
        }
        Err(Stop::Bad(m)) => {
            eprintln!("error: mapc: {m}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::testutil::fixtures;

    /// Apple's mapc (Xcode 27.2) on make_mapping.py's mapping models, byte for byte
    #[test]
    fn goldens() {
        let gold = fixtures("mapc").join("golden");
        let mut n = 0;
        for e in std::fs::read_dir(&gold).unwrap() {
            let p = e.unwrap().path();
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()).filter(|_| p.extension().is_some_and(|x| x == "cdm")) else {
                continue;
            };
            let src = fixtures("mapc").join(format!("src/{stem}.xcmappingmodel"));
            let (cdm, warnings) = compile(&std::fs::read(src.join("xcmapping.xml")).unwrap(), &format!("{stem}.xcmappingmodel")).ok().expect(stem);
            if cdm != std::fs::read(&p).unwrap() {
                let ours = std::env::temp_dir().join(format!("{stem}.cdm"));
                std::fs::write(&ours, &cdm).unwrap();
                panic!("{stem}.cdm differs from Apple's (ours: {})", ours.display());
            }
            let want = std::fs::read_to_string(gold.join(format!("{stem}.stderr"))).unwrap_or_default();
            assert_eq!(warnings.iter().map(|w| format!("{w}\n")).collect::<String>(), want, "{stem} warnings");
            n += 1;
        }
        assert!(n > 0);
    }

    /// Core Data's version hashes, from NSEntityDescription.versionHash on the Mac
    #[test]
    fn version_hashes() {
        let attr = |name: &str, ty, optional| Prop {
            name: name.into(),
            optional,
            transient: false,
            vhm: None,
            kind: Kind::Attr { ty, external: false, history: false },
        };
        let e = |props, unique, vhm: Option<&str>| Entity { name: "Thing".into(), abstract_: false, props, vhm: vhm.map(Into::into), unique };
        // one optional String attribute "ident", with and without a uniqueness constraint on it
        let hex = |e: &Entity| crate::hex(&entity_hash(e));
        assert!(hex(&e(vec![attr("ident", 700, true)], vec![], None)).starts_with("771e66ed1d674845ac00e84cd37e0b12"));
        assert!(hex(&e(vec![attr("ident", 700, true)], vec![vec!["ident".into()]], None)).starts_with("3af23f6a5198c231c9357b094b74d5df"));
        // constraints ["bb"], ["aa", "bb"] and a modifier: "vm", then "aa.bb", "bb"
        assert!(hex(&e(vec![attr("aa", 700, true), attr("bb", 700, true)], vec![vec!["bb".into()], vec!["aa".into(), "bb".into()]], Some("vm")))
            .starts_with("913c281d1df8b69ebf8d69bddb6a3131"));
        let rel = Prop {
            name: "rel".into(),
            optional: true,
            transient: false,
            vhm: None,
            kind: Kind::Rel { dest: "Other".into(), inverse: Some("back".into()), max: 1, min: 0, ordered: false },
        };
        assert!(hex(&e(vec![rel], vec![], None)).starts_with("fe9652a4faef0da04c8af47ef2cda398"));
    }

    #[test]
    fn command_line() {
        assert_eq!(main(&["only-one".into()]), 1);
        assert_eq!(main(&["--print-diagnostic-categories".into(), "a".into(), "b".into()]), 0);
    }
}
