//! Daily time budgets for groups of apps: what counts, when to warn, and when
//! the apps have to close.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Days, NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};

use crate::schedule::{ConfigError, hhmm};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub groups: Vec<Group>,
    /// When a new budget day begins. Later than midnight, so playing past
    /// midnight doesn't start a fresh day.
    #[serde(with = "hhmm")]
    pub day_starts: NaiveTime,
    /// For `foreground` groups, time stops counting after this long without
    /// keyboard or mouse input.
    pub idle_minutes: u32,
    /// One budget for every program in no group. Left out when unset, so
    /// rules without it read the same as before it existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub others: Option<Others>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            groups: Vec::new(),
            day_starts: NaiveTime::from_hms_opt(4, 0, 0).expect("valid time"),
            idle_minutes: 5,
            others: None,
        }
    }
}

/// The name the budget for programs in no group is counted under.
pub const OTHERS_GROUP: &str = "Other programs";

/// "More time" under this name moves night mode later: the minutes delay
/// the night that starts on that day. No group may be called this.
pub const NIGHT_DELAY: &str = "Night mode";

/// A budget for programs in no group, counted while on screen. Once it's
/// used up, whichever of them comes to the front is closed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Others {
    pub daily_minutes: u32,
    #[serde(default = "default_warn_minutes")]
    pub warn_minutes: Vec<u32>,
    #[serde(default)]
    pub grace_minutes: u32,
    /// Programs that never count, such as a terminal or the file manager.
    #[serde(default)]
    pub allowed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub name: String,
    /// Program file names, such as `"League of Legends.exe"`. Case doesn't matter.
    pub apps: Vec<String>,
    /// 0 blocks the group entirely.
    pub daily_minutes: u32,
    #[serde(default)]
    pub counting: Counting,
    #[serde(default = "default_warn_minutes")]
    pub warn_minutes: Vec<u32>,
    /// Extra minutes of use after the limit before the apps are closed, such
    /// as time to finish a match.
    #[serde(default)]
    pub grace_minutes: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Counting {
    /// While one of the apps is on screen and someone is using the PC. Right
    /// for most apps.
    #[default]
    Foreground,
    /// Whenever one of the apps is running. Right for things watched without
    /// touching the keyboard, which `foreground` would count as idle.
    Running,
}

/// Programs that must never be closed, because Windows, the Linux desktop or
/// Pact needs them. They're never in a group, and never count as other
/// programs.
const PROTECTED_APPS: &[&str] = &[
    // Windows
    "csrss.exe",
    "dwm.exe",
    "explorer.exe",
    "lockapp.exe",
    "logonui.exe",
    "lsass.exe",
    "pact-helper.exe",
    "pact-service.exe",
    "pact-setup.exe",
    "pact-user.exe",
    "searchhost.exe",
    "services.exe",
    "shellexperiencehost.exe",
    "smss.exe",
    "startmenuexperiencehost.exe",
    "svchost.exe",
    "system",
    "wininit.exe",
    "winlogon.exe",
    // Linux desktops
    "cinnamon",
    "gnome-shell",
    "i3",
    "i3bar",
    "i3lock",
    "nemo-desktop",
    "pact-linux",
    "plasmashell",
    "xfce4-panel",
    "xfdesktop",
    "xorg",
    "xss-lock",
];

/// Whether Pact must leave a program alone.
pub fn is_protected(exe: &str) -> bool {
    PROTECTED_APPS.contains(&exe.to_lowercase().as_str())
}

fn default_warn_minutes() -> Vec<u32> {
    vec![15, 5]
}

