//! `x86sim tool intentbuilderc`: Apple's SiriKit intent definition compiler for Linux, with Swift Build's interface
//! (Intents.xcspec, IntentsCompiler.swift):
//!   compile -input FILE -output DIR [-classPrefix P]: DIR/<name>.intentdefinition, the bundle resource (the input's
//!     bytes: Apple's tool re-serializes and adds an INIntentHash per intent, which older files lack and load without)
//!   generate -input FILE -output DIR -language Swift [-classPrefix P] [-swiftVersion V] [-visibility V]
//!     [-moduleName M] [-dryRun]: one Swift file per intent (<Intent>Intent.swift), enum with a header and type, in
//!     that order; -dryRun writes nothing and prints their paths, one per line (Swift Build's generated-file list).
//! The Swift is byte-identical to Xcode 27.2's intentbuilderc (27B52) on the probes in
//! tests/dev/fixtures/intentbuilder, which cover every parameter type it knows. Its rules, from Apple's generator
//! (IDEIntentBuilderCore's SupportedTypes.plist and its outputs):
//!   - a parameter's Swift type comes from its type's row (TYPES); a type it does not know is a String
//!   - enums without INEnumGeneratesHeader are the old per-intent kind: <Intent><Enum>, declared in the intent's file
//!   - a resolved parameter whose type has unsupported reasons (or that lists its own) gets its own resolution result
//!   - dynamic options need Configurable or SupportsResolution; model versions before 1.2 get the iOS 13 methods
//!   - the class prefix goes on every generated class name, not on the selectors that name the intent
use anyhow::{bail, Context, Result};
use plist::{Dictionary, Value};
use std::ffi::OsString;
use std::path::Path;

const USAGE: &str = "Usage: intentbuilderc compile -input <path> -output <path> [-classPrefix <classprefix>]
       intentbuilderc generate -input <path> -output <path> -language <language> [-classPrefix <classprefix>] [-swiftVersion <swiftversion>] [-visibility <visibility>] [-moduleName <modulename>] [-dryRun]
Options:
    -input PATH                              Compile the intent definition file at PATH
    -output PATH                             Output directory
    -language NAME                           Language of generated classes (\"Objective-C\", \"Swift\")
    -classPrefix NAME                        Class prefix to use for the generated classes
    -swiftVersion NAME                       Version of Swift to use for the generated classes
    -visibility (public, private, project)   Visibility attribute for the generated classes
    -moduleName NAME                         The name of the module that contains generated classes
    -dryRun                                  If specified, no code generation will be performed.";

const AVAIL12: &str = "@available(iOS 12.0, macOS 11.0, watchOS 5.0, *) @available(tvOS, unavailable)";
const AVAIL13: &str = "@available(iOS 13.0, macOS 11.0, watchOS 6.0, *)";
const AVAIL13_1016: &str = "@available(iOS 13.0, macOS 10.16, watchOS 6.0, *)";
const AVAIL12_12: &str = "@available(iOS 12.0, macOS 12.0, watchOS 5.0, *)";
const AVAIL14: &str = "@available(iOS 14.0, macOS 11.0, watchOS 7.0, *)";

pub fn run(argv: Vec<OsString>) -> Result<i32> {
    let argv: Vec<String> = argv.into_iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let usage = |msg: &str| -> Result<i32> {
        eprintln!("{USAGE}");
        bail!("{msg}")
    };
    let sub = argv.first().map(String::as_str);
    if !matches!(sub, Some("compile" | "generate")) {
        if argv.is_empty() {
            bail!("No arguments were given");
        }
        return usage("Unknown command");
    }
    let mut o = std::collections::HashMap::new();
    let mut dry_run = false;
    let mut it = argv[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-dryRun" => dry_run = true,
            "-input" | "-output" | "-language" | "-classPrefix" | "-swiftVersion" | "-visibility" | "-moduleName" => match it.next() {
                Some(v) => drop(o.insert(&a[1..], v.as_str())),
                None => return usage(&format!("Missing value for {a}")),
            },
            _ => return usage(&format!("Unknown argument: {a}")),
        }
    }
    let (Some(&input), Some(&output)) = (o.get("input"), o.get("output")) else {
        return usage(if sub == Some("generate") { "Missing input, output or language" } else { "Missing input or output" });
    };
    if sub == Some("compile") {
        load(Path::new(input))?;
        let name = super::pypath::basename(input);
        let dst = Path::new(output).join(format!("{}.intentdefinition", name.strip_suffix(".intentdefinition").unwrap_or(name)));
        std::fs::create_dir_all(output)?;
        std::fs::copy(input, &dst).with_context(|| dst.display().to_string())?;
        return Ok(0);
    }
    match o.get("language").copied() {
        None => return usage("Missing input, output or language"),
        Some("Swift") => {}
        Some("Objective-C") => bail!("Objective-C code generation is not supported on this platform"),
        Some(_) => return usage("Incorrect language, should be \"Objective-C\" or \"Swift\""),
    }
    let style = Style { prefix: o.get("classPrefix").copied().unwrap_or(""), internal: o.get("visibility") == Some(&"project") };
    let paths = generate(Path::new(input), output, dry_run, &style)?;
    if dry_run {
        for p in paths {
            println!("{p}");
        }
    }
    Ok(0)
}

/// How the generated classes are named and seen: -classPrefix, -visibility
#[derive(Default)]
pub struct Style<'a> {
    pub prefix: &'a str,
    /// -visibility project: `internal` (public and private both give `public`)
    pub internal: bool,
}

