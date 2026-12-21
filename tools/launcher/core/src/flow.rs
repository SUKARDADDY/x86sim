//! Flows (`x86sim flow`; MCP flow_run, flow_shrink, flow_record): a test written as a file of steps, run through the
//! agent tools (the calls MCP and `batch` make, in this process, by the binary's [`Phone`]), shrunk to the steps a
//! failure needs ([`shrink`], with [`crate::ddmin`]) and recorded from what is done on a phone ([`record_step`]).
//!
//! A flow is TOML or JSON, as `x86sim env --file`: an optional `name`, an optional `[setup]` that makes every run
//! start from the same state, and `steps`, each a table with one action:
//!
//! ```toml
//! name = "settings"
//! [setup]
//! app = "com.apple.Preferences"   # terminated, then launched, before step 1
//! [[steps]]
//! tap = "General"
//! [[steps]]
//! expect = { target = "About", timeout = 5 }
//! ```
//!
//! An action's value is its main argument (tap's target, type's text, wait's seconds; [`MAIN_ARG`]) or a table of the
//! MCP tool's arguments. Actions are named as the CLI (`wait-for`, `launch`) or the MCP tool (`wait_for`, `app_launch`)
//! names them; any tool that acts on one phone can be a step with a table. A batch step (`{tool = "tap", target =
//! "General"}`) is one too. A step may carry a `name` for the report.
use crate::ddmin;
use crate::json::Schema;
use anyhow::{anyhow, bail, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The CLI's names of steps whose MCP tool is named otherwise
const ALIASES: &[(&str, &str)] = &[("launch", "app_launch"), ("terminate", "app_terminate"), ("open", "open_url"), ("env", "sim_env")];

/// The argument a step's plain value is, per tool ("": the tool takes none: `snapshot = true`)
pub const MAIN_ARG: &[(&str, &str)] = &[
    ("tap", "target"),
    ("long_press", "target"),
    ("scroll_to", "target"),
    ("wait_for", "target"),
    ("expect", "target"),
    ("type", "text"),
    ("key", "key"),
    ("scroll", "direction"),
    ("swipe", "direction"),
    ("press", "button"),
    ("app_launch", "bundle_id"),
    ("app_terminate", "bundle_id"),
    ("open_url", "url"),
    ("screenshot", "path"),
    ("wait", "seconds"),
    ("snapshot", ""),
];

/// Tools that drive devices but are no step: they run steps themselves, or take, start and stop phones (the setup
/// does what a flow needs of that)
const NOT_STEPS: &[&str] = &["batch", "phone_take", "phone_release", "pool_status", "sim_start", "sim_stop", "sim_restart", "phones_list", "sim_status", "sim_devices"];

/// The setup's reset modes ([`Setup::reset`])
pub const RESETS: &[&str] = &["none", "app", "restart", "erase"];

/// A step's MCP tool, from its action's name
pub fn tool_name(action: &str) -> String {
    let t = action.trim().replace('-', "_");
    ALIASES.iter().find(|(a, _)| *a == t).map_or(t, |(_, m)| m.to_string())
}

fn main_arg(tool: &str) -> Option<&'static str> {
    MAIN_ARG.iter().find(|(t, _)| *t == tool).map(|(_, a)| *a)
}

/// One step: an MCP tool and its arguments (without `phone`: the flow's)
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub tool: String,
    pub args: Map<String, Value>,
    pub label: Option<String>,
}

impl Step {
    /// A step of a flow file: `{tap = "General"}`, `{expect = {target = "About", timeout = 5}}`, `{tool = "tap", ...}`
    pub fn of(v: &Value) -> Result<Step> {
        let o = v.as_object().ok_or_else(|| anyhow!("a step is a table with one action (tap = \"General\"), not {v}"))?;
        let label = o.get("name").and_then(Value::as_str).map(str::to_string);
        let step = if let Some(t) = o.get("tool") {
            let tool = t.as_str().filter(|t| !t.is_empty()).ok_or_else(|| anyhow!("tool: a tool's name, not {t}"))?;
            let mut args = o.clone();
            args.remove("tool");
            args.remove("name");
            Step { tool: tool_name(tool), args, label }
        } else {
            let acts: Vec<(&String, &Value)> = o.iter().filter(|(k, _)| *k != "name").collect();
            let (act, val) = match acts.as_slice() {
                [(a, v)] => (a.as_str(), *v),
                [] => bail!("a step with no action: {v}"),
                more => bail!("a step has one action, not {}: {v}", more.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", ")),
            };
            let tool = tool_name(act);
            let args = match (val, main_arg(&tool)) {
                (Value::Object(m), _) => m.clone(),
                (Value::Bool(true), Some("")) => Map::new(),
                (v, Some(k)) if !k.is_empty() && !v.is_array() => Map::from_iter([(k.to_string(), v.clone())]),
                _ => bail!("{act}: takes a table of its arguments ({act} = {{ ... }}), not {val}"),
            };
            Step { tool, args, label }
        };
        anyhow::ensure!(
            crate::share::mcphttp::scope::drives_devices(&step.tool) && !NOT_STEPS.contains(&step.tool.as_str()),
            "{}: not a step (a step is an action, check or wait on the flow's phone; the setup starts, resets and restores it)",
            step.tool
        );
        anyhow::ensure!(!step.args.contains_key("phone") && !step.args.contains_key("device"), "{}: a step acts on the flow's phone (no phone / device)", step.tool);
        Ok(step)
    }

    /// The step as a call answered it (a recording): `phone`, `device` and `after` left out
    pub fn of_call(tool: &str, args: &Value) -> Step {
        let mut a = args.as_object().cloned().unwrap_or_default();
        for k in ["phone", "device", "after"] {
            a.remove(k);
        }
        let a = match without_nulls(Value::Object(a)) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        Step { tool: tool.to_string(), args: a, label: None }
    }

    /// The step in a flow file: its main argument alone when that is all it has, under the CLI's name of the action
    pub fn to_value(&self) -> Value {
        let act = ALIASES.iter().find(|(_, t)| *t == self.tool).map_or(self.tool.as_str(), |(a, _)| *a);
        let mut o = Map::new();
        if let Some(l) = &self.label {
            o.insert("name".into(), json!(l));
        }
        let plain = match main_arg(&self.tool) {
            Some("") if self.args.is_empty() => Some(json!(true)),
            Some(k) if self.args.len() == 1 => self.args.get(k).filter(|v| !v.is_object() && !v.is_array()).cloned(),
            _ => None,
        };
        o.insert(act.to_string(), plain.unwrap_or_else(|| Value::Object(self.args.clone())));
        Value::Object(o)
    }

    /// The step in one line: `tap "General"`, `expect {"target":"About","timeout":5}`
    pub fn line(&self) -> String {
        let v = self.to_value();
        let (act, val) = v.as_object().and_then(|o| o.iter().find(|(k, _)| *k != "name")).map(|(k, v)| (k.clone(), v.clone())).unwrap_or_default();
        match val {
            Value::Bool(true) => act,
            v => format!("{act} {v}"),
        }
    }
}