impl Limits {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(1..=60).contains(&self.idle_minutes) {
            return Err(ConfigError::IdleOutOfRange(self.idle_minutes));
        }
        let mut names = BTreeSet::new();
        for group in &self.groups {
            if group.name.trim().is_empty() {
                return Err(ConfigError::EmptyGroupName);
            }
            if group.name == OTHERS_GROUP || group.name == NIGHT_DELAY {
                return Err(ConfigError::ReservedGroupName(group.name.clone()));
            }
            if !names.insert(group.name.as_str()) {
                return Err(ConfigError::DuplicateGroup(group.name.clone()));
            }
            if group.apps.is_empty() || group.apps.iter().any(|app| app.trim().is_empty()) {
                return Err(ConfigError::NoApps(group.name.clone()));
            }
            if let Some(app) = group.apps.iter().find(|app| is_protected(app)) {
                return Err(ConfigError::ProtectedApp(app.clone()));
            }
            if group.daily_minutes > 24 * 60 {
                return Err(ConfigError::DailyOutOfRange(group.daily_minutes));
            }
            if group.grace_minutes > 120 {
                return Err(ConfigError::GraceOutOfRange(group.grace_minutes));
            }
            if let Some(&m) = group.warn_minutes.iter().find(|m| !(1..=120).contains(*m)) {
                return Err(ConfigError::WarnOutOfRange(m));
            }
        }
        if let Some(others) = &self.others {
            if others.daily_minutes > 24 * 60 {
                return Err(ConfigError::DailyOutOfRange(others.daily_minutes));
            }
            if others.grace_minutes > 120 {
                return Err(ConfigError::GraceOutOfRange(others.grace_minutes));
            }
            if let Some(&m) = others.warn_minutes.iter().find(|m| !(1..=120).contains(*m)) {
                return Err(ConfigError::WarnOutOfRange(m));
            }
            if others.allowed.iter().any(|app| app.trim().is_empty()) {
                return Err(ConfigError::NoApps(OTHERS_GROUP.into()));
            }
        }
        Ok(())
    }

    /// The group a program belongs to, if any.
    pub fn group_of(&self, exe: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.matches(exe))
    }

    /// Whether time on `exe` counts as other programs: in no group, not
    /// allowed, and not something Pact must leave alone.
    pub fn counts_as_other(&self, exe: &str) -> bool {
        let Some(others) = &self.others else {
            return false;
        };
        !exe.is_empty()
            && !is_protected(exe)
            && self.group_of(exe).is_none()
            && !others
                .allowed
                .iter()
                .any(|app| crate::site::covers(app, exe))
    }

    /// Every budget: the groups, then other programs if they have one. The
    /// latter matches no program by name.
    pub fn budgets(&self) -> Vec<Group> {
        let mut all = self.groups.clone();
        if let Some(others) = &self.others {
            all.push(Group {
                name: OTHERS_GROUP.into(),
                apps: Vec::new(),
                daily_minutes: others.daily_minutes,
                counting: Counting::Foreground,
                warn_minutes: others.warn_minutes.clone(),
                grace_minutes: others.grace_minutes,
            });
        }
        all
    }

    /// The budget day that `now` belongs to.
    pub fn day_of(&self, now: NaiveDateTime) -> NaiveDate {
        if now.time() < self.day_starts {
            now.date()
                .checked_sub_days(Days::new(1))
                .unwrap_or(now.date())
        } else {
            now.date()
        }
    }
}

impl Group {
    /// Whether a program file name, or a site, belongs to this group. A
    /// site in the group also covers its subdomains.
    pub fn matches(&self, exe: &str) -> bool {
        self.apps.iter().any(|app| crate::site::covers(app, exe))
    }

    fn limit_seconds(&self) -> u64 {
        u64::from(self.daily_minutes) * 60
    }

    fn close_seconds(&self) -> u64 {
        u64::from(self.daily_minutes + self.grace_minutes) * 60
    }
}

/// Different programs kept per day; the server accepts no more.
pub const MAX_APPS_PER_DAY: usize = 200;
pub const MAX_APP_NAME: usize = 120;
/// Where programs beyond the limit are counted.
pub const OTHER_APPS: &str = "(other programs)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    Warning { group: String, minutes_left: u32 },
    LimitReached { group: String, grace_minutes: u32 },
}