/// Writes the Swift files of one intent definition into `out` (not with `dry_run`); their paths. Customized system
/// intents (INIntentType System) and enums without a header get no file.
pub fn generate(input: &Path, out: &str, dry_run: bool, style: &Style) -> Result<Vec<String>> {
    let m = load(input)?;
    let list = |k: &str| m.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_dictionary).collect::<Vec<_>>();
    let enums = list("INEnums");
    // INIntentDefinitionModelVersion: before 1.2, dynamic options are the iOS 13 methods; none is the current model
    let legacy_options = s(&m, "INIntentDefinitionModelVersion").and_then(|v| v.split('.').map(|p| p.parse::<u32>().ok()).collect::<Option<Vec<_>>>()).is_some_and(|v| v < vec![1, 2]);
    let cx = Cx {
        prefix: style.prefix,
        legacy_options,
        headed: enums.iter().filter(|e| b(e, "INEnumGeneratesHeader")).filter_map(|e| s(e, "INEnumName")).map(String::from).collect(),
    };
    let mut files = vec![];
    for d in list("INIntents").into_iter().filter(|d| s(d, "INIntentType") != Some("System")) {
        files.push(cx.intent_file(&Intent::new(&cx, d), &enums));
    }
    for d in enums.iter().filter(|e| b(e, "INEnumGeneratesHeader")) {
        files.push(cx.enum_file(d));
    }
    for d in list("INTypes") {
        files.push(cx.type_file(d));
    }
    if style.internal {
        let re = regex_lite::Regex::new(r"\bpublic\b").unwrap();
        for (_, text) in &mut files {
            *text = re.replace_all(text, "internal").into_owned();
        }
    }
    use super::pypath::{join, normpath};
    let paths: Vec<String> = files.iter().map(|(n, _)| normpath(&join(out, n))).collect();
    if !dry_run {
        std::fs::create_dir_all(out).with_context(|| out.to_string())?;
        for ((_, text), p) in files.iter().zip(&paths) {
            std::fs::write(p, text).with_context(|| p.clone())?;
        }
    }
    Ok(paths)
}

fn load(path: &Path) -> Result<Dictionary> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if !path.is_file() {
        bail!("{}: The file \u{201c}{name}\u{201d} doesn\u{2019}t exist.", path.display());
    }
    match plist::Value::from_file(path).with_context(|| name.to_string())? {
        Value::Dictionary(d) => Ok(d),
        _ => bail!("{name}: not a dictionary"),
    }
}

fn s<'a>(d: &'a Dictionary, k: &str) -> Option<&'a str> {
    d.get(k)?.as_string()
}

fn b(d: &Dictionary, k: &str) -> bool {
    d.get(k).and_then(Value::as_boolean).unwrap_or(false)
}

fn dicts<'a>(d: &'a Dictionary, k: &str) -> impl Iterator<Item = &'a Dictionary> {
    d.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_dictionary)
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// A row of Apple's SupportedTypes.plist: what a parameter of that type is in Swift
struct Ty {
    name: &'static str,
    swift: &'static str,
    /// SwiftOptional: `T?` and `[E]?`
    opt: bool,
    /// SwiftCollectionType: the element of a multiple-value parameter (else `swift`)
    coll: Option<&'static str>,
    /// SwiftReferenceType: the element of its options collection (else the element)
    reference: Option<&'static str>,
    /// ResolutionResultType ("(null)" without one, as Apple writes it)
    result: Option<&'static str>,
    /// SwiftAPIAvailability
    avail: Option<&'static str>,
    /// UnsupportedReasons' codes
    reasons: &'static [&'static str],
    requires_dynamic: bool,
    import: Option<&'static str>,
}