/// What makes every run of a flow start from the same state, in this order: `from_saved`, `reset`, `env`, `app`
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Setup {
    /// a saved device state (`x86sim saved`): the phone is made again from it and booted before every run (slow:
    /// a boot per run, but the same apps, data and settings each time)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_saved: Option<String>,
    /// none, app (default with `app`: the app is terminated, then launched), restart (the phone restarted, back at
    /// its home screen), erase (the phone erased, as `simctl erase`, and booted)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset: Option<String>,
    /// the test environment (MCP sim_env's settings, as `x86sim env --file`): a table, or the path of an env file
    /// (relative to the flow file)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<Value>,
    /// the app under test (bundle id): launched before step 1; a new crash record of it fails the step it came in
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

impl Setup {
    pub fn is_empty(&self) -> bool {
        *self == Setup::default()
    }

    fn reset_mode(&self) -> &str {
        self.reset.as_deref().unwrap_or(if self.app.is_some() { "app" } else { "none" })
    }

    /// What the setup does, in order
    fn plan(&self) -> Vec<SetupStep> {
        let mut v = vec![];
        if let Some(s) = &self.from_saved {
            v.push(SetupStep::Restore(s.clone()));
        }
        match self.reset_mode() {
            "restart" => v.push(SetupStep::Restart),
            "erase" => v.push(SetupStep::Erase),
            "app" => v.extend(self.app.clone().map(SetupStep::Terminate)),
            _ => {}
        }
        v.extend(self.env.clone().map(SetupStep::Env));
        v.extend(self.app.clone().map(SetupStep::Launch));
        v
    }
}

#[derive(Debug, Clone, PartialEq)]
enum SetupStep {
    Restore(String),
    Restart,
    Erase,
    Env(Value),
    Terminate(String),
    Launch(String),
}

impl SetupStep {
    fn line(&self) -> String {
        match self {
            SetupStep::Restore(s) => format!("from saved {s:?}"),
            SetupStep::Restart => "restart".into(),
            SetupStep::Erase => "erase".into(),
            SetupStep::Env(e) => format!("env {e}"),
            SetupStep::Terminate(a) => format!("terminate {a:?}"),
            SetupStep::Launch(a) => format!("launch {a:?}"),
        }
    }

    fn run(&self, phone: &mut dyn Phone) -> Result<String> {
        match self {
            SetupStep::Restore(s) => phone.restore(s),
            SetupStep::Restart => phone.restart(),
            SetupStep::Erase => phone.erase(),
            SetupStep::Env(e) => phone.call("sim_env", e),
            SetupStep::Terminate(a) => phone.call("app_terminate", &json!({"bundle_id": a, "after": "none"})),
            SetupStep::Launch(a) => phone.call("app_launch", &json!({"bundle_id": a})),
        }
    }
}

/// A flow file
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Flow {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "Setup::is_empty")]
    pub setup: Setup,
    pub steps: Vec<Value>,
}

impl Flow {
    /// A flow from TOML (`toml`) or JSON text, checked: its steps parse and its setup's reset is one of [`RESETS`]
    pub fn parse(text: &str, toml: bool) -> Result<Flow> {
        let f: Flow = if toml { ::toml::from_str(text).map_err(|e| anyhow!("{e}"))? } else { serde_json::from_str(text)? };
        f.steps()?;
        if let Some(r) = &f.setup.reset {
            anyhow::ensure!(RESETS.contains(&r.as_str()), "setup.reset: one of {}, not {r:?}", RESETS.join(", "));
        }
        Ok(f)
    }

    /// The flow file at `path` (.toml: TOML, else JSON); an env file its setup names is read in (relative to it)
    pub fn load(path: &Path) -> Result<Flow> {
        let text = std::fs::read_to_string(path).with_context(|| format!("flow: {}", path.display()))?;
        let mut f = Flow::parse(&text, is_toml(path)).with_context(|| format!("flow: {}", path.display()))?;
        if let Some(Value::String(env)) = &f.setup.env {
            let p = path.parent().unwrap_or(Path::new(".")).join(env);
            let spec = crate::simenv::Spec::load(&p.to_string_lossy())?;
            f.setup.env = Some(without_nulls(serde_json::to_value(spec)?));
        }
        if f.name.is_empty() {
            f.name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        }
        Ok(f)
    }

    pub fn steps(&self) -> Result<Vec<Step>> {
        self.steps.iter().enumerate().map(|(i, s)| Step::of(s).with_context(|| format!("step {}", i + 1))).collect()
    }

    /// The flow as TOML or JSON text. In TOML each step is a `[[steps]]` with its action on one line (an inline table
    /// for its arguments), as one is written by hand
    pub fn text(&self, toml: bool) -> Result<String> {
        if !toml {
            return Ok(serde_json::to_string_pretty(self)? + "\n");
        }
        let mut o = ::toml::to_string(&Flow { steps: vec![], ..self.clone() })?.replace("steps = []\n", "");
        for s in &self.steps {
            o += "\n[[steps]]\n";
            for (k, v) in s.as_object().into_iter().flatten() {
                o += &format!("{} = {}\n", toml_key(k), toml_inline(v)?);
            }
        }
        Ok(o)
    }

