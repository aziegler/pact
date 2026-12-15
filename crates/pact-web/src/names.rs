//! Readable names for what devices record (`com.whatsapp` is "WhatsApp"):
//! the approvers' own, else the built-in ones, else the raw name. Devices
//! and rules keep the raw name; only the dashboard shows these.

use std::collections::BTreeMap;

use dioxus::prelude::*;
use pact_core::{default_label, kind_of};
use serde::{Deserialize, Serialize};

use crate::api;
use crate::pages::KindIcon;

/// What the server knows: every recorded name, and the names given.
#[derive(Clone, Default, PartialEq, Deserialize)]
struct Known {
    recorded: Vec<String>,
    labels: BTreeMap<String, String>,
}

/// Shared by every page, loaded once after logging in.
#[derive(Clone, Copy)]
pub struct Names {
    /// Names given by approvers, by raw name in lowercase.
    given: Signal<BTreeMap<String, String>>,
    recorded: Signal<Vec<String>>,
}

impl Names {
    /// Every raw name a device ever recorded.
    pub fn recorded(&self) -> Vec<String> {
        self.recorded.read().clone()
    }

    /// The name to show for `raw`.
    pub fn label(&self, raw: &str) -> String {
        let given = self.given.read();
        given
            .get(&raw.trim().to_lowercase())
            .cloned()
            .or_else(|| default_label(raw).map(str::to_owned))
            .unwrap_or_else(|| raw.to_owned())
    }
}

/// Provides the names; called once by the logged-in shell.
pub fn provide_names() {
    let names = use_context_provider(|| Names {
        given: Signal::new(BTreeMap::new()),
        recorded: Signal::new(Vec::new()),
    });
    let known = use_resource(|| async { api::get::<Known>("/api/names").await });
    use_effect(move || {
        if let Some(Ok(known)) = &*known.read() {
            let mut given = names.given;
            let mut recorded = names.recorded;
            given.set(
                known
                    .labels
                    .iter()
                    .map(|(raw, label)| (raw.to_lowercase(), label.clone()))
                    .collect(),
            );
            recorded.set(known.recorded.clone());
        }
    });
}

pub fn use_names() -> Names {
    use_context()
}

#[derive(Serialize)]
struct NameChange<'a> {
    name: &'a str,
    label: &'a str,
}

/// For approvers: every recorded name, with the name shown for it.
#[component]
pub fn NamesCard() -> Element {
    let names = use_names();
    let mut filter = use_signal(String::new);
    let wanted = filter().trim().to_lowercase();
    let recorded = names.recorded.read().clone();
    let shown: Vec<String> = recorded
        .into_iter()
        .filter(|raw| {
            wanted.is_empty()
                || raw.to_lowercase().contains(&wanted)
                || names.label(raw).to_lowercase().contains(&wanted)
        })
        .collect();
    rsx! {
        section { class: "card names",
            h2 { "Program names" }
            p { class: "muted",
                "The names the dashboard shows for programs, phone apps and websites. "
                "Devices and rules keep using the name on the left. Leave a name empty to go back to the usual one."
            }
            input {
                r#type: "search",
                placeholder: "Find a program",
                value: "{filter}",
                oninput: move |e| filter.set(e.value()),
            }
            if shown.is_empty() {
                p { class: "muted", "Nothing recorded with that name." }
            }
            ul { class: "plain names-list",
                for raw in shown {
                    NameRow { key: "{raw}", raw }
                }
            }
        }
    }
}

#[component]
fn NameRow(raw: String) -> Element {
    let names = use_names();
    let given = names.given.read().get(&raw.to_lowercase()).cloned();
    let usual = default_label(&raw).unwrap_or(raw.as_str()).to_owned();
    let mut typed = use_signal(|| given.clone().unwrap_or_default());
    let mut message = use_signal(|| None::<(bool, String)>);
    let mut busy = use_signal(|| false);
    let changed = typed().trim() != given.clone().unwrap_or_default();
    let save = {
        let raw = raw.clone();
        move |event: FormEvent| {
            event.prevent_default();
            let raw = raw.clone();
            async move {
                busy.set(true);
                let label = typed().trim().to_owned();
                let body = NameChange {
                    name: &raw,
                    label: &label,
                };
                match api::put::<_, ()>("/api/names", &body).await {
                    Ok(()) => {
                        let mut given = names.given;
                        if label.is_empty() {
                            given.write().remove(&raw.to_lowercase());
                        } else {
                            given.write().insert(raw.to_lowercase(), label.clone());
                        }
                        typed.set(label);
                        message.set(Some((true, "Saved.".into())));
                    }
                    Err(e) => message.set(Some((false, e.to_string()))),
                }
                busy.set(false);
            }
        }
    };
    rsx! {
        li {
            form { class: "name-row", onsubmit: save,
                span { class: "raw",
                    KindIcon { kind: kind_of(&raw) }
                    code { "{raw}" }
                }
                input {
                    value: "{typed}",
                    placeholder: "{usual}",
                    maxlength: "80",
                    oninput: move |e| {
                        typed.set(e.value());
                        message.set(None);
                    },
                }
                button { class: "primary", disabled: busy() || !changed, "Save" }
                if let Some((ok, text)) = message() {
                    span { class: if ok { "success small" } else { "error small" }, "{text}" }
                }
            }
        }
    }
}