#[rustfmt::skip]
const TYPES: &[Ty] = &[
    Ty { name: "Decimal", swift: "NSNumber", opt: true, coll: Some("Double"), reference: None, result: Some("INDoubleResolutionResult"), avail: None, reasons: &["negativeNumbersNotSupported", "greaterThanMaximumValue", "lessThanMinimumValue"], requires_dynamic: false, import: None },
    Ty { name: "Integer", swift: "NSNumber", opt: true, coll: Some("Int"), reference: None, result: Some("INIntegerResolutionResult"), avail: None, reasons: &["negativeNumbersNotSupported", "greaterThanMaximumValue", "lessThanMinimumValue"], requires_dynamic: false, import: None },
    Ty { name: "Boolean", swift: "NSNumber", opt: true, coll: Some("NSNumber"), reference: None, result: Some("INBooleanResolutionResult"), avail: Some(AVAIL13_1016), reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Double", swift: "Double", opt: false, coll: None, reference: None, result: Some("INDoubleResolutionResult"), avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Int32", swift: "Int", opt: false, coll: Some("Int"), reference: None, result: Some("INIntegerResolutionResult"), avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Int64", swift: "Integer", opt: false, coll: None, reference: None, result: Some("INIntegerResolutionResult"), avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Bool", swift: "Bool", opt: false, coll: Some("NSNumber"), reference: None, result: Some("INBooleanResolutionResult"), avail: Some(AVAIL13_1016), reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "String", swift: "String", opt: true, coll: None, reference: Some("NSString"), result: Some("INStringResolutionResult"), avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Dictionary", swift: "Dictionary", opt: true, coll: None, reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Data", swift: "Data", opt: true, coll: None, reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "File", swift: "INFile", opt: true, coll: None, reference: None, result: Some("INFileResolutionResult"), avail: Some(AVAIL13_1016), reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Date", swift: "Date", opt: true, coll: None, reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "DateComponents", swift: "DateComponents", opt: true, coll: None, reference: Some("NSDateComponents"), result: Some("INDateComponentsResolutionResult"), avail: Some(AVAIL13_1016), reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "TimeInterval", swift: "NSNumber", opt: true, coll: Some("NSNumber"), reference: None, result: Some("INTimeIntervalResolutionResult"), avail: Some(AVAIL13_1016), reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Distance", swift: "Measurement<UnitLength>", opt: true, coll: None, reference: Some("NSMeasurement"), result: Some("INLengthResolutionResult"), avail: None, reasons: &["negativeNumbersNotSupported"], requires_dynamic: false, import: None },
    Ty { name: "Temperature", swift: "Measurement<UnitTemperature>", opt: true, coll: None, reference: Some("NSMeasurement"), result: Some("INTemperatureResolutionResult"), avail: None, reasons: &["negativeNumbersNotSupported"], requires_dynamic: false, import: None },
    Ty { name: "Mass", swift: "Measurement<UnitMass>", opt: true, coll: None, reference: Some("NSMeasurement"), result: Some("INMassResolutionResult"), avail: Some(AVAIL13_1016), reasons: &["negativeNumbersNotSupported"], requires_dynamic: false, import: None },
    Ty { name: "Volume", swift: "Measurement<UnitVolume>", opt: true, coll: None, reference: Some("NSMeasurement"), result: Some("INVolumeResolutionResult"), avail: Some(AVAIL13_1016), reasons: &["negativeNumbersNotSupported"], requires_dynamic: false, import: None },
    Ty { name: "Speed", swift: "Measurement<UnitSpeed>", opt: true, coll: None, reference: Some("NSMeasurement"), result: Some("INSpeedResolutionResult"), avail: Some(AVAIL13_1016), reasons: &["negativeNumbersNotSupported"], requires_dynamic: false, import: None },
    Ty { name: "Energy", swift: "Measurement<UnitEnergy>", opt: true, coll: None, reference: Some("NSMeasurement"), result: Some("INEnergyResolutionResult"), avail: Some(AVAIL13_1016), reasons: &["negativeNumbersNotSupported"], requires_dynamic: false, import: None },
    Ty { name: "DecimalNumber", swift: "Decimal", opt: true, coll: None, reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "URL", swift: "URL", opt: true, coll: None, reference: Some("NSURL"), result: Some("INURLResolutionResult"), avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "UUID", swift: "UUID", opt: true, coll: None, reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "UserActivity", swift: "UserActivity", opt: true, coll: None, reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Range", swift: "Range", opt: false, coll: Some("NSValue *"), reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Placemark", swift: "CLPlacemark", opt: true, coll: None, reference: None, result: Some("INPlacemarkResolutionResult"), avail: None, reasons: &[], requires_dynamic: false, import: Some("CoreLocation") },
    Ty { name: "Location", swift: "CLLocation", opt: true, coll: None, reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: Some("CoreLocation") },
    Ty { name: "Person", swift: "INPerson", opt: true, coll: None, reference: None, result: Some("INPersonResolutionResult"), avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "SpeakableString", swift: "INSpeakableString", opt: true, coll: None, reference: None, result: Some("INSpeakableStringResolutionResult"), avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "DateComponentsRange", swift: "INDateComponentsRange", opt: true, coll: None, reference: None, result: Some("INDateComponentsRangeResolutionResult"), avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "Image", swift: "INImage", opt: true, coll: None, reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "ConditionalOperator", swift: "INConditionalOperator", opt: false, coll: Some("NSNumber *"), reference: None, result: None, avail: None, reasons: &[], requires_dynamic: false, import: None },
    Ty { name: "CurrencyAmount", swift: "INCurrencyAmount", opt: true, coll: None, reference: None, result: Some("INCurrencyAmountResolutionResult"), avail: Some(AVAIL12_12), reasons: &["negativeNumbersNotSupported", "greaterThanMaximumValue", "lessThanMinimumValue"], requires_dynamic: false, import: None },
    Ty { name: "PaymentMethod", swift: "INPaymentMethod", opt: true, coll: None, reference: None, result: Some("INPaymentMethodResolutionResult"), avail: None, reasons: &[], requires_dynamic: true, import: None },
];

/// What a parameter or property is in Swift
struct Kind {
    /// the single value's type, without `?`
    single: String,
    opt: bool,
    /// a multiple value's element
    elem: String,
    /// the element of its options collection
    option: String,
    /// its resolution result (a single value's)
    result: String,
    avail: Option<&'static str>,
    reasons: &'static [&'static str],
    requires_dynamic: bool,
    import: Option<&'static str>,
}

impl Kind {
    fn ty(t: &Ty) -> Kind {
        let elem = t.coll.unwrap_or(t.swift).to_string();
        Kind {
            single: t.swift.into(),
            opt: t.opt,
            option: t.reference.unwrap_or(&elem).into(),
            elem,
            result: t.result.unwrap_or("(null)").into(),
            avail: t.avail,
            reasons: t.reasons,
            requires_dynamic: t.requires_dynamic,
            import: t.import,
        }
    }

    /// An INObject subclass: a custom type or a system one (INIntentParameterObjectTypeNamespace System)
    fn object(name: String) -> Kind {
        Kind {
            single: name.clone(),
            opt: true,
            elem: name.clone(),
            option: name.clone(),
            result: format!("{name}ResolutionResult"),
            avail: None,
            reasons: &[],
            requires_dynamic: false,
            import: None,
        }
    }
}

/// The definition-wide facts the generated names and methods depend on
struct Cx<'a> {
    prefix: &'a str,
    legacy_options: bool,
    /// enums with INEnumGeneratesHeader: their own file and name; the others are declared per intent
    headed: Vec<String>,
}

/// One INIntentParameter* / INIntentResponseParameter* / INTypeProperty* dictionary (`pre` is the key prefix)
struct Param {
    name: String,
    kind: Kind,
    /// a legacy enum (no header) this one uses
    legacy_enum: Option<String>,
    multi: bool,
    resolves: bool,
    dynamic: bool,
    search: bool,
    /// the unsupported reasons of its own resolution result
    reasons: Vec<String>,
}

