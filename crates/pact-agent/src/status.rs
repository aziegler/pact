//! What `status` prints on every platform: rules, server, usage.

use std::fmt::Write as _;
use std::fs;

use chrono::{DateTime, Local};
use pact_core::signed_key::VerifyingKey;
use pact_core::verify_config;

use crate::files::Paths;
use crate::state::State;
use crate::sync::Settings;

/// A summary of the rules in force, the server and today's usage, from the
/// agent's files.
pub fn status_text(paths: &Paths, key: &VerifyingKey) -> String {
    let mut out = String::new();
    // Writing to a String can't fail.
    let mut line = |text: String| {
        let _ = writeln!(out, "{text}");
    };
    let config = fs::read_to_string(paths.active_config())
        .ok()
        .and_then(|text| verify_config(key, &text).ok());
    let state = fs::read_to_string(paths.state())
        .ok()
        .and_then(|text| serde_json::from_str::<State>(&text).ok());
    let device = state.as_ref().and_then(|s| s.device_name.clone());
    // The build that's running, as it last said: `status` may come from
    // another program, such as pact-setup.
    if let Some(program) = state.as_ref().and_then(|s| s.program.as_deref()) {
        line(format!("program: {}", short_commit(program)));
    }

    match &config {
        Some(config) => line(format!("rules: version {}", config.version)),
        None => line("rules: none yet".into()),
    }
    if let Some(config) = &config {
        let night = config.night.for_device(device.as_deref());
        // The agent's time and zone, as it decides night mode.
        let now = match &state {
            Some(state) => state.local(
                state
                    .now()
                    .unwrap_or_else(|| chrono::Utc::now().timestamp()),
            ),
            None => Local::now().naive_local(),
        };
        if night.is_night(now) {
            line("night: now".into());
        } else if let Some(start) = night.next_start(now) {
            line(format!(
                "night: next at {}",
                start.format("%a %-d %b %H:%M")
            ));
        }
    }
    let server = fs::read_to_string(paths.settings())
        .ok()
        .and_then(|text| serde_json::from_str::<Settings>(&text).ok());
    match (&server, &device) {
        (Some(server), Some(name)) => line(format!("server: {} as {name:?}", server.server)),
        (Some(server), None) => line(format!("server: {}", server.server)),
        (None, _) => line("server: none, working offline".into()),
    }

    let Some(state) = state else {
        line("usage: nothing recorded yet".into());
        return out;
    };
    if let Some(alive) = state.alive_at {
        line(format!("last running: {}", local(alive)));
    }
    match state.synced_at {
        Some(at) => line(format!("last report accepted: {}", local(at))),
        None if server.is_some() => line("last report accepted: never".into()),
        None => {}
    }
    line(format!(
        "waiting to be sent: {} events, {} finished days",
        state.events.len(),
        state.unsent_days.len()
    ));
    line(format!("usage on {}:", state.ledger.day));
    let groups = config
        .map(|c| c.limits.on(state.ledger.day).budgets())
        .unwrap_or_default();
    for group in &groups {
        let used = state.ledger.used(&group.name);
        let others = used - state.ledger.own(&group.name);
        let shared = if others >= 60 {
            format!(" ({} on other devices)", others / 60)
        } else {
            String::new()
        };
        let extra = state.ledger.extra(&group.name) / 60;
        let more = if extra > 0 {
            format!(" + {extra} more today")
        } else {
            String::new()
        };
        if let Some(rule) = group.sessions {
            let session = state.ledger.session(&group.name);
            let now = match session.ended {
                Some(ended) => format!(
                    ", ended {} (break of {} min)",
                    crate::clock::local(ended, state.zone.as_ref()).format("%H:%M"),
                    rule.break_minutes
                ),
                None if session.extra_only => {
                    format!(", an extra session, {} min used", session.used / 60)
                }
                None => format!(", {} min used", session.used / 60),
            };
            line(format!(
                "  {:<16} {:>3} minutes today{shared}; session {} of {}{now}",
                group.name,
                used / 60,
                session.number,
                rule.per_day
            ));
            continue;
        }
        if group.is_unlimited() {
            line(format!(
                "  {:<16} {:>3} minutes, no limit{shared}",
                group.name,
                used / 60
            ));
            continue;
        }
        line(format!(
            "  {:<16} {:>3} of {}{more} minutes{shared}",
            group.name,
            used / 60,
            group.daily_minutes
        ));
    }
    for (name, seconds) in &state.ledger.seconds {
        if !groups.iter().any(|g| &g.name == name) {
            line(format!(
                "  {name:<16} {:>3} minutes (no longer a group)",
                seconds / 60
            ));
        }
    }
    let mut programs: Vec<(&String, &u64)> = state.ledger.apps.iter().collect();
    programs.sort_by(|a, b| b.1.cmp(a.1));
    if !programs.is_empty() {
        line(format!("programs on {}:", state.ledger.day));
        for (name, seconds) in programs.iter().take(10) {
            line(format!("  {name:<24} {:>3} minutes", *seconds / 60));
        }
    }
    out
}

fn local(unix: i64) -> String {
    DateTime::from_timestamp(unix, 0)
        .map(|t| {
            t.with_timezone(&Local)
                .format("%a %-d %b %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

/// The first 7 characters of a commit, as GitHub shows them.
pub(crate) fn short_commit(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}