    /// Written to `path`, as TOML or JSON by its extension
    pub fn write(&self, path: &Path) -> Result<()> {
        std::fs::write(path, self.text(is_toml(path))?).with_context(|| format!("flow: {}", path.display()))
    }

    /// The flow with only the steps at `keep` (indices into `steps`, in order)
    pub fn only(&self, keep: &[usize]) -> Flow {
        Flow { steps: keep.iter().filter_map(|i| self.steps.get(*i).cloned()).collect(), ..self.clone() }
    }
}

/// A TOML key: bare when it can be, else quoted
fn toml_key(k: &str) -> String {
    if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        k.to_string()
    } else {
        ::toml::Value::String(k.to_string()).to_string()
    }
}

/// A JSON value as an inline TOML value (null has none)
fn toml_inline(v: &Value) -> Result<String> {
    Ok(match v {
        Value::Null => bail!("a step's value is null (TOML has none)"),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => ::toml::Value::String(s.clone()).to_string(),
        Value::Array(a) => format!("[{}]", a.iter().map(toml_inline).collect::<Result<Vec<_>>>()?.join(", ")),
        Value::Object(m) if m.is_empty() => "{}".into(),
        Value::Object(m) => format!("{{ {} }}", m.iter().map(|(k, v)| Ok(format!("{} = {}", toml_key(k), toml_inline(v)?))).collect::<Result<Vec<_>>>()?.join(", ")),
    })
}

/// Where flows are kept by name: var/flows (`flow run NAME`, `flow record stop NAME`; MCP resources x86sim://flow/NAME)
pub fn flows_dir() -> PathBuf {
    crate::aot::repo_root().join("var/flows")
}

/// The kept flows (.toml and .json files in [`flows_dir`]), by name
pub fn kept() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(flows_dir()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "toml" || e == "json")).collect();
    v.sort();
    v
}

/// The flow file an argument names: a path (one with a folder in it, or a file that is there), else a flow kept by
/// that name in [`flows_dir`] (".toml" added when the name has no extension)
pub fn named(arg: &str) -> PathBuf {
    let p = Path::new(arg);
    if p.components().count() > 1 || p.exists() {
        return p.to_path_buf();
    }
    flows_dir().join(if p.extension().is_some() { arg.to_string() } else { format!("{arg}.toml") })
}

fn is_toml(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml"))
}

/// `v` without its null fields, at any depth (an env file's unset settings, a recorded call's unset options)
fn without_nulls(v: Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.into_iter().filter(|(_, x)| !x.is_null()).map(|(k, x)| (k, without_nulls(x))).collect()),
        Value::Array(a) => Value::Array(a.into_iter().map(without_nulls).collect()),
        v => v,
    }
}

/// What a flow runs on: one phone's agent tools (the binary's MCP dispatch, in its process) and what the setup needs
pub trait Phone {
    /// The phone's name, for the report
    fn name(&self) -> String;
    /// Whether `tool` with `args` is a call it takes (the tool exists, its arguments are its own): every step is
    /// checked before the first one runs
    fn check(&self, tool: &str, args: &Value) -> Result<()>;
    /// One tool call on the phone: its text answer, or why it failed
    fn call(&mut self, tool: &str, args: &Value) -> Result<String>;
    /// The screen as text (a snapshot): what a failed step's report shows
    fn screen(&mut self) -> String;
    /// The newest crash record of an app (a new one after a step: the app crashed)
    fn crash_mark(&mut self, app: &str) -> Option<String>;
    /// Made again from a saved state, booted and at its home screen
    fn restore(&mut self, saved: &str) -> Result<String>;
    /// Restarted and back at its home screen
    fn restart(&mut self) -> Result<String>;
    /// Erased (simctl erase), booted and at its home screen
    fn erase(&mut self) -> Result<String>;
}

/// A step's (or a setup step's) result
#[derive(Debug, Clone, Serialize, Default, JsonSchema, PartialEq)]
pub struct StepResult {
    /// the step's number in the flow file, from 1 (a shrink trial keeps the file's numbers); 0 for a setup step
    pub n: usize,
    /// the step in one line (`tap "General"`), or its `name`
    pub step: String,
    /// passed, failed, or skipped (not run: an earlier step failed)
    pub status: String,
    pub ms: u64,
    /// the first line of its answer
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// the screen as text when it failed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
}

/// Why a run failed: the step and the kind of failure ([`Failure::same`] tells a shrink trial's failure from another)
#[derive(Debug, Clone, Serialize, Default, JsonSchema, PartialEq, Eq)]
pub struct Failure {
    /// the failing step's number in the flow file (0: the setup or the flow itself)
    pub step: usize,
    pub tool: String,
    /// expect (a check that failed), timeout (waited for something that did not come), not-found (nothing matched a
    /// target), crash (the setup's app crashed: a new crash record), setup (the setup failed), invalid (a step the
    /// tools do not take; nothing ran), error (anything else)
    pub kind: String,
    pub error: String,
}

impl Failure {
    /// The same failure as `o`: the same kind at the same step; a crash of the app at any step
    pub fn same(&self, o: &Failure) -> bool {
        self.kind == o.kind && (self.kind == "crash" || self.step == o.step)
    }
}

/// The kind of failure an error of `tool` is ([`Failure::kind`])
pub fn kind_of(tool: &str, error: &str) -> &'static str {
    let e = error.to_lowercase();
    if tool == "expect" || e.starts_with("fail") || e.contains("\nfail") {
        "expect"
    } else if e.contains("timed out") || e.contains("timeout") || (tool == "wait_for" && e.contains("within")) {
        "timeout"
    } else if ["no element", "not found", "nothing matches", "no match", "matches nothing", "not on screen"].iter().any(|s| e.contains(s)) {
        "not-found"
    } else {
        "error"
    }
}

