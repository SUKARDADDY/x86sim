//! `x86sim tool PlistBuddy`: macOS's /usr/libexec/PlistBuddy, which build scripts run by that path (version bumps, git
//! hash stamps: Signal's update_plist_info.sh). Swift Build's namespace binds its wrapper there (macos::overlays).
//!
//! As Apple's (macOS 27, compared with tests/plistbuddy/ref-mac.sh): the command language, its lexing (quotes, `\`
//! escapes, `\:` in entry names), messages and which stream each goes to, the exit status (1 once a command fails),
//! Print's text and -x's XML byte for byte (CoreFoundation's writer: sorted keys, its reals, base64 lines), value
//! parsing (reals through `float`, integers saturated, dates in the local zone), saving as XML whatever the file was,
//! at the end of a -c run when something changed and no Exit came. Print lists a dictionary in the file's order, where
//! Apple's lists it in CFDictionary's hash order.
use anyhow::Result;
use std::ffi::{CStr, CString, OsString};
use std::io::{BufRead, Write};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq)]
enum V {
    Str(String),
    Int(i128),
    Real(f64),
    Bool(bool),
    /// seconds since 1970
    Date(f64),
    Data(Vec<u8>),
    Array(Vec<V>),
    Dict(Vec<(String, V)>),
}

impl V {
    fn is_container(&self) -> bool {
        matches!(self, V::Array(_) | V::Dict(_))
    }
}

fn from_plist(v: plist::Value) -> V {
    use plist::Value as P;
    match v {
        P::String(s) => V::Str(s),
        P::Integer(i) => V::Int(i.as_signed().map(i128::from).or(i.as_unsigned().map(i128::from)).unwrap_or(0)),
        P::Real(r) => V::Real(r),
        P::Boolean(b) => V::Bool(b),
        P::Date(d) => V::Date(match std::time::SystemTime::from(d).duration_since(std::time::UNIX_EPOCH) {
            Ok(t) => t.as_secs_f64(),
            Err(e) => -e.duration().as_secs_f64(),
        }),
        P::Data(d) => V::Data(d),
        P::Array(a) => V::Array(a.into_iter().map(from_plist).collect()),
        P::Dictionary(d) => V::Dict(d.into_iter().map(|(k, v)| (k, from_plist(v))).collect()),
        P::Uid(u) => V::Int(u.get().into()),
        _ => V::Str(String::new()),
    }
}

const USAGE: &str = "Usage: PlistBuddy [-cxlh] <file.plist>
    -c \"<command>\" execute command, otherwise run in interactive mode
    -x output will be in the form of an xml plist where appropriate
    -l if the path to <file.plist> contains symbolic links, they will
       not be followed.
    -h print the complete help info, with command guide

";

const HELP: &str = include_str!("help.txt");

/// `x86sim tool PlistBuddy ARGS`
pub fn run(argv: Vec<OsString>) -> Result<i32> {
    let args = super::tools::strings(argv);
    let (stdin, stdout, stderr) = (std::io::stdin(), std::io::stdout(), std::io::stderr());
    Ok(main(&args, &mut stdin.lock(), &mut stdout.lock(), &mut stderr.lock()))
}

/// A run with its streams: the exit status
fn main(args: &[String], input: &mut dyn BufRead, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut b = Buddy { out, err, xml: false, path: String::new(), root: V::Dict(vec![]), dirty: false, failed: false };
    let (mut cmds, mut file, mut follow) = (vec![], false, true);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-c" => match it.next() {
                Some(c) => cmds.push(c.clone()),
                None => return b.say(USAGE, 1),
            },
            "-x" => b.xml = true,
            "-h" => return b.say(HELP, 1),
            "-l" => follow = false,
            _ if file => return b.say("Invalid Arguments\n\n", 1),
            // read where it is named (a flag after a file comes too late for the file: "-z FILE" reads "-z")
            _ => {
                file = true;
                b.path = if follow { resolved(a) } else { a.clone() };
                if !b.load(true) {
                    return 1;
                }
            }
        }
    }
    if !file {
        return b.say(USAGE, 1);
    }
    if cmds.is_empty() {
        // interactive: a prompt per line until Exit or the end of input; only Save saves
        let mut line = String::new();
        loop {
            let _ = write!(b.out, "Command: ");
            let _ = b.out.flush();
            line.clear();
            if input.read_line(&mut line).unwrap_or(0) == 0 {
                return 0;
            }
            match parse(line.trim_end_matches(['\n', '\r'])) {
                Err(m) => drop(b.say(&m, 0)),
                Ok(Cmd::Exit) => return 0,
                Ok(c) => b.run(c),
            }
        }
    }
    // every command parsed before one runs: one that does not parse is the run's only output
    let cmds = match cmds.iter().map(|c| parse(c)).collect::<Result<Vec<_>, _>>() {
        Ok(c) => c,
        Err(m) => return b.say(&m, 1),
    };
    for c in cmds {
        b.run(c);
    }
    if b.dirty {
        b.save();
    }
    b.failed as i32
}

