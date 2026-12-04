//! Today: minutes per group, how the devices are doing, recent events.

use std::collections::BTreeMap;

use dioxus::prelude::*;
use pact_core::Limits;

use super::programs::ProgramList;
use crate::Failure;
use crate::api::{self, AppRow, ConfigView, Device, Event, UsageRow};
use crate::util::{ago, budget_today, duration, now, when};

/// A device that hasn't reported for this long is shown as offline.
const OFFLINE_AFTER: i64 = 10 * 60;
const CLOCK_TOLERANCE: i64 = 5 * 60;

#[component]
pub fn Overview() -> Element {
    let config = use_resource(api::config);
    match &*config.read() {
        None => rsx! { p { class: "loading", "Loading…" } },
        Some(Err(error)) => rsx! { Failure { error: error.clone() } },
        Some(Ok(config)) => {
            let config = config.clone();
            rsx! {
                div { class: "grid",
                    TodayCard { config: config.clone() }
                    DevicesCard { current: config.as_ref().map(|c| c.version) }
                }
                ProgramsToday { config: config.clone() }
                EventsCard {}
            }
        }
    }
}

#[component]
fn TodayCard(config: Option<ConfigView>) -> Element {
    let limits = config
        .as_ref()
        .map(|c| c.rules.limits.clone())
        .unwrap_or_default();
    let today = budget_today(&limits);
    let usage = use_resource(move || async move {
        api::get::<Vec<UsageRow>>(&format!("/api/usage?from={today}&to={today}")).await
    });

    let rows = match &*usage.read() {
        None => {
            return rsx! { section { class: "card", h2 { "Today" } p { class: "loading", "Loading…" } } };
        }
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(rows)) => rows.clone(),
    };
    let used = totals(&rows);
    let day_starts = limits.day_starts.format("%H:%M").to_string();
    let items = today_items(&limits, &used);

    rsx! {
        section { class: "card",
            h2 { "Today" }
            p { class: "muted", "Since {day_starts}, across all devices." }
            if items.is_empty() {
                p { class: "muted", "No groups yet. Add some under Rules." }
            }
            for (name, seconds, limit) in items {
                Meter { name, seconds, limit }
            }
        }
    }
}

/// Seconds per group, added up over devices.
fn totals(rows: &[UsageRow]) -> BTreeMap<String, u64> {
    let mut totals = BTreeMap::new();
    for row in rows {
        *totals.entry(row.group.clone()).or_default() += row.seconds;
    }
    totals
}

/// Configured groups first, in their order, then anything else that was used.
fn today_items(limits: &Limits, used: &BTreeMap<String, u64>) -> Vec<(String, u64, Option<u32>)> {
    let mut items: Vec<_> = limits
        .groups
        .iter()
        .map(|g| {
            (
                g.name.clone(),
                used.get(&g.name).copied().unwrap_or(0),
                Some(g.daily_minutes),
            )
        })
        .collect();
    for (name, &seconds) in used {
        if !limits.groups.iter().any(|g| &g.name == name) {
            items.push((name.clone(), seconds, None));
        }
    }
    items
}

#[component]
fn Meter(name: String, seconds: u64, limit: Option<u32>) -> Element {
    let (percent, over, of) = match limit {
        Some(0) => (100.0, true, "blocked".to_owned()),
        Some(minutes) => {
            let ratio = seconds as f64 / (f64::from(minutes) * 60.0);
            (
                (ratio * 100.0).min(100.0),
                ratio >= 1.0,
                format!("of {}", duration(u64::from(minutes) * 60)),
            )
        }
        None => (0.0, false, "no limit".to_owned()),
    };
    let class = if over { "bar over" } else { "bar" };
    rsx! {
        div { class: "meter",
            div { class: "meter-label",
                span { class: "name", "{name}" }
                span { "{duration(seconds)} " span { class: "muted", "{of}" } }
            }
            div { class: "track",
                div { class, width: "{percent}%" }
            }
        }
    }
}

#[component]
fn ProgramsToday(config: Option<ConfigView>) -> Element {
    let limits = config.map(|c| c.rules.limits).unwrap_or_default();
    let today = budget_today(&limits);
    let apps = use_resource(move || async move {
        api::get::<Vec<AppRow>>(&format!("/api/apps?from={today}&to={today}")).await
    });
    match &*apps.read() {
        Some(Ok(rows)) => rsx! {
            ProgramList {
                title: "Programs today",
                rows: rows.clone(),
                groups: limits.groups.clone(),
                per_day: false,
            }
        },
        Some(Err(error)) => rsx! { Failure { error: error.clone() } },
        None => rsx! {},
    }
}

#[component]
fn DevicesCard(current: Option<u64>) -> Element {
    let devices = use_resource(|| async { api::get::<Vec<Device>>("/api/devices").await });
    let list = match &*devices.read() {
        None => {
            return rsx! { section { class: "card", h2 { "Devices" } p { class: "loading", "Loading…" } } };
        }
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(list)) => list
            .iter()
            .filter(|d| !d.revoked)
            .cloned()
            .collect::<Vec<_>>(),
    };
    rsx! {
        section { class: "card",
            h2 { "Devices" }
            if list.is_empty() {
                p { class: "muted", "No devices yet. Add one under Devices." }
            }
            ul { class: "plain",
                for device in list {
                    DeviceStatus { device, current }
                }
            }
        }
    }
}

#[component]
pub fn DeviceStatus(device: Device, current: Option<u64>) -> Element {
    let (state, class) = match device.last_seen {
        None => ("never connected".to_owned(), "chip warn"),
        Some(seen) if now() - seen > OFFLINE_AFTER => {
            (format!("silent since {}", when(seen)), "chip warn")
        }
        Some(seen) => (format!("online, {}", ago(seen)), "chip ok"),
    };
    let clock = device
        .clock_offset
        .filter(|offset| offset.abs() > CLOCK_TOLERANCE)
        .map(|offset| format!("clock {} min off", offset.abs() / 60));
    let outdated = match (current, device.config_version) {
        (Some(_), Some(0) | None) if device.last_seen.is_some() => {
            Some("hasn't fetched rules yet".to_owned())
        }
        (Some(current), Some(has)) if has < current => {
            Some(format!("on rules v{has}, v{current} pending"))
        }
        _ => None,
    };
    rsx! {
        li { class: "device",
            span { class: "name", "{device.name}" }
            span { class: class, "{state}" }
            if let Some(clock) = clock {
                span { class: "chip warn", "{clock}" }
            }
            if let Some(outdated) = outdated {
                span { class: "chip", "{outdated}" }
            }
        }
    }
}

#[component]
fn EventsCard() -> Element {
    let events = use_resource(|| async { api::get::<Vec<Event>>("/api/events?limit=20").await });
    let list = match &*events.read() {
        None => return rsx! { p { class: "loading", "Loading…" } },
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(list)) => list.clone(),
    };
    rsx! {
        section { class: "card",
            h2 { "Recent events" }
            if list.is_empty() {
                p { class: "muted", "Nothing reported yet." }
            }
            ul { class: "events",
                for event in list {
                    li { key: "{event.id}", class: if event.kind == "problem" { "problem" },
                        span { class: "muted time", "{when(event.at)}" }
                        span { class: "device", {event.device.clone().unwrap_or_else(|| "server".into())} }
                        span { "{event.message}" }
                    }
                }
            }
        }
    }
}