impl Cx<'_> {
    /// `intent`: the intent whose file declares legacy enums (None for a type's properties)
    fn param(&self, d: &Dictionary, pre: &str, intent: Option<&str>) -> Param {
        let k = |key: &str| s(d, &format!("{pre}{key}"));
        let flag = |key: &str| b(d, &format!("{pre}{key}"));
        let ty = k("Type").unwrap_or_default();
        let mut legacy_enum = None;
        let kind = if let Some(e) = k("EnumType") {
            let class = match intent.filter(|_| !self.headed.iter().any(|h| h == e)) {
                Some(i) => {
                    legacy_enum = Some(e.to_string());
                    format!("{}{i}{e}", self.prefix)
                }
                None => format!("{}{e}", self.prefix),
            };
            Kind { single: class, opt: false, elem: "Int".into(), option: "Int".into(), result: format!("{}{e}ResolutionResult", self.prefix), avail: None, reasons: &[], requires_dynamic: false, import: None }
        } else if let Some(o) = k("ObjectType") {
            Kind::object(if k("ObjectTypeNamespace") == Some("System") { format!("IN{o}") } else { format!("{}{o}", self.prefix) })
        } else if ty == "Object" {
            Kind::object("INObject".into())
        } else {
            Kind::ty(TYPES.iter().find(|t| t.name == ty).unwrap_or_else(|| TYPES.iter().find(|t| t.name == "String").unwrap()))
        };
        // the type's own reasons the parameter does not list, then the parameter's
        let own: Vec<String> = dicts(d, &format!("{pre}UnsupportedReasons")).filter_map(|r| s(r, &format!("{pre}UnsupportedReasonCode"))).map(String::from).collect();
        let mut reasons: Vec<String> = kind.reasons.iter().filter(|r| !own.iter().any(|o| o == *r)).map(|r| r.to_string()).collect();
        reasons.extend(own);
        Param {
            name: k("Name").unwrap_or_default().into(),
            legacy_enum,
            multi: flag("SupportsMultipleValues"),
            resolves: flag("SupportsResolution"),
            dynamic: (flag("SupportsDynamicEnumeration") || kind.requires_dynamic) && (flag("Configurable") || flag("SupportsResolution")),
            search: flag("SupportsSearch"),
            reasons,
            kind,
        }
    }
}

impl Param {
    /// The property's type as written
    fn swift_type(&self) -> String {
        let q = if self.kind.opt { "?" } else { "" };
        if self.multi {
            format!("[{}]{q}", self.kind.elem)
        } else {
            format!("{}{q}", self.kind.single)
        }
    }

    /// Its type in a response initializer and in its default value (`?` there)
    fn plain_type(&self) -> String {
        if self.multi {
            format!("[{}]", self.kind.elem)
        } else {
            self.kind.single.clone()
        }
    }

    /// The property line, with its type's availability (`default`: what a property without one gets)
    fn property(&self, default: Option<&str>) -> String {
        let body = format!("    @NSManaged public var {}: {}", self.name, self.swift_type());
        match self.kind.avail.or(default) {
            Some(a) => format!("    {a}\n{body}"),
            None => body,
        }
    }
}

/// Property declarations as intentbuilderc joins them: a blank line before each with an availability
fn prop_block(params: &[Param], default: Option<&str>) -> String {
    let lines: Vec<String> = params.iter().map(|p| p.property(default)).collect();
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
            if l.starts_with("    @available") {
                out.push('\n');
            }
        }
        out.push_str(l);
    }
    out
}

struct Code {
    name: String,
    format: String,
}

const STANDARD_CODES: [&str; 6] = ["ready", "continueInApp", "inProgress", "success", "failure", "failureRequiringAppLaunch"];

struct Intent {
    /// INIntentName, as the selectors name it
    name: String,
    /// the class prefix and the name: what the generated classes are named after
    class: String,
    params: Vec<Param>,
    out_params: Vec<Param>,
    widgets: bool,
    codes: Vec<Code>,
}

impl Intent {
    fn new(cx: &Cx, d: &Dictionary) -> Intent {
        let name = s(d, "INIntentName").unwrap_or_default().to_string();
        let empty = Dictionary::new();
        let resp = d.get("INIntentResponse").and_then(Value::as_dictionary).unwrap_or(&empty);
        Intent {
            class: format!("{}{name}", cx.prefix),
            params: dicts(d, "INIntentParameters").map(|p| cx.param(p, "INIntentParameter", Some(&name))).collect(),
            out_params: dicts(resp, "INIntentResponseParameters").map(|p| cx.param(p, "INIntentResponseParameter", Some(&name))).collect(),
            widgets: b(d, "INIntentEligibleForWidgets"),
            codes: dicts(resp, "INIntentResponseCodes")
                .map(|c| Code { name: s(c, "INIntentResponseCodeName").unwrap_or_default().into(), format: s(c, "INIntentResponseCodeFormatString").unwrap_or_default().into() })
                .collect(),
            name,
        }
    }

    fn custom_codes(&self) -> impl Iterator<Item = &Code> {
        self.codes.iter().filter(|c| !STANDARD_CODES.contains(&c.name.as_str()))
    }

    /// Its parameters' own resolution results: resolved, with unsupported reasons
    fn custom_results(&self) -> impl Iterator<Item = &Param> {
        self.params.iter().filter(|p| p.resolves && !p.reasons.is_empty())
    }

    fn result_class(&self, p: &Param) -> String {
        format!("{}{}ResolutionResult", self.class, cap(&p.name))
    }
}