/// One day's usage, and which notices that day has already given, so a
/// restart doesn't repeat them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    pub day: NaiveDate,
    /// Seconds used per group name, on this device.
    pub seconds: BTreeMap<String, u64>,
    /// Seconds the other devices used on the same day, per group, as the
    /// server last said. Budgets are shared, so they count too.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub others: BTreeMap<String, u64>,
    /// Extra seconds granted for this day, per group ("more time").
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, u64>,
    /// Seconds taken away for this day, per group ("less time").
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub less: BTreeMap<String, u64>,
    /// Seconds per program on this device: the one in use, and those of
    /// groups counted whenever open.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub apps: BTreeMap<String, u64>,
    /// The smallest warning threshold given per group.
    #[serde(default)]
    warned: BTreeMap<String, u32>,
    /// Groups already told their limit is reached.
    #[serde(default)]
    announced: BTreeSet<String>,
    /// How often the day was recounted under new rules. Totals may then
    /// go down, which is otherwise a sign of a reset count.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub recounts: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Default, PartialEq)]
pub struct Review {
    pub notices: Vec<Notice>,
    /// Groups whose apps must be closed now, and on every later launch today.
    pub closed: Vec<String>,
}

impl Ledger {
    pub fn new(day: NaiveDate) -> Self {
        Ledger {
            day,
            seconds: BTreeMap::new(),
            others: BTreeMap::new(),
            extra: BTreeMap::new(),
            less: BTreeMap::new(),
            apps: BTreeMap::new(),
            warned: BTreeMap::new(),
            announced: BTreeSet::new(),
            recounts: 0,
        }
    }

    /// Moves to `day` if it's a different day, returning the finished one.
    pub fn roll_to(&mut self, day: NaiveDate) -> Option<Ledger> {
        if day == self.day {
            return None;
        }
        Some(std::mem::replace(self, Ledger::new(day)))
    }

    pub fn add(&mut self, group: &str, seconds: u64) {
        if seconds > 0 {
            *self.seconds.entry(group.to_owned()).or_default() += seconds;
        }
    }

    /// Counts time for a program. Past [`MAX_APPS_PER_DAY`] different ones,
    /// the rest go under [`OTHER_APPS`], so a day can't grow without bound.
    pub fn add_app(&mut self, app: &str, seconds: u64) {
        if seconds == 0 || app.is_empty() {
            return;
        }
        let name: String = app.chars().take(MAX_APP_NAME).collect();
        let key = if self.apps.contains_key(&name) || self.apps.len() < MAX_APPS_PER_DAY - 1 {
            name
        } else {
            OTHER_APPS.to_owned()
        };
        *self.apps.entry(key).or_default() += seconds;
    }

    /// Recounts the day's budgets from the time per program, under `limits`:
    /// when the rules change, the whole day counts under the new groups. A
    /// program added to Games today brings its earlier time with it.
    ///
    /// Groups counted whenever open keep their own count, since programs
    /// running side by side would otherwise count twice. Budgets the new
    /// rules dropped go to zero, so the server's copy follows.
    pub fn regroup(&mut self, limits: &Limits) {
        // Days recorded before programs were counted have nothing to go by.
        if self.apps.is_empty() {
            return;
        }
        self.recounts += 1;
        let mut recounted: BTreeMap<String, u64> = BTreeMap::new();
        for group in limits
            .groups
            .iter()
            .filter(|g| g.counting == Counting::Foreground)
        {
            let total = self
                .apps
                .iter()
                .filter(|(app, _)| group.matches(app))
                .map(|(_, seconds)| *seconds)
                .sum();
            recounted.insert(group.name.clone(), total);
        }
        if limits.others.is_some() {
            let total = self
                .apps
                .iter()
                .filter(|(app, _)| limits.counts_as_other(app))
                .map(|(_, seconds)| *seconds)
                .sum();
            recounted.insert(OTHERS_GROUP.to_owned(), total);
        }
        let running: BTreeSet<&str> = limits
            .groups
            .iter()
            .filter(|g| g.counting == Counting::Running)
            .map(|g| g.name.as_str())
            .collect();
        for (group, seconds) in self.seconds.iter_mut() {
            if !running.contains(group.as_str()) {
                *seconds = recounted.remove(group).unwrap_or(0);
            }
        }
        for (group, seconds) in recounted {
            if seconds > 0 {
                self.seconds.insert(group, seconds);
            }
        }
    }

