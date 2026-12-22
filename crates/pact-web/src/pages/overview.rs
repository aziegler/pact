//! Today: minutes per group, how the devices are doing, recent events.

use std::collections::{BTreeMap, BTreeSet};

use dioxus::prelude::*;
use pact_core::{Limits, NIGHT_DELAY};

use super::device_picker::{DevicePicker, chosen};
use super::programs::ProgramList;
use crate::api::{
    self, Allowance, AppRow, ConfigView, Created, Device, Event, Extension, SessionsView, UsageRow,
};
use crate::util::{ago, budget_today, duration, now, when};
use crate::{Failure, use_me, use_viewing};

/// A device that hasn't reported for this long is shown as offline.
const OFFLINE_AFTER: i64 = 10 * 60;
const CLOCK_TOLERANCE: i64 = 5 * 60;

#[component]
pub fn Overview() -> Element {
    let user = use_viewing().id();
    let mut config_resource = use_resource(move || async move {
        let config = api::config_of(user).await?;
        let owned: BTreeSet<String> = api::get::<Vec<Device>>("/api/devices")
            .await?
            .into_iter()
            .filter(|d| !d.revoked && d.user_id == Some(user))
            .map(|d| d.name)
            .collect();
        Ok::<_, api::ApiError>((config, owned))
    });
    match &*config_resource.read() {
        None => rsx! { p { class: "loading", "Loading…" } },
        Some(Err(error)) => rsx! { Failure { error: error.clone() } },
        Some(Ok((config, owned))) => {
            let config = config.clone();
            rsx! {
                div { class: "grid",
                    TodayCard { config: config.clone(), owned: owned.clone() }
                    DevicesCard { user, current: config.as_ref().map(|c| c.version) }
                }
                ProgramsToday {
                    config: config.clone(),
                    owned: owned.clone(),
                    on_changed: move |_| config_resource.restart(),
                }
                EventsCard { user }
            }
        }
    }
}

