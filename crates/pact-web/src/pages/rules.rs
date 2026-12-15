//! The rules: night mode and budgets. The approver saves (the server signs a
//! new version); a member proposes the change for approval.

use chrono::{NaiveTime, Weekday};
use dioxus::prelude::*;
use pact_core::{
    Counting, DayRule, Group, Limits, NO_LIMIT, NightWindow, OTHERS_GROUP, Others,
    Rules as RuleSet, Schedule, Sessions, is_protected,
};

use crate::api::{self, Allowance, ConfigVersion, Created, Device, Saved};
use crate::util::when;
use crate::{Failure, use_me, use_viewing};

const WEEK: [Weekday; 7] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
    Weekday::Sun,
];

pub(super) fn starting_rules() -> RuleSet {
    RuleSet {
        night: Schedule {
            windows: vec![],
            warn_minutes: vec![15, 5, 1],
            relock_seconds: 60,
            delays: Vec::new(),
        },
        limits: Limits::default(),
    }
}

#[component]
pub fn Rules() -> Element {
    let user = use_viewing().id();
    let mut config = use_resource(move || async move {
        let current = api::config_of(user).await?;
        let devices = api::get::<Vec<Device>>("/api/devices").await?;
        Ok::<_, api::ApiError>((current, devices))
    });
    match &*config.read() {
        None => rsx! { p { class: "loading", "Loading…" } },
        Some(Err(error)) => rsx! { Failure { error: error.clone() } },
        Some(Ok((current, devices))) => {
            let version = current.as_ref().map(|c| c.version);
            let rules = current
                .as_ref()
                .map(|c| c.rules.clone())
                .unwrap_or_else(starting_rules);
            // Devices to choose from: the enrolled ones, and any name a
            // window still lists, so it can be unticked.
            let mut names: Vec<String> = devices
                .iter()
                .filter(|d| !d.revoked && d.user_id == Some(user))
                .map(|d| d.name.clone())
                .collect();
            for window in &rules.night.windows {
                for name in &window.devices {
                    if !names.contains(name) {
                        names.push(name.clone());
                    }
                }
            }
            rsx! {
                // A new version remounts the editor and the list with fresh values.
                div { key: "{version:?}",
                    Editor {
                        initial: rules,
                        devices: names,
                        version,
                        user,
                        on_saved: move |_| config.restart(),
                    }
                    AllowanceCard { user }
                    VersionList { user }
                }
            }
        }
    }
}

#[component]
fn Editor(
    initial: RuleSet,
    devices: Vec<String>,
    version: Option<u64>,
    user: i64,
    on_saved: EventHandler<()>,
) -> Element {
    let me = use_me();
    let viewing = use_viewing();
    // Members change only their own rules, through a request.
    let read_only = !me.is_approver() && user != me.id;
    let owner_name = viewing.name();
    let mut draft = use_signal(|| initial.clone());
    // Bumped by "Undo changes" so the fields show the original values again.
    let mut generation = use_signal(|| 0u32);
    let mut note = use_signal(String::new);
    let mut message = use_signal(|| None::<(bool, String)>);
    let mut busy = use_signal(|| false);

    let changed = *draft.read() != initial;
    let problem = draft.read().validate().err().map(|e| e.to_string());
    let approver = me.is_approver();

    let reset_to = initial.clone();
    let submit = move |_| {
        let initial = reset_to.clone();
        async move {
            busy.set(true);
            let rules = draft();
            let result = if approver {
                // From which version, so groups changed elsewhere meanwhile
                // aren't undone.
                let base = version.map(|v| format!("&base={v}")).unwrap_or_default();
                api::put::<_, Saved>(&format!("/api/config?user={user}{base}"), &rules)
                    .await
                    .map(|saved| {
                        format!(
                            "Saved and signed as version {}. Devices pick it up within minutes.",
                            saved.version
                        )
                    })
            } else {
                let body = serde_json::json!({ "rules": rules, "note": note() });
                api::post::<_, Created>("/api/requests", &body)
                    .await
                    .map(|_| {
                        "Sent for approval. You'll see the decision under Requests.".to_owned()
                    })
            };
            busy.set(false);
            match result {
                Ok(text) => {
                    message.set(Some((true, text)));
                    if approver {
                        on_saved.call(());
                    } else {
                        draft.set(initial.clone());
                        note.set(String::new());
                        generation += 1;
                    }
                }
                Err(error) => message.set(Some((false, error.to_string()))),
            }
        }
    };

    let rules = draft();
    rsx! {
        div { class: "title-row",
            h1 {
                if user == me.id { "Your rules" } else { "{owner_name}'s rules" }
            }
            span { class: "muted",
                match version {
                    Some(v) => rsx! { "Version {v}" },
                    None => rsx! { "Nothing saved yet" },
                }
            }
        }
        if read_only {
            p { class: "muted", "Only an approver can change {owner_name}'s rules." }
        } else if !approver {
            p { class: "muted", "Changes you make here are sent as a request. They apply once approved." }
        }

        {
            // Keyed so "Undo changes" rebuilds the fields with the original values.
            rsx! {
                div { key: "{generation}",
                    NightSection { schedule: rules.night.clone(), devices: devices.clone(), draft }
                    BudgetSection { limits: rules.limits.clone(), draft }
                }
            }
        }

        section {
            class: if changed { "card actions dirty" } else { "card actions" },
            hidden: read_only,
            if let Some(problem) = &problem {
                p { class: "error", "{problem}" }
            }
            if !approver {
                label { "Why? (shown to the approver)"
                    textarea { value: "{note}", oninput: move |e| note.set(e.value()), rows: "2" }
                }
            }
            div { class: "buttons",
                button {
                    class: "primary",
                    disabled: !changed || problem.is_some() || busy(),
                    onclick: submit,
                    if approver { "Save and sign" } else { "Send for approval" }
                }
                button {
                    disabled: !changed || busy(),
                    onclick: move |_| {
                        draft.set(initial.clone());
                        generation += 1;
                        message.set(None);
                    },
                    "Undo changes"
                }
            }
            if let Some((ok, text)) = message() {
                p { class: if ok { "success" } else { "error" }, "{text}" }
            }
        }
    }
}