    /// This device's and the other devices' time together.
    pub fn used(&self, group: &str) -> u64 {
        self.own(group) + self.others.get(group).copied().unwrap_or(0)
    }

    /// Extra seconds granted today for `group`.
    pub fn extra(&self, group: &str) -> u64 {
        self.extra.get(group).copied().unwrap_or(0)
    }

    /// Takes the extra time granted today. A group given more time after
    /// its limit was reached is warned and announced afresh.
    pub fn set_extra(&mut self, extra: BTreeMap<String, u64>) {
        for (group, &seconds) in &extra {
            if seconds > self.extra(group) {
                self.announced.remove(group);
                self.warned.remove(group);
            }
        }
        self.extra = extra;
    }

    /// Seconds taken away today for `group`.
    pub fn less(&self, group: &str) -> u64 {
        self.less.get(group).copied().unwrap_or(0)
    }

    /// Takes the time taken away today. Less time can bring the limit
    /// closer: warnings and the limit are given again from there.
    pub fn set_less(&mut self, less: BTreeMap<String, u64>) {
        for (group, &seconds) in &less {
            if seconds > self.less(group) {
                self.warned.remove(group);
            }
        }
        self.less = less;
    }

    /// This device's time only.
    pub fn own(&self, group: &str) -> u64 {
        self.seconds.get(group).copied().unwrap_or(0)
    }