/// The file's head; `imports`: the modules its types need beyond Intents
fn header(name: &str, imports: &[&str]) -> String {
    let more: String = imports.iter().map(|i| format!("import {i}\n")).collect();
    format!("//\n// {name}.swift\n//\n// This file was automatically generated and should not be edited.\n//\n\n#if canImport(Intents)\n\nimport Intents\n{more}\n")
}

fn imports<'a>(params: impl Iterator<Item = &'a Param>) -> Vec<&'static str> {
    let mut v = vec![];
    for i in params.filter_map(|p| p.kind.import) {
        if !v.contains(&i) {
            v.push(i);
        }
    }
    v
}

const FOOTER: &str = "#endif\n";

fn enum_cases(d: &Dictionary) -> String {
    dicts(d, "INEnumValues")
        .map(|v| format!("    case `{}` = {}", s(v, "INEnumValueName").unwrap_or_default(), v.get("INEnumValueIndex").and_then(Value::as_signed_integer).unwrap_or(0)))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Cx<'_> {
    fn intent_file(&self, it: &Intent, enums: &[&Dictionary]) -> (String, String) {
        let mut blocks = vec![];
        // the legacy enums it uses, in the order its parameters and response parameters first use them
        let mut used: Vec<&str> = vec![];
        for e in it.params.iter().chain(&it.out_params).filter_map(|p| p.legacy_enum.as_deref()) {
            if !used.contains(&e) {
                used.push(e);
            }
        }
        for e in used {
            let Some(d) = enums.iter().find(|d| s(d, "INEnumName") == Some(e)) else { continue };
            let (old, new) = (format!("{}{e}", it.class), format!("{}{e}", self.prefix));
            let msg = format!("{old} is deprecated. Please use {new} instead. You can update this by tapping the warning icon next to this enum in the Intent Definition file");
            blocks.push(format!("@available(iOS, introduced: 12.0, deprecated: 12.0, message: \"{msg}\", renamed: \"{new}\")\n@available(watchOS, introduced: 5.0, deprecated: 5.0, message: \"{msg}\", renamed: \"{new}\")\n@objc public enum {old}: Int {{\n{}\n}}", enum_cases(d)));
        }
        blocks.push(intent_class(it));
        blocks.push(self.intent_protocol(it));
        blocks.push(response_code_enum(it));
        blocks.push(response_class(it));
        for p in it.custom_results() {
            let (class, reason) = (it.result_class(p), format!("{}{}UnsupportedReason", it.class, cap(&p.name)));
            let cases: Vec<String> = p.reasons.iter().enumerate().map(|(i, r)| if i == 0 { format!("    case {r} = 1") } else { format!("    case {r}") }).collect();
            blocks.push(format!("{AVAIL13}\n@objc public enum {reason}: Int {{\n{}\n}}", cases.join("\n")));
            blocks.push(format!(
                "{AVAIL13}\n@objc({class})\npublic class {class}: {} {{\n    @objc(unsupportedForReason:)\n    public class func unsupported(forReason reason: {reason}) -> Self {{\n        return __unsupported(withReason: reason.rawValue)\n    }}\n}}",
                p.kind.result
            ));
        }
        let name = format!("{}Intent", it.class);
        let head = header(&name, &imports(it.params.iter().chain(&it.out_params)));
        (format!("{name}.swift"), format!("{head}{}\n\n{FOOTER}", blocks.join("\n\n")))
    }

    fn intent_protocol(&self, it: &Intent) -> String {
        let i = format!("{}Intent", it.class);
        let resolving: Vec<&Param> = it.params.iter().filter(|p| p.resolves).collect();
        let dynamic: Vec<&Param> = it.params.iter().filter(|p| p.dynamic).collect();
        let mut sections = vec![];
        if !it.widgets {
            sections.push(handling_section(it));
        }
        if !resolving.is_empty() {
            sections.push(resolution_section(it, &resolving));
        }
        if !dynamic.is_empty() {
            sections.push(self.dynamic_section(it, &dynamic));
        }
        sections.push(confirm_section(it));
        if it.widgets {
            sections.push(handling_section(it));
        }
        if !dynamic.is_empty() {
            sections.push(defaults_section(it, &dynamic));
            if !self.legacy_options {
                sections.push(deprecated_section(it, &dynamic));
            }
        }
        format!("/*!\n @abstract Protocol to declare support for handling a {i}. By implementing this protocol, a class can provide logic for resolving, confirming and handling the intent.\n @discussion The minimum requirement for an implementing class is that it should be able to handle the intent. The confirmation method is optional. The handling method is always called last, after confirming the intent.\n */\n{AVAIL12}\n@objc({i}Handling)\npublic protocol {i}Handling: NSObjectProtocol {{\n\n{}\n\n}}", sections.join("\n\n"))
    }

    /// The options methods: an INObjectCollection from iOS 14 (searchable ones always; before model 1.2 named
    /// provide<P>Options), else, before model 1.2, the optional iOS 13 array methods
    fn dynamic_section(&self, it: &Intent, params: &[&Param]) -> String {
        let (n, i) = (&it.name, format!("{}Intent", it.class));
        let term_doc = if params.iter().any(|p| p.search) { "     @param  searchTerm The search term\n" } else { "" };
        let items: Vec<String> = params
            .iter()
            .map(|p| {
                let c = cap(&p.name);
                if self.legacy_options && !p.search {
                    let e = &p.kind.elem;
                    return format!(
                        "    {AVAIL13}\n    @available(*, renamed: \"provide{c}Options(for:)\")\n    @objc(provide{c}OptionsFor{n}:withCompletion:)\n    optional func provide{c}Options(for intent: {i}, with completion: @escaping ([{e}]?, Error?) -> Swift.Void)\n\n    {AVAIL13}\n    @objc(provide{c}OptionsFor{n}:withCompletion:)\n    optional func provide{c}Options(for intent: {i}) async throws -> [{e}]"
                    );
                }
                let m = if self.legacy_options { format!("provide{c}Options") } else { format!("provide{c}OptionsCollection") };
                let e = &p.kind.option;
                let (sig, sel, renamed) = if p.search { (", searchTerm: String?", "searchTerm:", "(for:searchTerm:)") } else { ("", "", "(for:)") };
                format!(
                    "    {AVAIL14}\n    @available(*, renamed: \"{m}{renamed}\")\n    @objc({m}For{n}:{sel}withCompletion:)\n    func {m}(for intent: {i}{sig}, with completion: @escaping (INObjectCollection<{e}>?, Error?) -> Swift.Void)\n\n    {AVAIL14}\n    @objc({m}For{n}:{sel}withCompletion:)\n    func {m}(for intent: {i}{sig}) async throws -> INObjectCollection<{e}>"
                )
            })
            .collect();
        format!("    /*!\n     @abstract Dynamic options methods - provide options for the parameter at runtime\n     @discussion Called to query dynamic options for the parameter and this intent in its current form.\n\n     @param  intent The input intent\n{term_doc}     @param  completion The response block contains options for the parameter\n     */\n{}", items.join("\n\n"))
    }

    fn enum_file(&self, d: &Dictionary) -> (String, String) {
        // the selectors name it without the class prefix
        let bare = s(d, "INEnumName").unwrap_or_default();
        let n = format!("{}{bare}", self.prefix);
        let code = format!(
            "{AVAIL12}\n@objc public enum {n}: Int {{\n{}\n}}\n\n{AVAIL13} @available(tvOS, unavailable)\n@objc({n}ResolutionResult)\npublic class {n}ResolutionResult: INEnumResolutionResult {{\n\n    // This resolution result is for when the app extension wants to tell Siri to proceed, with a given {n}. The resolvedValue can be different than the original {n}. This allows app extensions to apply business logic constraints.\n    // Use notRequired() to continue with a 'nil' value.\n    @objc(successWithResolved{bare}:)\n    public class func success(with resolvedValue: {n}) -> Self {{\n        return __success(withResolvedValue: resolvedValue.rawValue)\n    }}\n\n    // This resolution result is to ask Siri to confirm if this is the value with which the user wants to continue.\n    @objc(confirmationRequiredWith{bare}ToConfirm:)\n    public class func confirmationRequired(with valueToConfirm: {n}) -> Self {{\n        return __confirmationRequiredWithValue(toConfirm: valueToConfirm.rawValue)\n    }}\n}}",
            enum_cases(d)
        );
        (format!("{n}.swift"), format!("{}{code}\n\n{FOOTER}", header(&n, &[])))
    }

    fn type_file(&self, d: &Dictionary) -> (String, String) {
        let bare = s(d, "INTypeName").unwrap_or_default();
        let n = format!("{}{bare}", self.prefix);
        // the default properties are INObject's
        let props: Vec<Param> = dicts(d, "INTypeProperties").filter(|p| !b(p, "INTypePropertyDefault")).map(|p| self.param(p, "INTypeProperty", None)).collect();
        let body = if props.is_empty() { String::new() } else { format!("{}\n\n", prop_block(&props, Some(AVAIL13))) };
        let code = format!(
            "{AVAIL12}\n@objc({n})\npublic class {n}: INObject {{\n\n{body}    override public class var supportsSecureCoding: Bool {{ true }}\n\n}}\n\n{AVAIL13} @available(tvOS, unavailable)\n@objc({n}ResolutionResult)\npublic class {n}ResolutionResult: INObjectResolutionResult {{\n\n    // This resolution result is for when the app extension wants to tell Siri to proceed, with a given {n}. The resolvedValue can be different than the original {n}. This allows app extensions to apply business logic constraints.\n    // Use notRequired() to continue with a 'nil' value.\n    @objc(successWithResolved{bare}:)\n    public class func success(with resolvedObject: {n}) -> Self {{\n        return super.success(with: resolvedObject)\n    }}\n\n    // This resolution result is to ask Siri to disambiguate between the provided {n}.\n    @objc(disambiguationWith{bare}sToDisambiguate:)\n    public class func disambiguation(with objectsToDisambiguate: [{n}]) -> Self {{\n        return super.disambiguation(with: objectsToDisambiguate)\n    }}\n\n    // This resolution result is to ask Siri to confirm if this is the value with which the user wants to continue.\n    @objc(confirmationRequiredWith{bare}ToConfirm:)\n    public class func confirmationRequired(with objectToConfirm: {n}?) -> Self {{\n        return super.confirmationRequired(with: objectToConfirm)\n    }}\n\n    @available(*, unavailable)\n    override public class func success(with resolvedObject: INObject) -> Self {{\n        fatalError()\n    }}\n\n    @available(*, unavailable)\n    override public class func disambiguation(with objectsToDisambiguate: [INObject]) -> Self {{\n        fatalError()\n    }}\n\n    @available(*, unavailable)\n    override public class func confirmationRequired(with objectToConfirm: INObject?) -> Self {{\n        fatalError()\n    }}\n\n}}"
        );
        (format!("{n}.swift"), format!("{}{code}\n\n{FOOTER}", header(&n, &imports(props.iter()))))
    }
}