#[component]
fn NightSection(schedule: Schedule, devices: Vec<String>, draft: Signal<RuleSet>) -> Element {
    let open = use_signal(|| false);
    let recap: Vec<String> = schedule.windows.iter().map(window_recap).collect();
    if !open() {
        return rsx! {
            section { class: "card",
                SectionHead { title: "Night mode", open }
                Recap { lines: recap, empty: "No night windows." }
            }
        };
    }
    rsx! {
        section { class: "card",
            SectionHead { title: "Night mode", open }
            p { class: "muted", "Devices lock during these hours. A window can run past midnight." }
            for (index, window) in schedule.windows.iter().cloned().enumerate() {
                WindowRow { key: "{index}", index, window, devices: devices.clone(), draft }
            }
            button {
                onclick: move |_| {
                    draft.write().night.windows.push(NightWindow {
                        days: WEEK.to_vec(),
                        start: NaiveTime::from_hms_opt(22, 30, 0).expect("valid time"),
                        end: NaiveTime::from_hms_opt(6, 30, 0).expect("valid time"),
                        devices: vec![],
                    });
                },
                "Add a window"
            }
            div { class: "fields",
                label { "Warn before (minutes)"
                    MinutesField {
                        value: schedule.warn_minutes.clone(),
                        on_change: move |list| draft.write().night.warn_minutes = list,
                    }
                }
                label { "Lock again every (seconds)"
                    NumberField {
                        value: schedule.relock_seconds,
                        on_change: move |n| draft.write().night.relock_seconds = n,
                    }
                }
            }
        }
    }
}

#[component]
fn WindowRow(
    index: usize,
    window: NightWindow,
    devices: Vec<String>,
    draft: Signal<RuleSet>,
) -> Element {
    let every = window.devices.is_empty();
    rsx! {
        div { class: "window",
            div { class: "days",
                for day in WEEK {
                    label { class: "day",
                        input {
                            r#type: "checkbox",
                            checked: window.days.contains(&day),
                            onchange: move |e| {
                                let mut rules = draft.write();
                                let days = &mut rules.night.windows[index].days;
                                days.retain(|d| *d != day);
                                if e.checked() {
                                    days.push(day);
                                    days.sort_by_key(|d| d.num_days_from_monday());
                                }
                            },
                        }
                        "{day}"
                    }
                }
            }
            if !devices.is_empty() {
                div { class: "days",
                    span { class: "muted", "On:" }
                    label { class: "day",
                        input {
                            r#type: "checkbox",
                            checked: every,
                            disabled: every,
                            onchange: move |_| draft.write().night.windows[index].devices.clear(),
                        }
                        "every device"
                    }
                    for name in devices {
                        {
                            let ticked = window.devices.contains(&name);
                            let device = name.clone();
                            rsx! {
                                label { class: "day", key: "{name}",
                                    input {
                                        r#type: "checkbox",
                                        checked: ticked,
                                        onchange: move |e| {
                                            let mut rules = draft.write();
                                            let list = &mut rules.night.windows[index].devices;
                                            list.retain(|n| n != &device);
                                            if e.checked() {
                                                list.push(device.clone());
                                            }
                                        },
                                    }
                                    "{name}"
                                }
                            }
                        }
                    }
                }
            }
            label { "From"
                TimeField { value: window.start, on_change: move |t| draft.write().night.windows[index].start = t }
            }
            label { "to"
                TimeField { value: window.end, on_change: move |t| draft.write().night.windows[index].end = t }
            }
            button { class: "link danger", onclick: move |_| { draft.write().night.windows.remove(index); }, "Remove" }
        }
    }
}