/// `x86sim flow run --json`, MCP flow_run: how a flow ran, step by step
#[derive(Debug, Clone, Serialize, Default, JsonSchema)]
pub struct Report {
    pub schema: Schema<1>,
    /// the flow's name (its file's, without one)
    pub flow: String,
    pub phone: String,
    /// every step ran and passed
    pub ok: bool,
    pub ms: u64,
    pub setup: Vec<StepResult>,
    /// the steps run (a shrink trial: only its subset), then those skipped after a failure
    pub steps: Vec<StepResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

/// A step's answer in one line: its first line, or for a JSON answer its "text" (a line per item, joined), else the
/// JSON on one line (MCP batch's step lines too)
pub fn step_line(text: &str) -> String {
    let t = text.trim();
    if t.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            let s = match v.get("text").and_then(|x| x.as_str()) {
                Some(s) => s.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("; "),
                None => v.to_string(),
            };
            return if s.chars().count() > 300 { format!("{}...", s.chars().take(300).collect::<String>()) } else { s };
        }
    }
    t.lines().next().unwrap_or("ok").to_string()
}

/// Runs `flow` on `phone`: its setup, then its steps (only those at `keep`, indices into `steps`, when given), until
/// one fails. Every step is checked first: a bad one fails the run with nothing run.
pub fn run(flow: &Flow, keep: Option<&[usize]>, phone: &mut dyn Phone) -> Report {
    let t0 = Instant::now();
    let mut r = Report { flow: flow.name.clone(), phone: phone.name(), ..Default::default() };
    let fail = |step: usize, tool: &str, kind: &str, error: String| Some(Failure { step, tool: tool.into(), kind: kind.into(), error });
    let steps = match flow.steps() {
        Ok(s) => s,
        Err(e) => {
            r.failure = fail(0, "flow", "invalid", format!("{e:#}"));
            return r;
        }
    };
    let chosen: Vec<(usize, &Step)> = steps.iter().enumerate().filter(|(i, _)| keep.is_none_or(|k| k.contains(i))).collect();
    for (i, s) in &chosen {
        if let Err(e) = phone.check(&s.tool, &Value::Object(s.args.clone())) {
            r.failure = fail(i + 1, &s.tool, "invalid", format!("step {}: {e:#}; nothing ran (every step is checked before the first one runs)", i + 1));
            r.ms = t0.elapsed().as_millis() as u64;
            return r;
        }
    }
    for st in flow.setup.plan() {
        let t = Instant::now();
        let res = st.run(phone);
        let ms = t.elapsed().as_millis() as u64;
        let ok = res.is_ok();
        let done = match res {
            Ok(out) => StepResult { step: st.line(), status: "passed".into(), ms, output: Some(step_line(&out)), ..Default::default() },
            Err(e) => {
                r.failure = fail(0, &st.line(), "setup", format!("{e:#}"));
                StepResult { step: st.line(), status: "failed".into(), ms, error: Some(format!("{e:#}")), screen: Some(phone.screen()), ..Default::default() }
            }
        };
        r.setup.push(done);
        if !ok {
            r.steps = chosen.iter().map(|(i, s)| skipped(*i, s)).collect();
            r.ms = t0.elapsed().as_millis() as u64;
            return r;
        }
    }
    let app = flow.setup.app.as_deref();
    let mark0 = app.map(|a| phone.crash_mark(a));
    for (k, (i, s)) in chosen.iter().enumerate() {
        let t = Instant::now();
        let res = phone.call(&s.tool, &Value::Object(s.args.clone()));
        let ms = t.elapsed().as_millis() as u64;
        let crashed = app.and_then(|a| phone.crash_mark(a).filter(|m| mark0.as_ref() != Some(&Some(m.clone()))));
        let step = s.label.clone().unwrap_or_else(|| s.line());
        let err = match (&res, &crashed) {
            (_, Some(m)) => Some(("crash", format!("{} crashed (new crash record {m}){}", app.unwrap_or(""), res.as_ref().err().map(|e| format!("; the step: {e:#}")).unwrap_or_default()))),
            (Err(e), None) => Some((kind_of(&s.tool, &format!("{e:#}")), format!("{e:#}"))),
            (Ok(_), None) => None,
        };
        match err {
            None => r.steps.push(StepResult { n: i + 1, step, status: "passed".into(), ms, output: res.ok().map(|o| step_line(&o)), ..Default::default() }),
            Some((kind, error)) => {
                r.failure = fail(i + 1, &s.tool, kind, error.clone());
                r.steps.push(StepResult { n: i + 1, step, status: "failed".into(), ms, error: Some(error), screen: Some(phone.screen()), ..Default::default() });
                r.steps.extend(chosen[k + 1..].iter().map(|(i, s)| skipped(*i, s)));
                break;
            }
        }
    }
    r.ok = r.failure.is_none();
    r.ms = t0.elapsed().as_millis() as u64;
    r
}

fn skipped(i: usize, s: &Step) -> StepResult {
    StepResult { n: i + 1, step: s.label.clone().unwrap_or_else(|| s.line()), status: "skipped".into(), ..Default::default() }
}

impl Report {
    /// For people: a line per step, the failure's error and screen, a summary
    pub fn text(&self) -> String {
        let mut o = format!("flow {} on {}\n", self.flow, self.phone);
        let line = |o: &mut String, s: &StepResult| {
            let st = match s.status.as_str() {
                "passed" => "ok",
                "failed" => "FAIL",
                _ => "skip",
            };
            let n = if s.n == 0 { "setup".to_string() } else { s.n.to_string() };
            let what = s.error.as_deref().or(s.output.as_deref()).map(|t| format!("  {}", t.lines().next().unwrap_or(""))).unwrap_or_default();
            *o += &format!("  {st:<4} {n:>5}  {:<40} {:>6} ms{what}\n", s.step, s.ms);
            if let Some(e) = s.error.as_deref().filter(|e| e.lines().count() > 1) {
                *o += &e.lines().skip(1).map(|l| format!("{:>14}{l}\n", "")).collect::<String>();
            }
            if let Some(sc) = &s.screen {
                *o += &format!("{:>14}screen then:\n{}", "", sc.lines().map(|l| format!("{:>16}{l}\n", "")).collect::<String>());
            }
        };
        self.setup.iter().chain(&self.steps).for_each(|s| line(&mut o, s));
        let ran = self.steps.iter().filter(|s| s.status != "skipped").count();
        let passed = self.steps.iter().filter(|s| s.status == "passed").count();
        o += &match &self.failure {
            None => format!("passed: {passed} step(s) in {:.1} s\n", self.ms as f64 / 1000.0),
            Some(f) if f.step == 0 => format!("FAILED in the {}: {} ({:.1} s)\n", if f.kind == "setup" { "setup" } else { "flow file" }, f.error.lines().next().unwrap_or(""), self.ms as f64 / 1000.0),
            Some(f) => format!("FAILED at step {} ({}, {}): {} of {} step(s) passed, {} not run ({:.1} s)\n", f.step, f.tool, f.kind, passed, self.steps.len(), self.steps.len() - ran, self.ms as f64 / 1000.0),
        };
        o
    }

