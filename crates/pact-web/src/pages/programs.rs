//! Time per program: the one in use, and programs of groups counted whenever
//! open. Shown on Today and in History.

use std::collections::{BTreeMap, BTreeSet};

use dioxus::prelude::*;
use pact_core::Group;

use crate::api::AppRow;
use crate::util::duration;

/// How many to show before "Show all".
const SHORT_LIST: usize = 12;

#[derive(Clone, PartialEq)]
struct Program {
    name: String,
    seconds: u64,
    days: usize,
    group: Option<String>,
}

/// Adds rows up per program, most used first.
fn programs(rows: &[AppRow], groups: &[Group]) -> Vec<Program> {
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
            group: groups
                .iter()
                .find(|g| g.matches(name))
                .map(|g| g.name.clone()),
        })
        .collect();
    list.sort_by(|a, b| b.seconds.cmp(&a.seconds).then_with(|| a.name.cmp(&b.name)));
    list
}

/// `rows` already filtered to the days and devices wanted. With `per_day`,
/// also shows on how many days each was used.
#[component]
pub fn ProgramList(title: String, rows: Vec<AppRow>, groups: Vec<Group>, per_day: bool) -> Element {
    let mut expanded = use_signal(|| false);
    let list = programs(&rows, &groups);
    let top = list.first().map_or(1, |p| p.seconds.max(1));
    let shown = if expanded() {
        list.len()
    } else {
        SHORT_LIST.min(list.len())
    };

    rsx! {
        section { class: "card",
            h2 { "{title}" }
            if list.is_empty() {
                p { class: "muted", "Nothing recorded yet." }
            }
            ul { class: "programs",
                for program in list.iter().take(shown).cloned() {
                    li { key: "{program.name}",
                        div { class: "meter-label",
                            span {
                                span { class: "name", "{program.name}" }
                                if let Some(group) = &program.group {
                                    " "
                                    span { class: "chip", "{group}" }
                                }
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
                    }
                }
            }
            if list.len() > SHORT_LIST {
                button {
                    class: "link",
                    onclick: move |_| expanded.toggle(),
                    if expanded() { "Show fewer" } else { "Show all {list.len()}" }
                }
            }
        }
    }
}