fn intent_class(it: &Intent) -> String {
    let body = if it.params.is_empty() { "\n\n".into() } else { format!("\n\n{}\n\n", prop_block(&it.params, None)) };
    format!("{AVAIL12}\n@objc({0}Intent)\npublic class {0}Intent: INIntent {{{body}}}", it.class)
}

fn resolution_section(it: &Intent, params: &[&Param]) -> String {
    let (n, i) = (&it.name, format!("{}Intent", it.class));
    let items: Vec<String> = params
        .iter()
        .map(|p| {
            let c = cap(&p.name);
            let r = if p.reasons.is_empty() { p.kind.result.clone() } else { it.result_class(p) };
            let r = if p.multi { format!("[{r}]") } else { r };
            format!(
                "    {AVAIL13}\n    @available(*, renamed: \"resolve{c}(for:)\")\n    @objc(resolve{c}For{n}:withCompletion:)\n    func resolve{c}(for intent: {i}, with completion: @escaping ({r}) -> Swift.Void)\n\n    {AVAIL13}\n    @objc(resolve{c}For{n}:withCompletion:)\n    func resolve{c}(for intent: {i}) async -> {r}"
            )
        })
        .collect();
    format!("    /*!\n     @abstract Resolution methods - Determine if this intent is ready for the next step (confirmation)\n     @discussion Called to make sure the app extension is capable of handling this intent in its current form. This method is for validating if the intent needs any further fleshing out.\n\n     @param  intent The input intent\n     @param  completion The response block contains an INIntentResolutionResult for the parameter being resolved\n\n     @see INIntentResolutionResult\n     */\n{}", items.join("\n\n"))
}

