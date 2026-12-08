//! Enrolled devices, everyone's. The approver adds them for someone (getting
//! a pairing code to type on the device), gives them to someone else, makes
//! new codes, and revokes them. The device programs can be downloaded here.

use std::collections::BTreeMap;

use dioxus::document::eval;
use dioxus::prelude::*;

use super::overview::DeviceStatus;
use crate::api::{self, ConfigVersion, Device, Downloads, NewDevice, Pairing};
use crate::util::{local, when};
use crate::{Failure, use_me, use_viewing};

/// What to show after adding a device or making a new code.
#[derive(Clone, PartialEq)]
struct Code {
    device: String,
    code: String,
    expires: i64,
    /// Only right after adding the device.
    token: Option<String>,
}

#[component]
pub fn Devices() -> Element {
    let me = use_me();
    let viewing = use_viewing();
    let people = viewing.people.read().clone();
    let mut data = use_resource(|| async {
        // The latest version of each person's rules.
        let mut current: BTreeMap<i64, u64> = BTreeMap::new();
        for v in api::get::<Vec<ConfigVersion>>("/api/configs").await? {
            if let Some(owner) = v.user_id {
                let latest = current.entry(owner).or_default();
                *latest = (*latest).max(v.version);
            }
        }
        let devices = api::get::<Vec<Device>>("/api/devices").await?;
        Ok::<_, api::ApiError>((current, devices))
    });
    let downloads = use_resource(api::downloads);
    let origin = use_resource(|| async {
        eval("return location.origin")
            .join::<String>()
            .await
            .unwrap_or_default()
    });
    let mut shown = use_signal(|| None::<Code>);
    let (current, devices) = match &*data.read() {
        None => return rsx! { p { class: "loading", "Loading…" } },
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(data)) => data.clone(),
    };
    let (active, revoked): (Vec<_>, Vec<_>) = devices.into_iter().partition(|d| !d.revoked);

    rsx! {
        h1 { "Devices" }
        section { class: "card",
            if active.is_empty() {
                p { class: "muted", "No devices yet." }
            }
            ul { class: "plain",
                for device in active {
                    div { key: "{device.id}", class: "device-row",
                        DeviceStatus {
                            device: device.clone(),
                            current: device.user_id.and_then(|u| current.get(&u).copied()),
                        }
                        if me.is_approver() && people.len() > 1 {
                            OwnerPicker {
                                id: device.id,
                                owner: device.user_id,
                                people: people.clone(),
                                on_done: move |_| data.restart(),
                            }
                        } else if let Some(owner) = &device.user {
                            span { class: "chip", "{owner}" }
                        }
                        ProgramVersion {
                            device: device.clone(),
                            downloads: downloads.read().clone().flatten(),
                        }
                        if me.is_approver() {
                            AutoUpdate {
                                id: device.id,
                                on: device.auto_update,
                                on_done: move |_| data.restart(),
                            }
                        } else if !device.auto_update {
                            span { class: "muted small", "updates held" }
                        }
                        span { class: "muted small", "added {when(device.created_at)}" }
                        if let Some(until) = device.pairing_until {
                            span { class: "chip", "code valid until {clock(until)}" }
                        }
                        if me.is_approver() {
                            NewCodeButton {
                                id: device.id,
                                name: device.name.clone(),
                                on_code: move |code| {
                                    shown.set(Some(code));
                                    data.restart();
                                },
                            }
                            RevokeButton { id: device.id, name: device.name.clone(), on_done: move |_| data.restart() }
                        }
                    }
                }
            }
            if !revoked.is_empty() {
                p { class: "muted small",
                    "Revoked: "
                    {revoked.iter().map(|d| d.name.clone()).collect::<Vec<_>>().join(", ")}
                }
            }
        }
        if let Some(code) = shown() {
            PairingCard {
                code,
                downloads: downloads.read().clone().flatten(),
                origin: origin.read().clone().unwrap_or_default(),
                on_close: move |_| shown.set(None),
            }
        }
        if me.is_approver() {
            AddDevice {
                people: people.clone(),
                owner: viewing.id(),
                on_added: move |code| {
                    shown.set(Some(code));
                    data.restart();
                },
            }
        }
        DownloadsCard { downloads: downloads.read().clone().flatten() }
    }
}