    /// Decides what to say and what to close. Notices only go to groups in
    /// use right now, so nobody is warned about an app they haven't opened.
    pub fn review(&mut self, limits: &Limits, active: &BTreeSet<String>) -> Review {
        let mut review = Review::default();
        for group in &limits.budgets() {
            let used = self.used(&group.name);
            let in_use = active.contains(&group.name);
            let extra = self.extra(&group.name);
            let less = self.less(&group.name);
            // Today's limit, with time given and taken away.
            let limit = (group.limit_seconds() + extra).saturating_sub(less);
            // Time to finish comes once, after the daily limit, and counts as
            // used. More time extends the day from the limit: it doesn't add
            // another time to finish, and never ends sooner than the first.
            // Less time brings both closer.
            let close = group
                .close_seconds()
                .saturating_sub(less.saturating_sub(extra))
                .max(limit);

            if used >= limit {
                if in_use && self.announced.insert(group.name.clone()) {
                    review.notices.push(Notice::LimitReached {
                        group: group.name.clone(),
                        grace_minutes: u32::try_from(close.saturating_sub(used).div_ceil(60))
                            .unwrap_or(u32::MAX),
                    });
                }
                if used >= close {
                    review.closed.push(group.name.clone());
                }
                continue;
            }

            if !in_use {
                continue;
            }
            let remaining = limit - used;
            let Some(threshold) = group
                .warn_minutes
                .iter()
                .copied()
                .filter(|&minutes| u64::from(minutes) * 60 >= remaining)
                .min()
            else {
                continue;
            };
            if self
                .warned
                .get(&group.name)
                .is_some_and(|&given| threshold >= given)
            {
                continue;
            }
            self.warned.insert(group.name.clone(), threshold);
            review.notices.push(Notice::Warning {
                group: group.name.clone(),
                minutes_left: u32::try_from(remaining.div_ceil(60)).unwrap_or(u32::MAX),
            });
        }
        review
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(name: &str, daily_minutes: u32, grace_minutes: u32) -> Group {
        Group {
            name: name.into(),
            apps: vec!["Game.exe".into()],
            daily_minutes,
            counting: Counting::Foreground,
            warn_minutes: vec![15, 5],
            grace_minutes,
        }
    }

    fn limits(groups: Vec<Group>) -> Limits {
        Limits {
            groups,
            ..Limits::default()
        }
    }

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, d).unwrap()
    }

    fn active(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    fn minutes(m: u64) -> u64 {
        m * 60
    }

    #[test]
    fn matching_ignores_case_and_needs_the_whole_name() {
        let g = group("Games", 60, 0);
        assert!(g.matches("game.EXE"));
        assert!(!g.matches("Game.exe.bak"));
        assert!(!g.matches("OtherGame.exe"));
    }

    #[test]
    fn day_starts_at_the_configured_time() {
        let l = limits(vec![]);
        let at = |d, h| day(d).and_hms_opt(h, 0, 0).unwrap();
        assert_eq!(l.day_of(at(5, 3)), day(4));
        assert_eq!(l.day_of(at(5, 4)), day(5));
        assert_eq!(l.day_of(at(5, 23)), day(5));
    }

    #[test]
    fn rolling_to_a_new_day_returns_the_old_one_and_starts_fresh() {
        let mut ledger = Ledger::new(day(4));
        ledger.add("Games", 100);
        assert_eq!(ledger.roll_to(day(4)), None);
        let finished = ledger.roll_to(day(5)).unwrap();
        assert_eq!(finished.used("Games"), 100);
        assert_eq!(ledger.day, day(5));
        assert_eq!(ledger.used("Games"), 0);
    }

    #[test]
    fn warnings_fire_once_each_and_only_while_in_use() {
        let l = limits(vec![group("Games", 60, 0)]);
        let mut ledger = Ledger::new(day(4));
        let games = active(&["Games"]);

        ledger.add("Games", minutes(44));
        assert_eq!(ledger.review(&l, &games), Review::default());

        ledger.add("Games", minutes(1));
        // In the warning zone but not in use: nothing, and nothing is spent.
        assert_eq!(ledger.review(&l, &active(&[])), Review::default());
        assert_eq!(
            ledger.review(&l, &games).notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 15
            }]
        );
        assert_eq!(ledger.review(&l, &games), Review::default());

        ledger.add("Games", minutes(10) + 30);
        assert_eq!(
            ledger.review(&l, &games).notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 5
            }]
        );
        assert_eq!(ledger.review(&l, &games), Review::default());
    }

    #[test]
    fn grace_gives_extra_time_before_closing() {
        let l = limits(vec![group("Games", 60, 30)]);
        let mut ledger = Ledger::new(day(4));
        let games = active(&["Games"]);
        ledger.add("Games", minutes(56));
        ledger.review(&l, &games);

        ledger.add("Games", minutes(4));
        let review = ledger.review(&l, &games);
        assert_eq!(
            review.notices,
            vec![Notice::LimitReached {
                group: "Games".into(),
                grace_minutes: 30
            }]
        );
        assert!(review.closed.is_empty());

        ledger.add("Games", minutes(29));
        assert_eq!(ledger.review(&l, &games), Review::default());

        ledger.add("Games", minutes(1));
        let review = ledger.review(&l, &games);
        assert!(review.notices.is_empty(), "announced only once");
        assert_eq!(review.closed, vec!["Games".to_owned()]);
    }

    #[test]
    fn closing_continues_even_when_not_in_use() {
        let l = limits(vec![group("Games", 10, 0)]);
        let mut ledger = Ledger::new(day(4));
        ledger.add("Games", minutes(10));
        assert_eq!(
            ledger.review(&l, &active(&[])).closed,
            vec!["Games".to_owned()]
        );
    }

    #[test]
    fn zero_minutes_blocks_from_the_start() {
        let l = limits(vec![group("Games", 0, 0)]);
        let mut ledger = Ledger::new(day(4));
        let review = ledger.review(&l, &active(&["Games"]));
        assert_eq!(review.closed, vec!["Games".to_owned()]);
        assert_eq!(review.notices.len(), 1);
    }

    #[test]
    fn opening_late_in_the_budget_gives_one_warning_with_the_real_time_left() {
        let l = limits(vec![group("Games", 60, 0)]);
        let mut ledger = Ledger::new(day(4));
        ledger.add("Games", minutes(57) + 30);
        assert_eq!(
            ledger.review(&l, &active(&["Games"])).notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 3
            }]
        );
        assert_eq!(ledger.review(&l, &active(&["Games"])), Review::default());
    }

    #[test]
    fn notices_given_survive_saving_and_loading() {
        let l = limits(vec![group("Games", 60, 0)]);
        let mut ledger = Ledger::new(day(4));
        ledger.add("Games", minutes(50));
        assert_eq!(ledger.review(&l, &active(&["Games"])).notices.len(), 1);

        let json = serde_json::to_string(&ledger).unwrap();
        let mut loaded: Ledger = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded, ledger);
        assert_eq!(loaded.review(&l, &active(&["Games"])), Review::default());
    }

    #[test]
    fn groups_are_independent() {
        let l = limits(vec![group("Games", 60, 0), group("Video", 10, 0)]);
        let mut ledger = Ledger::new(day(4));
        ledger.add("Video", minutes(10));
        let review = ledger.review(&l, &active(&["Games"]));
        assert_eq!(review.closed, vec!["Video".to_owned()]);
        assert!(review.notices.is_empty());
    }

    #[test]
    fn validation_rejects_bad_groups() {
        assert_eq!(limits(vec![group("Games", 60, 0)]).validate(), Ok(()));
        assert_eq!(
            limits(vec![group("Games", 60, 0), group("Games", 30, 0)]).validate(),
            Err(ConfigError::DuplicateGroup("Games".into()))
        );
        assert_eq!(
            limits(vec![group(" ", 60, 0)]).validate(),
            Err(ConfigError::EmptyGroupName)
        );
        let mut g = group("Games", 60, 0);
        g.apps.clear();
        assert_eq!(
            limits(vec![g]).validate(),
            Err(ConfigError::NoApps("Games".into()))
        );
        assert_eq!(
            limits(vec![group("Games", 1441, 0)]).validate(),
            Err(ConfigError::DailyOutOfRange(1441))
        );
        assert_eq!(
            limits(vec![group("Games", 60, 121)]).validate(),
            Err(ConfigError::GraceOutOfRange(121))
        );
        let mut g = group("Games", 60, 0);
        g.apps.push("Explorer.EXE".into());
        assert_eq!(
            limits(vec![g]).validate(),
            Err(ConfigError::ProtectedApp("Explorer.EXE".into()))
        );
        let mut l = limits(vec![]);
        l.idle_minutes = 0;
        assert_eq!(l.validate(), Err(ConfigError::IdleOutOfRange(0)));
    }

    #[test]
    fn json_fills_in_defaults() {
        let json = r#"{"groups": [{"name": "Video", "apps": ["vlc.exe"],
            "daily_minutes": 90, "counting": "running"}]}"#;
        let l: Limits = serde_json::from_str(json).unwrap();
        assert_eq!(l.day_starts, NaiveTime::from_hms_opt(4, 0, 0).unwrap());
        assert_eq!(l.idle_minutes, 5);
        assert_eq!(l.groups[0].counting, Counting::Running);
        assert_eq!(l.groups[0].warn_minutes, vec![15, 5]);
        assert_eq!(l.groups[0].grace_minutes, 0);
    }

    #[test]
    fn other_devices_time_counts_against_the_budget() {
        let limits = Limits {
            groups: vec![group("Games", 60, 0)],
            ..Limits::default()
        };
        let active = BTreeSet::from(["Games".to_owned()]);
        let mut ledger = Ledger::new(NaiveDate::from_ymd_opt(2026, 12, 4).unwrap());
        ledger.add("Games", 20 * 60);
        assert!(ledger.review(&limits, &active).closed.is_empty());
        ledger.others.insert("Games".into(), 40 * 60);
        assert_eq!(ledger.own("Games"), 20 * 60);
        assert_eq!(ledger.used("Games"), 60 * 60);
        assert_eq!(ledger.review(&limits, &active).closed, ["Games"]);
    }

    #[test]
    fn programs_are_counted_and_capped() {
        let mut ledger = Ledger::new(NaiveDate::from_ymd_opt(2026, 12, 4).unwrap());
        ledger.add_app("firefox", 2);
        ledger.add_app("firefox", 3);
        ledger.add_app("", 9);
        assert_eq!(ledger.apps["firefox"], 5);
        for i in 0..MAX_APPS_PER_DAY + 10 {
            ledger.add_app(&format!("app{i}"), 1);
        }
        assert_eq!(ledger.apps.len(), MAX_APPS_PER_DAY);
        assert!(ledger.apps[OTHER_APPS] >= 10);
        // Known ones keep counting under their own name.
        ledger.add_app("firefox", 1);
        assert_eq!(ledger.apps["firefox"], 6);
    }

    #[test]
    fn rule_changes_recount_the_whole_day() {
        let mut ledger = Ledger::new(day(1));
        // League counted under other programs, before it joined Games.
        ledger.add_app("League.exe", minutes(9));
        ledger.add_app("Game.exe", minutes(20));
        ledger.add_app("firefox.exe", minutes(10));
        ledger.add_app("explorer.exe", minutes(5));
        ledger.add("Games", minutes(20));
        ledger.add(OTHERS_GROUP, minutes(19));
        ledger.add("Old", minutes(3));
        ledger.add("Build", minutes(50));

        let mut games = group("Games", 60, 0);
        games.apps.push("league.exe".into());
        let mut build = group("Build", 60, 0);
        build.apps = vec!["cargo.exe".into()];
        build.counting = Counting::Running;
        let mut new = limits(vec![games, build]);
        new.others = Some(Others {
            daily_minutes: 60,
            warn_minutes: vec![],
            grace_minutes: 0,
            allowed: vec![],
        });
        ledger.regroup(&new);

        assert_eq!(ledger.own("Games"), minutes(29));
        // firefox only: explorer is protected, League moved to Games.
        assert_eq!(ledger.own(OTHERS_GROUP), minutes(10));
        // Dropped from the rules: zero, so the server's copy follows.
        assert_eq!(ledger.seconds["Old"], 0);
        // Counted whenever open: kept as counted.
        assert_eq!(ledger.own("Build"), minutes(50));
    }

    #[test]
    fn days_without_programs_are_left_alone() {
        let mut ledger = Ledger::new(day(1));
        ledger.add("Games", minutes(20));
        ledger.regroup(&limits(vec![]));
        assert_eq!(ledger.own("Games"), minutes(20));
    }

    #[test]
    fn more_time_reopens_a_group_and_warns_again() {
        let limits = limits(vec![group("Games", 30, 0)]);
        let mut ledger = Ledger::new(day(1));
        ledger.add("Games", minutes(30));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(review.closed, vec!["Games".to_owned()]);

        ledger.set_extra([("Games".to_owned(), minutes(20))].into());
        let review = ledger.review(&limits, &active(&["Games"]));
        assert!(review.closed.is_empty());
        ledger.add("Games", minutes(16));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(
            review.notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 4
            }]
        );
        ledger.add("Games", minutes(4));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(review.closed, vec!["Games".to_owned()]);
        assert!(matches!(review.notices[0], Notice::LimitReached { .. }));
    }

    #[test]
    fn more_time_counts_the_time_to_finish_and_adds_none() {
        // 30 minutes, then 10 to finish.
        let limits = limits(vec![group("Games", 30, 10)]);
        let mut ledger = Ledger::new(day(1));
        ledger.add("Games", minutes(40));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(review.closed, vec!["Games".to_owned()]);

        // 15 more minutes: the 10 taken to finish count, so 5 are left,
        // and none to finish after them.
        ledger.set_extra([("Games".to_owned(), minutes(15))].into());
        let review = ledger.review(&limits, &active(&["Games"]));
        assert!(review.closed.is_empty());
        assert_eq!(
            review.notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 5
            }]
        );
        ledger.add("Games", minutes(5));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(review.closed, vec!["Games".to_owned()]);
        assert_eq!(
            review.notices,
            vec![Notice::LimitReached {
                group: "Games".into(),
                grace_minutes: 0
            }]
        );
    }

    #[test]
    fn more_time_shorter_than_the_time_to_finish_takes_nothing_away() {
        let limits = limits(vec![group("Games", 30, 10)]);
        let mut ledger = Ledger::new(day(1));
        ledger.add("Games", minutes(33));
        ledger.review(&limits, &active(&["Games"]));
        // The limit moves to 35; closing stays at 40, as before.
        ledger.set_extra([("Games".to_owned(), minutes(5))].into());
        let review = ledger.review(&limits, &active(&["Games"]));
        assert!(review.closed.is_empty());
        ledger.add("Games", minutes(2));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(
            review.notices,
            vec![Notice::LimitReached {
                group: "Games".into(),
                grace_minutes: 5
            }]
        );
        ledger.add("Games", minutes(5));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(review.closed, vec!["Games".to_owned()]);
    }

    #[test]
    fn less_time_brings_the_limit_and_the_time_to_finish_closer() {
        // 30 minutes, then 10 to finish; 15 taken away today.
        let limits = limits(vec![group("Games", 30, 10)]);
        let mut ledger = Ledger::new(day(1));
        ledger.add("Games", minutes(10));
        ledger.set_less([("Games".to_owned(), minutes(15))].into());
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(
            review.notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 5
            }]
        );
        ledger.add("Games", minutes(5));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(
            review.notices,
            vec![Notice::LimitReached {
                group: "Games".into(),
                grace_minutes: 10
            }]
        );
        ledger.add("Games", minutes(10));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(review.closed, vec!["Games".to_owned()]);
    }

    #[test]
    fn taking_away_more_than_is_left_closes_without_time_to_finish() {
        // 105 minutes, then 15 to finish; 66 used, then 105 taken away.
        let limits = limits(vec![group("Games", 105, 15)]);
        let mut ledger = Ledger::new(day(1));
        ledger.add("Games", minutes(66));
        ledger.set_less([("Games".to_owned(), minutes(105))].into());
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(
            review.notices,
            vec![Notice::LimitReached {
                group: "Games".into(),
                grace_minutes: 0
            }]
        );
        assert_eq!(review.closed, vec!["Games".to_owned()]);
    }

    #[test]
    fn more_and_less_time_add_up() {
        let limits = limits(vec![group("Games", 30, 0)]);
        let mut ledger = Ledger::new(day(1));
        ledger.set_extra([("Games".to_owned(), minutes(30))].into());
        ledger.set_less([("Games".to_owned(), minutes(15))].into());
        ledger.add("Games", minutes(44));
        assert!(
            ledger
                .review(&limits, &active(&["Games"]))
                .closed
                .is_empty()
        );
        ledger.add("Games", minutes(1));
        let review = ledger.review(&limits, &active(&["Games"]));
        assert_eq!(review.closed, vec!["Games".to_owned()]);
    }
}
