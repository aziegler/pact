//! Changing your password, and for the approver, managing accounts.

use dioxus::prelude::*;

use crate::api::{self, Created, Me};
use crate::{Failure, use_me};

#[component]
pub fn Account() -> Element {
    let me = use_me();
    rsx! {
        h1 { "Account" }
        div { class: "grid",
            ChangePassword {}
            if me.is_approver() {
                Users {}
            }
        }
    }
}

#[component]
fn ChangePassword() -> Element {
    let mut current = use_signal(String::new);
    let mut new = use_signal(String::new);
    let mut message = use_signal(|| None::<(bool, String)>);
    let save = move |event: FormEvent| async move {
        event.prevent_default();
        let body = serde_json::json!({ "current": current(), "new": new() });
        match api::post::<_, ()>("/api/me/password", &body).await {
            Ok(()) => {
                current.set(String::new());
                new.set(String::new());
                message.set(Some((true, "Password changed.".into())));
            }
            Err(api::ApiError::Forbidden) => {
                message.set(Some((false, "The current password is wrong.".into())));
            }
            Err(e) => message.set(Some((false, e.to_string()))),
        }
    };
    rsx! {
        section { class: "card",
            h2 { "Change password" }
            form { onsubmit: save,
                label { "Current password"
                    input { r#type: "password", autocomplete: "current-password", value: "{current}", oninput: move |e| current.set(e.value()) }
                }
                label { "New password (at least 10 characters)"
                    input { r#type: "password", autocomplete: "new-password", value: "{new}", oninput: move |e| new.set(e.value()) }
                }
                button { r#type: "submit", class: "primary", disabled: new().chars().count() < 10, "Change" }
            }
            if let Some((ok, text)) = message() {
                p { class: if ok { "success" } else { "error" }, "{text}" }
            }
        }
    }
}

#[component]
fn Users() -> Element {
    let mut users = use_resource(|| async { api::get::<Vec<Me>>("/api/users").await });
    let mut name = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut role = use_signal(|| "member".to_owned());
    let mut message = use_signal(|| None::<(bool, String)>);

    let add = move |event: FormEvent| async move {
        event.prevent_default();
        let body =
            serde_json::json!({ "name": name().trim(), "password": password(), "role": role() });
        match api::post::<_, Created>("/api/users", &body).await {
            Ok(_) => {
                message.set(Some((true, format!("Added {}.", name().trim()))));
                name.set(String::new());
                password.set(String::new());
                users.restart();
            }
            Err(e) => message.set(Some((false, e.to_string()))),
        }
    };

    let list = match &*users.read() {
        None => return rsx! { p { class: "loading", "Loading…" } },
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(list)) => list.clone(),
    };
    rsx! {
        section { class: "card",
            h2 { "People" }
            ul { class: "plain",
                for user in list {
                    li { key: "{user.id}", class: "device",
                        span { class: "name", "{user.name}" }
                        span { class: "chip", if user.is_approver() { "approver" } else { "member" } }
                    }
                }
            }
            h3 { "Add someone" }
            form { onsubmit: add,
                label { "Name"
                    input { value: "{name}", oninput: move |e| name.set(e.value()) }
                }
                label { "Password (at least 10 characters)"
                    input { r#type: "password", autocomplete: "new-password", value: "{password}", oninput: move |e| password.set(e.value()) }
                }
                label { "Role"
                    select { value: "{role}", onchange: move |e| role.set(e.value()),
                        option { value: "member", "Member: sees everything, proposes changes" }
                        option { value: "approver", "Approver: changes rules, decides requests" }
                    }
                }
                button {
                    r#type: "submit",
                    class: "primary",
                    disabled: name().trim().is_empty() || password().chars().count() < 10,
                    "Add"
                }
            }
            if let Some((ok, text)) = message() {
                p { class: if ok { "success" } else { "error" }, "{text}" }
            }
        }
    }
}