#[component]
fn BudgetSection(limits: Limits, draft: Signal<RuleSet>) -> Element {
    rsx! {
        section { class: "card",
            h2 { "Daily budgets" }
            p { class: "muted",
                "Apps in a group share one daily allowance. Groups, with their names and programs, are the same for everyone; the limits here are only this person's."
             }
            div { class: "fields",
                label { "New day starts at"
                    TimeField { value: limits.day_starts, on_change: move |t| draft.write().limits.day_starts = t }
                }
                label { "Idle after (minutes)"
                    NumberField { value: limits.idle_minutes, on_change: move |n| draft.write().limits.idle_minutes = n }
                }
            }
            for (index, group) in limits.groups.iter().cloned().enumerate() {
                GroupCard {
                    key: "{index}",
                    index,
                    group,
                    others_limited: limits.others.is_some(),
                    draft,
                }
            }
            button {
                onclick: move |_| {
                    let mut rules = draft.write();
                    let number = rules.limits.groups.len() + 1;
                    rules.limits.groups.push(Group {
                        name: format!("Group {number}"),
                        apps: vec![],
                        daily_minutes: 60,
                        counting: Counting::Foreground,
                        warn_minutes: vec![15, 5],
                        grace_minutes: 0,
                        sessions: None,
                        by_days: Vec::new(),
                        break_closes: Vec::new(),
                        public: false,
                    });
                },
                "Add a group"
            }
            OthersCard { others: limits.others.clone(), draft }
        }
    }
}

/// A section's title, with the button that shows or hides its details.
#[component]
fn SectionHead(title: &'static str, open: Signal<bool>) -> Element {
    rsx! {
        div { class: "title-row",
            h2 { "{title}" }
            button {
                class: "link",
                "aria-expanded": "{open()}",
                onclick: move |_| open.toggle(),
                if open() { "Hide details" } else { "Show details" }
            }
        }
    }
}

#[component]
fn Recap(lines: Vec<String>, empty: &'static str) -> Element {
    rsx! {
        if lines.is_empty() {
            p { class: "muted", "{empty}" }
        } else {
            ul { class: "recap",
                for line in lines {
                    li { "{line}" }
                }
            }
        }
    }
}

/// "Mon–Fri", "Sat, Sun" or "every day".
fn days_text(days: &[Weekday]) -> String {
    let mut numbers: Vec<u32> = days.iter().map(|d| d.num_days_from_monday()).collect();
    numbers.sort_unstable();
    numbers.dedup();
    if numbers.len() == 7 {
        return "every day".to_owned();
    }
    let mut parts = Vec::new();
    let mut i = 0;
    while i < numbers.len() {
        let mut j = i;
        while j + 1 < numbers.len() && numbers[j + 1] == numbers[j] + 1 {
            j += 1;
        }
        let name = |n: u32| WEEK[n as usize].to_string();
        match j - i {
            0 => parts.push(name(numbers[i])),
            1 => {
                parts.push(name(numbers[i]));
                parts.push(name(numbers[j]));
            }
            _ => parts.push(format!("{}–{}", name(numbers[i]), name(numbers[j]))),
        }
        i = j + 1;
    }
    parts.join(", ")
}

fn minutes_text(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m:02}"),
    }
}

/// The choice in a "Limit" menu.
fn limit_kind(daily_minutes: u32, sessions: Option<Sessions>) -> &'static str {
    match sessions {
        Some(_) => "sessions",
        None if daily_minutes >= NO_LIMIT => "none",
        None => "daily",
    }
}

/// What that choice starts from, coming from `daily_minutes` a day.
fn limit_of_kind(kind: &str, daily_minutes: u32) -> (u32, Option<Sessions>) {
    let daily = if daily_minutes >= NO_LIMIT {
        60
    } else {
        daily_minutes
    };
    match kind {
        "none" => (NO_LIMIT, None),
        "sessions" => (
            daily,
            Some(Sessions {
                per_day: 3,
                minutes: (daily / 3).max(1),
                break_minutes: 60,
            }),
        ),
        _ => (daily, None),
    }
}