#[component]
fn TodayCard(config: Option<ConfigView>, owned: BTreeSet<String>) -> Element {
    let viewing = use_viewing();
    let user = viewing.id();
    let me = use_me();
    let approver = me.is_approver();
    let mine = user == me.id;
    let focus = viewing.more.read().clone();
    let limits = config
        .as_ref()
        .map(|c| c.rules.limits.clone())
        .unwrap_or_default();
    let today = budget_today(&limits);
    // Today's limits, with the day rules for today applied.
    let limits = limits.on(today);
    let mut data = use_resource(move || async move {
        let range = format!("from={today}&to={today}&user={user}");
        let usage = api::get::<Vec<UsageRow>>(&format!("/api/usage?{range}")).await?;
        let extra = api::get::<Vec<Extension>>(&format!("/api/extensions?{range}")).await?;
        let sessions =
            api::get::<SessionsView>(&format!("/api/sessions?day={today}&user={user}")).await?;
        // Members give themselves time from a daily allowance.
        let allowance = if approver || !mine {
            None
        } else {
            Some(api::get::<Allowance>(&format!("/api/allowance?day={today}")).await?)
        };
        Ok::<_, api::ApiError>((usage, extra, allowance, sessions))
    });

    let (rows, extensions, allowance, sessions) = match &*data.read() {
        None => {
            return rsx! { section { class: "card", h2 { "Today" } p { class: "loading", "Loading…" } } };
        }
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(data)) => data.clone(),
    };
    // The person's devices, plus any with usage today (removed or moved since).
    let devices: BTreeSet<String> = rows
        .iter()
        .map(|row| row.device.clone())
        .chain(owned)
        .collect();
    let selected = chosen(&devices);
    let shown: Vec<UsageRow> = rows
        .into_iter()
        .filter(|row| selected.as_ref().is_none_or(|name| &row.device == name))
        .collect();
    let used = totals(&shown);
    let mut extra: BTreeMap<String, i32> = BTreeMap::new();
    for e in &extensions {
        *extra.entry(e.group.clone()).or_default() += e.minutes;
    }
    let day_starts = limits.day_starts.format("%H:%M").to_string();
    let has_night = config
        .as_ref()
        .is_some_and(|c| !c.rules.night.windows.is_empty());
    let night_delay = extra.get(NIGHT_DELAY).copied().unwrap_or(0).max(0) as u32;
    let items = today_items(&limits, &used);
    let whose = if user == use_me().id {
        "your".to_owned()
    } else {
        format!("{}'s", viewing.name())
    };

    rsx! {
        section { class: "card",
            div { class: "title-row",
                h2 { "Today" }
                DevicePicker { devices }
            }
            if let Some(device) = &selected {
                p { class: "muted",
                    "Since {day_starts}, on {device} only. Limits count all {whose} devices together."
                }
            } else {
                p { class: "muted", "Since {day_starts}, across {whose} devices." }
            }
            if items.is_empty() {
                p { class: "muted", "No groups yet. Add some under Rules." }
            }
            for (name, seconds, limit) in items {
                Meter {
                    key: "{name}",
                    name: name.clone(),
                    seconds,
                    limit: limit.map(|l| (l as i32 + extra.get(&name).copied().unwrap_or(0)).max(0) as u32),
                    extra: extra.get(&name).copied().unwrap_or(0),
                }
                if let Some(info) = session_info(&limits, &sessions, &name, extra.get(&name).copied().unwrap_or(0), &extensions) {
                    SessionRows { completed: info.completed, current: info.current, next: info.next }
                }
                if limit.is_some() && (approver || allowance.as_ref().is_some_and(|a| a.left_minutes > 0)) {
                    MoreTime {
                        user,
                        day: today.to_string(),
                        open: focus.as_deref() == Some(name.as_str()),
                        approver,
                        group: name,
                        left: allowance.as_ref().map(|a| a.left_minutes),
                        on_given: move |_| data.restart(),
                    }
                }
            }
            if has_night {
                div { class: "night-row",
                    span { "Night mode tonight: " }
                    span { class: "muted",
                        if night_delay >= NIGHT_SKIPPED {
                            "off"
                        } else if night_delay > 0 {
                            "{night_delay} min later than usual"
                        } else {
                            "as usual"
                        }
                    }
                }
                if night_delay < NIGHT_SKIPPED && (approver || allowance.as_ref().is_some_and(|a| a.left_minutes > 0)) {
                    MoreTime {
                        user,
                        day: today.to_string(),
                        open: focus.as_deref() == Some(NIGHT_DELAY),
                        approver: false,
                        group: NIGHT_DELAY.to_owned(),
                        left: allowance.as_ref().map(|a| a.left_minutes),
                        on_given: move |_| data.restart(),
                    }
                }
            }
            if let Some(a) = &allowance && a.daily_minutes > 0 {
                p { class: "muted small",
                    "More time you can take today: {a.left_minutes} of {a.daily_minutes} min."
                }
            }
            if !extensions.is_empty() {
                ul { class: "plain small muted",
                    for e in extensions {
                        li { key: "{e.id}",
                            if e.minutes < 0 {
                                "−{-e.minutes} min {e.group}, by {e.by} at {when(e.created_at)}"
                            } else {
                                "+{e.minutes} min {e.group}, by {e.by} at {when(e.created_at)}"
                            }
                            if !e.note.is_empty() { ": “{e.note}”" }
                        }
                    }
                }
            }
        }
    }
}

/// Buttons giving more time today, with an optional note. `left` is what a
/// member may still take today; approvers have no limit, and can also take
/// time away (`approver`).
#[component]
fn MoreTime(
    user: i64,
    day: String,
    group: String,
    open: bool,
    #[props(default)] approver: bool,
    left: Option<u32>,
    on_given: EventHandler<()>,
) -> Element {
    let mut open = use_signal(|| open);
    let mut note = use_signal(String::new);
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);
    let label = if group == NIGHT_DELAY {
        "Later tonight…"
    } else if approver {
        "More or less time…"
    } else {
        "More time…"
    };
    let night = group == NIGHT_DELAY;
    if !open() {
        return rsx! {
            div { class: "more-time",
                button { class: "link", onclick: move |_| open.set(true), "{label}" }
            }
        };
    }
    let give = move |minutes: i32| {
        let day = day.clone();
        let group = group.clone();
        async move {
            busy.set(true);
            let body = serde_json::json!({
                "user": user, "day": day, "group": group, "minutes": minutes, "note": note(),
            });
            let result = api::post::<_, Created>("/api/extensions", &body).await;
            busy.set(false);
            match result {
                Ok(_) => {
                    open.set(false);
                    note.set(String::new());
                    error.set(None);
                    on_given.call(());
                }
                Err(e) => error.set(Some(e.to_string())),
            }
        }
    };
    let base: &[u32] = if night {
        &[30, 60, 120, NIGHT_SKIPPED]
    } else {
        &[15, 30, 60]
    };
    let mut choices: Vec<u32> = base
        .iter()
        .copied()
        .filter(|m| left.is_none_or(|left| *m <= left))
        .collect();
    if let Some(left) = left
        && left > 0
        && !choices.contains(&left)
        && left < 60
    {
        choices.push(left);
    }
    let mut choices: Vec<i32> = choices.into_iter().map(|m| m as i32).collect();
    if approver && !night {
        choices.extend([-15, -30, -60]);
    }
    rsx! {
        div { class: "more-time",
            for minutes in choices {
                button {
                    key: "{minutes}",
                    disabled: busy(),
                    onclick: {
                        let give = give.clone();
                        move |_| give(minutes)
                    },
                    if minutes >= NIGHT_SKIPPED as i32 {
                        "Not tonight"
                    } else if minutes < 0 {
                        "−{-minutes} min"
                    } else {
                        "+{minutes} min"
                    }
                }
            }
            input {
                placeholder: "Note (optional)",
                value: "{note}",
                oninput: move |e| note.set(e.value()),
            }
            button { class: "link", onclick: move |_| open.set(false), "Cancel" }
            if let Some(message) = error() {
                span { class: "error", "{message}" }
            }
        }
    }
}