    /// As JUnit XML (CI's test reports): the flow a testsuite, each step a testcase (the setup one before them)
    pub fn junit(&self) -> String {
        use crate::xctest::report::{xml_attr, xml_text};
        let all: Vec<&StepResult> = self.setup.iter().chain(&self.steps).collect();
        let failures = all.iter().filter(|s| s.status == "failed").count();
        let skipped = all.iter().filter(|s| s.status == "skipped").count();
        let mut o = format!(
            "<?xml version='1.0' encoding='utf-8'?>\n<testsuites name=\"x86sim flow\" tests=\"{}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{:.3}\">\n  <testsuite name=\"{}\" tests=\"{}\" failures=\"{failures}\" errors=\"0\" skipped=\"{skipped}\" time=\"{:.3}\">\n",
            all.len(),
            self.ms as f64 / 1000.0,
            xml_attr(&self.flow),
            all.len(),
            self.ms as f64 / 1000.0
        );
        for s in all {
            let name = if s.n == 0 { format!("setup: {}", s.step) } else { format!("{}. {}", s.n, s.step) };
            let head = format!("    <testcase classname=\"{}\" name=\"{}\" time=\"{:.3}\"", xml_attr(&self.flow), xml_attr(&name), s.ms as f64 / 1000.0);
            o += &match s.status.as_str() {
                "failed" => {
                    let err = s.error.as_deref().unwrap_or("");
                    let body = format!("{err}{}", s.screen.as_deref().map(|sc| format!("\n\nscreen then:\n{sc}")).unwrap_or_default());
                    format!("{head}>\n      <failure message=\"{}\">{}</failure>\n    </testcase>\n", xml_attr(err.lines().next().unwrap_or("")), xml_text(&body))
                }
                "skipped" => format!("{head}>\n      <skipped message=\"an earlier step failed\" />\n    </testcase>\n"),
                _ => format!("{head} />\n"),
            };
        }
        o + "  </testsuite>\n</testsuites>\n"
    }
}

/// `x86sim flow shrink --json`, MCP flow_shrink: the smallest sub-flow found that still fails
#[derive(Debug, Clone, Serialize, Default, JsonSchema)]
pub struct Shrunk {
    pub schema: Schema<1>,
    pub flow: String,
    pub phone: String,
    /// the failure every trial had to end with (the whole flow's); none with a check command
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
    /// the command that decided instead (exit 0: still fails)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    pub steps_before: usize,
    pub steps_after: usize,
    /// the kept steps' numbers in the flow file
    pub kept: Vec<usize>,
    /// runs of a sub-flow (the first run of the whole flow not counted)
    pub tries: usize,
    /// sub-flows answered from the cache instead of run again
    pub cached: usize,
    /// 1-minimal: removing any one kept step makes the failure go. False: the try limit came first
    pub minimal: bool,
    pub ms: u64,
    /// the file the shrunk flow was written to
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
}

/// Shrinks `flow` to a 1-minimal sub-flow that still fails (ddmin over its steps), each trial run from the setup's
/// state. Still fails: with `check`, it answers (true: still fails); else the run ends with the same failure as the
/// whole flow's ([`Failure::same`]). At most `max_tries` trials; `say` hears each.
pub fn shrink(flow: &Flow, phone: &mut dyn Phone, max_tries: usize, check: Option<&dyn Fn(&Report) -> Result<bool>>, say: &mut dyn FnMut(&str)) -> Result<(Shrunk, Flow)> {
    let t0 = Instant::now();
    let n = flow.steps()?.len();
    if flow.setup.is_empty() {
        say("note: the flow has no [setup]: each trial starts from where the last one left the phone, not from the same state");
    }
    say(&format!("run 1: the whole flow ({n} steps)"));
    let full = run(flow, None, phone);
    say(full.text().trim_end());
    let reference = match (&full.failure, check) {
        (Some(f), _) if matches!(f.kind.as_str(), "setup" | "invalid") => bail!("the whole flow did not get to its steps: {}", f.error),
        (_, Some(c)) => {
            anyhow::ensure!(c(&full)?, "the check says the whole flow does not fail: nothing to shrink");
            None
        }
        (Some(f), None) => Some(f.clone()),
        (None, None) => bail!("the whole flow passes: nothing to shrink"),
    };
    let mut k = 0;
    let r = ddmin::ddmin(n, max_tries, |subset| {
        k += 1;
        let rep = run(flow, Some(subset), phone);
        if let Some(f) = rep.failure.as_ref().filter(|f| f.kind == "setup") {
            bail!("trial {k}: the setup failed: {}", f.error);
        }
        let fails = match (check, &reference) {
            (Some(c), _) => c(&rep)?,
            (None, Some(want)) => rep.failure.as_ref().is_some_and(|f| f.same(want)),
            (None, None) => false,
        };
        let nums: Vec<String> = subset.iter().map(|i| (i + 1).to_string()).collect();
        let how = match &rep.failure {
            Some(f) => format!("failed at step {} ({})", f.step, f.kind),
            None => "passed".into(),
        };
        say(&format!("try {k}: steps {} -> {how}: {} ({:.1} s)", nums.join(","), if fails { "still fails" } else { "not this failure" }, rep.ms as f64 / 1000.0));
        Ok(fails)
    })?;
    let out = flow.only(&r.keep);
    let s = Shrunk {
        flow: flow.name.clone(),
        phone: phone.name(),
        failure: reference,
        steps_before: n,
        steps_after: r.keep.len(),
        kept: r.keep.iter().map(|i| i + 1).collect(),
        tries: r.tries,
        cached: r.cached,
        minimal: r.minimal,
        ms: t0.elapsed().as_millis() as u64,
        ..Default::default()
    };
    Ok((s, Flow { name: format!("{} (shrunk)", flow.name), ..out }))
}

