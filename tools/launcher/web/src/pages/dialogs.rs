//! The dialogs that change the device list (owner only; share/hub/mod.rs): add, rename, remove, clone, erase. One host
//! shows whichever `Hub::dialog` asks for, so a row's menu or the device page can open them. Each request is a Dioxus
//! action (use_action): busy while it runs, its error in the dialog (an alert), the dialog closed when it is done.
//! Text fields are forms (Enter submits); what can't be undone is an alert dialog.
use crate::api::{self, Phone};
use crate::ui::*;
use crate::{go, hub, Route};
use dioxus::prelude::*;
use serde_json::{json, Value};

#[derive(Clone, PartialEq)]
pub struct DialogReq {
    pub kind: &'static str,
    pub phone: Option<Phone>,
}

pub fn open(kind: &'static str, phone: Option<Phone>) {
    let mut d = hub().dialog;
    d.set(Some(DialogReq { kind, phone }));
}

#[component]
pub fn DeviceDialogHost() -> Element {
    let h = hub();
    let req = h.dialog.read().clone();
    let Some(r) = req else { return rsx! {} };
    let mut d = h.dialog;
    let close = EventHandler::new(move |_: ()| d.set(None));
    match (r.kind, r.phone) {
        ("add", _) => rsx! { AddDevice { onclose: close } },
        ("rename", Some(p)) => rsx! { Rename { phone: p, onclose: close } },
        ("remove", Some(p)) => rsx! { Remove { phone: p, onclose: close } },
        ("clone", Some(p)) => rsx! { CloneDevice { phone: p, onclose: close } },
        ("erase", Some(p)) => rsx! { Erase { phone: p, onclose: close } },
        _ => rsx! {},
    }
}

/// A dialog's request: POST `path` with `body`; `done` gets the answer (the dialog closes there)
fn use_request(mut done: impl FnMut(Value) + 'static) -> (Action<(String, Value), Value>, bool, String) {
    let req = use_action(|path: String, body: Value| async move { api::post(&path, body).await });
    let mut handled = use_signal(|| false);
    use_effect(move || match req.value() {
        Some(Ok(v)) => {
            if !*handled.peek() {
                handled.set(true);
                done(v.read().clone());
            }
        }
        _ => {
            if *handled.peek() {
                handled.set(false);
            }
        }
    });
    let err = match req.value() {
        Some(Err(e)) => e.to_string(),
        _ => String::new(),
    };
    (req, req.pending(), err)
}

