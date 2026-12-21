//! Property lists laid out byte for byte as Python's plistlib writes them (keys sorted; in binary, equal strings and
//! numbers shared, containers and UIDs shared only when they are the same object): the bytes momc and xcstringstool
//! wrote before the port, which Swift Build copies into app bundles
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub enum V {
    Str(String),
    Int(i64),
    Real(f64),
    Bool(bool),
    Data(Vec<u8>),
    Date(plist::Date),
    /// A UID; values with the same `Some(identity)` are one object
    Uid(u64, Option<usize>),
    Array(Vec<V>),
    Dict(Vec<(String, V)>),
}

/// What plistlib shares one object for: equal scalars (by type and value), and the same UID object
#[derive(PartialEq, Eq, Hash)]
enum Key<'a> {
    Str(&'a str),
    Int(i64),
    Real(u64),
    Bool(bool),
    Data(&'a [u8]),
    Date(u64),
    Uid(usize),
}

fn key(v: &V) -> Option<Key<'_>> {
    Some(match v {
        V::Str(s) => Key::Str(s),
        V::Int(i) => Key::Int(*i),
        V::Real(f) if !f.is_nan() => Key::Real(if *f == 0.0 { 0 } else { f.to_bits() }),
        V::Bool(b) => Key::Bool(*b),
        V::Data(d) => Key::Data(d),
        V::Date(d) => Key::Date(since_2001(d).to_bits()),
        V::Uid(_, Some(id)) => Key::Uid(*id),
        _ => return None,
    })
}

fn sorted(d: &[(String, V)]) -> Vec<&(String, V)> {
    let mut v: Vec<_> = d.iter().collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

#[derive(Default)]
struct Walk<'a> {
    objs: Vec<&'a V>,
    keys: Vec<Option<&'a str>>,
    shared: HashMap<Key<'a>, usize>,
    own: HashMap<*const V, usize>,
}

impl<'a> Walk<'a> {
    fn num(&self, v: &V) -> usize {
        key(v).map_or_else(|| self.own[&(v as *const V)], |k| self.shared[&k])
    }

    /// plistlib's _flatten: the value, then (for a dict) its keys, then its children
    fn flatten(&mut self, v: &'a V) {
        let n = self.objs.len();
        match key(v) {
            Some(k) if self.shared.contains_key(&k) => return,
            Some(k) => self.shared.insert(k, n),
            None => self.own.insert(v as *const V, n),
        };
        self.objs.push(v);
        self.keys.push(None);
        match v {
            V::Array(a) => a.iter().for_each(|x| self.flatten(x)),
            V::Dict(d) => {
                let items = sorted(d);
                for (k, _) in &items {
                    if !self.shared.contains_key(&Key::Str(k)) {
                        self.shared.insert(Key::Str(k), self.objs.len());
                        self.objs.push(v);
                        self.keys.push(Some(k));
                    }
                }
                items.into_iter().for_each(|(_, x)| self.flatten(x));
            }
            _ => {}
        }
    }
}

/// plistlib.dumps(v, fmt=FMT_BINARY)
pub fn binary(v: &V) -> Vec<u8> {
    use super::bplist::{be, finish, width};
    let mut w = Walk::default();
    w.flatten(v);
    let rs = width(w.objs.len() as u64);
    let mut out = b"bplist00".to_vec();
    let mut offsets = vec![];
    for (obj, k) in w.objs.iter().zip(&w.keys) {
        offsets.push(out.len() as u64);
        let o = &mut out;
        match (obj, k) {
            (_, Some(k)) => super::bplist::string(o, k),
            (V::Str(s), _) => super::bplist::string(o, s),
            (V::Bool(b), _) => o.push(if *b { 9 } else { 8 }),
            (V::Int(i), _) => super::bplist::int(o, *i),
            (V::Real(r), _) => super::bplist::real(o, *r),
            (V::Date(d), _) => {
                o.push(0x33);
                o.extend(since_2001(d).to_be_bytes());
            }
            (V::Data(d), _) => super::bplist::data(o, d),
            (V::Uid(u, _), _) => super::bplist::uid(o, *u),
            (V::Array(a), _) => {
                super::bplist::marker(o, 0xA0, a.len());
                a.iter().for_each(|x| o.extend(be(w.num(x) as u64, rs)));
            }
            (V::Dict(d), _) => {
                let items = sorted(d);
                super::bplist::marker(o, 0xD0, items.len());
                items.iter().for_each(|(k, _)| o.extend(be(w.shared[&Key::Str(k)] as u64, rs)));
                items.iter().for_each(|(_, x)| o.extend(be(w.num(x) as u64, rs)));
            }
        }
    }
    finish(&mut out, &offsets, rs);
    out
}

/// A date as a binary plist holds it: seconds since 2001-01-01 UTC
fn since_2001(d: &plist::Date) -> f64 {
    let t = std::time::SystemTime::from(*d);
    let unix = match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    };
    unix - 978_307_200.0
}

/// plistlib.dumps(v) (XML); None where plistlib raises (control characters in a string)
pub fn xml(v: &V) -> Option<Vec<u8>> {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n",
    );
    xml_value(v, 0, &mut out)?;
    out.push_str("</plist>\n");
    Some(out.into_bytes())
}