impl Shrunk {
    pub fn text(&self) -> String {
        format!(
            "shrunk {}: {} -> {} step(s) (steps {}){}, {} tries ({} from the cache) in {:.1} s{}\n",
            self.flow,
            self.steps_before,
            self.steps_after,
            self.kept.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", "),
            if self.minimal { ", 1-minimal" } else { ", not minimal: the try limit came first" },
            self.tries,
            self.cached,
            self.ms as f64 / 1000.0,
            self.out.as_deref().map(|o| format!("\nwritten to {o}")).unwrap_or_default()
        )
    }
}

/// `flow shrink --check CMD`: runs CMD (sh -c) after a trial, with the trial's report (JSON) in the file
/// $X86SIM_FLOW_REPORT and the phone in $X86SIM_PHONE; exit 0 means the failure is still there (as C-Reduce's test)
pub fn check_command(cmd: &str, report: &Report, dir: &Path) -> Result<bool> {
    let f = dir.join(format!("x86sim-flow-report-{}.json", std::process::id()));
    std::fs::write(&f, serde_json::to_vec_pretty(report)?)?;
    let o = crate::cancel::output(std::process::Command::new("sh").args(["-c", cmd]).env("X86SIM_FLOW_REPORT", &f).env("X86SIM_PHONE", &report.phone));
    let _ = std::fs::remove_file(&f);
    Ok(o.with_context(|| format!("--check {cmd}"))?.status.success())
}

/// The shrunk flow's file next to `path`: name.min.toml for name.toml
pub fn shrunk_path(path: &Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "flow".into());
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "json".into());
    path.with_file_name(format!("{stem}.min.{ext}"))
}

// ---------------------------------------------------------------------------------------------------------------------
// Recording: `x86sim flow record start` makes <device>/flow-record.jsonl; every step-like tool call on the phone (MCP,
// and the CLI's agent commands, which make the same calls) adds a line to it; `stop OUT` turns it into a flow file.

/// The tools a recording keeps: the step vocabulary ([`MAIN_ARG`]) and the other actions that take a phone
const RECORDED: &[&str] = &["fill", "drag", "set_value", "pinch", "sim_env", "sim_button", "sim_orientation", "sim_keyboard", "sim_location", "ax_action"];

fn record_file(dev: &Path) -> PathBuf {
    dev.join("flow-record.jsonl")
}

/// Whether a recording is going on on the device at `dev`
pub fn recording(dev: &Path) -> bool {
    record_file(dev).is_file()
}

/// Starts recording on the device at `dev` (a recording going on starts over); `app`: the flow's setup app
pub fn record_start(dev: &Path, app: Option<&str>) -> Result<()> {
    let head = json!({"recording": crate::capture::local_time(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())), "app": app});
    std::fs::write(record_file(dev), format!("{head}\n")).with_context(|| format!("flow record: {}", record_file(dev).display()))
}

/// Whether a recording keeps calls of `tool`
pub fn recordable(tool: &str) -> bool {
    (main_arg(tool).is_some() || RECORDED.contains(&tool)) && tool != "snapshot"
}

