//! MCP resources and prompts (`x86sim mcp`: resources/list, resources/templates/list, resources/read, prompts/list,
//! prompts/get; over HTTP the same, each session being an `x86sim mcp`).
//!
//! Resources are what an agent can read without calling a tool, read-only and cheap: a device's screen as text,
//! its screenshot, its state, an app's recent log, the phone's flow recording, and flows kept by name. Each device
//! resource is read through the tool that answers the same question (the binary's dispatch, as a call would run it:
//! `read`'s `call`), so it says what the tool says, a device that is off included:
//!
//! | URI | what | tool |
//! |---|---|---|
//! | `x86sim://devices` | every device and its state (JSON) | phones_list |
//! | `x86sim://device/{phone}/snapshot` | the screen as text | snapshot |
//! | `x86sim://device/{phone}/screenshot` | the newest frame, one pixel per point (PNG) | screenshot (settle=false) |
//! | `x86sim://device/{phone}/state` | the device's entry and its running apps (JSON) | phones_list, app_state |
//! | `x86sim://device/{phone}/app/{bundle_id}/log` | the app's last crash and recent log | app_logs |
//! | `x86sim://device/{phone}/recording` | the flow being recorded (TOML) | flow_record status |
//! | `x86sim://flow/{name}` | a flow kept in var/flows | |
//!
//! Prompts are built-in task descriptions that steer an agent to x86Sim's own tools ([`PROMPTS`]).
use crate::{ax, flow, instance};
use anyhow::Result;
use serde_json::{json, Value};
use std::path::PathBuf;

/// JSON-RPC errors: a resource that is not there (MCP's resource not found), arguments that are wrong
pub const NOT_FOUND: i64 = -32002;
pub const INVALID: i64 = -32602;
pub const FAILED: i64 = -32603;

/// A JSON-RPC error: (code, message)
pub type RpcError = (i64, String);

/// A resource URI, parsed ([`parse`])
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uri {
    Devices,
    Snapshot(String),
    Screenshot(String),
    State(String),
    AppLog(String, String),
    Recording(String),
    Flow(String),
}

impl Uri {
    /// The device it is about, if any
    pub fn device(&self) -> Option<&str> {
        match self {
            Uri::Snapshot(d) | Uri::Screenshot(d) | Uri::State(d) | Uri::AppLog(d, _) | Uri::Recording(d) => Some(d),
            Uri::Devices | Uri::Flow(_) => None,
        }
    }

    /// Back to its URI (names percent-encoded)
    pub fn uri(&self) -> String {
        let e = crate::share::server::pct_encode;
        match self {
            Uri::Devices => "x86sim://devices".into(),
            Uri::Snapshot(d) => format!("x86sim://device/{}/snapshot", e(d)),
            Uri::Screenshot(d) => format!("x86sim://device/{}/screenshot", e(d)),
            Uri::State(d) => format!("x86sim://device/{}/state", e(d)),
            Uri::AppLog(d, b) => format!("x86sim://device/{}/app/{}/log", e(d), e(b)),
            Uri::Recording(d) => format!("x86sim://device/{}/recording", e(d)),
            Uri::Flow(f) => format!("x86sim://flow/{}", e(f)),
        }
    }
}

/// A resource URI, or None when it is not one of ours. A flow's name is a file name (no folders, no "..")
pub fn parse(uri: &str) -> Option<Uri> {
    let rest = uri.strip_prefix("x86sim://")?;
    let parts: Vec<String> = rest.split('/').map(crate::share::server::pct_decode_path).collect();
    if parts.iter().any(|p| p.is_empty() || p.contains('/')) {
        return None;
    }
    let p: Vec<&str> = parts.iter().map(String::as_str).collect();
    Some(match p.as_slice() {
        ["devices"] => Uri::Devices,
        ["device", d, "snapshot"] => Uri::Snapshot(d.to_string()),
        ["device", d, "screenshot"] => Uri::Screenshot(d.to_string()),
        ["device", d, "state"] => Uri::State(d.to_string()),
        ["device", d, "recording"] => Uri::Recording(d.to_string()),
        ["device", d, "app", b, "log"] => Uri::AppLog(d.to_string(), b.to_string()),
        ["flow", f] if !f.starts_with('.') && !f.contains('\\') => Uri::Flow(f.to_string()),
        _ => return None,
    })
}

