//! Notifications, changing your password, and for the approver, managing
//! accounts.

use dioxus::prelude::*;

use crate::api::{self, Created, Me, PushInfo, PushSubscription};
use crate::push::{self, Browser, Subscribed};
use crate::util::when;
use crate::{Failure, use_me};

#[component]
pub fn Account() -> Element {
    let me = use_me();
    rsx! {
        h1 { "Account" }
        div { class: "grid",
            Notifications {}
            ChangePassword {}
            if me.is_approver() {
                Users {}
                TimeZone {}
            }
        }
        if me.is_approver() {
            crate::names::NamesCard {}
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

#[derive(Clone, PartialEq, serde::Deserialize, serde::Serialize)]
struct Zone {
    name: String,
}

/// The household's time zone: every device tells local time by it, so
/// changing the zone on a device moves neither night mode nor the limits.
#[component]
fn TimeZone() -> Element {
    let mut current = use_resource(|| async {
        let zone = api::get::<Zone>("/api/time-zone").await?;
        let browser = document::eval("return Intl.DateTimeFormat().resolvedOptions().timeZone")
            .join::<String>()
            .await
            .unwrap_or_default();
        Ok::<_, api::ApiError>((zone.name, browser))
    });
    let mut typed = use_signal(String::new);
    let mut message = use_signal(|| None::<(bool, String)>);
    let save = move |name: String| async move {
        match api::put::<_, Zone>("/api/time-zone", &Zone { name }).await {
            Ok(zone) => {
                message.set(Some((
                    true,
                    format!("Devices now use {}, within a minute.", zone.name),
                )));
                typed.set(String::new());
                current.restart();
            }
            Err(e) => message.set(Some((false, e.to_string()))),
        }
    };
    let (zone, browser) = match &*current.read() {
        None => {
            return rsx! { section { class: "card", h2 { "Time zone" } p { class: "loading", "Loading…" } } };
        }
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(pair)) => pair.clone(),
    };
    rsx! {
        section { class: "card",
            h2 { "Time zone" }
            p { "Devices use " strong { "{zone}" } " for night mode and the start of the day, whatever their own settings say." }
            if !browser.is_empty() && browser != zone {
                button {
                    onclick: move |_| save(browser.clone()),
                    "Use this browser's: {browser}"
                }
            }
            form {
                onsubmit: move |event: FormEvent| async move {
                    event.prevent_default();
                    save(typed().trim().to_owned()).await;
                },
                label { "Another zone, such as Europe/Paris"
                    input { value: "{typed}", oninput: move |e| typed.set(e.value()) }
                }
                button { r#type: "submit", disabled: typed().trim().is_empty(), "Change" }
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

/// What each topic means to whoever reads it.
fn topic_label(topic: &str, approver: bool) -> &'static str {
    match (topic, approver) {
        ("problems", _) => "Device problems",
        ("limits", _) => "Limit warnings",
        ("requests", true) => "New change requests",
        ("requests", false) => "Answers to my requests",
        _ => "Other",
    }
}

#[component]
fn Notifications() -> Element {
    let me = use_me();
    let mut info = use_resource(|| async { api::get::<PushInfo>("/api/push").await });
    let mut browser = use_resource(|| async { push::status().await });
    let mut message = use_signal(|| None::<(bool, String)>);
    let mut busy = use_signal(|| false);

    let (info_now, browser_now) = match (&*info.read(), &*browser.read()) {
        (Some(Ok(info)), Some(browser)) => (info.clone(), browser.clone()),
        (Some(Err(error)), _) => return rsx! { Failure { error: error.clone() } },
        _ => {
            return rsx! { section { class: "card", h2 { "Notifications" } p { class: "loading", "Loading…" } } };
        }
    };
    let here = match &browser_now {
        Browser::Ready {
            endpoint: Some(endpoint),
        } => info_now
            .subscriptions
            .iter()
            .find(|s| &s.endpoint == endpoint)
            .map(|s| s.id),
        _ => None,
    };

    // Straight from the click, so the browser shows its question.
    let key = info_now.public_key.clone();
    let turn_on = move |_| {
        busy.set(true);
        message.set(None);
        let asked = push::subscribe(&key);
        spawn(async move {
            let outcome = asked.join::<Subscribed>().await;
            let result = match outcome {
                Ok(Subscribed { subscription: Some(mut subscription), label, .. }) => {
                    subscription["label"] = label.unwrap_or_default().into();
                    api::post::<_, Created>("/api/push", &subscription)
                        .await
                        .map(|_| "Notifications are on for this browser.".to_owned())
                        .map_err(|e| e.to_string())
                }
                Ok(Subscribed { error: Some(error), .. }) => Err(match error.as_str() {
                    "blocked" => "The browser blocks notifications for this site. Allow them in its site settings, then try again.".into(),
                    "dismissed" => "The browser's question was closed without an answer. Try again.".into(),
                    other => format!("The browser refused: {other}"),
                }),
                Ok(_) => Err("The browser didn't subscribe.".into()),
                Err(e) => Err(format!("The browser refused: {e}")),
            };
            message.set(Some(match result {
                Ok(text) => (true, text),
                Err(text) => (false, text),
            }));
            busy.set(false);
            info.restart();
            browser.restart();
        });
    };

    let status = match (&browser_now, here) {
        (Browser::Ready { .. }, Some(id)) => rsx! {
            p { class: "success", "On for this browser." }
            div { class: "buttons",
                button {
                    disabled: busy(),
                    onclick: move |_| async move {
                        let result = api::post::<_, ()>(&format!("/api/push/{id}/test"), &()).await;
                        message.set(Some(match result {
                            Ok(()) => (true, "Sent. It should show up in a few seconds.".into()),
                            Err(e) => (false, e.to_string()),
                        }));
                    },
                    "Send a test"
                }
                button {
                    class: "danger",
                    disabled: busy(),
                    onclick: move |_| async move {
                        busy.set(true);
                        push::unsubscribe().await;
                        let result = api::delete(&format!("/api/push/{id}")).await;
                        message.set(result.err().map(|e| (false, e.to_string())));
                        busy.set(false);
                        info.restart();
                        browser.restart();
                    },
                    "Turn off here"
                }
            }
        },
        (Browser::Ready { .. }, None) => rsx! {
            p { class: "muted", "Get a notification on this browser or phone, even with the page closed." }
            button { class: "primary", disabled: busy(), onclick: turn_on, "Turn on for this browser" }
        },
        (Browser::Blocked, _) => rsx! {
            p { class: "error", "This browser blocks notifications from this site. Allow them in its site settings, then reload the page." }
        },
        (Browser::Install, _) => rsx! {
            p { class: "muted",
                "On iPhone and iPad, notifications need Pact on the Home Screen: tap Share, then Add to Home Screen, then open Pact from there and come back to this page."
            }
        },
        (Browser::Insecure, _) => rsx! {
            p { class: "muted", "Notifications need the dashboard to be opened over https." }
        },
        (Browser::Unsupported, _) => rsx! {
            p { class: "muted", "This browser can't receive notifications." }
        },
    };

    rsx! {
        section { class: "card",
            h2 { "Notifications" }
            {status}
            if let Some((ok, text)) = message() {
                p { class: if ok { "success" } else { "error" }, "{text}" }
            }
            if !info_now.subscriptions.is_empty() {
                h3 { "Where you get them" }
                ul { class: "plain subscriptions",
                    for subscription in info_now.subscriptions.clone() {
                        SubscriptionRow {
                            key: "{subscription.id}",
                            subscription: subscription.clone(),
                            here: here == Some(subscription.id),
                            approver: me.is_approver(),
                            on_change: move |_| info.restart(),
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SubscriptionRow(
    subscription: PushSubscription,
    here: bool,
    approver: bool,
    on_change: EventHandler<()>,
) -> Element {
    let id = subscription.id;
    let mut error = use_signal(|| None::<String>);
    let topics = ["problems", "limits", "requests"];
    let label = if subscription.label.is_empty() {
        "A browser".to_owned()
    } else {
        subscription.label.clone()
    };
    rsx! {
        li {
            div { class: "device",
                span { class: "name", "{label}" }
                if here {
                    span { class: "chip ok", "this browser" }
                }
                span { class: "muted", "since {when(subscription.created_at)}" }
                if !here {
                    button {
                        class: "link danger",
                        onclick: move |_| async move {
                            match api::delete(&format!("/api/push/{id}")).await {
                                Ok(()) => on_change.call(()),
                                Err(e) => error.set(Some(e.to_string())),
                            }
                        },
                        "Remove"
                    }
                }
            }
            div { class: "topics",
                for topic in topics {
                    label { class: "check", key: "{topic}",
                        input {
                            r#type: "checkbox",
                            checked: subscription.topics.iter().any(|t| t == topic),
                            onchange: {
                                let current = subscription.topics.clone();
                                move |e: FormEvent| {
                                    let mut chosen: Vec<String> = current
                                        .iter()
                                        .filter(|t| t.as_str() != topic)
                                        .cloned()
                                        .collect();
                                    if e.checked() {
                                        chosen.push(topic.to_owned());
                                    }
                                    async move {
                                        let body = serde_json::json!({ "topics": chosen });
                                        match api::put::<_, ()>(&format!("/api/push/{id}"), &body).await {
                                            Ok(()) => on_change.call(()),
                                            Err(e) => error.set(Some(e.to_string())),
                                        }
                                    }
                                }
                            },
                        }
                        "{topic_label(topic, approver)}"
                    }
                }
            }
            if let Some(reason) = subscription.last_error.clone() {
                p { class: "error", "Last notification failed: {reason}" }
            }
            if let Some(text) = error() {
                p { class: "error", "{text}" }
            }
        }
    }
}