/// Adds a call to the device's recording, if one is going on and the tool is a step ([`recordable`]; the caller adds
/// only calls that succeeded)
pub fn record_step(dev: &Path, tool: &str, args: &Value) {
    if !recordable(tool) || !recording(dev) {
        return;
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(record_file(dev)) {
        let _ = writeln!(f, "{}", Step::of_call(tool, args).to_value());
    }
}

/// The recording so far as a flow (named `name`), without ending it
pub fn record_flow(dev: &Path, name: &str) -> Result<Flow> {
    let text = std::fs::read_to_string(record_file(dev)).map_err(|_| anyhow!("no recording on this device (x86sim flow record start)"))?;
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let head: Value = lines.next().map(serde_json::from_str).transpose()?.unwrap_or_default();
    let steps = lines.map(serde_json::from_str).collect::<std::result::Result<Vec<Value>, _>>()?;
    let setup = Setup { app: head["app"].as_str().map(str::to_string), ..Default::default() };
    Ok(Flow { name: name.into(), setup, steps })
}

/// Ends the recording: the flow written to `out` (TOML or JSON by its extension)
pub fn record_stop(dev: &Path, out: &Path) -> Result<Flow> {
    let name = out.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let f = record_flow(dev, &name)?;
    if let Some(d) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d)?;
    }
    f.write(out)?;
    std::fs::remove_file(record_file(dev))?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn steps_parse() {
        let s = |v: Value| Step::of(&v).unwrap();
        assert_eq!(s(json!({"tap": "General"})), Step { tool: "tap".into(), args: Map::from_iter([("target".into(), json!("General"))]), label: None });
        assert_eq!(s(json!({"wait-for": {"target": "About", "timeout": 5}})).tool, "wait_for");
        assert_eq!(s(json!({"launch": "com.apple.Preferences"})).args["bundle_id"], "com.apple.Preferences");
        assert_eq!(s(json!({"wait": 2})).args["seconds"], 2);
        assert!(s(json!({"snapshot": true})).args.is_empty());
        let b = s(json!({"tool": "tap", "target": "x", "name": "the x"}));
        assert_eq!((b.tool.as_str(), b.args.len(), b.label.as_deref()), ("tap", 1, Some("the x")));
        for bad in [json!("tap"), json!({}), json!({"tap": "a", "type": "b"}), json!({"fill": "x"}), json!({"batch": {}}), json!({"tap": {"target": "a", "phone": "p"}}), json!({"debug_command": {"command": "x"}}), json!({"dev_build": {}}), json!({"sim_stop": {}})] {
            assert!(Step::of(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn steps_write_back_as_read() {
        for v in [json!({"tap": "General"}), json!({"launch": "com.x"}), json!({"snapshot": true}), json!({"expect": {"target": "A", "timeout": 5}}), json!({"name": "n", "fill": {"fields": []}})] {
            assert_eq!(Step::of(&v).unwrap().to_value(), v);
        }
        assert_eq!(Step::of(&json!({"tap": "General"})).unwrap().line(), "tap \"General\"");
        assert_eq!(Step::of_call("tap", &json!({"phone": "p", "target": "A", "after": "none"})).to_value(), json!({"tap": "A"}));
    }

    #[test]
    fn toml_and_json_files() {
        let t = "name = \"s\"\n[setup]\napp = \"com.apple.Preferences\"\n\n[[steps]]\ntap = \"General\"\n\n[[steps]]\nexpect = { target = \"About\", timeout = 5 }\n";
        let f = Flow::parse(t, true).unwrap();
        assert_eq!(f.steps.len(), 2);
        assert_eq!(f.setup.app.as_deref(), Some("com.apple.Preferences"));
        assert_eq!(Flow::parse(&f.text(true).unwrap(), true).unwrap(), f);
        assert_eq!(Flow::parse(&f.text(false).unwrap(), false).unwrap(), f);
        // steps as written by hand: one line each, arguments inline
        assert!(f.text(true).unwrap().ends_with("[[steps]]\ntap = \"General\"\n\n[[steps]]\nexpect = { target = \"About\", timeout = 5 }\n"), "{}", f.text(true).unwrap());
        let odd = Flow { steps: vec![json!({"fill": {"fields": [{"target": "E-mail \"x\"", "text": "a\nb"}], "submit": true}}), json!({"name": "n", "wait": 1.5})], ..Default::default() };
        assert_eq!(Flow::parse(&odd.text(true).unwrap(), true).unwrap(), odd);
        assert!(Flow::parse("steps = []\nbogus = 1\n", true).is_err());
        assert!(Flow::parse("[setup]\nreset = \"wipe\"\n", true).is_err());
        assert!(Flow::parse("{\"steps\": [{\"tap\": 1, \"type\": 2}]}", false).is_err());
    }

    #[test]
    fn setup_order() {
        let s = Setup { app: Some("a".into()), ..Default::default() };
        assert_eq!(s.plan(), vec![SetupStep::Terminate("a".into()), SetupStep::Launch("a".into())]);
        let s = Setup { app: Some("a".into()), reset: Some("restart".into()), from_saved: Some("base".into()), env: Some(json!({"appearance": "dark"})) };
        assert_eq!(s.plan(), vec![SetupStep::Restore("base".into()), SetupStep::Restart, SetupStep::Env(json!({"appearance": "dark"})), SetupStep::Launch("a".into())]);
        assert!(Setup::default().plan().is_empty());
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_of("expect", "FAIL: no element matches \"X\""), "expect");
        assert_eq!(kind_of("wait_for", "\"X\" did not show within 5 s"), "timeout");
        assert_eq!(kind_of("tap", "no element matches \"Nope\""), "not-found");
        assert_eq!(kind_of("tap", "the device is off"), "error");
        let f = |step, kind: &str| Failure { step, kind: kind.into(), ..Default::default() };
        assert!(f(3, "expect").same(&f(3, "expect")) && !f(3, "expect").same(&f(4, "expect")) && !f(3, "expect").same(&f(3, "error")));
        assert!(f(2, "crash").same(&f(7, "crash")));
    }

    /// A phone whose screen is a stack of pages: `tap X` pushes X, `press home` clears it, `expect X` checks the top,
    /// `crash` makes a crash record; any call can be made to fail with `bad`
    #[derive(Default)]
    struct Fake {
        pages: Vec<String>,
        crashes: usize,
        calls: Vec<String>,
        restores: usize,
    }

    impl Phone for Fake {
        fn name(&self) -> String {
            "fake".into()
        }
        fn check(&self, tool: &str, _: &Value) -> Result<()> {
            anyhow::ensure!(tool != "nosuch", "no such tool");
            Ok(())
        }
        fn call(&mut self, tool: &str, args: &Value) -> Result<String> {
            self.calls.push(format!("{tool} {}", args["target"].as_str().or(args["bundle_id"].as_str()).unwrap_or("")));
            let t = args["target"].as_str().unwrap_or("").to_string();
            match tool {
                "tap" => self.pages.push(t.clone()),
                "press" => self.pages.clear(),
                "app_terminate" => self.pages.clear(),
                "expect" if self.pages.last() != Some(&t) => bail!("FAIL: {t} is not there"),
                "key" if args["key"] == "crash" => self.crashes += 1,
                "bad" => bail!("no element matches {t:?}"),
                _ => {}
            }
            Ok(format!("{tool} done\nmore"))
        }
        fn screen(&mut self) -> String {
            format!("@e1 page {:?}", self.pages.last())
        }
        fn crash_mark(&mut self, _: &str) -> Option<String> {
            (self.crashes > 0).then(|| format!("crash-{}", self.crashes))
        }
        fn restore(&mut self, _: &str) -> Result<String> {
            self.restores += 1;
            self.pages.clear();
            Ok("restored".into())
        }
        fn restart(&mut self) -> Result<String> {
            self.pages.clear();
            Ok("restarted".into())
        }
        fn erase(&mut self) -> Result<String> {
            Ok("erased".into())
        }
    }

    fn flow(app: bool, steps: Vec<Value>) -> Flow {
        Flow { name: "t".into(), setup: Setup { app: app.then(|| "com.x".into()), ..Default::default() }, steps }
    }

    #[test]
    fn runs_until_a_step_fails() {
        let f = flow(true, vec![json!({"tap": "A"}), json!({"expect": "A"}), json!({"expect": "B"}), json!({"tap": "C"})]);
        let mut p = Fake::default();
        let r = run(&f, None, &mut p);
        assert!(!r.ok);
        assert_eq!(r.setup.len(), 2);
        assert_eq!(r.steps.iter().map(|s| s.status.as_str()).collect::<Vec<_>>(), ["passed", "passed", "failed", "skipped"]);
        assert_eq!(r.steps[2].screen.as_deref(), Some("@e1 page Some(\"A\")"));
        assert_eq!(r.steps[0].output.as_deref(), Some("tap done"));
        let fl = r.failure.clone().unwrap();
        assert_eq!((fl.step, fl.tool.as_str(), fl.kind.as_str()), (3, "expect", "expect"));
        assert!(r.text().contains("FAILED at step 3 (expect, expect)"), "{}", r.text());
        let x = r.junit();
        assert!(x.contains("tests=\"6\" failures=\"1\" skipped=\"1\"") && x.contains("<failure message=\"FAIL: B is not there\">"), "{x}");
        assert!(p.calls.iter().all(|c| !c.starts_with("tap C")));
    }

    #[test]
    fn a_bad_step_runs_nothing() {
        let mut p = Fake::default();
        let r = run(&flow(false, vec![json!({"tap": "A"}), json!({"nosuch": {}})]), None, &mut p);
        assert_eq!(r.failure.unwrap().kind, "invalid");
        assert!(p.calls.is_empty());
    }

    #[test]
    fn a_new_crash_fails_its_step() {
        let mut p = Fake::default();
        let r = run(&flow(true, vec![json!({"tap": "A"}), json!({"key": "crash"}), json!({"tap": "B"})]), None, &mut p);
        let fl = r.failure.unwrap();
        assert_eq!((fl.step, fl.kind.as_str()), (2, "crash"));
        // an old crash record is no failure
        let mut p = Fake { crashes: 1, ..Default::default() };
        assert!(run(&flow(true, vec![json!({"tap": "A"})]), None, &mut p).ok);
    }

    #[test]
    fn shrinks_a_planted_failure_to_its_two_steps() {
        // ten steps; only "tap Wrong" (4) then "expect Right" (9) together fail: Wrong stays on top unless
        // another tap or home comes between
        let steps = vec![
            json!({"tap": "Right"}),
            json!({"expect": "Right"}),
            json!({"wait": 0}),
            json!({"tap": "Wrong"}),
            json!({"snapshot": true}),
            json!({"wait": 0}),
            json!({"screenshot": "x.png"}),
            json!({"wait": 0}),
            json!({"expect": "Right"}),
            json!({"wait": 0}),
        ];
        // the setup puts "Right" on top: every trial starts there
        let mut f = flow(true, steps);
        f.setup.reset = Some("app".into());
        struct Right(Fake);
        impl Phone for Right {
            fn name(&self) -> String {
                self.0.name()
            }
            fn check(&self, t: &str, a: &Value) -> Result<()> {
                self.0.check(t, a)
            }
            fn call(&mut self, tool: &str, args: &Value) -> Result<String> {
                let r = self.0.call(tool, args);
                if tool == "app_launch" {
                    self.0.pages.push("Right".into());
                }
                r
            }
            fn screen(&mut self) -> String {
                self.0.screen()
            }
            fn crash_mark(&mut self, a: &str) -> Option<String> {
                self.0.crash_mark(a)
            }
            fn restore(&mut self, s: &str) -> Result<String> {
                self.0.restore(s)
            }
            fn restart(&mut self) -> Result<String> {
                self.0.restart()
            }
            fn erase(&mut self) -> Result<String> {
                self.0.erase()
            }
        }
        let mut p = Right(Fake::default());
        let mut said = vec![];
        let (s, min) = shrink(&f, &mut p, 200, None, &mut |l: &str| said.push(l.to_string())).unwrap();
        assert_eq!(s.kept, vec![4, 9], "{said:#?}");
        assert!(s.minimal);
        assert_eq!(min.steps, vec![json!({"tap": "Wrong"}), json!({"expect": "Right"})]);
        assert_eq!(min.setup, f.setup);
        assert_eq!(s.failure.unwrap().step, 9);
        // each trial (and the first run) went through the setup again
        let launches = p.0.calls.iter().filter(|c| c.starts_with("app_launch")).count();
        assert_eq!(launches, s.tries + 1);
        assert!(said.iter().any(|l| l.starts_with("try 1: steps 1,2,3,4,5 ->")), "{said:#?}");
    }

    #[test]
    fn shrink_refuses_a_passing_flow_and_takes_a_check() {
        let mut p = Fake::default();
        let f = flow(false, vec![json!({"tap": "A"}), json!({"expect": "A"})]);
        assert!(shrink(&f, &mut p, 10, None, &mut |_| {}).unwrap_err().to_string().contains("passes"));
        // the check decides: "still fails" while step 1 (tap A) ran
        let check = |r: &Report| -> Result<bool> { Ok(r.steps.iter().any(|s| s.step == "tap \"A\"")) };
        let (s, _) = shrink(&f, &mut p, 10, Some(&check), &mut |_| {}).unwrap();
        assert_eq!(s.kept, vec![1]);
        assert!(s.failure.is_none());
    }

    #[test]
    fn records_calls_as_steps() {
        let dev = std::env::temp_dir().join(format!("x86sim-flow-rec-{}", std::process::id()));
        std::fs::create_dir_all(&dev).unwrap();
        record_step(&dev, "tap", &json!({"target": "A"}));
        assert!(!recording(&dev));
        record_start(&dev, Some("com.x")).unwrap();
        record_step(&dev, "tap", &json!({"phone": "p", "target": "A", "after": "none"}));
        record_step(&dev, "snapshot", &json!({}));
        record_step(&dev, "phones_list", &json!({}));
        record_step(&dev, "expect", &json!({"target": "A", "timeout": 2}));
        let out = dev.join("rec.toml");
        let f = record_stop(&dev, &out).unwrap();
        assert_eq!(f.steps, vec![json!({"tap": "A"}), json!({"expect": {"target": "A", "timeout": 2}})]);
        assert_eq!(f.setup.app.as_deref(), Some("com.x"));
        assert_eq!(Flow::load(&out).unwrap().steps, f.steps);
        assert!(!recording(&dev));
        let seen: HashSet<_> = std::fs::read_dir(&dev).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(seen.len(), 1);
        std::fs::remove_dir_all(&dev).unwrap();
    }

    #[test]
    fn names_and_paths() {
        assert_eq!(named("login"), flows_dir().join("login.toml"));
        assert_eq!(named("login.json"), flows_dir().join("login.json"));
        assert_eq!(named("./login.toml"), Path::new("./login.toml"));
        assert_eq!(named("a/b.toml"), Path::new("a/b.toml"));
    }

    #[test]
    fn shrunk_file_name() {
        assert_eq!(shrunk_path(Path::new("a/settings.toml")), Path::new("a/settings.min.toml"));
        assert_eq!(shrunk_path(Path::new("f.json")), Path::new("f.min.json"));
    }
}
