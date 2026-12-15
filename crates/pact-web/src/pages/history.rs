//! The last 30 days, one small chart per group with its daily limit.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, Days, NaiveDate};
use dioxus::prelude::*;

use super::device_picker::{DevicePicker, chosen};
use super::programs::ProgramList;
use crate::api::{self, AppRow, UsageRow};
use crate::util::{budget_today, duration, short_day};
use crate::{Failure, use_me, use_viewing};

const DAYS: u64 = 30;

#[component]
pub fn History() -> Element {
    let user = use_viewing().id();
    let me = use_me();
    // Approvers add programs to anyone's groups; members ask, for their own.
    let add_for = (me.is_approver() || me.id == user).then_some(user);
    let mut data = use_resource(move || async move {
        let config = api::config_of(user).await?;
        let limits = config.map(|c| c.rules.limits).unwrap_or_default();
        let to = budget_today(&limits);
        let from = to.checked_sub_days(Days::new(DAYS - 1)).unwrap_or(to);
        let range = format!("from={from}&to={to}&user={user}");
        let rows = api::get::<Vec<UsageRow>>(&format!("/api/usage?{range}")).await?;
        let apps = api::get::<Vec<AppRow>>(&format!("/api/apps?{range}")).await?;
        let owned: Vec<String> = api::get::<Vec<api::Device>>("/api/devices")
            .await?
            .into_iter()
            .filter(|d| !d.revoked && d.user_id == Some(user))
            .map(|d| d.name)
            .collect();
        Ok::<_, api::ApiError>((limits, from, rows, apps, owned))
    });
    let (limits, from, rows, apps, owned) = match &*data.read() {
        None => return rsx! { p { class: "loading", "Loading…" } },
        Some(Err(error)) => return rsx! { Failure { error: error.clone() } },
        Some(Ok(data)) => data.clone(),
    };

    let days: Vec<NaiveDate> = (0..DAYS)
        .filter_map(|offset| from.checked_add_days(Days::new(offset)))
        .collect();
    // The person's devices, plus any with usage in these days (revoked or
    // moved since), so each can be looked at on its own.
    let devices: BTreeSet<String> = rows
        .iter()
        .map(|row| row.device.clone())
        .chain(apps.iter().map(|row| row.device.clone()))
        .chain(owned)
        .collect();
    let selected = chosen(&devices);

    // Seconds per group and day, for the chosen device or all of them.
    let mut per_group: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    for row in rows
        .iter()
        .filter(|row| selected.as_ref().is_none_or(|name| &row.device == name))
    {
        *per_group
            .entry(row.group.clone())
            .or_default()
            .entry(row.day.clone())
            .or_default() += row.seconds;
    }
    // Each group's limit per day, as its day rules give it; none without.
    let mut groups: Vec<(String, Vec<Option<u64>>)> = limits
        .budgets()
        .iter()
        .map(|g| {
            let per_day = days
                .iter()
                .map(|day| {
                    let g = g.on(day.weekday());
                    let minutes = match g.sessions {
                        Some(s) => Some(s.per_day * s.minutes),
                        None => (!g.is_unlimited()).then_some(g.daily_minutes),
                    };
                    minutes.map(|m| u64::from(m) * 60)
                })
                .collect();
            (g.name.clone(), per_day)
        })
        .collect();
    for name in per_group.keys() {
        if !groups.iter().any(|(g, _)| g == name) {
            groups.push((name.clone(), Vec::new()));
        }
    }

    rsx! {
        div { class: "title-row",
            h1 { "Last {DAYS} days" }
            DevicePicker { devices: devices.clone() }
        }
        if groups.is_empty() {
            p { class: "muted", "Nothing to show yet." }
        }
        for (name, limit) in groups {
            {
                let by_day = per_group.get(&name).cloned().unwrap_or_default();
                let values: Vec<(NaiveDate, u64)> = days
                    .iter()
                    .map(|day| (*day, by_day.get(&day.to_string()).copied().unwrap_or(0)))
                    .collect();
                rsx! { GroupChart { key: "{name}", name: name.clone(), limit, values } }
            }
        }
        ProgramList {
            title: "Programs",
            rows: apps
                .iter()
                .filter(|row| selected.as_ref().is_none_or(|name| &row.device == name))
                .cloned()
                .collect::<Vec<_>>(),
            limits: limits.clone(),
            per_day: true,
            add_for,
            on_changed: move |_| data.restart(),
        }
    }
}