fn limit_text(daily_minutes: u32, sessions: Option<Sessions>) -> String {
    match sessions {
        Some(s) => format!(
            "{} × {}, {} breaks",
            s.per_day,
            minutes_text(s.minutes),
            minutes_text(s.break_minutes)
        ),
        None if daily_minutes == 0 => "blocked".to_owned(),
        None if daily_minutes >= NO_LIMIT => "no limit".to_owned(),
        None => format!("{} a day", minutes_text(daily_minutes)),
    }
}

/// "Games: 1 h a day; Sat, Sun: 2 h a day".
fn group_recap(group: &Group) -> String {
    let mut text = format!(
        "{}: {}",
        group.name,
        limit_text(group.daily_minutes, group.sessions)
    );
    if !group.break_closes.is_empty() {
        text.push_str(&format!(
            "; breaks also close {}",
            group.break_closes.join(", ")
        ));
    }
    for rule in &group.by_days {
        text.push_str(&format!(
            "; {}: {}",
            days_text(&rule.days),
            limit_text(rule.daily_minutes, rule.sessions)
        ));
    }
    text
}

/// "Mon–Fri, 22:30 to 07:00, on GamingGael".
fn window_recap(window: &NightWindow) -> String {
    let mut text = format!(
        "{}, {} to {}",
        days_text(&window.days),
        window.start.format("%H:%M"),
        window.end.format("%H:%M")
    );
    if !window.devices.is_empty() {
        text.push_str(&format!(", on {}", window.devices.join(", ")));
    }
    text
}

