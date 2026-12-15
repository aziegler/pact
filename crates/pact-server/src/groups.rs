//! Groups are shared by the household: everyone has the same ones, with the
//! same programs. What's limited stays each person's own.

use std::collections::BTreeSet;

use pact_core::{Group, Limits, OTHERS_GROUP};

/// What people share of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub apps: Vec<String>,
    pub public: bool,
}

pub fn listed(limits: &Limits) -> Vec<Listed> {
    limits
        .groups
        .iter()
        .map(|g| Listed {
            name: g.name.clone(),
            apps: g.apps.clone(),
            public: g.public,
        })
        .collect()
}

fn has(apps: &[String], app: &str) -> bool {
    apps.iter().any(|a| a.eq_ignore_ascii_case(app))
}

fn find<'a>(groups: &'a [Listed], name: &str) -> Option<&'a Listed> {
    groups.iter().find(|g| g.name == name)
}

/// Groups that changed name: gone from `old`, and new in `new` with some of
/// the same programs.
fn renames(old: &[Listed], new: &[Listed]) -> Vec<(String, String)> {
    let mut taken = BTreeSet::new();
    old.iter()
        .filter(|g| find(new, &g.name).is_none())
        .filter_map(|gone| {
            let common = |g: &Listed| gone.apps.iter().filter(|app| has(&g.apps, app)).count();
            let to = new
                .iter()
                .filter(|g| find(old, &g.name).is_none() && !taken.contains(&g.name))
                .filter(|g| common(g) > 0)
                .max_by_key(|g| common(g))?;
            taken.insert(to.name.clone());
            Some((gone.name.clone(), to.name.clone()))
        })
        .collect()
}

fn renamed<'a>(renames: &'a [(String, String)], name: &'a str) -> &'a str {
    renames
        .iter()
        .find(|(old, _)| old == name)
        .map_or(name, |(_, new)| new)
}

fn rename_in(limits: &mut Limits, renames: &[(String, String)]) {
    for group in &mut limits.groups {
        group.name = renamed(renames, &group.name).to_owned();
        for name in &mut group.break_closes {
            *name = renamed(renames, name).to_owned();
        }
    }
}

/// The groups after a change, and which were renamed by it.
#[derive(Debug)]
pub struct Change {
    pub groups: Vec<Listed>,
    pub renamed: Vec<(String, String)>,
}

impl Change {
    /// Groups of `before` that are gone, not just renamed.
    pub fn removed(&self, before: &[Listed]) -> Vec<String> {
        before
            .iter()
            .map(|g| &g.name)
            .filter(|name| find(&self.groups, renamed(&self.renamed, name)).is_none())
            .cloned()
            .collect()
    }
}

/// Brings what `new` changed since `base` to `current`, the groups as they
/// are now: changes made in between by others are kept. Groups renamed in
/// between get their new name in `new` too.
pub fn change(base: &[Listed], new: &mut Limits, current: &[Listed]) -> Change {
    let since = renames(base, current);
    let names: BTreeSet<String> = new.groups.iter().map(|g| g.name.clone()).collect();
    let since: Vec<_> = since
        .into_iter()
        .filter(|(_, to)| !names.contains(to))
        .collect();
    rename_in(new, &since);
    let mut base = base.to_vec();
    for group in &mut base {
        group.name = renamed(&since, &group.name).to_owned();
    }
    let new = listed(new);
    let by_change = renames(&base, &new);

    let mut groups: Vec<Listed> = Vec::new();
    for group in &new {
        let old_name = by_change
            .iter()
            .find(|(_, to)| *to == group.name)
            .map_or(group.name.as_str(), |(from, _)| from);
        let was = find(&base, old_name);
        let now = find(current, old_name);
        let apps = match (was, now) {
            (Some(was), Some(now)) if was.apps == now.apps => group.apps.clone(),
            // Removed by someone else since.
            (Some(_), None) => continue,
            (None, None) => group.apps.clone(),
            (was, Some(now)) => {
                let was = was.map_or(&[][..], |g| &g.apps);
                let mut apps: Vec<String> = now
                    .apps
                    .iter()
                    .filter(|app| !has(was, app) || has(&group.apps, app))
                    .cloned()
                    .collect();
                for app in &group.apps {
                    if !has(was, app) && !has(&apps, app) {
                        apps.push(app.clone());
                    }
                }
                apps
            }
        };
        let public = match (was, now) {
            (Some(was), Some(now)) if was.public == group.public => now.public,
            _ => group.public,
        };
        if !apps.is_empty() {
            groups.push(Listed {
                name: group.name.clone(),
                apps,
                public,
            });
        }
    }
    // Added by someone else since.
    for group in current {
        if find(&base, &group.name).is_none() && find(&groups, &group.name).is_none() {
            groups.push(group.clone());
        }
    }
    Change {
        groups,
        renamed: by_change,
    }
}