/// Minutes of "later tonight" that switch night mode off for the night:
/// the most one grant can give.
const NIGHT_SKIPPED: u32 = 12 * 60;

/// Seconds per group, added up over devices.
fn totals(rows: &[UsageRow]) -> BTreeMap<String, u64> {
    let mut totals = BTreeMap::new();
    for row in rows {
        *totals.entry(row.group.clone()).or_default() += row.seconds;
    }
    totals
}

/// For a group used in sessions: which session it's in, or until when it's
/// on a break. Sessions count every device of the person. `net_extra` is
/// the day's more time minus less time, in minutes.
/// Where a group in sessions stands: sessions completed, then the current
/// session's minutes, or what comes next.
struct SessionInfo {
    completed: String,
    /// Minutes used in the current session, and its length when known.
    current: Option<(u64, Option<u32>, &'static str)>,
    next: Option<String>,
}

fn session_info(
    limits: &Limits,
    view: &SessionsView,
    group: &str,
    net_extra: i32,
    extensions: &[Extension],
) -> Option<SessionInfo> {
    let rule = limits.groups.iter().find(|g| g.name == group)?.sessions?;
    let session = view.groups.get(group).copied().unwrap_or_default();
    let per_day = rule.per_day;
    let running = session.begun() > 0 && session.ended.is_none();
    // A regular session running isn't completed yet.
    let completed = if running && !session.extra_only {
        session.number.saturating_sub(1)
    } else {
        session.number
    };
    let plural = if per_day == 1 { "session" } else { "sessions" };
    let completed = format!("{completed} of {per_day} {plural} completed");
    // More time given since the last session ended, to use now.
    let given = i64::from(net_extra) * 60;
    let pending = given - i64::try_from(session.extra_base).unwrap_or(0)
        + i64::try_from(session.less_base).unwrap_or(0);
    // What he took himself well into the break waits for the next session.
    let waiting: i64 = match session.ended {
        Some(ended) if session.number < per_day => extensions
            .iter()
            .filter(|e| {
                e.taken && e.group == group && e.created_at > ended + pact_core::ADD_TO_SESSION_FOR
            })
            .map(|e| i64::from(e.minutes) * 60)
            .sum(),
        _ => 0,
    };
    let pending = pending - waiting;
    let hhmm = |t: i64| {
        crate::util::local(t)
            .map(|t| t.format("%H:%M").to_string())
            .unwrap_or_default()
    };
    let (current, next) = match session.ended {
        _ if session.begun() == 0 => (
            None,
            Some(format!(
                "{} min each, with {} min breaks. None started yet.",
                rule.minutes, rule.break_minutes
            )),
        ),
        None if session.extra_only => (Some((session.used, None, "Extra session")), None),
        None => (
            Some((session.used, Some(rule.minutes), "Current session")),
            None,
        ),
        Some(_) if pending >= 60 => (
            None,
            Some(format!(
                "{} min of more time to use now, as an extra session.",
                pending / 60
            )),
        ),
        Some(ended) => {
            let until = ended + i64::from(rule.break_minutes) * 60;
            let text = if session.number >= per_day {
                "No sessions left today.".to_owned()
            } else if until > view.now {
                let also = &limits.groups.iter().find(|g| g.name == group)?.break_closes;
                if also.is_empty() {
                    format!("Break until {}.", hhmm(until))
                } else {
                    format!(
                        "Break until {}. {} closed too.",
                        hhmm(until),
                        also.join(", ")
                    )
                }
            } else {
                "The next session can start now.".to_owned()
            };
            let text = if waiting >= 60 {
                format!("{text} {} min more for the next session.", waiting / 60)
            } else {
                text
            };
            (None, Some(text))
        }
    };
    Some(SessionInfo {
        completed,
        current,
        next,
    })
}

#[component]
fn SessionRows(
    completed: String,
    current: Option<(u64, Option<u32>, &'static str)>,
    next: Option<String>,
) -> Element {
    rsx! {
        div { class: "session",
            p { class: "small", "{completed}" }
            if let Some((used, length, label)) = current {
                div { class: "meter thin",
                    div { class: "meter-label small",
                        span { "{label}" }
                        span {
                            "{used / 60} min"
                            if let Some(length) = length {
                                span { class: "muted", " / {length} min" }
                            } else {
                                span { class: "muted", " used" }
                            }
                        }
                    }
                    if let Some(length) = length {
                        div { class: "track thin",
                            div {
                                class: if used >= u64::from(length) * 60 { "bar over" } else { "bar" },
                                width: "{(used as f64 / (f64::from(length.max(1)) * 60.0) * 100.0).min(100.0)}%",
                            }
                        }
                    }
                }
            }
            if let Some(next) = next {
                p { class: "muted small", "{next}" }
            }
        }
    }
}

/// Configured groups first, in their order, then anything else that was used.
fn today_items(limits: &Limits, used: &BTreeMap<String, u64>) -> Vec<(String, u64, Option<u32>)> {
    let mut items: Vec<_> = limits
        .budgets()
        .iter()
        .map(|g| {
            (
                g.name.clone(),
                used.get(&g.name).copied().unwrap_or(0),
                // With sessions, the day is all of them.
                match g.sessions {
                    Some(s) => Some(s.per_day.saturating_mul(s.minutes)),
                    None => (!g.is_unlimited()).then_some(g.daily_minutes),
                },
            )
        })
        .collect();
    for (name, &seconds) in used {
        if !limits.budgets().iter().any(|g| &g.name == name) {
            items.push((name.clone(), seconds, None));
        }
    }
    items
}

#[component]
fn Meter(name: String, seconds: u64, limit: Option<u32>, #[props(default)] extra: i32) -> Element {
    let (percent, over, of) = match limit {
        Some(0) => (100.0, true, "blocked".to_owned()),
        Some(minutes) => {
            let ratio = seconds as f64 / (f64::from(minutes) * 60.0);
            (
                (ratio * 100.0).min(100.0),
                ratio >= 1.0,
                if extra > 0 {
                    format!(
                        "of {} (+{extra} min today)",
                        duration(u64::from(minutes) * 60)
                    )
                } else if extra < 0 {
                    format!(
                        "of {} (−{} min today)",
                        duration(u64::from(minutes) * 60),
                        -extra
                    )
                } else {
                    format!("of {}", duration(u64::from(minutes) * 60))
                },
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
fn ProgramsToday(
    config: Option<ConfigView>,
    owned: BTreeSet<String>,
    on_changed: EventHandler<()>,
) -> Element {
    let user = use_viewing().id();
    let me = use_me();
    let add_for = (me.is_approver() || me.id == user).then_some(user);
    let limits = config.map(|c| c.rules.limits).unwrap_or_default();
    let today = budget_today(&limits);
    let mut apps = use_resource(move || async move {
        api::get::<Vec<AppRow>>(&format!("/api/apps?from={today}&to={today}&user={user}")).await
    });
    match &*apps.read() {
        Some(Ok(rows)) => {
            let devices: BTreeSet<String> = rows
                .iter()
                .map(|row| row.device.clone())
                .chain(owned)
                .collect();
            let selected = chosen(&devices);
            let rows: Vec<AppRow> = rows
                .iter()
                .filter(|row| selected.as_ref().is_none_or(|name| &row.device == name))
                .cloned()
                .collect();
            rsx! {
            ProgramList {
                title: "Programs today",
                rows,
                limits: limits.clone(),
                per_day: false,
                add_for,
                on_changed: move |()| {
                    apps.restart();
                    on_changed.call(());
                },
            }
            }
        }
        Some(Err(error)) => rsx! { Failure { error: error.clone() } },
        None => rsx! {},
    }
}

#[component]
fn DevicesCard(user: i64, current: Option<u64>) -> Element {
    let devices = use_resource(|| async { api::get::<Vec<Device>>("/api/devices").await });
    let list = match &*devices.read() {
        None => {
            return rsx! { section { class: "card", h2 { "Devices" } p { class: "loading", "Loading…" } } };
        }
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(list)) => list
            .iter()
            .filter(|d| !d.revoked && d.user_id == Some(user))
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
fn EventsCard(user: i64) -> Element {
    let events = use_resource(move || async move {
        api::get::<Vec<Event>>(&format!("/api/events?limit=20&user={user}")).await
    });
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