/// FILE with its links followed, as Apple's names an absolute path in its messages (a missing file's dir resolved)
fn resolved(file: &str) -> String {
    let p = std::path::Path::new(file);
    if !p.is_absolute() {
        return file.to_string();
    }
    let r = std::fs::canonicalize(p).or_else(|_| match (p.parent(), p.file_name()) {
        (Some(d), Some(n)) => std::fs::canonicalize(d).map(|d| d.join(n)),
        _ => Ok(p.to_path_buf()),
    });
    r.map(|r| r.display().to_string()).unwrap_or_else(|_| file.to_string())
}

/// A parsed command
enum Cmd {
    /// Exit, Quit, Bye: the end of interactive mode (nothing in a -c run)
    Exit,
    Help,
    Save,
    Revert,
    Print(Option<String>),
    Clear(String),
    Set(String, String),
    Add(String, String, String),
    Copy(String, String),
    Delete(String),
    Merge(String, Option<String>),
    Import(String, String),
    /// a command whose words did not lex: only its message
    Note(&'static str),
}

/// LINE as a command, or what Apple's prints for one it rejects
fn parse(line: &str) -> Result<Cmd, String> {
    let chars: Vec<char> = line.chars().collect();
    let name_end = chars.iter().position(|c| c.is_whitespace()).unwrap_or(chars.len());
    let name: String = chars[..name_end].iter().collect::<String>().to_ascii_lowercase();
    let mut lx = Lexer { s: &chars, i: name_end };
    let mut words = |n: usize, rest: bool| -> Result<Vec<String>, ()> {
        (0..n).map(|i| lx.next(rest && i == n - 1).map(Option::unwrap_or_default)).collect()
    };
    const UNCLOSED: &str = "Parse Error: Unclosed Quotes\n";
    let w = match name.as_str() {
        "exit" | "quit" | "bye" => return Ok(Cmd::Exit),
        "help" => return Ok(Cmd::Help),
        "save" => return Ok(Cmd::Save),
        "revert" => return Ok(Cmd::Revert),
        "set" | "=" => return words(2, true).map(|w| Cmd::Set(w[0].clone(), w[1].clone())).map_err(|_| format!("{UNCLOSED}Value Required for Set Command\n")),
        "print" | "ls" | "clear" | "delete" | "rm" | "-" => words(1, false),
        "copy" | "cp" | "merge" | "import" => words(2, false),
        "add" | "+" => words(3, true),
        _ => return Err("Unrecognized Command\n".into()),
    };
    let Ok(mut w) = w else { return Ok(Cmd::Note(UNCLOSED)) };
    Ok(match name.as_str() {
        "print" | "ls" => Cmd::Print(Some(w.remove(0)).filter(|e| !e.is_empty())),
        "clear" => Cmd::Clear(w.remove(0)),
        "delete" | "rm" | "-" => Cmd::Delete(w.remove(0)),
        "copy" | "cp" => Cmd::Copy(w.remove(0), w.remove(0)),
        "merge" => Cmd::Merge(w.remove(0), Some(w.remove(0)).filter(|e| !e.is_empty())),
        "import" => Cmd::Import(w.remove(0), w.remove(0)),
        _ if !TYPES.contains(&w[1].to_ascii_lowercase().as_str()) => return Err(format!("Unrecognized Type: {}\n", w[1])),
        _ => Cmd::Add(w.remove(0), w.remove(0), w.remove(0)),
    })
}

struct Buddy<'a> {
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    xml: bool,
    path: String,
    root: V,
    dirty: bool,
    failed: bool,
}