/// Gives `limits` the shared groups. Each keeps the limit it has here, else
/// the one in `fallback`, else it's only counted.
pub fn adopt(
    limits: &mut Limits,
    shared: &[Listed],
    renames: &[(String, String)],
    fallback: Option<&Limits>,
) {
    rename_in(limits, renames);
    let own = std::mem::take(&mut limits.groups);
    let of = |groups: &[Group], name: &str| groups.iter().find(|g| g.name == name).cloned();
    limits.groups = shared
        .iter()
        .map(|g| {
            let mut group = of(&own, &g.name)
                .or_else(|| fallback.and_then(|f| of(&f.groups, &g.name)))
                .unwrap_or_else(|| Group::unlimited(&g.name, Vec::new()));
            group.apps = g.apps.clone();
            group.public = g.public;
            group
        })
        .collect();
    let others = limits.others.is_some();
    for group in &mut limits.groups {
        group.break_closes.retain(|name| {
            if name == OTHERS_GROUP {
                others
            } else {
                find(shared, name).is_some()
            }
        });
    }
}

/// Everyone's groups put together. A program keeps the first group it's in.
pub fn together<'a>(everyone: impl Iterator<Item = &'a Limits>) -> Vec<Listed> {
    let mut all: Vec<Listed> = Vec::new();
    for group in everyone.flat_map(listed) {
        let fresh: Vec<String> = group
            .apps
            .iter()
            .filter(|app| !all.iter().any(|g| has(&g.apps, app)))
            .cloned()
            .collect();
        match all.iter_mut().find(|g| g.name == group.name) {
            Some(known) => {
                known.apps.extend(fresh);
                known.public |= group.public;
            }
            // A group can't be empty.
            None if fresh.is_empty() => all.push(group),
            None => all.push(Listed {
                name: group.name,
                apps: fresh,
                public: group.public,
            }),
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(name: &str, apps: &[&str], minutes: u32) -> Group {
        let apps = apps.iter().map(|a| a.to_string()).collect();
        Group {
            daily_minutes: minutes,
            ..Group::unlimited(name, apps)
        }
    }

    fn limits(groups: Vec<Group>) -> Limits {
        Limits {
            groups,
            ..Limits::default()
        }
    }

    fn apps<'a>(change: &'a Change, name: &str) -> &'a [String] {
        &find(&change.groups, name).unwrap().apps
    }

    #[test]
    fn a_change_from_an_old_version_keeps_what_happened_since() {
        let base = limits(vec![group("Games", &["a"], 60), group("Video", &["v"], 60)]);
        // Since: b added to Games, and a new group.
        let current = limits(vec![
            group("Games", &["a", "b"], 60),
            group("Video", &["v"], 60),
            group("Chat", &["c"], 60),
        ]);
        // The change adds x to Games and removes Video.
        let mut new = limits(vec![group("Games", &["a", "x"], 30)]);
        let change = change(&listed(&base), &mut new, &listed(&current));
        assert_eq!(apps(&change, "Games"), ["a", "b", "x"]);
        assert_eq!(apps(&change, "Chat"), ["c"]);
        assert_eq!(change.removed(&listed(&current)), ["Video"]);
    }

    #[test]
    fn renaming_keeps_each_persons_limit() {
        let before = limits(vec![group("Games", &["a", "b"], 60)]);
        let mut new = limits(vec![group("Play", &["a", "b", "c"], 60)]);
        let change = change(&listed(&before), &mut new, &listed(&before));
        assert!(change.removed(&listed(&before)).is_empty());

        let mut theirs = limits(vec![group("Games", &["a", "b"], 15)]);
        adopt(&mut theirs, &change.groups, &change.renamed, None);
        assert_eq!(theirs.groups, [group("Play", &["a", "b", "c"], 15)]);
    }

    #[test]
    fn putting_groups_together_keeps_a_program_in_one_group() {
        let one = limits(vec![group("Games", &["a"], 60)]);
        let two = limits(vec![
            group("Video", &["A", "v"], 60),
            group("Games", &["b"], 5),
        ]);
        let all = together([&one, &two].into_iter());
        assert_eq!(find(&all, "Games").unwrap().apps, ["a", "b"]);
        assert_eq!(find(&all, "Video").unwrap().apps, ["v"]);
    }
}
