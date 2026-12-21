//! x86sim flow (`x86sim flow run|shrink|record`), MCP flow_run, flow_shrink, flow_record: x86sim_core::flow on one
//! phone, its steps run by this binary's tool dispatch (mcp.rs `call`, as batch's steps are), in this process.
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use x86sim_core::{ax, devctl, devlife, flow, instance, pool, saved, sim};

/// A flow's phone: one device's MCP tools, and the boot steps its setup takes
pub struct Phone(pub instance::Instance);

impl Phone {
    /// The device as the tools name it: its folder's path (never another device of the same name)
    fn key(&self) -> String {
        self.0.dir.to_string_lossy().into_owned()
    }

    /// After a boot: back at its home screen (the pool's wait: SpringBoard answering, its icons named)
    fn home(&mut self, did: String) -> Result<String> {
        let t0 = std::time::Instant::now();
        pool::wait_home(&self.0.id, 600, &mut |l: &str| tracing::info!(component = "flow", "{l}"))?;
        self.0 = instance::load(&self.0.dir);
        Ok(format!("{did}; at its home screen after {:.1} s", t0.elapsed().as_secs_f64()))
    }

    fn stop(&self) -> Result<()> {
        if devlife::running(&self.0.dir) {
            sim::stop(&self.0.dir)?;
        }
        Ok(())
    }
}

impl flow::Phone for Phone {
    fn name(&self) -> String {
        self.0.name.clone()
    }

    fn check(&self, tool: &str, args: &Value) -> Result<()> {
        anyhow::ensure!(super::all_tools().as_array().is_some_and(|v| v.iter().any(|t| t["name"] == tool)), "{tool}: no such tool");
        match super::unknown_args(tool, args) {
            Some(e) => bail!(e),
            None => Ok(()),
        }
    }