/// resources/templates/list
pub fn templates() -> Value {
    let t = |uri: &str, name: &str, title: &str, mime: &str, what: &str| json!({"uriTemplate": uri, "name": name, "title": title, "mimeType": mime, "description": what});
    json!({"resourceTemplates": [
        t("x86sim://device/{phone}/snapshot", "snapshot", "A device's screen as text", "text/plain",
          "The screen as the snapshot tool answers it: every element with its ref, role, label, value and point. {phone}: a device's name or folder. A device that is off: an error saying so."),
        t("x86sim://device/{phone}/screenshot", "screenshot", "A device's screenshot", "image/png",
          "The newest frame as a PNG, upright, one pixel per point (the snapshot's coordinates); no wait for the screen to settle."),
        t("x86sim://device/{phone}/state", "state", "A device's state", "application/json",
          "The device as phones_list gives it (model, OS, state, home screen, memory) and, when it is running, its apps as app_state gives them."),
        t("x86sim://device/{phone}/app/{bundle_id}/log", "app-log", "An app's recent log", "text/plain",
          "As app_logs: the crash report of its last run that crashed, why its last run aborted, and its recent os_log lines."),
        t("x86sim://device/{phone}/recording", "recording", "The flow being recorded", "application/toml",
          "The steps flow_record has recorded on the device so far, as a flow file."),
        t("x86sim://flow/{name}", "flow", "A kept flow", "application/toml",
          "A flow kept by name in var/flows (x86sim flow record stop NAME, flow run NAME)."),
    ]})
}

/// resources/list: x86sim://devices; each running device's snapshot, screenshot and state (and its recording, while
/// one goes on); each kept flow. Cheap: no device is asked anything.
pub fn list() -> Value {
    let r = |u: Uri, name: String, title: String, mime: &str| json!({"uri": u.uri(), "name": name, "title": title, "mimeType": mime});
    let mut v = vec![r(Uri::Devices, "devices".into(), "Every device".into(), "application/json")];
    for s in instance::summaries_unprobed(0).into_iter().filter(|s| s.state != "off") {
        let n = s.name.clone();
        v.push(r(Uri::Snapshot(n.clone()), format!("{n}-snapshot"), format!("{n}: the screen as text"), "text/plain"));
        v.push(r(Uri::Screenshot(n.clone()), format!("{n}-screenshot"), format!("{n}: screenshot"), "image/png"));
        v.push(r(Uri::State(n.clone()), format!("{n}-state"), format!("{n}: device and app state"), "application/json"));
        if instance::find(&s.id).is_some_and(|i| flow::recording(&i.dir)) {
            v.push(r(Uri::Recording(n.clone()), format!("{n}-recording"), format!("{n}: the flow being recorded"), "application/toml"));
        }
    }
    for f in flow::kept() {
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mime = if name.ends_with(".json") { "application/json" } else { "application/toml" };
        v.push(r(Uri::Flow(name.clone()), name.clone(), format!("flow {name}"), mime));
    }
    json!({"resources": v})
}