/// The first 7 characters of a commit, as GitHub shows them.
fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

/// Which build the device runs, and whether this server offers a newer one.
#[component]
fn ProgramVersion(device: Device, downloads: Option<Downloads>) -> Element {
    let mut open = use_signal(|| false);
    if device.last_seen.is_none() {
        return rsx! {};
    }
    let latest = downloads
        .as_ref()
        .and_then(|d| d.commit.clone())
        .filter(|c| !c.is_empty() && c != "dev");
    let version = device.program_version.clone();
    let os = device.program_os.clone();
    let file = downloads.as_ref().and_then(|d| {
        d.files
            .iter()
            .find(|f| Some(&f.platform) == os.as_ref())
            .map(|f| f.name.clone())
    });
    let behind = match (&version, &latest) {
        (Some(v), _) if v == "dev" => false,
        (Some(v), Some(latest)) => v != latest,
        // Programs from before versions were reported.
        (None, Some(_)) => true,
        _ => false,
    };
    let label = match &version {
        Some(v) if v == "dev" => "dev build".to_owned(),
        Some(v) => format!("program {}", short(v)),
        None => "older program".to_owned(),
    };
    if !behind {
        let title = if latest.is_some() { "up to date" } else { "" };
        return rsx! { span { class: "muted small", title: "{title}", "{label}" } };
    }
    let windows = !matches!(os.as_deref(), Some("linux" | "android"));
    let android = os.as_deref() == Some("android");
    rsx! {
        span { class: "chip warn", "{label}: update available" }
        button { class: "link", onclick: move |_| open.toggle(),
            if open() { "Hide" } else { "How to update" }
        }
        if open() {
            div { class: "update-steps",
                if let Some(name) = &file {
                    p {
                        a { href: "/downloads/{name}", download: "{name}", "Download {name}" }
                    }
                } else {
                    p { class: "muted", "The downloads are at the bottom of this page." }
                }
                if windows {
                    ol {
                        li { "On the PC, unzip it and double-click pact-setup.exe." }
                        li { "Answer Y to \"Update to it?\". For the whole PC, accept the administrator prompt." }
                        li { "Pact stops normally, takes the new programs and starts again within seconds. Its server, rules and usage stay." }
                    }
                    p { class: "muted small",
                        "From a terminal: pact-setup update (as administrator), or pact-setup update --user."
                    }
                } else if android {
                    ol {
                        li { "Open the link on the phone, and open the downloaded file." }
                        li { "Tap Update. The pairing, rules and usage stay." }
                    }
                } else {
                    ol {
                        li { "chmod +x pact-linux" }
                        li { "./pact-linux install" }
                    }
                    p { class: "muted small", "It replaces the installed program and restarts it; settings and usage stay." }
                }
            }
        }
    }
}

fn clock(timestamp: i64) -> String {
    local(timestamp)
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_default()
}