fn confirm_section(it: &Intent) -> String {
    let (n, i) = (&it.name, format!("{}Intent", it.class));
    format!("    @available(*, renamed: \"confirm(intent:)\")\n    @objc(confirm{n}:completion:)\n    optional func confirm(intent: {i}, completion: @escaping ({i}Response) -> Swift.Void)\n\n    /*!\n     @abstract Confirmation method - Validate that this intent is ready for the next step (i.e. handling)\n     @discussion Called prior to asking the app to handle the intent. The app should return a response object that contains additional information about the intent, which may be relevant for the system to show the user prior to handling. If unimplemented, the system will assume the intent is valid, and will assume there is no additional information relevant to this intent.\n\n     @param  intent The input intent\n     @param  completion The response block contains a {i}Response containing additional details about the intent that may be relevant for the system to show the user prior to handling.\n\n     @see {i}Response\n     */\n    {AVAIL13}\n    @objc(confirm{n}:completion:)\n    optional func confirm(intent: {i}) async -> {i}Response")
}

/// The handle methods: required (completion variant first, the doc above the async one) unless the intent is
/// eligible for widgets (doc first, both optional)
fn handling_section(it: &Intent) -> String {
    let (n, i) = (&it.name, format!("{}Intent", it.class));
    let doc = format!("    /*!\n     @abstract Handling method - Execute the task represented by the {i} that's passed in\n     @discussion Called to actually execute the intent. The app must return a response for this intent.\n\n     @param  intent The input intent\n     @param  completion The response handling block takes a {i}Response containing the details of the result of having executed the intent\n\n     @see  {i}Response\n     */");
    let completion = |opt: &str| {
        format!("    @available(*, renamed: \"handle(intent:)\")\n    @objc(handle{n}:completion:)\n    {opt}func handle(intent: {i}, completion: @escaping ({i}Response) -> Swift.Void)\n    \n")
    };
    let asynchronous = |opt: &str| format!("    {AVAIL13}\n    @objc(handle{n}:completion:)\n    {opt}func handle(intent: {i}) async -> {i}Response");
    if it.widgets {
        format!("{doc}\n{}{}", completion("optional "), asynchronous("optional "))
    } else {
        format!("{}{doc}\n{}", completion(""), asynchronous(""))
    }
}

fn defaults_section(it: &Intent, params: &[&Param]) -> String {
    let (n, i) = (&it.name, format!("{}Intent", it.class));
    let items: Vec<String> = params
        .iter()
        .map(|p| {
            let c = cap(&p.name);
            format!("    {AVAIL14}\n    @objc(default{c}For{n}:)\n    optional func default{c}(for intent: {i}) -> {}?", p.plain_type())
        })
        .collect();
    format!("    /*!\n     @abstract Default values for parameters with dynamic options\n     @discussion Called to query the parameter default value.\n     */\n{}", items.join("\n\n"))
}

fn deprecated_section(it: &Intent, params: &[&Param]) -> String {
    let (n, i) = (&it.name, format!("{}Intent", it.class));
    let items: Vec<String> = params
        .iter()
        .map(|p| {
            let (c, e) = (cap(&p.name), &p.kind.elem);
            format!("    @available(iOS, introduced: 13.0, deprecated: 14.0, message: \"\")\n    @available(watchOS, introduced: 6.0, deprecated: 7.0, message: \"\")\n    @objc(provide{c}OptionsFor{n}:withCompletion:)\n    optional func provide{c}Options(for intent: {i}, with completion: @escaping ([{e}]?, Error?) -> Swift.Void)")
        })
        .collect();
    format!("    /*!\n     @abstract Deprecated dynamic options methods.\n     */\n{}", items.join("\n\n"))
}

/// The standard codes, then the definition's own from 100
fn response_code_enum(it: &Intent) -> String {
    let mut cases = String::new();
    for (k, c) in it.custom_codes().enumerate() {
        cases.push_str(&if k == 0 { format!("\n    case {} = 100", c.name) } else { format!("\n    case {}", c.name) });
    }
    format!("/*!\n @abstract Constants indicating the state of the response.\n */\n{AVAIL12}\n@objc public enum {}IntentResponseCode: Int {{\n    case unspecified = 0\n    case ready\n    case continueInApp\n    case inProgress\n    case success\n    case failure\n    case failureRequiringAppLaunch{cases}\n}}", it.class)
}