/// One budget for every program in no group.
#[component]
fn OthersCard(others: Option<Others>, draft: Signal<RuleSet>) -> Element {
    let mut edit = move |change: &dyn Fn(&mut Others)| {
        if let Some(others) = draft.write().limits.others.as_mut() {
            change(others);
        }
    };
    rsx! {
        div { class: "group",
            label { class: "check",
                input {
                    r#type: "checkbox",
                    checked: others.is_some(),
                    onchange: move |e| {
                        let mut rules = draft.write();
                        rules.limits.others = e.checked().then(|| Others {
                            daily_minutes: 120,
                            warn_minutes: vec![15, 5],
                            grace_minutes: 0,
                            allowed: vec![],
                        });
                        if !e.checked() {
                            rename_in_breaks(&mut rules.limits, OTHERS_GROUP, None);
                        }
                    },
                }
                strong { "Limit programs that aren't in a group" }
            }
            p { class: "muted small",
                "They share one daily budget, \"{OTHERS_GROUP}\", counted while on screen. Once it's used up, whichever of them comes to the front is closed. What Windows or the desktop needs is never counted."
            }
            if let Some(others) = &others {
                div { class: "fields",
                    label { "Minutes a day"
                        NumberField { value: others.daily_minutes, on_change: move |n| edit(&|o| o.daily_minutes = n) }
                    }
                    label { "Extra minutes to finish"
                        NumberField { value: others.grace_minutes, on_change: move |n| edit(&|o| o.grace_minutes = n) }
                    }
                    label { "Warn before (minutes)"
                        MinutesField {
                            value: others.warn_minutes.clone(),
                            on_change: move |list: Vec<u32>| edit(&|o| o.warn_minutes = list.clone()),
                        }
                    }
                }
                label { "Never counted, one per line (such as a terminal or the file manager)"
                    textarea {
                        rows: "2",
                        value: others.allowed.join("\n"),
                        onchange: move |e| {
                            let list: Vec<String> = e
                                .value()
                                .lines()
                                .map(str::trim)
                                .filter(|line| !line.is_empty())
                                .map(str::to_owned)
                                .collect();
                            edit(&|o| o.allowed = list.clone());
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn GroupCard(index: usize, group: Group, others_limited: bool, draft: Signal<RuleSet>) -> Element {
    let mut confirming = use_signal(|| false);
    // Collapsed to one line, except a new group still to fill in.
    let mut open = use_signal(|| group.apps.is_empty());
    let name = group.name.clone();
    let after = if others_limited {
        format!("Its programs will count as {OTHERS_GROUP}.")
    } else {
        "Its programs will no longer be limited.".to_owned()
    };
    let recap = group_recap(&group);
    let summary = recap
        .strip_prefix(&format!("{}: ", group.name))
        .unwrap_or(&recap)
        .to_owned();
    if !open() {
        return rsx! {
            div { class: "group collapsed",
                div { class: "title-row",
                    p { strong { "{group.name}" } span { class: "muted", " · {summary}" } }
                    button { class: "link", "aria-expanded": "false", onclick: move |_| open.set(true), "Show details" }
                }
            }
        };
    }
    rsx! {
        div { class: "group",
            div { class: "title-row",
                strong { "{group.name}" }
                button { class: "link", "aria-expanded": "true", onclick: move |_| open.set(false), "Hide details" }
            }
            if confirming() {
                div { class: "modal-backdrop", onclick: move |_| confirming.set(false),
                    div {
                        class: "modal card",
                        role: "dialog",
                        onclick: move |e| e.stop_propagation(),
                        h3 { "Remove the group {name} for everyone?" }
                        p { "{after}" }
                        p { "To keep the group without limiting this person, choose “No limit” instead." }
                        p { class: "muted small", "Once saved, this is recorded in the events." }
                        div { class: "buttons",
                            button {
                                class: "primary danger",
                                onclick: move |_| {
                                    confirming.set(false);
                                    let mut rules = draft.write();
                                    let removed = rules.limits.groups.remove(index);
                                    rename_in_breaks(&mut rules.limits, &removed.name, None);
                                },
                                "Remove"
                            }
                            button { onclick: move |_| confirming.set(false), "Cancel" }
                        }
                    }
                }
            }
            div { class: "fields",
                label { "Name"
                    input {
                        value: "{group.name}",
                        onchange: move |e| {
                            let mut rules = draft.write();
                            let new = e.value().trim().to_owned();
                            let old = std::mem::replace(&mut rules.limits.groups[index].name, new.clone());
                            rename_in_breaks(&mut rules.limits, &old, Some(&new));
                        },
                    }
                }
                label { "Limit"
                    select {
                        value: limit_kind(group.daily_minutes, group.sessions),
                        onchange: move |e| {
                            let mut rules = draft.write();
                            let g = &mut rules.limits.groups[index];
                            (g.daily_minutes, g.sessions) = limit_of_kind(&e.value(), g.daily_minutes);
                        },
                        option { value: "none", "No limit, only count" }
                        option { value: "daily", "Minutes a day" }
                        option { value: "sessions", "Sessions with breaks" }
                    }
                }
                if let Some(sessions) = group.sessions {
                    label { "Sessions a day"
                        NumberField {
                            value: sessions.per_day,
                            on_change: move |n| {
                                if let Some(s) = draft.write().limits.groups[index].sessions.as_mut() {
                                    s.per_day = n;
                                }
                            },
                        }
                    }
                    label { "Minutes each"
                        NumberField {
                            value: sessions.minutes,
                            on_change: move |n| {
                                if let Some(s) = draft.write().limits.groups[index].sessions.as_mut() {
                                    s.minutes = n;
                                }
                            },
                        }
                    }
                    label { "Break after each (minutes)"
                        NumberField {
                            value: sessions.break_minutes,
                            on_change: move |n| {
                                if let Some(s) = draft.write().limits.groups[index].sessions.as_mut() {
                                    s.break_minutes = n;
                                }
                            },
                        }
                    }
                } else if !group.is_unlimited() {
                    label { "Minutes a day"
                        NumberField { value: group.daily_minutes, on_change: move |n| draft.write().limits.groups[index].daily_minutes = n }
                    }
                }
                label {
                    if group.sessions.is_some() { "Extra minutes to finish each" } else { "Extra minutes to finish" }
                    NumberField { value: group.grace_minutes, on_change: move |n| draft.write().limits.groups[index].grace_minutes = n }
                }
                label { "Warn before (minutes)"
                    MinutesField {
                        value: group.warn_minutes.clone(),
                        on_change: move |list| draft.write().limits.groups[index].warn_minutes = list,
                    }
                }
                label { "Count time"
                    select {
                        value: if group.counting == Counting::Running { "running" } else { "foreground" },
                        onchange: move |e| {
                            draft.write().limits.groups[index].counting =
                                if e.value() == "running" { Counting::Running } else { Counting::Foreground };
                        },
                        option { value: "foreground", "While on screen and in use" }
                        option { value: "running", "Whenever open" }
                    }
                }
            }
            label { "Programs, one per line"
                textarea {
                    rows: "3",
                    value: group.apps.join("\n"),
                    onchange: move |e| {
                        draft.write().limits.groups[index].apps = e
                            .value()
                            .lines()
                            .map(str::trim)
                            .filter(|line| !line.is_empty())
                            .map(str::to_owned)
                            .collect();
                    },
                }
            }
            PickProgram { index, draft }
            {
                // What the raw names stand for, where the dashboard names them.
                let names: crate::names::Names = consume_context();
                let shown: Vec<String> = group
                    .apps
                    .iter()
                    .filter_map(|raw| {
                        let label = names.label(raw);
                        (label != *raw).then(|| format!("{raw}: {label}"))
                    })
                    .collect();
                rsx! {
                    if !shown.is_empty() {
                        p { class: "muted small", {shown.join(" · ")} }
                    }
                }
            }
            label { class: "check",
                input {
                    r#type: "checkbox",
                    checked: group.public,
                    onchange: move |e| draft.write().limits.groups[index].public = e.checked(),
                }
                "Public: for work or school"
            }
            p { class: "muted small",
                if group.public {
                    "Everyone sees its websites by name, and only an approver adds to it."
                } else {
                    "Each person's websites in it are only theirs to see, and they can sort their own into it if it has a limit."
                }
            }
            BreakCloses { index, group: group.clone(), others_limited, draft }
            DayRules { index, group: group.clone(), draft }
            button { class: "link danger", onclick: move |_| confirming.set(true), "Remove this group" }
        }
    }
}

/// Adds a program devices have recorded, by its readable name.
#[component]
fn PickProgram(index: usize, draft: Signal<RuleSet>) -> Element {
    let names: crate::names::Names = consume_context();
    let mut choices: Vec<(String, String)> = {
        let rules = draft.read();
        names
            .recorded()
            .into_iter()
            .filter(|raw| rules.limits.group_of(raw).is_none() && !is_protected(raw))
            .map(|raw| (names.label(&raw), raw))
            .collect()
    };
    if choices.is_empty() {
        return rsx! {};
    }
    choices.sort_by_key(|(label, _)| label.to_lowercase());
    rsx! {
        label { "Add a program seen on a device"
            select {
                value: "",
                onchange: move |e| {
                    let raw = e.value();
                    if !raw.is_empty() {
                        draft.write().limits.groups[index].apps.push(raw);
                    }
                },
                option { value: "", selected: true, "Choose a program…" }
                for (label, raw) in choices {
                    option { key: "{raw}", value: "{raw}",
                        if label == raw { "{raw}" } else { "{label} ({raw})" }
                    }
                }
            }
        }
    }
}

/// Follows a group renamed, or removed, in what other groups close during
/// their breaks.
fn rename_in_breaks(limits: &mut Limits, old: &str, new: Option<&str>) {
    for group in &mut limits.groups {
        group.break_closes.retain(|n| n != old || new.is_some());
        for name in &mut group.break_closes {
            if name == old
                && let Some(new) = new
            {
                *name = new.to_owned();
            }
        }
    }
}

/// What else closes during a group's breaks between sessions.
#[component]
fn BreakCloses(
    index: usize,
    group: Group,
    others_limited: bool,
    draft: Signal<RuleSet>,
) -> Element {
    let has_sessions =
        group.sessions.is_some() || group.by_days.iter().any(|r| r.sessions.is_some());
    if !has_sessions && group.break_closes.is_empty() {
        return rsx! {};
    }
    let mut choices: Vec<String> = draft
        .read()
        .limits
        .groups
        .iter()
        .filter(|g| g.name != group.name)
        .map(|g| g.name.clone())
        .collect();
    if others_limited {
        choices.push(OTHERS_GROUP.to_owned());
    }
    rsx! {
        div { class: "break-closes",
            h4 { "Also closed during its breaks" }
            if choices.is_empty() {
                p { class: "muted small", "No other groups yet." }
            } else {
                div { class: "days",
                    for name in choices {
                        {
                            let ticked = group.break_closes.contains(&name);
                            let choice = name.clone();
                            rsx! {
                                label { key: "{name}", class: "day",
                                    input {
                                        r#type: "checkbox",
                                        checked: ticked,
                                        onchange: move |e| {
                                            let mut rules = draft.write();
                                            let list = &mut rules.limits.groups[index].break_closes;
                                            list.retain(|n| *n != choice);
                                            if e.checked() {
                                                list.push(choice.clone());
                                            }
                                        },
                                    }
                                    "{name}"
                                }
                            }
                        }
                    }
                }
            }
            if !others_limited {
                p { class: "muted small", "To close programs in no group as well, turn on the {OTHERS_GROUP} budget below." }
            }
        }
    }
}

/// A group's other limits on some days of the week, such as more time on
/// weekends.
#[component]
fn DayRules(index: usize, group: Group, draft: Signal<RuleSet>) -> Element {
    let used: Vec<Weekday> = group.by_days.iter().flat_map(|r| r.days.clone()).collect();
    let free: Vec<Weekday> = WEEK.into_iter().filter(|d| !used.contains(d)).collect();
    let usual = if group.sessions.is_some() {
        "its sessions"
    } else {
        "its minutes a day"
    };
    rsx! {
        div { class: "day-rules",
            h4 { "Other limits on some days" }
            if group.by_days.is_empty() {
                p { class: "muted small", "Every day uses the limit above." }
            } else {
                p { class: "muted small", "Days not ticked below use the limit above ({usual})." }
            }
            for (rule_index, rule) in group.by_days.iter().cloned().enumerate() {
                DayRuleRow { key: "{rule_index}", index, rule_index, rule, used: used.clone(), draft }
            }
            if !free.is_empty() {
                button {
                    class: "link",
                    onclick: move |_| {
                        let mut rules = draft.write();
                        let g = &mut rules.limits.groups[index];
                        // The weekend if it's free, else every day left.
                        let weekend: Vec<Weekday> =
                            [Weekday::Sat, Weekday::Sun].into_iter().filter(|d| free.contains(d)).collect();
                        let days = if weekend.is_empty() { free.clone() } else { weekend };
                        g.by_days.push(DayRule { days, daily_minutes: g.daily_minutes, sessions: g.sessions });
                    },
                    "Add a different limit for some days"
                }
            }
        }
    }
}

#[component]
fn DayRuleRow(
    index: usize,
    rule_index: usize,
    rule: DayRule,
    used: Vec<Weekday>,
    draft: Signal<RuleSet>,
) -> Element {
    let mut edit = move |change: &dyn Fn(&mut DayRule)| {
        change(&mut draft.write().limits.groups[index].by_days[rule_index]);
    };
    rsx! {
        div { class: "window",
            div { class: "days",
                for day in WEEK {
                    label { class: "day",
                        input {
                            r#type: "checkbox",
                            checked: rule.days.contains(&day),
                            // A day already in another of the group's rules.
                            disabled: !rule.days.contains(&day) && used.contains(&day),
                            onchange: move |e| {
                                let checked = e.checked();
                                edit(&|r| {
                                    r.days.retain(|d| *d != day);
                                    if checked {
                                        r.days.push(day);
                                        r.days.sort_by_key(|d| d.num_days_from_monday());
                                    }
                                });
                            },
                        }
                        "{day}"
                    }
                }
            }
            div { class: "fields",
                label { "Limit"
                    select {
                        value: limit_kind(rule.daily_minutes, rule.sessions),
                        onchange: move |e| {
                            let kind = e.value();
                            edit(&|r| (r.daily_minutes, r.sessions) = limit_of_kind(&kind, r.daily_minutes));
                        },
                        option { value: "none", "No limit, only count" }
                        option { value: "daily", "Minutes a day" }
                        option { value: "sessions", "Sessions with breaks" }
                    }
                }
                if let Some(sessions) = rule.sessions {
                    label { "Sessions a day"
                        NumberField {
                            value: sessions.per_day,
                            on_change: move |n| edit(&|r| if let Some(s) = r.sessions.as_mut() { s.per_day = n }),
                        }
                    }
                    label { "Minutes each"
                        NumberField {
                            value: sessions.minutes,
                            on_change: move |n| edit(&|r| if let Some(s) = r.sessions.as_mut() { s.minutes = n }),
                        }
                    }
                    label { "Break after each (minutes)"
                        NumberField {
                            value: sessions.break_minutes,
                            on_change: move |n| edit(&|r| if let Some(s) = r.sessions.as_mut() { s.break_minutes = n }),
                        }
                    }
                } else if rule.daily_minutes < NO_LIMIT {
                    label { "Minutes a day"
                        NumberField { value: rule.daily_minutes, on_change: move |n| edit(&|r| r.daily_minutes = n) }
                    }
                }
            }
            button {
                class: "link danger",
                onclick: move |_| {
                    draft.write().limits.groups[index].by_days.remove(rule_index);
                },
                "Remove these days"
            }
        }
    }
}

#[component]
fn TimeField(value: NaiveTime, on_change: EventHandler<NaiveTime>) -> Element {
    rsx! {
        input {
            r#type: "time",
            value: value.format("%H:%M").to_string(),
            onchange: move |e| {
                if let Ok(time) = NaiveTime::parse_from_str(&e.value(), "%H:%M") {
                    on_change.call(time);
                }
            },
        }
    }
}

#[component]
fn NumberField(value: u32, on_change: EventHandler<u32>) -> Element {
    rsx! {
        input {
            r#type: "number",
            min: "0",
            inputmode: "numeric",
            value: "{value}",
            onchange: move |e| {
                if let Ok(number) = e.value().trim().parse::<u32>() {
                    on_change.call(number);
                }
            },
        }
    }
}

/// A list such as "15, 5, 1". Keeps what was typed until it makes sense.
#[component]
fn MinutesField(value: Vec<u32>, on_change: EventHandler<Vec<u32>>) -> Element {
    let joined = value
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let mut text = use_signal(|| joined.clone());
    let mut invalid = use_signal(|| false);
    rsx! {
        input {
            class: if invalid() { "invalid" } else { "" },
            value: "{text}",
            placeholder: "15, 5, 1",
            oninput: move |e| text.set(e.value()),
            onchange: move |e| {
                let parsed: Result<Vec<u32>, _> = e
                    .value()
                    .split([',', ' '])
                    .filter(|part| !part.is_empty())
                    .map(str::parse::<u32>)
                    .collect();
                match parsed {
                    Ok(list) => {
                        invalid.set(false);
                        on_change.call(list);
                    }
                    Err(_) => invalid.set(true),
                }
            },
        }
        if invalid() {
            span { class: "error small", "Use whole numbers separated by commas." }
        }
    }
}

/// More time a member may give themselves each day. Approvers set it;
/// approvers themselves need none.
#[component]
fn AllowanceCard(user: i64) -> Element {
    let me = use_me();
    let viewing = use_viewing();
    let person = viewing.people.read().iter().find(|p| p.id == user).cloned();
    let mut allowance = use_resource(move || async move {
        api::get::<Allowance>(&format!("/api/allowance?user={user}")).await
    });
    let mut typed = use_signal(|| None::<String>);
    let mut message = use_signal(|| None::<(bool, String)>);
    let Some(person) = person.filter(|p| !p.is_approver()) else {
        return rsx! {};
    };
    let current = match &*allowance.read() {
        Some(Ok(a)) => a.clone(),
        _ => return rsx! {},
    };
    let shown = typed().unwrap_or_else(|| current.daily_minutes.to_string());
    let save = move |event: FormEvent| async move {
        event.prevent_default();
        let Some(text) = typed() else { return };
        let Ok(minutes) = text.trim().parse::<u32>() else {
            message.set(Some((false, "Give a number of minutes.".into())));
            return;
        };
        let body = serde_json::json!({ "daily_minutes": minutes });
        match api::put::<_, ()>(&format!("/api/users/{user}/allowance"), &body).await {
            Ok(()) => {
                typed.set(None);
                message.set(Some((true, "Saved. It applies right away.".into())));
                allowance.restart();
            }
            Err(e) => message.set(Some((false, e.to_string()))),
        }
    };
    let name = if user == me.id {
        "you".to_owned()
    } else {
        person.name.clone()
    };
    rsx! {
        section { class: "card",
            h2 { "More time" }
            p { class: "muted",
                "Extra minutes {name} can take on the Today page, for any group, for the same day. Approvers are notified each time."
            }
            if me.is_approver() {
                form { class: "inline", onsubmit: save,
                    label { class: "inline",
                        input {
                            r#type: "number",
                            min: "0",
                            value: "{shown}",
                            oninput: move |e| typed.set(Some(e.value())),
                        }
                        "minutes a day"
                    }
                    button { r#type: "submit", class: "primary", disabled: typed().is_none(), "Save" }
                }
            } else {
                p { "{current.daily_minutes} minutes a day." }
            }
            p { class: "muted small", "Taken today: {current.used_minutes} min." }
            if let Some((ok, text)) = message() {
                p { class: if ok { "success" } else { "error" }, "{text}" }
            }
        }
    }
}

#[component]
fn VersionList(user: i64) -> Element {
    let versions = use_resource(move || async move {
        api::get::<Vec<ConfigVersion>>(&format!("/api/configs?user={user}")).await
    });
    let list = match &*versions.read() {
        Some(Ok(list)) => list.clone(),
        _ => return rsx! {},
    };
    if list.is_empty() {
        return rsx! {};
    }
    rsx! {
        section { class: "card",
            h2 { "Earlier versions" }
            ul { class: "events",
                for version in list.into_iter().take(15) {
                    li { key: "{version.version}",
                        span { class: "device", "v{version.version}" }
                        span { class: "muted time", "{when(version.created_at)}" }
                        span {
                            "by {version.created_by}"
                            if let Some(request) = version.request_id { ", from request #{request}" }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Weekday::{Fri, Mon, Sat, Sun, Thu, Tue, Wed};

    #[test]
    fn days_read_as_ranges() {
        assert_eq!(days_text(&WEEK), "every day");
        assert_eq!(days_text(&[Mon, Tue, Wed, Thu, Fri]), "Mon–Fri");
        assert_eq!(days_text(&[Sun, Sat]), "Sat, Sun");
        assert_eq!(days_text(&[Mon, Wed, Thu, Fri, Sun]), "Mon, Wed–Fri, Sun");
        assert_eq!(minutes_text(90), "1 h 30");
        assert_eq!(limit_text(0, None), "blocked");
    }
}