#[component]
fn GroupChart(name: String, limit: Vec<Option<u64>>, values: Vec<(NaiveDate, u64)>) -> Element {
    const WIDTH: f64 = 640.0;
    const HEIGHT: f64 = 150.0;
    const LEFT: f64 = 8.0;
    const BOTTOM: f64 = 22.0;
    const TOP: f64 = 16.0;

    let limit_of = |index: usize| limit.get(index).copied().flatten();
    let lowest = limit.iter().flatten().min().copied();
    let highest = limit.iter().flatten().max().copied();
    let some_days = limit.iter().any(Option::is_none);
    let peak = values.iter().map(|(_, s)| *s).max().unwrap_or(0);
    let scale_max = peak.max(highest.unwrap_or(0)).max(600) as f64 * 1.1;
    let plot_height = HEIGHT - BOTTOM - TOP;
    let slot = (WIDTH - LEFT * 2.0) / values.len().max(1) as f64;
    let y = move |seconds: u64| TOP + plot_height - seconds as f64 / scale_max * plot_height;

    let total: u64 = values.iter().map(|(_, s)| s).sum();
    let used_days = values.iter().filter(|(_, s)| *s > 0).count().max(1);
    let average = total / used_days as u64;
    let last = values.len().saturating_sub(1);

    rsx! {
        section { class: "card chart",
            div { class: "chart-head",
                h2 { "{name}" }
                span { class: "muted",
                    if total == 0 { "not used" } else { "average {duration(average)} on days used" }
                    match (lowest, highest) {
                        (Some(low), Some(high)) if low == high => rsx! {
                            ", limit {duration(low)}"
                            if some_days { " on some days" }
                        },
                        (Some(low), Some(high)) => rsx! { ", limit {duration(low)} to {duration(high)} depending on the day" },
                        _ => rsx! {},
                    }
                }
            }
            svg {
                view_box: "0 0 {WIDTH} {HEIGHT}",
                role: "img",
                "aria-label": "Daily use of {name}",
                for (index, (day, seconds)) in values.iter().enumerate() {
                    {
                        let x = LEFT + index as f64 * slot + slot * 0.15;
                        let top = y(*seconds);
                        let over = limit_of(index).is_some_and(|l| *seconds > l);
                        let class = if over { "bar over" } else { "bar" };
                        let label = format!("{}: {}", day.format("%a %-d %b"), duration(*seconds));
                        rsx! {
                            rect {
                                class,
                                x: "{x}",
                                y: "{top}",
                                width: "{slot * 0.7}",
                                height: "{(TOP + plot_height - top).max(0.0)}",
                                rx: "2",
                                title { "{label}" }
                            }
                        }
                    }
                }
                // The limit, as a line across each day's slot.
                for index in 0..values.len() {
                    if let Some(limit) = limit_of(index) {
                        line {
                            class: "limit",
                            x1: "{LEFT + index as f64 * slot}",
                            x2: "{LEFT + (index + 1) as f64 * slot}",
                            y1: "{y(limit)}", y2: "{y(limit)}",
                        }
                    }
                }
                line {
                    class: "axis",
                    x1: "{LEFT}", x2: "{WIDTH - LEFT}",
                    y1: "{TOP + plot_height}", y2: "{TOP + plot_height}",
                }
                for index in [0, last / 2, last] {
                    if let Some((day, _)) = values.get(index) {
                        text {
                            class: "tick",
                            x: "{LEFT + index as f64 * slot + slot / 2.0}",
                            y: "{HEIGHT - 6.0}",
                            text_anchor: "middle",
                            "{short_day(day)}"
                        }
                    }
                }
            }
        }
    }
}