fn escape(s: &str) -> Option<String> {
    if s.chars().any(|c| (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r')) {
        return None;
    }
    Some(s.replace("\r\n", "\n").replace('\r', "\n").replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"))
}

fn xml_value(v: &V, depth: usize, out: &mut String) -> Option<()> {
    use std::fmt::Write;
    let ind = "\t".repeat(depth);
    let _ = match v {
        V::Str(s) => writeln!(out, "{ind}<string>{}</string>", escape(s)?),
        V::Int(i) => writeln!(out, "{ind}<integer>{i}</integer>"),
        V::Real(r) => writeln!(out, "{ind}<real>{}</real>", super::py::repr_f64(*r)),
        V::Bool(b) => writeln!(out, "{ind}<{b}/>"),
        V::Date(d) => writeln!(out, "{ind}<date>{}</date>", d.to_xml_format()),
        // base64 in lines of at most 76 characters less the indent (tabs as 8), at the tag's indent
        V::Data(d) => {
            use base64::Engine;
            let _ = writeln!(out, "{ind}<data>");
            for c in d.chunks(76usize.saturating_sub(8 * depth).max(16) / 4 * 3) {
                let _ = writeln!(out, "{ind}{}", base64::engine::general_purpose::STANDARD.encode(c));
            }
            writeln!(out, "{ind}</data>")
        }
        V::Dict(d) if d.is_empty() => writeln!(out, "{ind}<dict/>"),
        V::Dict(d) => {
            let _ = writeln!(out, "{ind}<dict>");
            for (k, x) in sorted(d) {
                let _ = writeln!(out, "{ind}\t<key>{}</key>", escape(k)?);
                xml_value(x, depth + 1, out)?;
            }
            writeln!(out, "{ind}</dict>")
        }
        V::Array(a) if a.is_empty() => writeln!(out, "{ind}<array/>"),
        V::Array(a) => {
            let _ = writeln!(out, "{ind}<array>");
            for x in a {
                xml_value(x, depth + 1, out)?;
            }
            writeln!(out, "{ind}</array>")
        }
        V::Uid(..) => return None,
    };
    Some(())
}

impl From<&plist::Value> for V {
    fn from(v: &plist::Value) -> V {
        use plist::Value as P;
        match v {
            P::String(s) => V::Str(s.clone()),
            P::Integer(i) => V::Int(i.as_signed().unwrap_or(i.as_unsigned().unwrap_or(0) as i64)),
            P::Real(r) => V::Real(*r),
            P::Boolean(b) => V::Bool(*b),
            P::Data(d) => V::Data(d.clone()),
            P::Date(d) => V::Date(*d),
            P::Uid(u) => V::Uid(u.get(), None),
            P::Array(a) => V::Array(a.iter().map(V::from).collect()),
            P::Dictionary(d) => V::Dict(d.iter().map(|(k, x)| (k.clone(), V::from(x))).collect()),
            _ => V::Str(String::new()),
        }
    }
}

/// [`xml`] of a plist value written to `path`; an error where plistlib raises (control characters in a string)
pub fn write_xml(path: &std::path::Path, v: &plist::Value) -> anyhow::Result<()> {
    use anyhow::Context;
    let b = xml(&v.into()).with_context(|| format!("{}: plistlib can't write control characters in a string", path.display()))?;
    std::fs::write(path, b).with_context(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use plist::{Date, Dictionary, Value};

    /// plistlib.dumps of the same dictionary (Python 3.13), byte for byte
    #[test]
    fn xml_as_plistlib() {
        let date = Date::from_xml_format("2026-12-21T01:02:03Z").unwrap();
        let d: Dictionary = [
            ("b".to_string(), Value::Array(vec![])),
            ("a".to_string(), Value::String("x & <y>".into())),
            ("c".to_string(), Value::Dictionary(Dictionary::new())),
            ("e".to_string(), Value::Array(vec![Value::Boolean(true), Value::Integer(3.into()), Value::Real(600.0), Value::Real(1e20)])),
            ("f".to_string(), Value::Data([0, 1].repeat(40))),
            ("g".to_string(), Value::Array(vec![Value::Dictionary([("x".to_string(), Value::Data(b"hi".to_vec()))].into_iter().collect())])),
            ("h".to_string(), Value::Date(date)),
        ]
        .into_iter()
        .collect();
        let x = String::from_utf8(xml(&(&Value::Dictionary(d)).into()).unwrap()).unwrap();
        assert!(x.ends_with(
            "<plist version=\"1.0\">\n<dict>\n\t<key>a</key>\n\t<string>x &amp; &lt;y&gt;</string>\n\t<key>b</key>\n\t<array/>\n\t<key>c</key>\n\t<dict/>\n\t<key>e</key>\n\t<array>\n\t\t<true/>\n\t\t<integer>3</integer>\n\t\t<real>600.0</real>\n\t\t<real>1e+20</real>\n\t</array>\n\t<key>f</key>\n\t<data>\n\tAAEAAQABAAEAAQABAAEAAQABAAEAAQABAAEAAQABAAEAAQABAAEAAQABAAEAAQABAAEA\n\tAQABAAEAAQABAAEAAQABAAEAAQABAAEAAQABAAE=\n\t</data>\n\t<key>g</key>\n\t<array>\n\t\t<dict>\n\t\t\t<key>x</key>\n\t\t\t<data>\n\t\t\taGk=\n\t\t\t</data>\n\t\t</dict>\n\t</array>\n\t<key>h</key>\n\t<date>2026-12-21T01:02:03Z</date>\n</dict>\n</plist>\n"
        ));
        assert_eq!(xml(&V::Str("\x01".into())), None);
        let date = V::Dict(vec![("d".into(), V::Date(date))]);
        assert_eq!(crate::hex(&binary(&date)), "62706c6973743030d1010251643341c86c5905800000080b0d0000000000000101000000000000000300000000000000000000000000000016");
    }
}
