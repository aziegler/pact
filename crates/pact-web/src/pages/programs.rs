//! Time per program: the one in use, and programs of groups counted whenever
//! open, sorted into their groups. Shown on Today and in History, where a
//! program in no group can be added to one.

use std::collections::{BTreeMap, BTreeSet};

use dioxus::prelude::*;
use pact_core::{Kind, Limits, OTHERS_GROUP, is_protected, kind_of};

use crate::api::{self, AppRow, Created, Saved};
use crate::names::use_names;
use crate::use_me;
use crate::util::duration;

/// How many programs in no group to show before "Show all".
const SHORT_LIST: usize = 12;

#[derive(Clone, PartialEq)]
struct Program {
    name: String,
    seconds: u64,
    days: usize,
}

/// Adds rows up per program, most used first. Under a minute is left out.
fn programs(rows: &[AppRow]) -> Vec<Program> {
    let mut seconds: BTreeMap<&str, u64> = BTreeMap::new();
    let mut days: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for row in rows {
        *seconds.entry(&row.app).or_default() += row.seconds;
        days.entry(&row.app).or_default().insert(&row.day);
    }
    let mut list: Vec<Program> = seconds
        .into_iter()
        .filter(|(_, seconds)| *seconds >= 60)
        .map(|(name, seconds)| Program {
            name: name.to_owned(),
            seconds,
            days: days.get(name).map_or(0, BTreeSet::len),
        })
        .collect();
    list.sort_by(|a, b| b.seconds.cmp(&a.seconds).then_with(|| a.name.cmp(&b.name)));
    list
}

/// Programs in each group, in the rules' order, then those in no group.
fn sorted(list: Vec<Program>, limits: &Limits) -> (Vec<(String, Vec<Program>)>, Vec<Program>) {
    let mut grouped: Vec<(String, Vec<Program>)> = limits
        .groups
        .iter()
        .map(|g| (g.name.clone(), Vec::new()))
        .collect();
    let mut loose = Vec::new();
    for program in list {
        match limits.groups.iter().position(|g| g.matches(&program.name)) {
            Some(index) => grouped[index].1.push(program),
            None => loose.push(program),
        }
    }
    grouped.retain(|(_, programs)| !programs.is_empty());
    (grouped, loose)
}