#[component]
fn AddDevice(onclose: EventHandler<()>) -> Element {
    let h = hub();
    let models = crate::poll::use_poll::<Vec<Value>>(|| Some("/api/hub/models".into()), 3000);
    let mut model = use_signal(String::new);
    let rt = use_signal(String::new);
    let mut name = use_signal(String::new);
    let (mut req, busy, err) = use_request(move |r| {
        toast(format!("{} added", r["name"].as_str().unwrap_or("Device")));
        h.reload();
        onclose.call(());
        go(Route::phone(r["id"].as_str().unwrap_or("")));
    });
    let list = models.get().unwrap_or_default();
    let m = list.iter().find(|x| x["name"] == model()).or(list.first()).cloned();
    // the newest installed version that takes the model (one made for it first: the iPhone Duo's own build)
    let fits: Vec<Value> = m.as_ref().map(|m| m["runtimes"].as_array().cloned().unwrap_or_default().into_iter().filter(|r| r["present"] == true && r["fits"] == true).collect()).unwrap_or_default();
    let pick = if fits.iter().any(|r| r["root"] == rt()) { rt() } else { fits.iter().find(|r| r["preferred"] == true).or(fits.last()).and_then(|r| r["root"].as_str()).unwrap_or("").to_string() };
    let can = m.is_some() && !pick.is_empty() && !busy;
    let pname = m.as_ref().and_then(|m| m["platform_name"].as_str()).unwrap_or("iOS").to_string();
    let (m_c, pick_c) = (m.clone(), pick.clone());
    let create = move |_| {
        let Some(m) = m_c.clone() else { return };
        if pick_c.is_empty() {
            return;
        }
        req.call("/api/hub/devices".into(), json!({"model": m["name"], "runtime": pick_c, "name": name()}));
    };
    let mm = m.clone();
    rsx! {
        Modal { title: "Add a device", onclose, busy, onsubmit: create, wide: true,
            footer: rsx! {
                if busy { Busy { text: "Setting it up…" } }
                button { class: "btn ghost", r#type: "button", disabled: busy, onclick: move |_| onclose.call(()), "Cancel" }
                Tip { text: if can { "First start takes a few minutes" } else { "Pick an installed version first" },
                    button { class: "btn", r#type: "submit", "aria-disabled": "{!can}", Icon { name: "plus" } "Add device" }
                }
            },
            if models.get().is_none() { Busy { text: "Reading…" } } else {
                div { class: "grid gap-4",
                    ModelPicker { list: list.clone(), value: mm.as_ref().and_then(|m| m["name"].as_str()).unwrap_or("").to_string(), onchange: move |v| model.set(v) }
                    FormField { label: "{pname} version", for_id: "add-version",
                        {version_field(mm.clone(), pick.clone(), rt, models)}
                    }
                    if mm.as_ref().is_some_and(|m| m["retail"] == true && m["download"].is_null()) {
                        p { class: "text-xs text-zinc-600 dark:text-zinc-400", "Experimental: Apple's own firmware, run by iDroid's ikernel. A new device's first start takes a few minutes." }
                    }
                    FormField { label: "Name", for_id: "add-name",
                        input { id: "add-name", class: "input", placeholder: "Optional", maxlength: "60", autocomplete: "off", spellcheck: "false", value: "{name}", oninput: move |e| name.set(e.value()),
                            "aria-invalid": "{!err.is_empty()}", "aria-describedby": (!err.is_empty()).then_some("add-err") }
                    }
                    if !err.is_empty() { ErrorLine { id: "add-err", text: err.clone() } }
                }
            }
        }
    }
}

/// A model's family, as the picker groups and filters them
fn family(x: &Value) -> &'static str {
    if x["retail"] == true {
        return "retail";
    }
    match x["platform"].as_str() {
        Some("tvos") => "tv",
        Some("watchos") => "watch",
        Some("xros") => "vision",
        _ if x["name"].as_str().unwrap_or("").starts_with("iPad") => "ipad",
        _ => "iphone",
    }
}

const FAMILIES: [(&str, &str, &str); 6] =
    [("iphone", "iPhone", "iPhone"), ("ipad", "iPad", "iPad"), ("tv", "TV", "Apple TV"), ("watch", "Watch", "Apple Watch"), ("vision", "Vision", "Apple Vision Pro"), ("retail", "Retail", "Apple's firmware (retail, experimental)")];

/// The model to add: a search, the family, and the models (one radio group, by family); a model no installed version
/// takes says Not downloaded (the version field offers the download)
#[component]
fn ModelPicker(list: Vec<Value>, value: String, onchange: EventHandler<String>) -> Element {
    let mut q = use_signal(String::new);
    let mut fam = use_signal(|| "all".to_string());
    let lid = use_id("models");
    let needle = q().trim().to_lowercase();
    let shown = |f: &str| -> Vec<Value> {
        list.iter().filter(|x| family(x) == f && (fam() == "all" || fam() == f) && (needle.is_empty() || x["name"].as_str().unwrap_or("").to_lowercase().contains(&needle) || x["id"].as_str().unwrap_or("").to_lowercase().contains(&needle))).cloned().collect()
    };
    let groups: Vec<(&str, Vec<Value>)> = FAMILIES.iter().map(|(k, _, title)| (*title, shown(k))).filter(|(_, v)| !v.is_empty()).collect();
    let mut seg = vec![("all".to_string(), "All".to_string(), String::new())];
    seg.extend(FAMILIES.iter().map(|(k, short, _)| (k.to_string(), short.to_string(), String::new())));
    rsx! {
        div { class: "grid gap-2",
            span { class: "text-sm font-medium", id: "{lid}-label", "Model" }
            div { class: "flex flex-wrap items-center gap-2",
                input { r#type: "search", class: "input min-w-0 flex-[1_1_12rem]", placeholder: "Search models", "aria-label": "Search models", "aria-controls": "{lid}",
                    autocomplete: "off", spellcheck: "false", autofocus: true, value: "{q}", oninput: move |e| q.set(e.value()) }
                Seg { items: seg, value: fam(), label: "Family", onchange: {
                    let (list, value) = (list.clone(), value.clone());
                    move |f: String| {
                        // the picked model is not in the family now shown: the family's first is
                        if f != "all" && !list.iter().any(|x| x["name"] == value.as_str() && family(x) == f) {
                            if let Some(n) = list.iter().find(|x| family(x) == f).and_then(|x| x["name"].as_str()) {
                                onchange.call(n.to_string());
                            }
                        }
                        fam.set(f)
                    }
                } }
            }
            div { id: "{lid}", role: "radiogroup", "aria-labelledby": "{lid}-label", class: "max-h-72 overflow-y-auto rounded-lg border", "data-scroll": "1",
                if groups.is_empty() { Empty { text: "No model matches" } }
                for (title, models) in groups {
                    div { key: "{title}", role: "group", "aria-label": "{title}",
                        div { class: "sticky top-0 border-b bg-zinc-50 px-3 py-1.5 text-xs font-medium text-zinc-600 dark:bg-zinc-900 dark:text-zinc-400", "aria-hidden": "true", "{title}" }
                        for x in models {
                            {
                                let name = x["name"].as_str().unwrap_or("").to_string();
                                let ready = x["runtimes"].as_array().is_some_and(|r| r.iter().any(|r| r["present"] == true && r["fits"] == true));
                                let sel = name == value;
                                let n2 = name.clone();
                                rsx! {
                                    label { key: "{name}", class: "flex cursor-pointer items-center gap-3 px-3 py-2 text-sm hover:bg-zinc-50 has-[:checked]:bg-zinc-100 dark:hover:bg-zinc-800/60 dark:has-[:checked]:bg-zinc-800",
                                        input { r#type: "radio", class: "size-6 shrink-0 cursor-pointer accent-zinc-900 dark:accent-zinc-50", name: "add-model", value: "{name}", checked: sel, onchange: move |_| onchange.call(n2.clone()) }
                                        span { class: "min-w-0 flex-1 truncate", "{name}" }
                                        if !ready { span { class: "shrink-0 text-xs text-zinc-600 dark:text-zinc-400", "Not downloaded" } }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn version_field(m: Option<Value>, pick: String, mut rt: Signal<String>, models: crate::poll::Poll<Vec<Value>>) -> Element {
    let Some(m) = m else { return rsx! {} };
    let rts = m["runtimes"].as_array().cloned().unwrap_or_default();
    if rts.iter().any(|r| r["present"] == true && r["fits"] == true) {
        let items: Vec<PickItem> = rts.iter().map(|r| {
            let l = r["label"].as_str().unwrap_or("");
            PickItem { value: r["root"].as_str().unwrap_or("").into(), label: if r["present"] == true { l.into() } else { format!("{l} · not downloaded") }, disabled: !(r["present"] == true && r["fits"] == true), ..Default::default() }
        }).collect();
        return rsx! { Pick { id: "add-version", items, value: pick, onchange: move |v| rt.set(v), class: "w-full" } };
    }
    let d = &m["download"];
    if d.is_null() {
        return rsx! {
            div { id: "add-version", class: "flex items-center justify-between gap-3 rounded-lg border bg-zinc-50/80 px-3 py-2 dark:bg-zinc-950/50",
                span { class: "text-sm text-zinc-600 dark:text-zinc-400", "Not downloaded" }
                button { class: "btn outline sm", r#type: "button", onclick: move |_| { let mut h = hub().dialog; h.set(None); go(Route::Versions {}); }, Icon { name: "download" } "Versions" }
            }
        };
    }
    let (build, label) = (d["build"].as_str().unwrap_or("").to_string(), d["label"].as_str().unwrap_or("").to_string());
    if let Some(f) = d["fetch"].as_object() {
        let phase = f.get("phase").and_then(|v| v.as_str()).unwrap_or("");
        let pct = f.get("pct").and_then(|v| v.as_f64());
        let line = match (phase, pct) { ("downloading", Some(p)) => format!("Downloading · {}%", p.round()), ("decrypting", _) => "Decrypting…".into(), ("unpacking", _) => "Unpacking…".into(), _ => "Downloading…".into() };
        return rsx! { div { id: "add-version", class: "flex w-full flex-col gap-1.5 rounded-lg border bg-zinc-50/80 px-3 py-2.5 text-xs text-zinc-600 dark:bg-zinc-950/50 dark:text-zinc-400", span { class: "tabular-nums", "{label} · {line}" } Bar { value: pct.map(|p| p / 100.0), label: "Downloading {label}" } } };
    }
    // a retail firmware's: experimental, and the download's and the disk's size, said before it starts; why the last
    // one failed
    let note = d["note"].as_str().unwrap_or("").to_string();
    let failed = d["error"].as_str().unwrap_or("").to_string();
    rsx! {
        div { class: "grid gap-2",
            div { id: "add-version", class: "flex items-center justify-between gap-3 rounded-lg border bg-zinc-50/80 px-3 py-2 dark:bg-zinc-950/50",
                span { class: "text-sm text-zinc-600 dark:text-zinc-400", "Not downloaded" }
                button { class: "btn outline sm", r#type: "button", "aria-describedby": (!note.is_empty()).then_some("add-note"), onclick: move |_| { let (b, l) = (build.clone(), label.clone()); spawn(async move { if let Err(e) = api::post("/api/hub/runtimes/fetch", json!({"build": b, "label": l})).await { toast_err(e) } models.reload(); }); },
                    Icon { name: "download" } "Download {label}"
                }
            }
            if !note.is_empty() { p { id: "add-note", class: "text-xs text-zinc-600 dark:text-zinc-400", "{note}" } }
            if !failed.is_empty() { ErrorLine { text: "The last download failed: {failed}" } }
        }
    }
}

#[component]
fn Rename(phone: Phone, onclose: EventHandler<()>) -> Element {
    let h = hub();
    let mut name = use_signal(|| phone.name.clone());
    let (mut req, busy, err) = use_request(move |_| {
        toast(format!("Renamed to {}", name.peek().trim()));
        h.reload();
        onclose.call(());
    });
    let id = phone.id.clone();
    let cur = phone.name.clone();
    let ok = !name().trim().is_empty() && name().trim() != cur && !busy;
    rsx! {
        Modal { title: "Rename {phone.name}", onclose, busy,
            onsubmit: move |_| if ok { req.call(api::phone_path(&id, "rename"), json!({"name": name()})); },
            footer: rsx! {
                button { class: "btn ghost", r#type: "button", disabled: busy, onclick: move |_| onclose.call(()), "Cancel" }
                button { class: "btn", r#type: "submit", disabled: !ok, "Rename" }
            },
            div { class: "grid gap-2",
                FormField { label: "Name", for_id: "ren-name",
                    input { id: "ren-name", class: "input", autofocus: true, maxlength: "60", autocomplete: "off", spellcheck: "false", required: true, value: "{name}", oninput: move |e| name.set(e.value()),
                        "aria-invalid": "{!err.is_empty()}", "aria-describedby": (!err.is_empty()).then_some("ren-err") }
                }
                if !err.is_empty() { ErrorLine { id: "ren-err", text: err.clone() } }
            }
        }
    }
}

#[component]
fn Remove(phone: Phone, onclose: EventHandler<()>) -> Element {
    let h = hub();
    let id = phone.id.clone();
    let plan = use_resource({ let id = id.clone(); move || { let id = id.clone(); async move { api::get_json(&api::phone_path(&id, "remove")).await } } });
    let (mut req, busy, err) = use_request(move |r| {
        toast(r["message"].as_str().unwrap_or("Removed").to_string());
        h.reload();
        onclose.call(());
        if matches!(crate::current(), Route::Phone { .. }) {
            go(Route::Devices {});
        }
    });
    let p = plan.read().clone();
    let (detail, tip, block) = match &p {
        Some(Ok(v)) => {
            let b = v["bytes"].as_f64().unwrap_or(0.0);
            let paths: Vec<String> = v["paths"].as_array().cloned().unwrap_or_default().iter().filter_map(|x| x.as_str().map(String::from)).collect();
            let block = if v["default"] == true { "The main device stays" } else if v["running"] == true { "Stop it first" } else { "" };
            (format!("Apps, data and settings · {}", if b < 1e6 { "under 1 MB".into() } else { crate::fmt::gb(b) }), paths.join("\n"), block)
        }
        Some(Err(e)) => (e.message.clone(), String::new(), "x"),
        None => (String::new(), String::new(), "x"),
    };
    rsx! {
        Modal { title: "Remove {phone.name}?", onclose, busy, alert: true,
            footer: rsx! {
                button { class: "btn ghost", r#type: "button", autofocus: true, disabled: busy, onclick: move |_| onclose.call(()), "Cancel" }
                Tip { text: if block == "x" { "" } else { block },
                    button { class: "btn danger", r#type: "button", disabled: !block.is_empty() || busy, onclick: move |_| { req.call(api::phone_path(&id, "remove"), json!({})); }, Icon { name: "trash" } "Remove" }
                }
            },
            div { class: "flex flex-col gap-2 text-sm text-zinc-600 dark:text-zinc-400",
                if p.is_none() { Busy { text: "Measuring…" } } else { Tip { text: tip, "{detail}" } }
                if busy { Busy { text: "Removing…" } }
                if !err.is_empty() { ErrorLine { text: err.clone() } }
            }
        }
    }
}

#[component]
fn CloneDevice(phone: Phone, onclose: EventHandler<()>) -> Element {
    let h = hub();
    let mut name = use_signal(|| format!("{} copy", phone.name));
    let (mut req, busy, err) = use_request(move |r| {
        toast(r["message"].as_str().unwrap_or("Cloned").to_string());
        h.reload();
        onclose.call(());
    });
    let id = phone.id.clone();
    let ok = !name().trim().is_empty() && !busy;
    rsx! {
        Modal { title: "Clone {phone.name}", onclose, busy,
            onsubmit: move |_| if ok { req.call(api::phone_path(&id, "clone"), json!({"name": name()})); },
            footer: rsx! {
                if busy { Busy { text: "Cloning…" } }
                button { class: "btn ghost", r#type: "button", disabled: busy, onclick: move |_| onclose.call(()), "Cancel" }
                button { class: "btn", r#type: "submit", disabled: !ok, Icon { name: "copy" } "Clone" }
            },
            div { class: "grid gap-2",
                FormField { label: "Name of the copy", for_id: "clone-name",
                    input { id: "clone-name", class: "input", autofocus: true, maxlength: "60", autocomplete: "off", spellcheck: "false", required: true, value: "{name}", oninput: move |e| name.set(e.value()),
                        "aria-invalid": "{!err.is_empty()}", "aria-describedby": (!err.is_empty()).then_some("clone-err") }
                }
                if !err.is_empty() { ErrorLine { id: "clone-err", text: err.clone() } }
            }
        }
    }
}

#[component]
fn Erase(phone: Phone, onclose: EventHandler<()>) -> Element {
    let (mut req, busy, err) = use_request(move |r| {
        toast(r["message"].as_str().unwrap_or("Erased").to_string());
        onclose.call(());
    });
    let id = phone.id.clone();
    rsx! {
        Modal { title: "Erase all content and settings of {phone.name}?", onclose, busy, alert: true,
            footer: rsx! {
                if busy { Busy { text: "Erasing…" } }
                button { class: "btn ghost", r#type: "button", autofocus: true, disabled: busy, onclick: move |_| onclose.call(()), "Cancel" }
                button { class: "btn danger", r#type: "button", disabled: busy, onclick: move |_| { req.call(api::phone_path(&id, "erase"), json!({})); }, Icon { name: "eraser" } "Erase" }
            },
            div { class: "flex flex-col gap-2 text-sm text-zinc-600 dark:text-zinc-400",
                span { "{phone.model} · {phone.os}" }
                if !err.is_empty() { ErrorLine { text: err.clone() } }
            }
        }
    }
}