    fn call(&mut self, tool: &str, args: &Value) -> Result<String> {
        let mut a = args.clone();
        a["phone"] = json!(self.key());
        let parts = super::parts_of(super::call(tool, &a)?);
        Ok(parts.iter().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"))
    }

    fn screen(&mut self) -> String {
        match ax::snapshot(&self.0, ax::SnapOpts::default()) {
            Ok(s) => s.text(),
            Err(e) => format!("(no snapshot: {e:#})"),
        }
    }

    fn crash_mark(&mut self, app: &str) -> Option<String> {
        devctl::crash_mark(&self.0.dir, app).map(|p| p.display().to_string())
    }

    fn restore(&mut self, name: &str) -> Result<String> {
        self.stop()?;
        let (dir, did) = saved::restore(name, &self.0.name, true)?;
        sim::start_wait(&dir, 300)?;
        self.0 = instance::load(&dir);
        self.home(did)
    }

    fn restart(&mut self) -> Result<String> {
        sim::restart(&self.0.dir)?;
        self.home("restarted".into())
    }

    fn erase(&mut self) -> Result<String> {
        self.stop()?;
        let did = flow::Phone::call(self, "sim_erase", &json!({}))?;
        sim::start_wait(&self.0.dir, 300)?;
        self.home(flow::step_line(&did))
    }
}

pub fn tools(phone: &Value) -> Vec<Value> {
    let file = json!({"type": "string", "description": "the flow file (TOML or JSON) on this machine"});
    let inline = json!({"type": "object", "description": "the flow itself, as its JSON file has it: {name, setup: {app, reset, from_saved, env}, steps: [{\"tap\": \"General\"}, ...]}"});
    vec![
        json!({"name": "flow_run", "description": "Run a flow: a test as a file of steps (TOML or JSON; docs/AGENT-TOOLS.md \"Flows\"). Its setup first (from_saved: the phone made again from a saved state; reset: none / app / restart / erase; env: sim_env's settings; app: terminated, then launched), then each step, one action each with the same arguments as its tool here (tap = \"General\", expect = {target = \"About\", timeout = 5}), until one fails. Every step is checked before the first one runs. Answers each step's result and time; for the failed one its error, the kind of failure (expect, timeout, not-found, crash: the setup app's new crash record, error) and the screen as text then. junit: also write a JUnit XML report to that file.",
               "inputSchema": {"type": "object", "properties": {"phone": phone, "file": file, "flow": inline, "junit": {"type": "string"}}}}),
        json!({"name": "flow_shrink", "description": "Shrink a failing flow to the fewest steps that still fail (delta debugging, ddmin: 1-minimal, removing any one more step makes it pass). Each try runs the flow's setup first, so give it one that resets what the steps change. Still fails: the same kind of failure at the same step (a crash of the app at any step); check: a shell command run after each try instead (the try's report as JSON in $X86SIM_FLOW_REPORT; exit 0: still fails). Results are cached by subset; max_tries (default 200) caps the tries. Writes the shrunk flow to out (default: FILE.min.toml beside the file) and answers which steps it kept, the tries and the time.",
               "inputSchema": {"type": "object", "properties": {"phone": phone, "file": file, "flow": inline, "out": {"type": "string"}, "check": {"type": "string"}, "max_tries": {"type": "integer", "minimum": 1}}}}),
        json!({"name": "flow_record", "description": "Record a flow: start: from now on every action, wait_for, expect, wait and screenshot done on the phone (these tools, batch steps and the CLI's agent commands, by anyone) that succeeds becomes a step; app names the setup's app. stop: the recording written to out (TOML or JSON by its extension) and ended. status: the steps so far.",
               "inputSchema": {"type": "object", "properties": {"phone": phone, "action": {"type": "string", "enum": ["start", "stop", "status"]}, "out": {"type": "string"}, "app": {"type": "string"}}, "required": ["action"]}}),
    ]
}

/// The flow a call names: `file`, or the flow inline (`flow`)
fn flow_of(a: &Value) -> Result<(flow::Flow, Option<PathBuf>)> {
    match (a["file"].as_str().filter(|f| !f.is_empty()), a.get("flow").filter(|f| !f.is_null())) {
        (Some(f), None) => Ok((flow::Flow::load(&flow::named(f))?, Some(flow::named(f)))),
        (None, Some(v)) => Ok((flow::Flow::parse(&v.to_string(), false)?, None)),
        _ => bail!("file (a flow file) or flow (the flow itself), one of them"),
    }
}

/// Some(answer) for this module's tools, None for others
pub fn call(name: &str, a: &Value, phone: &dyn Fn() -> Result<instance::Instance>) -> Option<Result<Value>> {
    if !matches!(name, "flow_run" | "flow_shrink" | "flow_record") {
        return None;
    }
    Some((|| -> Result<Value> {
        let inst = phone()?;
        match name {
            "flow_run" => {
                let (f, _) = flow_of(a)?;
                let r = flow::run(&f, None, &mut Phone(inst));
                if let Some(j) = a["junit"].as_str().filter(|j| !j.is_empty()) {
                    std::fs::write(j, r.junit())?;
                }
                x86sim_core::json::value(&r)
            }
            "flow_shrink" => {
                let (f, file) = flow_of(a)?;
                let (s, _) = shrink(&f, file.as_deref(), a["out"].as_str(), a["check"].as_str(), a["max_tries"].as_u64().unwrap_or(200) as usize, &mut Phone(inst), &mut |l: &str| tracing::info!(component = "flow", "{l}"))?;
                x86sim_core::json::value(&s)
            }
            _ => record(&inst, a["action"].as_str().unwrap_or(""), a["out"].as_str(), a["app"].as_str()),
        }
    })())
}

/// Shrinks `f` (from `file`, if it came from one) and writes the result to `out`, else beside the file
fn shrink(f: &flow::Flow, file: Option<&Path>, out: Option<&str>, check: Option<&str>, max_tries: usize, phone: &mut Phone, say: &mut dyn FnMut(&str)) -> Result<(flow::Shrunk, flow::Flow)> {
    let out = match (out.filter(|o| !o.is_empty()), file) {
        (Some(o), _) => PathBuf::from(o),
        (None, Some(p)) => flow::shrunk_path(p),
        (None, None) => bail!("out: where to write the shrunk flow (a flow given inline has no file to put it beside)"),
    };
    let dir = x86sim_core::aot::scratch();
    let _ = std::fs::create_dir_all(&dir);
    let check_fn = check.map(|c| move |r: &flow::Report| flow::check_command(c, r, &dir));
    let (mut s, min) = flow::shrink(f, phone, max_tries, check_fn.as_ref().map(|c| c as &dyn Fn(&flow::Report) -> Result<bool>), say)?;
    s.check = check.map(str::to_string);
    min.write(&out)?;
    s.out = Some(out.display().to_string());
    Ok((s, min))
}

fn record(inst: &instance::Instance, action: &str, out: Option<&str>, app: Option<&str>) -> Result<Value> {
    match action {
        "start" => {
            flow::record_start(&inst.dir, app)?;
            Ok(json!({"phone": inst.name, "recording": true}))
        }
        "stop" => {
            let out = out.filter(|o| !o.is_empty()).ok_or_else(|| anyhow!("stop: out, the flow file to write (.toml or .json)"))?;
            let path = flow::named(out);
            let f = flow::record_stop(&inst.dir, &path)?;
            Ok(json!({"phone": inst.name, "recording": false, "out": path, "steps": f.steps.len(), "flow": f.text(true)?}))
        }
        "status" => {
            let on = flow::recording(&inst.dir);
            let steps = if on { flow::record_flow(&inst.dir, "recording")?.steps } else { vec![] };
            Ok(json!({"phone": inst.name, "recording": on, "steps": steps}))
        }
        o => bail!("action: start, stop or status, not {o:?}"),
    }
}

/// `x86sim flow run FILE [--junit F] [--json] | shrink FILE [-o OUT] [--check CMD] [--max-tries N] [--json] |
/// record start [--app BUNDLEID] | stop OUT | status`
pub fn main(mut a: Vec<String>) -> Result<i32> {
    use crate::x86sim_parts::args::{flag, opt};
    let json = flag(&mut a, "--json");
    let junit = opt(&mut a, "--junit");
    let out = opt(&mut a, "-o").or_else(|| opt(&mut a, "--out"));
    let check = opt(&mut a, "--check");
    let max_tries = opt(&mut a, "--max-tries").map(|n| n.parse::<usize>().map_err(|_| anyhow!("--max-tries: a number, not {n:?}"))).transpose()?.unwrap_or(200);
    let app = opt(&mut a, "--app");
    if let Some(x) = a.iter().find(|x| x.starts_with('-')) {
        bail!(x86sim_core::exit::fail(2, format!("flow: unknown option {x} (x86sim flow --help)")));
    }
    let inst = instance::load(&devlife::configured_device());
    let usage = "x86sim flow run FILE [--junit F] [--json] | shrink FILE [-o OUT] [--check CMD] [--max-tries N] [--json] | record start [--app BUNDLEID] | record stop OUT | record status";
    match (a.first().map(String::as_str), a.get(1)) {
        (Some("run"), Some(file)) => {
            let f = flow::Flow::load(&flow::named(file))?;
            let r = flow::run(&f, None, &mut Phone(inst));
            if let Some(j) = junit {
                std::fs::write(&j, r.junit())?;
            }
            if json {
                x86sim_core::json::print(&r)?;
            } else {
                print!("{}", r.text());
            }
            Ok(i32::from(!r.ok))
        }
        (Some("shrink"), Some(file)) => {
            let file = flow::named(file);
            let f = flow::Flow::load(&file)?;
            let (s, min) = shrink(&f, Some(&file), out.as_deref(), check.as_deref(), max_tries, &mut Phone(inst), &mut |l: &str| eprintln!("{l}"))?;
            if json {
                x86sim_core::json::print(&s)?;
            } else {
                print!("{}\n{}", s.text(), min.text(true)?);
            }
            Ok(0)
        }
        (Some("record"), _) => {
            let what = a.get(1).map_or("status", String::as_str);
            let v = record(&inst, what, a.get(2).map(String::as_str), app.as_deref())?;
            match what {
                "stop" if !json => print!("{} step(s) written to {}\n\n{}", v["steps"], v["out"].as_str().unwrap_or(""), v["flow"].as_str().unwrap_or("")),
                "start" if !json => println!("recording on {}: x86sim flow record stop OUT.toml writes the flow", inst.name),
                _ => println!("{}", serde_json::to_string_pretty(&v)?),
            }
            Ok(0)
        }
        _ => bail!(x86sim_core::exit::fail(2, format!("usage: {usage}"))),
    }
}