fn response_class(it: &Intent) -> String {
    let r = format!("{}IntentResponse", it.class);
    let mut parts = vec![];
    if !it.out_params.is_empty() {
        parts.push(prop_block(&it.out_params, None));
    }
    parts.push(format!("    /*!\n     @abstract The response code indicating your success or failure in confirming or handling the intent.\n     */\n    @objc public fileprivate(set) var code: {r}Code = .unspecified"));
    parts.push(format!("    /*!\n     @abstract Initializes the response object with the specified code and user activity object.\n     @discussion The app extension has the option of capturing its private state as an NSUserActivity and returning it as the 'currentActivity'. If the app is launched, an NSUserActivity will be passed in with the private state. The NSUserActivity may also be used to query the app's UI extension (if provided) for a view controller representing the current intent handling state. In the case of app launch, the NSUserActivity will have its activityType set to the name of the intent. This intent object will also be available in the NSUserActivity.interaction property.\n\n     @param  code The response code indicating your success or failure in confirming or handling the intent.\n     @param  userActivity The user activity object to use when launching your app. Provide an object if you want to add information that is specific to your app. If you specify nil, the system automatically creates a user activity object for you, sets its type to the class name of the intent being handled, and fills it with an INInteraction object containing the intent and your response.\n     */\n    @objc(initWithCode:userActivity:)\n    public convenience init(code: {r}Code, userActivity: NSUserActivity?) {{\n        self.init()\n        self.code = code\n        self.userActivity = userActivity\n    }}"));
    // a convenience initializer per code whose format string names response parameters ("Posting failed.
    // ${failureReason}"): the standard codes in their order, then the definition's own
    let token = regex_lite::Regex::new(r"\$\{(\w+)\}").unwrap();
    let standard = STANDARD_CODES.iter().filter_map(|n| it.codes.iter().find(|c| c.name == *n));
    for c in standard.chain(it.custom_codes()) {
        let mut ps: Vec<&Param> = vec![];
        for t in token.captures_iter(&c.format) {
            if let Some(p) = it.out_params.iter().find(|p| p.name == t[1]) {
                if !ps.iter().any(|q| q.name == p.name) {
                    ps.push(p);
                }
            }
        }
        if ps.is_empty() {
            continue;
        }
        let avail = ps.iter().find_map(|p| p.kind.avail).map(|a| format!("    {a}\n")).unwrap_or_default();
        let sel: String = ps.iter().enumerate().map(|(k, p)| if k == 0 { format!("{}:", cap(&p.name)) } else { format!("{}:", p.name) }).collect();
        let args: Vec<String> = ps.iter().map(|p| format!("{}: {}", p.name, p.plain_type())).collect();
        let sets: String = ps.iter().map(|p| format!("        intentResponse.{0} = {0}\n", p.name)).collect();
        parts.push(format!(
            "    /*!\n     @abstract Initializes and returns the response object with the {0} code.\n     */\n{avail}    @objc({0}IntentResponseWith{sel})\n    public static func {0}({1}) -> {r} {{\n        let intentResponse = {r}(code: .{0}, userActivity: nil)\n{sets}        return intentResponse\n    }}",
            c.name,
            args.join(", ")
        ));
    }
    format!("{AVAIL12}\n@objc({r})\npublic class {r}: INIntentResponse {{\n\n{}\n\n}}", parts.join("\n\n"))
}

#[cfg(test)]
mod tests {
    /// Every case in tests/dev/fixtures/intentbuilder (see its _make/README): generate and -dryRun, compared with
    /// Xcode 27.2's intentbuilderc byte for byte
    #[test]
    fn same_as_xcode() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/dev/fixtures/intentbuilder");
        let mut cases: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().map(|e| e.path()).filter(|p| p.join("args").is_file()).collect();
        cases.sort();
        assert!(cases.len() >= 20);
        let tmp = std::env::temp_dir().join(format!("x86sim-intentbuilder-test-{}", std::process::id()));
        for case in cases {
            let args = std::fs::read_to_string(case.join("args")).unwrap();
            let args: Vec<&str> = args.split_whitespace().collect();
            let arg = |k: &str| args.iter().position(|a| *a == k).map(|i| args[i + 1]);
            let style = super::Style { prefix: arg("-classPrefix").unwrap_or(""), internal: arg("-visibility") == Some("project") };
            let _ = std::fs::remove_dir_all(&tmp);
            let out = tmp.to_string_lossy().to_string();
            let input = case.join("input.intentdefinition");
            let dry = super::generate(&input, &out, true, &style).unwrap();
            assert!(!tmp.exists(), "{}: -dryRun wrote files", case.display());
            let dry: String = dry.iter().map(|p| format!("{}\n", p.replace(&out, "@OUT@"))).collect();
            assert_eq!(dry, std::fs::read_to_string(case.join("dryrun")).unwrap(), "{}: -dryRun", case.display());
            super::generate(&input, &out, false, &style).unwrap();
            let mut want: Vec<_> = std::fs::read_dir(case.join("apple")).unwrap().flatten().map(|e| e.file_name()).collect();
            let mut got: Vec<_> = std::fs::read_dir(&tmp).unwrap().flatten().map(|e| e.file_name()).collect();
            want.sort();
            got.sort();
            assert_eq!(got, want, "{}: files", case.display());
            for f in want {
                let (g, w) = (std::fs::read_to_string(tmp.join(&f)).unwrap(), std::fs::read_to_string(case.join("apple").join(&f)).unwrap());
                assert!(g == w, "{}: {} differs from Xcode's", case.display(), f.to_string_lossy());
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
