//! x86sim gpu: the GPU a device renders on (core gpu.rs; BootSettings::gpu, applied at the device's next start).
use crate::x86sim_parts::args::flag_all;
use anyhow::{bail, Result};
use x86sim_core::{gpu, instance};

pub const USAGE: &str = "  gpu [list] [--json]                  the host's GPUs (name, type, driver, id) and the device's GPU
  gpu floor                            each Vulkan device below the GPU helper's floor, with every item it lacks
  gpu set auto|cpu|NAME|ID|INDEX       the device's GPU, at its next start: auto (the GPU helper's pick), cpu (no
                                       GPU: lavapipe, everything on the CPU), or a GPU by part of its name (nvidia,
                                       amd, 5090), id or list index; vrooom: the CPU through another driver, newer
                                       and less tested; devices on the same GPU share one helper";

/// `args`: what follows `gpu`; `phone`: the device (a list works without one)
pub fn run(phone: Option<instance::Instance>, mut args: Vec<String>) -> Result<()> {
    let json = flag_all(&mut args, "--json");
    let l = gpu::list()?;
    match args.first().map(String::as_str) {
        None | Some("list" | "ls") => {
            let setting = phone.as_ref().map(|i| instance::load_settings(&i.dir).gpu);
            let now = phone.as_ref().and_then(|i| instance::summaries_unprobed(0).into_iter().find(|s| s.id == i.id)).and_then(|s| s.gpu_name);
            if json {
                return x86sim_core::json::print(&gpu::info(phone.as_ref(), false)?);
            }
            let chosen = setting.as_deref().map(|s| gpu::resolve(s, &l).map(|g| g.index));
            println!("   #  type        name");
            for g in l.iter().filter(|g| g.usable) {
                let mark = if chosen == Some(Some(g.index)) { "*" } else { " " };
                println!(" {mark} {}  {:<10}  {}{}\n      {}  ({})", g.index, g.kind, gpu::short_name(&g.name), if g.auto { "  [auto]" } else { "" }, g.setting(), g.driver);
            }
            for g in l.iter().filter(|g| !g.usable) {
                let n = g.missing.len();
                let why = if n == 0 { String::new() } else { format!(": lacks {n} item{} (x86sim gpu floor names them)", if n == 1 { "" } else { "s" }) };
                println!("   ({} {}: below the translator's floor{why})", g.kind, gpu::short_name(&g.name));
            }
            if !l.iter().any(|g| g.usable && g.is_cpu()) {
                println!("   (cpu: {})", gpu::NO_CPU_DEVICE);
            }
            if let (Some(i), Some(s)) = (&phone, &setting) {
                println!("{}: {}{}", i.name, gpu::setting_label(s, &l), now.map(|n| format!(", renders on {n} now")).unwrap_or_default());
            }
            Ok(())
        }
        Some("floor") => {
            if json {
                return x86sim_core::json::print(&gpu::info(None, false)?);
            }
            for g in &l {
                println!("   {}  {:<10}  {}  ({})", g.index, g.kind, gpu::short_name(&g.name), g.driver);
                if g.usable {
                    println!("      above the floor");
                } else if g.missing.is_empty() {
                    println!("      below the floor (this GPU helper does not name the items)");
                } else {
                    println!("      below the floor: lacks {} item{}", g.missing.len(), if g.missing.len() == 1 { "" } else { "s" });
                    for m in &g.missing {
                        println!("      - {m}");
                    }
                }
            }
            Ok(())
        }
        Some("set") => {
            if args.len() < 2 {
                bail!("gpu set auto|cpu|NAME|ID|INDEX");
            }
            let Some(inst) = phone else { bail!("say which device (--phone NAME)") };
            let before = instance::load_settings(&inst.dir).gpu;
            let v = gpu::set(&inst.dir, &args[1..].join(" "))?;
            let running = instance::summaries_unprobed(0).into_iter().find(|s| s.id == inst.id).is_some_and(|s| s.state != "off");
            let tail = if v == before {
                ""
            } else if running {
                " (restart to apply)"
            } else {
                " (at its next start)"
            };
            println!("{}: GPU {}{tail}", inst.name, gpu::setting_label(&v, &l));
            Ok(())
        }
        Some(c) => bail!("gpu {c}: list, floor or set\n{USAGE}"),
    }
}