/// An entry as typed: its keys / indices, and whether it ends with an empty one (`Add :Array: dict` appends)
struct Entry {
    text: String,
    keys: Vec<String>,
    append: bool,
}

fn entry(text: &str) -> Entry {
    let (mut keys, mut cur, mut chars) = (vec![], String::new(), text.chars().peekable());
    let mut sep = false;
    while let Some(c) = chars.next() {
        sep = c == ':';
        match c {
            '\\' if chars.peek() == Some(&':') => cur.push(chars.next().unwrap_or(':')),
            ':' => {
                if !cur.is_empty() {
                    keys.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    let append = sep && !keys.is_empty();
    if !cur.is_empty() {
        keys.push(cur);
    }
    Entry { text: text.to_string(), keys, append }
}

/// C's atoi: leading blanks, a sign, digits
fn atoi(s: &str) -> i64 {
    let t = s.trim_start();
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let n = t.bytes().take_while(u8::is_ascii_digit).fold(0i64, |n, d| n.wrapping_mul(10).wrapping_add((d - b'0') as i64));
    if neg { -n } else { n }
}

fn child<'v>(v: &'v V, key: &str) -> Option<&'v V> {
    match v {
        V::Dict(d) => d.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        V::Array(a) => usize::try_from(atoi(key)).ok().and_then(|i| a.get(i)),
        _ => None,
    }
}

fn child_mut<'v>(v: &'v mut V, key: &str) -> Option<&'v mut V> {
    match v {
        V::Dict(d) => d.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
        V::Array(a) => usize::try_from(atoi(key)).ok().and_then(|i| a.get_mut(i)),
        _ => None,
    }
}

fn get<'v>(root: &'v V, keys: &[String]) -> Option<&'v V> {
    keys.iter().try_fold(root, |v, k| child(v, k))
}

fn get_mut<'v>(root: &'v mut V, keys: &[String]) -> Option<&'v mut V> {
    keys.iter().try_fold(root, |v, k| child_mut(v, k))
}

/// The command line's words: blanks split them; '…' and "…" quote; `\n`, `\t`, `\c` escape (`\:` stays, for
/// entries). Err on an unclosed quote
struct Lexer<'a> {
    s: &'a [char],
    i: usize,
}

impl Lexer<'_> {
    fn skip_blanks(&mut self) {
        while self.s.get(self.i).is_some_and(|c| c.is_whitespace()) {
            self.i += 1;
        }
    }
    /// The next word (None at the end); with `rest`, everything left, its blanks kept
    fn next(&mut self, rest: bool) -> Result<Option<String>, ()> {
        self.skip_blanks();
        if self.i >= self.s.len() {
            return Ok(None);
        }
        let (mut w, mut quote) = (String::new(), None);
        while let Some(&c) = self.s.get(self.i) {
            self.i += 1;
            match (c, quote) {
                ('\\', _) if self.i < self.s.len() => {
                    let n = self.s[self.i];
                    self.i += 1;
                    match n {
                        'n' => w.push('\n'),
                        't' => w.push('\t'),
                        ':' => w.push_str("\\:"),
                        n => w.push(n),
                    }
                }
                ('"' | '\'', None) => quote = Some(c),
                (c, Some(q)) if c == q => quote = None,
                (c, None) if c.is_whitespace() && !rest => break,
                (c, _) => w.push(c),
            }
        }
        if quote.is_some() {
            return Err(());
        }
        Ok(Some(w))
    }
}

const TYPES: [&str; 8] = ["string", "array", "dict", "bool", "real", "integer", "date", "data"];

