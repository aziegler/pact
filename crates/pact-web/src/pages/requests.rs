//! Proposed changes, each described as what it would change.

use std::collections::BTreeMap;

use dioxus::prelude::*;
use serde_json::Value;

use crate::api::{self, ChangeRequest, Saved};
use crate::util::{describe_changes, when};
use crate::{Failure, use_me};

#[component]
pub fn Requests() -> Element {
    let mut data = use_resource(|| async {
        let requests = api::get::<Vec<ChangeRequest>>("/api/requests").await?;
        // Each pending request is compared with its author's rules in force.
        let mut current = BTreeMap::new();
        for owner in requests
            .iter()
            .filter(|r| r.status == "pending")
            .filter_map(|r| r.user_id)
        {
            if let std::collections::btree_map::Entry::Vacant(slot) = current.entry(owner) {
                slot.insert(api::config_of(owner).await?);
            }
        }
        Ok::<_, api::ApiError>((current, requests))
    });
    let (current, requests) = match &*data.read() {
        None => return rsx! { p { class: "loading", "Loading…" } },
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(data)) => data.clone(),
    };
    let in_force = move |request: &ChangeRequest| {
        let config = request
            .user_id
            .and_then(|owner| current.get(&owner).cloned().flatten());
        (
            config
                .as_ref()
                .map(|c| serde_json::to_value(&c.rules).unwrap_or(Value::Null))
                .unwrap_or(Value::Null),
            config.map(|c| c.version),
        )
    };
    let (pending, decided): (Vec<_>, Vec<_>) =
        requests.into_iter().partition(|r| r.status == "pending");

    rsx! {
        h1 { "Requests" }
        h2 { class: "section", "Waiting" }
        if pending.is_empty() {
            p { class: "muted", "Nothing waiting for a decision." }
        }
        for request in pending {
            RequestCard {
                key: "{request.id}",
                current_rules: in_force(&request).0,
                current_version: in_force(&request).1,
                request,
                on_decided: move |_| data.restart(),
            }
        }
        if !decided.is_empty() {
            h2 { class: "section", "Decided" }
            for request in decided.into_iter().take(20) {
                RequestCard {
                    key: "{request.id}",
                    current_rules: Value::Null,
                    current_version: None,
                    request,
                    on_decided: move |_| data.restart(),
                }
            }
        }
    }
}

#[component]
fn RequestCard(
    request: ChangeRequest,
    current_rules: Value,
    current_version: Option<u64>,
    on_decided: EventHandler<()>,
) -> Element {
    let me = use_me();
    let mut note = use_signal(String::new);
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);
    let pending = request.status == "pending";
    let id = request.id;

    // Pending requests compare with what's in force now; decided ones are
    // history, so only their own summary matters.
    let changes = if pending {
        describe_changes(&current_rules, &request.rules)
    } else {
        Vec::new()
    };
    let outdated =
        pending && request.base_version.is_some() && request.base_version != current_version;

    let decide = move |approve: bool| async move {
        busy.set(true);
        let body = serde_json::json!({ "note": note() });
        let result = if approve {
            api::post::<_, Saved>(&format!("/api/requests/{id}/approve"), &body)
                .await
                .map(|_| ())
        } else {
            api::post::<_, ()>(&format!("/api/requests/{id}/reject"), &body).await
        };
        busy.set(false);
        match result {
            Ok(()) => on_decided.call(()),
            Err(e) => error.set(Some(e.to_string())),
        }
    };

    let status_class = match request.status.as_str() {
        "approved" => "chip ok",
        "rejected" => "chip warn",
        _ => "chip",
    };
    rsx! {
        section { class: "card request",
            div { class: "title-row",
                h3 { "#{request.id} from {request.proposed_by}" }
                span { class: status_class, "{request.status}" }
                span { class: "muted", "{when(request.created_at)}" }
            }
            if !request.note.is_empty() {
                blockquote { "{request.note}" }
            }
            if pending {
                if changes.is_empty() {
                    p { class: "muted", "This matches the current rules: it changes nothing." }
                } else {
                    ul { class: "changes",
                        for line in changes { li { "{line}" } }
                    }
                }
                if outdated {
                    p { class: "muted small",
                        "Written against version {request.base_version.unwrap_or_default()}. Approving replaces the current rules with exactly what's shown above."
                    }
                }
            }
            if let (Some(by), Some(at)) = (&request.decided_by, request.decided_at) {
                p { class: "muted",
                    "{request.status} by {by}, {when(at)}"
                    if !request.decision_note.is_empty() { ": “{request.decision_note}”" }
                }
            }
            if pending && me.is_approver() {
                div { class: "decide",
                    input {
                        placeholder: "Note for {request.proposed_by} (optional)",
                        value: "{note}",
                        oninput: move |e| note.set(e.value()),
                    }
                    button { class: "primary", disabled: busy(), onclick: move |_| decide(true), "Approve" }
                    button { disabled: busy(), onclick: move |_| decide(false), "Reject" }
                }
            }
            if let Some(message) = error() {
                p { class: "error", "{message}" }
            }
        }
    }
}
