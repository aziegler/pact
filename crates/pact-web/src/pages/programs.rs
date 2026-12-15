//! Time per program: the one in use, and programs of groups counted whenever
//! open, sorted into their groups. Shown on Today and in History, where a
//! program in no group can be added to one.

use std::collections::{BTreeMap, BTreeSet};

use dioxus::prelude::*;
use pact_core::{Group, Kind, Limits, OTHERS_GROUP, PRIVATE_SITES, covers, is_protected, kind_of};

use crate::api::{self, AppRow, Created, Saved};
use crate::names::use_names;
use crate::use_me;
use crate::util::duration;

/// How many programs in no group to show before "Show all".
const SHORT_LIST: usize = 12;

#[derive(Clone, PartialEq)]
struct Program {
    name: String,
    group: Option<String>,
    seconds: u64,
    days: usize,
}

/// Adds rows up per program, most used first. Under a minute is left out.
fn programs(rows: &[AppRow]) -> Vec<Program> {
    // Per group too: someone else's websites are one line in each.
    let mut seconds: BTreeMap<(&str, Option<&str>), u64> = BTreeMap::new();
    let mut days: BTreeMap<(&str, Option<&str>), BTreeSet<&str>> = BTreeMap::new();
    for row in rows {
        let key = (row.app.as_str(), row.group.as_deref());
        *seconds.entry(key).or_default() += row.seconds;
        days.entry(key).or_default().insert(&row.day);
    }
    let mut list: Vec<Program> = seconds
        .into_iter()
        .filter(|(_, seconds)| *seconds >= 60)
        .map(|(key, seconds)| Program {
            name: key.0.to_owned(),
            group: key.1.map(str::to_owned),
            seconds,
            days: days.get(&key).map_or(0, BTreeSet::len),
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
        let index = program
            .group
            .as_ref()
            .and_then(|name| limits.groups.iter().position(|g| &g.name == name));
        match index {
            Some(index) => grouped[index].1.push(program),
            None => loose.push(program),
        }
    }
    grouped.retain(|(_, programs)| !programs.is_empty());
    (grouped, loose)
}

/// `rows` already filtered to the days and devices wanted. With `per_day`,
/// also shows on how many days each was used. With `add_for`, each has a menu
/// to put it in a group, through that person's rules.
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
    let groups = limits.groups.clone();
    let mine = add_for == Some(use_me().id);
    let any_hidden = list.iter().any(|p| p.name == PRIVATE_SITES);
    let loose_title = if limits.others.is_some() {
        OTHERS_GROUP.to_owned()
    } else {
        "Not in a group".to_owned()
    };
    let loose_total: u64 = loose.iter().map(|p| p.seconds).sum();
    // A key to the icons, for the kinds there are.
    let kinds: Vec<Kind> = [Kind::Site, Kind::App, Kind::Program]
        .into_iter()
        .filter(|kind| list.iter().any(|p| kind_shown(&p.name) == *kind))
        .collect();

    let kinds_have_sites = kinds.contains(&Kind::Site);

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
            if mine && kinds_have_sites {
                p { class: "muted small", "Only you see the names of your websites, except in public groups." }
            } else if any_hidden {
                p { class: "muted small", "Website names are private: only their time shows, except in public groups." }
            }
            for (group , programs) in grouped {
                div { key: "{group}", class: "program-group",
                    h3 {
                        "{group} "
                        span { class: "muted small",
                            {duration(programs.iter().map(|p| p.seconds).sum())}
                        }
                    }
                    ul { class: "programs",
                        for program in programs {
                            ProgramRow {
                                key: "{program.name}",
                                program,
                                top,
                                per_day,
                                add: add_for.map(|user| (user, groups.clone())),
                                current: group.clone(),
                                on_changed,
                            }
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
                                    .filter(|_| !is_protected(&program.name))
                                    .map(|user| (user, groups.clone())),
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
    /// Through whose rules it can change groups, and the groups.
    #[props(default)]
    add: Option<(i64, Vec<Group>)>,
    /// The group it's in.
    #[props(default)]
    current: Option<String>,
    #[props(default)] on_changed: EventHandler<()>,
) -> Element {
    let kind = kind_shown(&program.name);
    let hidden = program.name == PRIVATE_SITES;
    let label = if hidden {
        "Websites".to_owned()
    } else {
        use_names().label(&program.name)
    };
    // The recorded name, for a name given to it.
    let raw = (!hidden && label != program.name).then(|| program.name.clone());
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
            if let Some((user, groups)) = add.filter(|_| !hidden) {
                GroupMenu { program: program.name.clone(), user, groups, current, on_changed }
            }
        }
    }
}

fn kind_shown(name: &str) -> Kind {
    if name == PRIVATE_SITES {
        Kind::Site
    } else {
        kind_of(name)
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

/// The menu's choices besides the groups; no group can have these names.
const NEW_GROUP: &str = "\u{1f}new";
const NO_GROUP: &str = "\u{1f}none";

/// Puts `program` in the group `to`, or in none, taking it out of the
/// others. A group that doesn't exist yet is made, without a limit.
fn put_in_group(limits: &mut Limits, program: &str, to: Option<&str>) -> Result<(), String> {
    for group in &mut limits.groups {
        if Some(group.name.as_str()) == to || !group.matches(program) {
            continue;
        }
        group.apps.retain(|app| !covers(app, program));
        if group.apps.is_empty() {
            return Err(format!(
                "It's the only program in {}: remove that group under Rules instead.",
                group.name
            ));
        }
    }
    let Some(to) = to else {
        return Ok(());
    };
    match limits.groups.iter_mut().find(|g| g.name == to) {
        Some(group) if group.matches(program) => {}
        Some(group) => group.apps.push(program.to_owned()),
        None => limits
            .groups
            .push(Group::unlimited(to, vec![program.to_owned()])),
    }
    Ok(())
}

/// A menu that puts a program in a group as soon as one is chosen: saved
/// straight away by an approver, sent as a request by a member changing
/// their own rules. Groups are shared, so it's for everyone. Except one's
/// own websites: those are sorted for oneself alone, without asking, unless
/// the group is public or has no limit.
#[component]
fn GroupMenu(
    program: String,
    user: i64,
    groups: Vec<Group>,
    /// The group it's in now.
    current: Option<String>,
    on_changed: EventHandler<()>,
) -> Element {
    let me = use_me();
    let approver = me.is_approver();
    // One of the person's own websites that the rules don't place.
    let own_site = user == me.id
        && kind_of(&program) == Kind::Site
        && !groups.iter().any(|g| g.matches(&program));
    let sorts_alone = move |g: &Group| own_site && !g.public && (approver || g.takes_own_sites());
    let alone: BTreeSet<String> = groups
        .iter()
        .filter(|g| sorts_alone(g))
        .map(|g| g.name.clone())
        .collect();
    let names = use_names();
    let mut naming = use_signal(|| false);
    let mut new_name = use_signal(String::new);
    let mut message = use_signal(|| None::<(bool, String)>);
    let mut busy = use_signal(|| false);
    // Rebuilds the menu after a choice, so it shows its title again.
    let mut round = use_signal(|| 0u32);

    let label = names.label(&program);
    let save = use_callback(move |to: Option<String>| {
        let program = program.clone();
        let label = label.clone();
        let alone = match &to {
            Some(name) => alone.contains(name),
            None => own_site,
        };
        spawn(async move {
            busy.set(true);
            let result: api::ApiResult<String> = async {
                if alone {
                    let body = serde_json::json!({ "site": program, "group": to });
                    api::put::<_, ()>("/api/my-sites", &body).await?;
                    return Ok(match &to {
                        Some(group) => format!("Moved {label} to {group}, for you only."),
                        None => format!("Moved {label} out of its group."),
                    });
                }
                let (base, mut rules) = match api::config_of(user).await? {
                    Some(c) => (format!("&base={}", c.version), c.rules),
                    None => (String::new(), super::rules::starting_rules()),
                };
                put_in_group(&mut rules.limits, &program, to.as_deref())
                    .map_err(api::ApiError::Message)?;
                let what = match &to {
                    Some(group) => format!("{label} to {group}"),
                    None => format!("{label} out of its group"),
                };
                if approver {
                    let path = format!("/api/config?user={user}{base}");
                    api::put::<_, Saved>(&path, &rules).await?;
                    Ok(format!("Moved {what}."))
                } else {
                    let body = serde_json::json!({
                        "rules": rules,
                        "note": format!("Move {what}"),
                    });
                    api::post::<_, Created>("/api/requests", &body).await?;
                    Ok(format!("Asked to move {what}."))
                }
            }
            .await;
            busy.set(false);
            match result {
                Ok(text) => {
                    naming.set(false);
                    new_name.set(String::new());
                    message.set(Some((true, text)));
                    if approver || alone {
                        on_changed.call(());
                    }
                }
                Err(e) => message.set(Some((false, e.to_string()))),
            }
        });
    });
    let title = match (&current, approver || own_site) {
        (Some(_), true) => "Move…",
        (Some(_), false) => "Ask to move…",
        (None, true) => "Add to a group…",
        (None, false) => "Ask to add to a group…",
    };
    // Name, and what the menu says: a member asks for the groups they can't
    // sort a website into themselves.
    let others: Vec<(String, String)> = groups
        .iter()
        .filter(|g| Some(&g.name) != current.as_ref())
        .map(|g| {
            let text = if own_site && !sorts_alone(g) {
                if approver {
                    format!("{} (for everyone)", g.name)
                } else {
                    format!("{} (ask, showing its name)", g.name)
                }
            } else {
                g.name.clone()
            };
            (g.name.clone(), text)
        })
        .collect();
    rsx! {
        div { class: "add-to-group",
            if naming() {
                form {
                    onsubmit: move |e: FormEvent| {
                        e.prevent_default();
                        let name = new_name().trim().to_owned();
                        if !name.is_empty() {
                            save.call(Some(name));
                        }
                    },
                    input {
                        placeholder: "Name of the new group",
                        "aria-label": "Name of the new group",
                        autofocus: true,
                        value: "{new_name}",
                        oninput: move |e| new_name.set(e.value()),
                    }
                    button {
                        class: "primary",
                        disabled: busy() || new_name().trim().is_empty(),
                        if approver { "Create" } else { "Ask" }
                    }
                    button { r#type: "button", class: "link", onclick: move |_| naming.set(false), "Cancel" }
                }
            } else {
                // A keyed list of one: a new key is a new menu.
                for key in [round()] {
                    select {
                        key: "{key}",
                        "aria-label": title,
                        disabled: busy(),
                        onchange: move |e| {
                            round += 1;
                            message.set(None);
                            match e.value().as_str() {
                                "" => {}
                                NEW_GROUP => naming.set(true),
                                NO_GROUP => save.call(None),
                                name => save.call(Some(name.to_owned())),
                            }
                        },
                        option { value: "", selected: true, "{title}" }
                        for (name, text) in others.iter() {
                            option { key: "{name}", value: "{name}", "{text}" }
                        }
                        // A new group is for everyone, so its name would show.
                        if !own_site {
                            option { value: NEW_GROUP, "New group…" }
                        }
                        if current.is_some() {
                            option { value: NO_GROUP, "No group" }
                        }
                    }
                }
            }
            if let Some((ok, text)) = message() {
                span { class: if ok { "success small" } else { "error small" }, "{text}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_in_one_group_at_a_time() {
        let mut limits = Limits::default();
        put_in_group(&mut limits, "a.exe", Some("Games")).unwrap();
        put_in_group(&mut limits, "b.exe", Some("Games")).unwrap();
        assert!(limits.groups[0].is_unlimited());

        put_in_group(&mut limits, "B.exe", Some("Video")).unwrap();
        assert_eq!(limits.groups[0].apps, ["a.exe"]);
        assert_eq!(limits.groups[1].apps, ["B.exe"]);

        // Choosing the group it's in changes nothing.
        let before = limits.clone();
        put_in_group(&mut limits, "a.exe", Some("Games")).unwrap();
        assert_eq!(limits, before);

        // A group can't be left empty.
        assert!(put_in_group(&mut limits, "a.exe", None).is_err());
    }
}