fn size(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// A new code for a device that's already added, such as after the last one
/// expired, or to reinstall it. Its current token stops working once used.
#[component]
fn NewCodeButton(id: i64, name: String, on_code: EventHandler<Code>) -> Element {
    let mut error = use_signal(|| None::<String>);
    let make = move |_| {
        let name = name.clone();
        async move {
            match api::post::<_, Pairing>(&format!("/api/devices/{id}/pair"), &()).await {
                Ok(pairing) => {
                    error.set(None);
                    on_code.call(Code {
                        device: name,
                        code: pairing.code,
                        expires: pairing.code_expires,
                        token: None,
                    });
                }
                Err(e) => error.set(Some(e.to_string())),
            }
        }
    };
    rsx! {
        button { class: "link", onclick: make, "New code" }
        if let Some(message) = error() {
            span { class: "error", "{message}" }
        }
    }
}

/// The pairing code, and how to use it on each kind of device.
#[component]
fn PairingCard(
    code: Code,
    downloads: Option<Downloads>,
    origin: String,
    on_close: EventHandler<()>,
) -> Element {
    let file = |platform: &str| {
        downloads
            .as_ref()
            .and_then(|d| d.files.iter().find(|f| f.platform == platform))
            .map(|f| f.name.clone())
    };
    let windows = file("windows");
    let linux = file("linux");
    let android = file("android");
    let Code {
        device,
        code: pairing,
        expires,
        token,
    } = code;
    rsx! {
        section { class: "card token",
            h2 { "Set up {device}" }
            p {
                "Pairing code: "
                strong { class: "code", "{pairing}" }
                span { class: "muted", " valid until {clock(expires)}, once." }
            }
            h3 { "Windows" }
            ol {
                li {
                    if let Some(name) = &windows {
                        a { href: "/downloads/{name}", download: "{name}", "Download Pact for Windows" }
                        ", and unzip it."
                    } else {
                        "Copy pact-setup.exe, pact-service.exe and pact-helper.exe to the PC."
                    }
                }
                li {
                    "From his account, double-click pact-setup.exe and choose: for the whole PC (needs an administrator's password once, hard to stop), or for this Windows account only."
                }
                li { "Press Enter to keep the server address, then type the code." }
            }
            h3 { "Linux" }
            ol {
                li {
                    if let Some(name) = &linux {
                        a { href: "/downloads/{name}", download: "{name}", "Download pact-linux" }
                    } else {
                        "Build pact-linux, as in the README."
                    }
                }
                li {
                    "In a terminal in the desktop:"
                    code { "chmod +x pact-linux && ./pact-linux install {origin} {pairing}" }
                }
            }
            h3 { "Android" }
            ol {
                li {
                    if let Some(name) = &android {
                        "On the phone, "
                        a { href: "/downloads/{name}", download: "{name}", "download Pact for Android" }
                        ", open the file and install it. Allow installing from the browser if Android asks."
                    } else {
                        "Install the Pact app, as in the README."
                    }
                }
                li { "Open Pact, keep the server address, type the code and tap Pair." }
                li {
                    "Allow notifications, then turn on Pact in Accessibility settings. If the switch is greyed out, the app shows how to allow it."
                }
            }
            if let Some(secret) = token {
                details {
                    summary { "Use a token instead" }
                    p { class: "small",
                        "In place of the code, for scripts. It's shown only this once, and stops working if the code is used."
                    }
                    code { "{secret}" }
                }
            }
            button { class: "link", onclick: move |_| on_close.call(()), "Done" }
        }
    }
}

#[component]
fn DownloadsCard(downloads: Option<Downloads>) -> Element {
    rsx! {
        section { class: "card",
            h2 { "Downloads" }
            match downloads {
                Some(downloads) if !downloads.files.is_empty() => rsx! {
                    ul { class: "plain",
                        for file in downloads.files {
                            li { key: "{file.name}",
                                a { href: "/downloads/{file.name}", download: "{file.name}", "{file.name}" }
                                span { class: "muted small", " {file.platform}, {size(file.size)}" }
                            }
                        }
                    }
                    p { class: "muted small", "Built with this server's key: they only accept rules it signed." }
                },
                _ => rsx! {
                    p { class: "muted",
                        "None on this server. CI adds them to each release once the repository's PACT_PUBLIC_KEY variable is set."
                    }
                },
            }
        }
    }
}

/// Two steps, so a device isn't revoked by a stray tap.
#[component]
fn RevokeButton(id: i64, name: String, on_done: EventHandler<()>) -> Element {
    let mut confirming = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let revoke = move |_| async move {
        match api::post::<_, ()>(&format!("/api/devices/{id}/revoke"), &()).await {
            Ok(()) => on_done.call(()),
            Err(e) => error.set(Some(e.to_string())),
        }
    };
    rsx! {
        if confirming() {
            span { class: "confirm",
                "Revoke {name}? It will stop receiving rules. "
                button { class: "danger", onclick: revoke, "Revoke" }
                button { class: "link", onclick: move |_| confirming.set(false), "Cancel" }
            }
        } else {
            button { class: "link danger", onclick: move |_| confirming.set(true), "Revoke" }
        }
        if let Some(message) = error() {
            span { class: "error", "{message}" }
        }
    }
}

#[component]
fn AddDevice(people: Vec<api::Me>, owner: i64, on_added: EventHandler<Code>) -> Element {
    let mut name = use_signal(String::new);
    let mut user = use_signal(|| owner);
    let mut error = use_signal(|| None::<String>);
    let add = move |event: FormEvent| async move {
        event.prevent_default();
        let body = serde_json::json!({ "name": name().trim(), "user": user() });
        match api::post::<_, NewDevice>("/api/devices", &body).await {
            Ok(created) => {
                let device = name().trim().to_owned();
                name.set(String::new());
                error.set(None);
                on_added.call(Code {
                    device,
                    code: created.code,
                    expires: created.code_expires,
                    token: Some(created.token),
                });
            }
            Err(e) => error.set(Some(e.to_string())),
        }
    };
    rsx! {
        section { class: "card",
            h2 { "Add a device" }
            form { class: "inline", onsubmit: add,
                input { placeholder: "Name, such as Gaming PC", value: "{name}", oninput: move |e| name.set(e.value()) }
                if people.len() > 1 {
                    label { class: "inline",
                        "for"
                        select {
                            onchange: move |e| {
                                if let Ok(id) = e.value().parse() {
                                    user.set(id);
                                }
                            },
                            for person in people.iter() {
                                option {
                                    key: "{person.id}",
                                    value: "{person.id}",
                                    selected: user() == person.id,
                                    "{person.name}"
                                }
                            }
                        }
                    }
                }
                button { r#type: "submit", class: "primary", disabled: name().trim().is_empty(), "Add" }
            }
            if let Some(message) = error() {
                p { class: "error", "{message}" }
            }
        }
    }
}

/// Whether a device updates itself to newer builds. Off holds it at its
/// build, such as while trying one.
#[component]
fn AutoUpdate(id: i64, on: bool, on_done: EventHandler<()>) -> Element {
    let mut error = use_signal(|| None::<String>);
    rsx! {
        label {
            class: "small",
            title: "Installs newer builds by itself (on a phone, after he confirms)",
            input {
                r#type: "checkbox",
                checked: on,
                onchange: move |e| async move {
                    let body = serde_json::json!({ "auto_update": e.checked() });
                    match api::put::<_, ()>(&format!("/api/devices/{id}"), &body).await {
                        Ok(()) => {
                            error.set(None);
                            on_done.call(());
                        }
                        Err(e) => error.set(Some(e.to_string())),
                    }
                },
            }
            " update automatically"
        }
        if let Some(message) = error() {
            span { class: "error", "{message}" }
        }
    }
}

/// Whose rules a device follows. Changing it sends that person's rules to
/// the device at its next check.
#[component]
fn OwnerPicker(
    id: i64,
    owner: Option<i64>,
    people: Vec<api::Me>,
    on_done: EventHandler<()>,
) -> Element {
    let mut error = use_signal(|| None::<String>);
    rsx! {
        select {
            class: "owner",
            title: "Whose rules it follows",
            onchange: move |e| async move {
                let Ok(user) = e.value().parse::<i64>() else { return };
                let body = serde_json::json!({ "user": user });
                match api::put::<_, ()>(&format!("/api/devices/{id}"), &body).await {
                    Ok(()) => {
                        error.set(None);
                        on_done.call(());
                    }
                    Err(e) => error.set(Some(e.to_string())),
                }
            },
            for person in people.iter() {
                option {
                    key: "{person.id}",
                    value: "{person.id}",
                    selected: owner == Some(person.id),
                    "{person.name}"
                }
            }
        }
        if let Some(message) = error() {
            span { class: "error", "{message}" }
        }
    }
}