impl Buddy<'_> {
    fn say(&mut self, s: &str, rc: i32) -> i32 {
        let _ = self.out.write_all(s.as_bytes());
        rc
    }
    fn outln(&mut self, s: &str) {
        let _ = writeln!(self.out, "{s}");
    }
    /// A failed command's message (stderr)
    fn fail(&mut self, s: &str) {
        let _ = writeln!(self.err, "{s}");
        self.failed = true;
    }

    /// Reads the file (a missing one is an empty dictionary); false when it cannot be read
    fn load(&mut self, announce: bool) -> bool {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if announce {
                    let m = format!("File Doesn't Exist, Will Create: {}", self.path);
                    self.outln(&m);
                }
                self.root = V::Dict(vec![]);
                return true;
            }
            Err(e) => return self.unreadable(&e.to_string()),
        };
        if bytes.is_empty() {
            return self.unreadable("Cannot parse a NULL or zero-length data");
        }
        match plist::Value::from_reader(std::io::Cursor::new(bytes)) {
            Ok(v) => {
                self.root = from_plist(v);
                true
            }
            Err(e) => self.unreadable(&e.to_string()),
        }
    }
    fn unreadable(&mut self, why: &str) -> bool {
        let m = format!("Error Reading File: {}", self.path);
        self.outln(&m);
        let _ = writeln!(self.err, "{why}");
        false
    }

    fn save(&mut self) {
        if let Err(e) = std::fs::write(&self.path, document(&self.root)) {
            let m = format!("Error Writing File: {} [{}]", self.path, strerror(&e));
            self.fail(&m);
            return;
        }
        self.dirty = false;
    }

    fn run(&mut self, c: Cmd) {
        match c {
            Cmd::Exit => {}
            Cmd::Help => drop(self.say(HELP, 0)),
            Cmd::Note(m) => drop(self.say(m, 0)),
            Cmd::Save => {
                self.outln("Saving...");
                self.save();
            }
            Cmd::Revert => {
                self.outln("Reverting to last saved state...");
                self.load(false);
                self.dirty = false;
            }
            Cmd::Print(e) => self.print(e.as_deref()),
            Cmd::Clear(t) => self.clear(&t),
            Cmd::Set(e, v) => self.set(&e, &v),
            Cmd::Add(e, t, v) => self.add_cmd(&e, &t, &v),
            Cmd::Copy(s, d) => self.copy(&s, &d),
            Cmd::Delete(e) => self.delete(&e),
            Cmd::Merge(f, e) => self.merge(&f, e.as_deref()),
            Cmd::Import(e, f) => self.import(&e, &f),
        }
    }

    fn print(&mut self, e: Option<&str>) {
        let e = entry(e.unwrap_or(""));
        let Some(v) = get(&self.root, &e.keys) else {
            return self.fail(&format!("Print: Entry, \"{}\", Does Not Exist", e.text));
        };
        let text = if self.xml { document(v) } else { pretty(v, 0) };
        let _ = self.out.write_all(&text);
    }

    fn clear(&mut self, ty: &str) {
        let t = ty.to_ascii_lowercase();
        if !TYPES.contains(&t.as_str()) {
            let m = format!("Unrecognized Type: {ty}");
            self.outln(&m);
        }
        self.outln("Initializing Plist...");
        self.root = match t.as_str() {
            "string" => V::Str(String::new()),
            "array" => V::Array(vec![]),
            "bool" => V::Bool(false),
            "real" => V::Real(0.0),
            "integer" => V::Int(0),
            "date" => V::Date(crate::now()),
            "data" => V::Data(vec![]),
            _ => V::Dict(vec![]),
        };
        self.dirty = true;
    }

    /// TEXT as a value of the type of OLD, or its format's message (on stdout)
    fn parse_like(&mut self, old: &V, text: &str) -> Option<V> {
        let v = match old {
            V::Str(_) => Some(V::Str(text.to_string())),
            V::Bool(_) => Some(V::Bool(text.eq_ignore_ascii_case("true") || text.eq_ignore_ascii_case("yes") || text == "1")),
            V::Int(_) => scan_integer(text).map(|i| V::Int(i.into())).or_else(|| self.note("Unrecognized Integer Format")),
            V::Real(_) => scan_real(text).map(V::Real).or_else(|| self.note("Unrecognized Real Format")),
            V::Date(_) => parse_date(text).map(V::Date).or_else(|| self.note("Unrecognized Date Format")),
            V::Data(_) => Some(V::Data(text.as_bytes().to_vec())),
            V::Array(_) => Some(V::Array(vec![])),
            V::Dict(_) => Some(V::Dict(vec![])),
        };
        v
    }
    fn note(&mut self, s: &str) -> Option<V> {
        self.outln(s);
        None
    }

    fn set(&mut self, e: &str, value: &str) {
        let e = entry(e);
        let Some(old) = get(&self.root, &e.keys).cloned() else {
            return self.fail(&format!("Set: Entry, \"{}\", Does Not Exist", e.text));
        };
        if old.is_container() {
            return self.fail("Set: Cannot Perform Set On Containers");
        }
        if let Some(v) = self.parse_like(&old, value) {
            if let Some(slot) = get_mut(&mut self.root, &e.keys) {
                *slot = v;
                self.dirty = true;
            }
        }
    }

    fn add_cmd(&mut self, e: &str, ty: &str, value: &str) {
        let t = ty.to_ascii_lowercase();
        let blank = match t.as_str() {
            "string" => V::Str(String::new()),
            "array" => V::Array(vec![]),
            "dict" => V::Dict(vec![]),
            "bool" => V::Bool(false),
            "real" => V::Real(0.0),
            "integer" => V::Int(0),
            "date" => V::Date(0.0),
            _ => V::Data(vec![]),
        };
        if let Some(v) = self.parse_like(&blank, value) {
            self.add("Add", &entry(e), v);
        }
    }

    /// Adds V at E (its missing dictionaries made), as Add, Copy and Import do; messages start with WHO
    fn add(&mut self, who: &str, e: &Entry, v: V) {
        let (parent_keys, last) = match (e.append, e.keys.split_last()) {
            (false, Some((last, parent))) => (parent, Some(last.as_str())),
            _ => (&e.keys[..], None),
        };
        make_dicts(&mut self.root, parent_keys);
        match (get_mut(&mut self.root, parent_keys), last) {
            (Some(V::Dict(d)), last) => {
                let key = last.unwrap_or("");
                if d.iter().any(|(k, _)| k == key) {
                    return self.fail(&format!("{who}: \"{}\" Entry Already Exists", e.text));
                }
                d.push((key.to_string(), v));
            }
            (Some(V::Array(a)), last) => match last.map(atoi).and_then(|i| usize::try_from(i).ok()).filter(|&i| i <= a.len()) {
                Some(i) => a.insert(i, v),
                None => a.push(v),
            },
            _ => return self.fail(&format!("{who}: Can't Add Entry, \"{}\", to Parent", e.text)),
        }
        self.dirty = true;
    }

    fn copy(&mut self, src: &str, dst: &str) {
        let s = entry(src);
        let Some(v) = get(&self.root, &s.keys).cloned() else {
            return self.fail(&format!("Copy: Entry, \"{}\", Does Not Exist", s.text));
        };
        self.add("Copy", &entry(dst), v);
    }

    fn delete(&mut self, e: &str) {
        let e = entry(e);
        if e.keys.is_empty() {
            return self.outln("Working Container has become Invalid.  Setting to :");
        }
        let removed = match e.keys.split_last() {
            Some((last, parent)) => match get_mut(&mut self.root, parent) {
                Some(V::Dict(d)) => d.iter().position(|(k, _)| k == last).map(|i| d.remove(i)).is_some(),
                Some(V::Array(a)) => usize::try_from(atoi(last)).ok().filter(|&i| i < a.len()).map(|i| a.remove(i)).is_some(),
                _ => false,
            },
            None => false,
        };
        if !removed {
            return self.fail(&format!("Delete: Entry, \"{}\", Does Not Exist", e.text));
        }
        self.dirty = true;
    }

    /// A file's bytes, or the messages Merge and Import print when it cannot be read
    fn read(&mut self, who: &str, file: &str) -> Option<Vec<u8>> {
        match std::fs::read(file) {
            Ok(b) => Some(b),
            Err(e) => {
                let _ = writeln!(self.err, "Error Opening File: {file} [{}]", strerror(&e));
                self.fail(&format!("{who}: Error Reading File: {file}"));
                None
            }
        }
    }

    fn merge(&mut self, file: &str, e: Option<&str>) {
        let Some(bytes) = self.read("Merge", file) else { return };
        let Ok(src) = plist::Value::from_reader(std::io::Cursor::new(bytes)).map(from_plist) else {
            return self.fail(&format!("Merge: Error Reading File: {file}"));
        };
        let e = entry(e.unwrap_or(""));
        let mut skipped = vec![];
        let mut wrong = None;
        match get_mut(&mut self.root, &e.keys) {
            None => return self.fail(&format!("Merge: \"{}\" Entry Does Not Exist", e.text)),
            Some(V::Dict(d)) => match src {
                V::Array(_) => wrong = Some(("array", "dict")),
                V::Dict(items) => {
                    for (k, v) in items {
                        if d.iter().any(|(dk, _)| *dk == k) {
                            skipped.push(k);
                        } else {
                            d.push((k, v));
                        }
                    }
                }
                v if d.iter().any(|(k, _)| k.is_empty()) => drop(v),
                v => d.push((String::new(), v)),
            },
            Some(V::Array(a)) => match src {
                V::Dict(_) => wrong = Some(("dict", "array")),
                V::Array(items) => a.extend(items),
                v => a.push(v),
            },
            Some(_) => return self.fail("Merge: Specified Entry Must Be a Container"),
        }
        if let Some((what, into)) = wrong {
            return self.fail(&format!("Merge: Can't Add {what} Entries to {into}"));
        }
        for k in skipped {
            self.outln(&format!("Duplicate Entry Was Skipped: {k}"));
        }
        self.dirty = true;
    }

    fn import(&mut self, e: &str, file: &str) {
        let e = entry(e);
        let Some(bytes) = self.read("Import", file) else { return };
        match get(&self.root, &e.keys).cloned() {
            None => self.add("Import", &e, V::Data(bytes)),
            Some(old) if old.is_container() => self.fail("Import: Specified Entry Must Not Be a Container"),
            Some(V::Data(_)) => {
                if let Some(slot) = get_mut(&mut self.root, &e.keys) {
                    *slot = V::Data(bytes);
                    self.dirty = true;
                }
            }
            Some(old) => {
                // the file as a C string, as Set takes text
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                let text = String::from_utf8_lossy(&bytes[..end]).into_owned();
                if let Some(v) = self.parse_like(&old, &text) {
                    if let Some(slot) = get_mut(&mut self.root, &e.keys) {
                        *slot = v;
                        self.dirty = true;
                    }
                }
            }
        }
    }
}

