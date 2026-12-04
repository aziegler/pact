//! Enrolled devices. The approver adds them (getting a token once) and can
//! revoke them.

use dioxus::prelude::*;

use super::overview::DeviceStatus;
use crate::api::{self, Device, NewDevice};
use crate::util::when;
use crate::{Failure, use_me};

#[component]
pub fn Devices() -> Element {
    let me = use_me();
    let mut data = use_resource(|| async {
        let current = api::config().await?.map(|c| c.version);
        let devices = api::get::<Vec<Device>>("/api/devices").await?;
        Ok::<_, api::ApiError>((current, devices))
    });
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
                        DeviceStatus { device: device.clone(), current }
                        span { class: "muted small", "added {when(device.created_at)}" }
                        if me.is_approver() {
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
        if me.is_approver() {
            AddDevice { on_added: move |_| data.restart() }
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
fn AddDevice(on_added: EventHandler<()>) -> Element {
    let mut name = use_signal(String::new);
    let mut token = use_signal(|| None::<(String, String)>);
    let mut error = use_signal(|| None::<String>);
    let add = move |event: FormEvent| async move {
        event.prevent_default();
        let body = serde_json::json!({ "name": name().trim() });
        match api::post::<_, NewDevice>("/api/devices", &body).await {
            Ok(created) => {
                token.set(Some((name().trim().to_owned(), created.token)));
                name.set(String::new());
                error.set(None);
                on_added.call(());
            }
            Err(e) => error.set(Some(e.to_string())),
        }
    };
    rsx! {
        section { class: "card",
            h2 { "Add a device" }
            form { class: "inline", onsubmit: add,
                input { placeholder: "Name, such as Gaming PC", value: "{name}", oninput: move |e| name.set(e.value()) }
                button { r#type: "submit", class: "primary", disabled: name().trim().is_empty(), "Add" }
            }
            if let Some(message) = error() {
                p { class: "error", "{message}" }
            }
            if let Some((device, secret)) = token() {
                div { class: "token",
                    p { strong { "Token for {device}. " } "It's shown only this once: copy it now for the device's setup." }
                    code { "{secret}" }
                    button { class: "link", onclick: move |_| token.set(None), "I've copied it" }
                }
            }
        }
    }
}