/// resources/read of `uri`. `call` runs a tool as the MCP server would (its answer's content parts).
pub fn read(uri: &str, call: &dyn Fn(&str, &Value) -> Result<Vec<Value>>) -> std::result::Result<Value, RpcError> {
    let u = parse(uri).ok_or_else(|| (INVALID, format!("{uri}: not an x86sim resource (resources/templates/list has their forms)")))?;
    let inst = match u.device() {
        Some(d) => Some(instance::find(d).ok_or_else(|| (NOT_FOUND, format!("{uri}: no device {d:?} (x86sim://devices lists them)")))?),
        None => None,
    };
    let phone = inst.as_ref().map(|i| json!(i.dir.to_string_lossy()));
    // a resource that needs the device running: says so at once when it is off
    let running = || -> std::result::Result<(), RpcError> {
        match inst.as_ref().and_then(ax::device_off) {
            Some(off) => Err((FAILED, format!("{uri}: {off}"))),
            None => Ok(()),
        }
    };
    let tool = |name: &str, args: Value| -> std::result::Result<Vec<Value>, RpcError> { call(name, &args).map_err(|e| (FAILED, format!("{uri}: {e:#}"))) };
    let text = |parts: &[Value]| parts.iter().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n");
    let one = |mime: &str, body: String| json!({"contents": [{"uri": uri, "mimeType": mime, "text": body}]});
    Ok(match &u {
        Uri::Devices => one("application/json", text(&tool("phones_list", json!({}))?)),
        Uri::Snapshot(_) => {
            running()?;
            one("text/plain", text(&tool("snapshot", json!({"phone": phone}))?))
        }
        Uri::Screenshot(_) => {
            running()?;
            let parts = tool("screenshot", json!({"phone": phone, "settle": false}))?;
            let img = parts.iter().find(|p| p["type"] == "image").ok_or_else(|| (FAILED, format!("{uri}: no picture ({})", text(&parts))))?;
            json!({"contents": [{"uri": uri, "mimeType": img["mimeType"], "blob": img["data"]}]})
        }
        Uri::State(_) => {
            let i = inst.as_ref().unwrap();
            let all: Value = serde_json::from_str(&text(&tool("phones_list", json!({}))?)).unwrap_or_default();
            let device = all["phones"].as_array().into_iter().flatten().find(|p| p["id"] == i.id.as_str() || p["name"] == i.name.as_str()).cloned().unwrap_or(Value::Null);
            let apps = match running() {
                Ok(()) => serde_json::from_str(&text(&tool("app_state", json!({"phone": phone}))?)).unwrap_or(Value::Null),
                Err(_) => Value::Null,
            };
            one("application/json", serde_json::to_string_pretty(&json!({"device": device, "apps": apps})).unwrap_or_default())
        }
        Uri::AppLog(_, b) => {
            // app_logs answers JSON: its "log" is the text (the crash report, why it aborted, the log lines)
            let t = text(&tool("app_logs", json!({"phone": phone, "bundle_id": b}))?);
            let log = serde_json::from_str::<Value>(&t).ok().and_then(|v| v["log"].as_str().map(str::to_string)).unwrap_or(t);
            one("text/plain", log)
        }
        Uri::Recording(_) => {
            let i = inst.as_ref().unwrap();
            let f = flow::record_flow(&i.dir, "recording").map_err(|e| (NOT_FOUND, format!("{uri}: {e:#}")))?;
            one("application/toml", f.text(true).map_err(|e| (FAILED, format!("{e:#}")))?)
        }
        Uri::Flow(name) => {
            let p: PathBuf = flow::flows_dir().join(name);
            let body = std::fs::read_to_string(&p).map_err(|_| (NOT_FOUND, format!("{uri}: no flow {name:?} in {}", flow::flows_dir().display())))?;
            one(if name.ends_with(".json") { "application/json" } else { "application/toml" }, body)
        }
    })
}

/// A built-in prompt: its name, title, what it is for, its arguments (name, what, required) and its text, where
/// {name} is an argument's value ({phone}: the given one, else a sentence saying how to get one)
pub struct Prompt {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub args: &'static [(&'static str, &'static str, bool)],
    pub text: &'static str,
}

const PHONE_ARG: (&str, &str, bool) = ("phone", "the device to use (default: the one you have; phones_list, or phone_take one from the pool)", false);