fn strerror(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(n) => unsafe { CStr::from_ptr(libc::strerror(n)) }.to_string_lossy().into_owned(),
        None => e.to_string(),
    }
}


/// sscanf's "%lld": None when there are no digits (blank text is 0); out of range saturates as strtoll does
fn scan_integer(s: &str) -> Option<i64> {
    let t = s.trim_start();
    if t.is_empty() {
        return Some(0);
    }
    let (neg, digits) = match t.as_bytes()[0] {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    let d: String = digits.chars().take_while(char::is_ascii_digit).collect();
    if d.is_empty() {
        return None;
    }
    let n = format!("{}{d}", if neg { "-" } else { "" }).parse::<i128>().unwrap_or(if neg { i128::MIN } else { i128::MAX });
    Some(n.clamp(i64::MIN.into(), i64::MAX.into()) as i64)
}

/// sscanf's "%f" (a float, widened): None when no number starts the text (blank text is 0)
fn scan_real(s: &str) -> Option<f64> {
    let t = s.trim_start();
    if t.is_empty() {
        return Some(0.0);
    }
    let b = t.as_bytes();
    let mut i = usize::from(matches!(b[0], b'+' | b'-'));
    let lower = t[i..].to_ascii_lowercase();
    for word in ["infinity", "inf", "nan"] {
        if lower.starts_with(word) {
            return t[..i + word.len()].parse::<f32>().ok().map(f64::from);
        }
    }
    let digits = |i: &mut usize| {
        let s = *i;
        while b.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i - s
    };
    let mut n = digits(&mut i);
    if b.get(i) == Some(&b'.') {
        i += 1;
        n += digits(&mut i);
    }
    if n == 0 {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if digits(&mut j) > 0 {
            i = j;
        }
    }
    t[..i].parse::<f32>().ok().map(f64::from)
}

fn tm_of(t: f64, utc: bool) -> libc::tm {
    let secs = t.floor() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        if utc {
            libc::gmtime_r(&secs, &mut tm);
        } else {
            libc::localtime_r(&secs, &mut tm);
        }
    }
    tm
}

