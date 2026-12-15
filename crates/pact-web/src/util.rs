//! Formatting times and durations, and describing what a change would do.

use std::collections::BTreeMap;

use chrono::{DateTime, Local, NaiveDate, Utc};
use pact_core::{Limits, NO_LIMIT};
use serde_json::Value;

pub fn now() -> i64 {
    Utc::now().timestamp()
}

/// The budget day it is now, which starts at `day_starts`, not midnight.
pub fn budget_today(limits: &Limits) -> NaiveDate {
    limits.day_of(Local::now().naive_local())
}

pub fn local(timestamp: i64) -> Option<DateTime<Local>> {
    DateTime::from_timestamp(timestamp, 0).map(|t| t.with_timezone(&Local))
}

/// Such as "Thu 4 Dec, 14:05".
pub fn when(timestamp: i64) -> String {
    local(timestamp)
        .map(|t| t.format("%a %-d %b, %H:%M").to_string())
        .unwrap_or_default()
}

/// Such as "just now", "12 min ago", "3 h ago", or a date for anything older.
pub fn ago(timestamp: i64) -> String {
    let seconds = now() - timestamp;
    match seconds {
        ..60 => "just now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        _ => when(timestamp),
    }
}

/// Such as "45 min" or "2 h 05".
pub fn duration(seconds: u64) -> String {
    let minutes = seconds / 60;
    if minutes < 60 {
        format!("{minutes} min")
    } else {
        format!("{} h {:02}", minutes / 60, minutes % 60)
    }
}

pub fn short_day(day: &NaiveDate) -> String {
    day.format("%-d/%-m").to_string()
}

/// One line per difference between two sets of rules, in plain words.
pub fn describe_changes(before: &Value, after: &Value) -> Vec<String> {
    let mut old = BTreeMap::new();
    let mut new = BTreeMap::new();
    flatten(before, "", &mut old);
    flatten(after, "", &mut new);
    let mut lines = Vec::new();
    for (path, value) in &new {
        match old.get(path) {
            // A window without a device list applies to every device.
            None if path.ends_with("only on") => {
                lines.push(format!("{path}: every device → {value}"));
            }
            None => lines.push(format!("{path}: {value} (new)")),
            Some(previous) if previous != value => {
                lines.push(format!("{path}: {previous} → {value}"));
            }
            Some(_) => {}
        }
    }
    for (path, value) in &old {
        if path.ends_with("only on") && !new.contains_key(path) {
            lines.push(format!("{path}: {value} → every device"));
        } else if !new.contains_key(path) {
            lines.push(format!("{path}: {value} (removed)"));
        }
    }
    lines
}

fn label(key: &str) -> String {
    match key {
        "night" => "Night mode",
        "windows" => "Window",
        "days" => "days",
        "start" => "starts",
        "end" => "ends",
        "devices" => "only on",
        "warn_minutes" => "warnings (min before)",
        "relock_seconds" => "relock every (s)",
        "limits" => "Budgets",
        "groups" => "Group",
        "apps" => "apps",
        "daily_minutes" => "daily minutes",
        "counting" => "counting",
        "grace_minutes" => "grace (min)",
        "sessions" => "sessions",
        "per_day" => "per day",
        "minutes" => "minutes each",
        "break_minutes" => "break (min)",
        "by_days" => "limits on some days",
        "public" => "websites shown by name",
        "break_closes" => "also closed during breaks",
        "day_starts" => "day starts",
        "idle_minutes" => "idle after (min)",
        "others" => "Other programs",
        "allowed" => "never counted",
        other => other,
    }
    .to_owned()
}

fn join(path: &str, part: &str) -> String {
    if path.is_empty() {
        part.to_owned()
    } else {
        format!("{path} › {part}")
    }
}

/// Paths to plain values. Groups are named by their name rather than their
/// position, so reordering them isn't reported as a change.
fn flatten(value: &Value, path: &str, out: &mut BTreeMap<String, String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                flatten(child, &join(path, &label(key)), out);
            }
        }
        Value::Array(items)
            if items
                .iter()
                .all(|item| !item.is_object() && !item.is_array()) =>
        {
            let text: Vec<String> = items.iter().map(scalar).collect();
            out.insert(path.to_owned(), text.join(", "));
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                match item.get("name").and_then(Value::as_str) {
                    Some(name) => {
                        let mut item = item.clone();
                        if let Some(map) = item.as_object_mut() {
                            map.remove("name");
                        }
                        flatten(&item, &join(path, name), out);
                    }
                    None => flatten(item, &join(path, &(index + 1).to_string()), out),
                }
            }
        }
        // A whole day's minutes are no limit.
        Value::Number(n)
            if path.ends_with("daily minutes") && n.as_u64() == Some(NO_LIMIT.into()) =>
        {
            out.insert(path.to_owned(), "no limit".to_owned());
        }
        other => {
            out.insert(path.to_owned(), scalar(other));
        }
    }
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `?a=1&b=two%20words` as pairs, decoded.
pub fn query_pairs(search: &str) -> Vec<(String, String)> {
    search
        .trim_start_matches('?')
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (decode(key), decode(value)))
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