pub const PROMPTS: &[Prompt] = &[
    Prompt {
        name: "qa_audit",
        title: "QA audit of an app",
        description: "Audit an app's screens for accessibility, dark mode and Dynamic Type problems with x86Sim's own tools, and report each finding with evidence.",
        args: &[("app", "the app's bundle id", true), PHONE_ARG, ("screens", "which screens or flows to cover (default: the first screen and those one tap away)", false)],
        text: "Do a QA audit of the app {app} on {phone}. Cover: {screens}.

1. app_launch {app}, then snapshot. Keep each screen's snapshot; work from refs, not coordinates.
2. On each screen: ax_audit (all=true) for labels, 44 pt targets, contrast, duplicate labels and controls VoiceOver cannot reach. Take a screenshot (marks=actionable) of any screen with findings.
3. Dark mode: sim_env appearance=dark, then snapshot, ax_audit and screenshot each screen again; look for text that disappears or loses contrast. Set appearance=light again at the end.
4. Dynamic Type: sim_env content_size=accessibility-extra-extra-extra-large, then ax_audit dynamic_type=true and a screenshot of each screen; look for truncated or overlapping text and controls pushed off screen. Set content_size=large again at the end.
5. If the app crashes or hangs (app_state, app_logs {app}), stop and report it with the log.

Report a table: screen, finding, severity (blocker / major / minor), the element's ref and label, and the screenshot it shows in. Say what you could not check.",
    },
    Prompt {
        name: "crash_triage",
        title: "Crash triage",
        description: "Find out why an app crashed: its crash report and log, a reproduction as a flow, shrunk to the steps the crash needs.",
        args: &[("app", "the crashing app's bundle id", true), PHONE_ARG, ("steps", "what was done before the crash, if known", false)],
        text: "Triage the crash of {app} on {phone}. What was done before it: {steps}.

1. app_logs {app}: the crash report of its last run that crashed (the symbolicated guest backtrace), why it aborted, and its recent log. app_state {app} gives its last exit. Note the exception, the crashing thread's top frames that are the app's own, and the last log lines before it.
2. Reproduce it: write a flow (TOML) with [setup] app = \"{app}\" and the steps that led there (tap, type, scroll-to, ...; one action each, as the tools take them) and run it with flow_run. A crash shows as kind \"crash\" at the step after which it came. Adjust the steps until it crashes; if it does not crash in five tries, say so and report what the log says.
3. flow_shrink the crashing flow (it keeps a crash at any step as the same failure) to the fewest steps that still crash, and flow_run the shrunk flow once more to confirm.
4. Report: the crash (exception, top frames, the log lines that matter), the shrunk flow's steps, how often it crashed, and what in the app's code the frames point to. Don't guess beyond what the report and log show.",
    },
    Prompt {
        name: "explore_and_record",
        title: "Explore an app and record it as a flow",
        description: "Exploratory pass over an app that keeps what it does as a flow file, with checks, that can be run again.",
        args: &[("app", "the app's bundle id", true), PHONE_ARG, ("goal", "what to explore or try (default: the app's main screens and actions)", false), ("name", "the flow's name (default: explore)", false)],
        text: "Explore the app {app} on {phone} and record what you do as a flow. Goal: {goal}.

1. flow_record action=start app={app}, then app_terminate and app_launch {app} so the recording starts from a fresh launch.
2. Work through the goal with snapshot (to see the screen as text) and actions on refs or labels: tap, type, fill, scroll_to, swipe, set_value, press. After each step that should change something, check it with expect (a label, value or state that proves it worked); these checks are recorded too. Don't delete data, make purchases, or leave the app unless the goal asks for it.
3. Note anything wrong as you go: errors, crashes (app_state, app_logs {app}), dead ends, wrong text.
4. flow_record action=stop out={name} (a bare name is kept in var/flows, and readable as the resource x86sim://flow/{name}.toml), then flow_run file={name} to check that it replays and passes. Fix or remove steps that do not replay.
5. Report what you covered, what you found, and the flow's file.",
    },
];

/// prompts/list
pub fn prompts() -> Value {
    json!({"prompts": PROMPTS.iter().map(|p| json!({
        "name": p.name, "title": p.title, "description": p.description,
        "arguments": p.args.iter().map(|(n, d, r)| json!({"name": n, "description": d, "required": r})).collect::<Vec<_>>(),
    })).collect::<Vec<_>>()})
}

/// prompts/get: the prompt `name` with `args` filled in (a required one missing, an unknown prompt: INVALID)
pub fn prompt(name: &str, args: &Value) -> std::result::Result<Value, RpcError> {
    let p = PROMPTS.iter().find(|p| p.name == name).ok_or_else(|| (INVALID, format!("no prompt {name:?} (prompts/list: {})", PROMPTS.iter().map(|p| p.name).collect::<Vec<_>>().join(", "))))?;
    let mut text = p.text.to_string();
    for (n, _, required) in p.args {
        let v = args[*n].as_str().map(str::trim).filter(|v| !v.is_empty());
        if *required && v.is_none() {
            return Err((INVALID, format!("{name}: argument {n:?} is required")));
        }
        let fill = match (v, *n) {
            (Some(v), _) => v.to_string(),
            (None, "phone") => "the device you have (phones_list; phone_take one from the pool if none is yours)".into(),
            (None, "screens") => "the first screen and those one tap away".into(),
            (None, "steps") => "not known".into(),
            (None, "goal") => "the app's main screens and actions".into(),
            (None, "name") => "explore".into(),
            (None, _) => String::new(),
        };
        text = text.replace(&format!("{{{n}}}"), &fill);
    }
    Ok(json!({"description": p.description, "messages": [{"role": "user", "content": {"type": "text", "text": text}}]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_parse_and_print() {
        for u in [
            Uri::Devices,
            Uri::Snapshot("qa".into()),
            Uri::Screenshot("iPhone 17 Pro".into()),
            Uri::State("device-a64-qa".into()),
            Uri::AppLog("qa".into(), "com.example.app".into()),
            Uri::Recording("qa".into()),
            Uri::Flow("login.toml".into()),
        ] {
            assert_eq!(parse(&u.uri()), Some(u.clone()), "{}", u.uri());
        }
        assert_eq!(Uri::Screenshot("iPhone 17 Pro".into()).uri(), "x86sim://device/iPhone%2017%20Pro/screenshot");
        for bad in ["x86sim://device/qa", "x86sim://device//snapshot", "x86sim://flow/..", "x86sim://flow/.hidden", "x86sim://flow/a%2Fb", "x86sim://flow/a/b", "file:///etc/passwd", "x86sim://device/qa/app/com.x/crash", ""] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn templates_name_every_form() {
        let t = templates();
        let all: Vec<&str> = t["resourceTemplates"].as_array().unwrap().iter().map(|t| t["uriTemplate"].as_str().unwrap()).collect();
        assert_eq!(all.len(), 6);
        for t in all {
            // each template, filled in, is a URI read() takes
            let u = t.replace("{phone}", "qa").replace("{bundle_id}", "com.x").replace("{name}", "f.toml");
            assert!(parse(&u).is_some(), "{u}");
        }
    }

    /// A tool call that answers as the tools would, recording what was asked
    fn fake(log: &std::sync::Mutex<Vec<String>>) -> impl Fn(&str, &Value) -> Result<Vec<Value>> + '_ {
        move |name: &str, a: &Value| {
            log.lock().unwrap().push(format!("{name} {}", a["settle"]));
            Ok(match name {
                "phones_list" => vec![json!({"type": "text", "text": "{\"phones\": [{\"id\": \"device-a64-x\", \"name\": \"x\"}]}"})],
                "screenshot" => vec![json!({"type": "image", "data": "iVBORw0K", "mimeType": "image/png"}), json!({"type": "text", "text": "x screen"})],
                "app_logs" => anyhow::bail!("no log of {}", a["bundle_id"]),
                _ => vec![json!({"type": "text", "text": format!("{name} answer")})],
            })
        }
    }

    #[test]
    fn reads_go_through_the_tools() {
        let log = std::sync::Mutex::new(vec![]);
        let call = fake(&log);
        let r = read("x86sim://devices", &call).unwrap();
        assert_eq!(r["contents"][0]["mimeType"], "application/json");
        assert!(r["contents"][0]["text"].as_str().unwrap().contains("device-a64-x"));
        // no such device: not found, and no tool asked
        let n = log.lock().unwrap().len();
        assert_eq!(read("x86sim://device/no-such-phone-here/snapshot", &call).unwrap_err().0, NOT_FOUND);
        assert_eq!(read("x86sim://flow/no-such-flow-here.toml", &call).unwrap_err().0, NOT_FOUND);
        assert_eq!(read("x86sim://nope", &call).unwrap_err().0, INVALID);
        assert_eq!(log.lock().unwrap().len(), n);
    }

    #[test]
    fn prompts_fill_their_arguments() {
        let l = prompts();
        let names: Vec<&str> = l["prompts"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["qa_audit", "crash_triage", "explore_and_record"]);
        for p in PROMPTS {
            let r = prompt(p.name, &json!({"app": "com.example.app"})).unwrap();
            let t = r["messages"][0]["content"]["text"].as_str().unwrap();
            assert!(t.contains("com.example.app") && !t.contains('{'), "{}: {t}", p.name);
            assert!(!t.contains("{app}") && !t.contains("{phone}"), "{}", p.name);
            assert_eq!(r["messages"][0]["role"], "user");
            assert_eq!(prompt(p.name, &json!({})).unwrap_err().0, INVALID);
        }
        let r = prompt("explore_and_record", &json!({"app": "a", "phone": "qa", "name": "login"})).unwrap();
        let t = r["messages"][0]["content"]["text"].as_str().unwrap();
        assert!(t.contains("on qa") && t.contains("out=login ") && t.contains("x86sim://flow/login.toml"), "{t}");
        assert_eq!(prompt("nope", &json!({})).unwrap_err().0, INVALID);
    }
}