/// Print's date: the local time as ctime has it, named by the zone's name for now (Apple's: "MST" in July too)
fn local_date(t: f64) -> String {
    let zone = tm_of(crate::now(), false).tm_zone;
    let zone = if zone.is_null() { String::new() } else { unsafe { CStr::from_ptr(zone) }.to_string_lossy().into_owned() };
    let tm = tm_of(t, false);
    let mut buf = [0u8; 128];
    let f = CString::new(format!("%a %b %d %H:%M:%S {zone} %Y")).unwrap_or_default();
    let n = unsafe { libc::strftime(buf.as_mut_ptr().cast(), buf.len(), f.as_ptr(), &tm) };
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// A date as Print writes it ("Wed Jan 01 20:04:05 MST 2020"; the zone GMT, the local zone's name or none), or
/// "01/02/2020" (local midnight)
fn parse_date(s: &str) -> Option<f64> {
    let w: Vec<&str> = s.split_whitespace().collect();
    let (text, fmt, utc) = match w.len() {
        6 => {
            unsafe { tzset() };
            let local = |i: usize| unsafe { CStr::from_ptr(*libc_tzname().add(i)) }.to_string_lossy().into_owned();
            let utc = match w[4] {
                "GMT" => true,
                z if z == local(0) || z == local(1) => false,
                _ => return None,
            };
            (format!("{} {} {} {} {}", w[0], w[1], w[2], w[3], w[5]), "%a %b %d %H:%M:%S %Y", utc)
        }
        5 => (w.join(" "), "%a %b %d %H:%M:%S %Y", false),
        1 => (w[0].to_string(), "%m/%d/%Y", false),
        _ => return None,
    };
    let c = CString::new(text.clone()).ok()?;
    let f = CString::new(fmt).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let end = unsafe { libc::strptime(c.as_ptr(), f.as_ptr(), &mut tm) };
    if end.is_null() || unsafe { *end } != 0 {
        return None;
    }
    tm.tm_isdst = -1;
    let t = unsafe { if utc { libc::timegm(&mut tm) } else { libc::mktime(&mut tm) } };
    Some(t as f64)
}

extern "C" {
    static tzname: [*const libc::c_char; 2];
    pub(super) fn tzset();
}

/// The local zone's names (standard, daylight)
fn libc_tzname() -> *const *const libc::c_char {
    unsafe { tzname.as_ptr() }
}

/// Makes the dictionaries KEYS name that are missing, from V down (Add makes an entry's parents)
fn make_dicts(v: &mut V, keys: &[String]) {
    let Some((k, rest)) = keys.split_first() else { return };
    if let V::Dict(d) = v {
        if !d.iter().any(|(dk, _)| dk == k) {
            d.push((k.clone(), V::Dict(vec![])));
        }
    }
    if let Some(c) = child_mut(v, k) {
        make_dicts(c, rest);
    }
}

/// Print's text for V at INDENT (its first line not indented; each line ends with a newline)
fn pretty(v: &V, indent: usize) -> Vec<u8> {
    let mut o = vec![];
    pretty_into(v, indent, &mut o);
    o
}

fn pretty_into(v: &V, indent: usize, o: &mut Vec<u8>) {
    let pad = |o: &mut Vec<u8>, n: usize| o.extend(std::iter::repeat_n(b' ', n));
    match v {
        V::Dict(d) => {
            o.extend_from_slice(b"Dict {\n");
            for (k, v) in d {
                pad(o, indent + 4);
                o.extend_from_slice(k.as_bytes());
                o.extend_from_slice(b" = ");
                pretty_into(v, indent + 4, o);
            }
            pad(o, indent);
            o.extend_from_slice(b"}\n");
        }
        V::Array(a) => {
            o.extend_from_slice(b"Array {\n");
            for v in a {
                pad(o, indent + 4);
                pretty_into(v, indent + 4, o);
            }
            pad(o, indent);
            o.extend_from_slice(b"}\n");
        }
        V::Str(s) => o.extend_from_slice(s.as_bytes()),
        V::Int(i) => o.extend_from_slice(i.to_string().as_bytes()),
        V::Real(r) => o.extend_from_slice(printf("%f", *r as f32 as f64).as_bytes()),
        V::Bool(b) => o.extend_from_slice(if *b { b"true" } else { b"false" }),
        V::Date(t) => o.extend_from_slice(local_date(*t).as_bytes()),
        V::Data(d) => o.extend_from_slice(d),
    }
    if !v.is_container() {
        o.push(b'\n');
    }
}

fn printf(fmt: &str, r: f64) -> String {
    let f = CString::new(fmt).unwrap_or_default();
    let mut buf = [0u8; 512];
    let n = unsafe { libc::snprintf(buf.as_mut_ptr().cast(), buf.len(), f.as_ptr(), r) };
    String::from_utf8_lossy(&buf[..(n.max(0) as usize).min(buf.len() - 1)]).into_owned()
}

/// V as a whole XML property list, as CoreFoundation writes it
fn document(v: &V) -> Vec<u8> {
    let mut o = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n".to_vec();
    xml_into(v, 0, &mut o);
    o.extend_from_slice(b"</plist>\n");
    o
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn xml_into(v: &V, indent: usize, o: &mut Vec<u8>) {
    let tabs = |o: &mut Vec<u8>, n: usize| o.extend(std::iter::repeat_n(b'\t', n));
    tabs(o, indent);
    let line = match v {
        V::Str(s) => format!("<string>{}</string>\n", escape(s)),
        V::Int(i) => format!("<integer>{i}</integer>\n"),
        V::Real(r) => format!("<real>{}</real>\n", real(*r)),
        V::Bool(b) => format!("<{}/>\n", if *b { "true" } else { "false" }),
        V::Date(t) => {
            let tm = tm_of(*t, true);
            format!("<date>{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z</date>\n", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
        }
        V::Data(d) => {
            o.extend_from_slice(b"<data>\n");
            base64_lines(d, indent, o);
            tabs(o, indent);
            "</data>\n".into()
        }
        V::Array(a) if a.is_empty() => "<array/>\n".into(),
        V::Dict(d) if d.is_empty() => "<dict/>\n".into(),
        V::Array(a) => {
            o.extend_from_slice(b"<array>\n");
            for v in a {
                xml_into(v, indent + 1, o);
            }
            tabs(o, indent);
            "</array>\n".into()
        }
        V::Dict(d) => {
            o.extend_from_slice(b"<dict>\n");
            let mut sorted: Vec<&(String, V)> = d.iter().collect();
            // CFStringCompare: UTF-16 units
            sorted.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            for (k, v) in sorted {
                tabs(o, indent + 1);
                o.extend_from_slice(format!("<key>{}</key>\n", escape(k)).as_bytes());
                xml_into(v, indent + 1, o);
            }
            tabs(o, indent);
            "</dict>\n".into()
        }
    };
    o.extend_from_slice(line.as_bytes());
}

/// A real as CoreFoundation writes it: "%.17g", with its words for zero and the infinities
fn real(r: f64) -> String {
    match r {
        r if r.is_nan() => "nan".into(),
        r if r.is_infinite() => if r > 0.0 { "+infinity" } else { "-infinity" }.into(),
        0.0 => "0.0".into(),
        r => printf("%.17g", r),
    }
}

/// CoreFoundation's base64 for <data>: a line ends once it reaches 76 characters less 8 per indent (at most 8)
fn base64_lines(d: &[u8], indent: usize, o: &mut Vec<u8>) {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let indent = indent.min(8);
    let max = 76 - 8 * indent;
    let mut buf = vec![];
    let flush = |buf: &mut Vec<u8>, o: &mut Vec<u8>| {
        o.extend(std::iter::repeat_n(b'\t', indent));
        o.append(buf);
        o.push(b'\n');
    };
    for (i, &p) in d.iter().enumerate() {
        match i % 3 {
            0 => buf.push(T[(p >> 2) as usize & 0x3f]),
            1 => buf.push(T[((((d[i - 1] as u32) << 8) | p as u32) >> 4) as usize & 0x3f]),
            _ => {
                buf.push(T[((((d[i - 1] as u32) << 8) | p as u32) >> 6) as usize & 0x3f]);
                buf.push(T[p as usize & 0x3f]);
            }
        }
        if buf.len() >= max {
            flush(&mut buf, o);
        }
    }
    if let Some(&last) = d.last() {
        match d.len() % 3 {
            1 => buf.extend([T[((last as u32) << 4) as usize & 0x30], b'=', b'=']),
            2 => buf.extend([T[((last as u32) << 2) as usize & 0x3c], b'=']),
            _ => {}
        }
    }
    if !buf.is_empty() {
        flush(&mut buf, o);
    }
}