/// `rows` already filtered to the days and devices wanted. With `per_day`,
/// also shows on how many days each was used. With `add_for`, programs in no
/// group can be added to one of that person's groups.
#[component]
pub fn ProgramList(
    title: String,
    rows: Vec<AppRow>,
    limits: Limits,
    per_day: bool,
    #[props(default)] add_for: Option<i64>,
    #[props(default)] on_changed: EventHandler<()>,
) -> Element {
    let mut expanded = use_signal(|| false);
    let list = programs(&rows);
    let top = list.first().map_or(1, |p| p.seconds.max(1));
    let (grouped, loose) = sorted(list.clone(), &limits);
    let shown = if expanded() {
        loose.len()
    } else {
        SHORT_LIST.min(loose.len())
    };
    let group_names: Vec<String> = limits.groups.iter().map(|g| g.name.clone()).collect();
    let loose_title = if limits.others.is_some() {
        OTHERS_GROUP.to_owned()
    } else {
        "Not in a group".to_owned()
    };
    let loose_total: u64 = loose.iter().map(|p| p.seconds).sum();
    // A key to the icons, for the kinds there are.
    let kinds: Vec<Kind> = [Kind::Site, Kind::App, Kind::Program]
        .into_iter()
        .filter(|kind| list.iter().any(|p| kind_of(&p.name) == *kind))
        .collect();

    rsx! {
        section { class: "card",
            h2 { "{title}" }
            if kinds.len() > 1 {
                p { class: "kinds muted small",
                    for kind in kinds {
                        span { key: "{kind_label(kind)}", class: "kind-key",
                            KindIcon { kind }
                            "{kind_label(kind)}"
                        }
                    }
                }
            }
            if list.is_empty() {
                p { class: "muted", "Nothing recorded yet." }
            }
            for (group, programs) in grouped {
                div { key: "{group}", class: "program-group",
                    h3 {
                        "{group} "
                        span { class: "muted small",
                            {duration(programs.iter().map(|p| p.seconds).sum())}
                        }
                    }
                    ul { class: "programs",
                        for program in programs {
                            ProgramRow { key: "{program.name}", program, top, per_day }
                        }
                    }
                }
            }
            if !loose.is_empty() {
                div { class: "program-group",
                    h3 {
                        "{loose_title} "
                        span { class: "muted small", {duration(loose_total)} }
                    }
                    ul { class: "programs",
                        for program in loose.iter().take(shown).cloned() {
                            ProgramRow {
                                key: "{program.name}",
                                program: program.clone(),
                                top,
                                per_day,
                                add: add_for
                                    .filter(|_| !group_names.is_empty() && !is_protected(&program.name))
                                    .map(|user| (user, group_names.clone())),
                                on_changed,
                            }
                        }
                    }
                    if loose.len() > SHORT_LIST {
                        button {
                            class: "link",
                            onclick: move |_| expanded.toggle(),
                            if expanded() { "Show fewer" } else { "Show all {loose.len()}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ProgramRow(
    program: Program,
    top: u64,
    per_day: bool,
    /// Whose groups it can be added to, and their names.
    #[props(default)]
    add: Option<(i64, Vec<String>)>,
    #[props(default)] on_changed: EventHandler<()>,
) -> Element {
    let kind = kind_of(&program.name);
    let label = use_names().label(&program.name);
    // The recorded name, for a name given to it.
    let raw = (label != program.name).then(|| program.name.clone());
    rsx! {
        li { class: kind_class(kind),
            div { class: "meter-label",
                span { class: "name", title: raw.clone(),
                    KindIcon { kind }
                    "{label}"
                }
                span {
                    "{duration(program.seconds)}"
                    if per_day {
                        span { class: "muted",
                            " on {program.days} "
                            if program.days == 1 { "day" } else { "days" }
                        }
                    }
                }
            }
            div { class: "track thin",
                div {
                    class: "bar",
                    width: "{program.seconds as f64 / top as f64 * 100.0}%",
                }
            }
            if let Some((user, groups)) = add {
                AddToGroup { program: program.name.clone(), user, groups, on_changed }
            }
        }
    }
}

fn kind_class(kind: Kind) -> &'static str {
    match kind {
        Kind::Site => "site",
        Kind::App => "app",
        Kind::Program => "program",
    }
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Site => "websites",
        Kind::App => "phone apps",
        Kind::Program => "computer programs",
    }
}

/// A small globe, phone or screen, in the kind's color.
#[component]
pub fn KindIcon(kind: Kind) -> Element {
    let title = match kind {
        Kind::Site => "Website",
        Kind::App => "Phone app",
        Kind::Program => "Computer program",
    };
    rsx! {
        svg {
            class: "kind-icon {kind_class(kind)}",
            view_box: "0 0 16 16",
            width: "14",
            height: "14",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.5",
            stroke_linecap: "round",
            role: "img",
            "aria-label": title,
            title { "{title}" }
            match kind {
                Kind::Site => rsx! {
                    circle { cx: "8", cy: "8", r: "6.5" }
                    path { d: "M1.5 8h13M8 1.5c1.9 2 2.8 4.1 2.8 6.5S9.9 12.5 8 14.5C6.1 12.5 5.2 10.4 5.2 8S6.1 3.5 8 1.5z" }
                },
                Kind::App => rsx! {
                    rect { x: "4.5", y: "1.5", width: "7", height: "13", rx: "1.5" }
                    path { d: "M7 12.2h2" }
                },
                Kind::Program => rsx! {
                    rect { x: "1.5", y: "2.5", width: "13", height: "9", rx: "1" }
                    path { d: "M5.5 14.5h5M8 11.5v3" }
                },
            }
        }
    }
}

/// Adds a program to one of someone's groups: saved straight away by an
/// approver, sent as a request by a member changing their own rules.
#[component]
fn AddToGroup(
    program: String,
    user: i64,
    groups: Vec<String>,
    on_changed: EventHandler<()>,
) -> Element {
    let approver = use_me().is_approver();
    let mut open = use_signal(|| false);
    let mut chosen = use_signal(|| groups.first().cloned().unwrap_or_default());
    let mut message = use_signal(|| None::<(bool, String)>);
    let mut busy = use_signal(|| false);

    if !open() {
        return rsx! {
            div { class: "add-to-group",
                button { class: "link", onclick: move |_| open.set(true), "Add to a group…" }
                if let Some((ok, text)) = message() {
                    span { class: if ok { "success" } else { "error" }, "{text}" }
                }
            }
        };
    }
    let add = move |_| {
        let program = program.clone();
        async move {
            busy.set(true);
            let group = chosen();
            let result = async {
                let mut rules = api::config_of(user)
                    .await?
                    .ok_or_else(|| api::ApiError::Message("no rules yet".into()))?
                    .rules;
                let Some(target) = rules.limits.groups.iter_mut().find(|g| g.name == group) else {
                    return Err(api::ApiError::Message(format!("{group} no longer exists")));
                };
                if !target.matches(&program) {
                    target.apps.push(program.clone());
                }
                if approver {
                    api::put::<_, Saved>(&format!("/api/config?user={user}"), &rules).await?;
                    Ok(format!("Added to {group}."))
                } else {
                    let body = serde_json::json!({
                        "rules": rules,
                        "note": format!("Add {program} to {group}"),
                    });
                    api::post::<_, Created>("/api/requests", &body).await?;
                    Ok(format!("Asked to add it to {group}."))
                }
            }
            .await;
            busy.set(false);
            match result {
                Ok(text) => {
                    open.set(false);
                    message.set(Some((true, text)));
                    on_changed.call(());
                }
                Err(e) => message.set(Some((false, e.to_string()))),
            }
        }
    };
    rsx! {
        div { class: "add-to-group",
            select {
                onchange: move |e| chosen.set(e.value()),
                for name in groups.iter() {
                    option { key: "{name}", value: "{name}", selected: *name == chosen(), "{name}" }
                }
            }
            button { class: "primary", disabled: busy(), onclick: add,
                if approver { "Add" } else { "Ask to add" }
            }
            button { class: "link", onclick: move |_| open.set(false), "Cancel" }
            if let Some((false, text)) = message() {
                span { class: "error", "{text}" }
            }
        }
    }
}
