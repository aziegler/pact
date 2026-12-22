//! Daily time budgets for groups of apps: what counts, when to warn, and when
//! the apps have to close.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, Days, NaiveDate, NaiveDateTime, NaiveTime, Weekday};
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

/// A day's minutes that mean no limit: the whole day. Devices that predate
/// this read it as a limit nobody reaches.
pub const NO_LIMIT: u32 = 24 * 60;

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
    /// 0 blocks the group entirely; [`NO_LIMIT`] only counts its time.
    pub daily_minutes: u32,
    #[serde(default)]
    pub counting: Counting,
    #[serde(default = "default_warn_minutes")]
    pub warn_minutes: Vec<u32>,
    /// Extra minutes of use after the limit before the apps are closed, such
    /// as time to finish a match. With sessions, after each one.
    #[serde(default)]
    pub grace_minutes: u32,
    /// Use in sessions with a break between them, in place of the daily
    /// limit. Left out when unset, so rules without it read as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Sessions>,
    /// Other limits on some days, such as more on weekends. On a day in
    /// none of them, the group's own limit applies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_days: Vec<DayRule>,
    /// Other groups closed too during this group's breaks between
    /// sessions, by name; [`OTHERS_GROUP`] for programs in no group.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub break_closes: Vec<String>,
    /// For groups such as Work: everyone sees its websites by name, and only
    /// an approver adds to it. In other groups, each person's websites are
    /// theirs to see and sort. For the dashboard only: the server leaves it
    /// out of what devices get.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public: bool,
}

/// A group's limit on some days of the week, in place of its usual one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DayRule {
    pub days: Vec<Weekday>,
    pub daily_minutes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Sessions>,
}

/// A few sessions a day, such as 3 of 30 minutes (plus the group's time to
/// finish), with at least an hour's break after each. A session only ends
/// once its time is used up; stopping early keeps it going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sessions {
    pub per_day: u32,
    /// Minutes of use in each, before its time to finish.
    pub minutes: u32,
    /// Minutes the apps stay closed after a session, at least.
    pub break_minutes: u32,
}

/// Where a group's sessions are today, the same on every device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Session {
    /// Sessions begun today, not counting extra ones; 0 before the first.
    pub number: u32,
    /// Extra sessions begun today: more time given while the apps were
    /// closed, to use straight away.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub extras: u32,
    /// Whether the latest is an extra one: only the time given, with no
    /// time to finish.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extra_only: bool,
    /// Seconds used in it, time to finish included.
    pub used: u64,
    /// When its time ran out and the apps closed (Unix time), starting the
    /// break. None while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<i64>,
    /// The day's more time and less time that went to earlier sessions:
    /// time given during a session is for that session, and while the apps
    /// are closed for an extra one.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub extra_base: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub less_base: u64,
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

impl Session {
    /// Every session begun today, extra ones included.
    pub fn begun(&self) -> u32 {
        self.number + self.extras
    }

    /// Takes in what another device knows: the furthest along wins. Two
    /// devices used at once each count their own time, so the larger counts.
    pub fn merge(&mut self, other: &Session) {
        if other.begun() > self.begun() {
            *self = *other;
            return;
        }
        if other.begun() < self.begun() {
            return;
        }
        self.used = self.used.max(other.used);
        self.ended = match (self.ended, other.ended) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.extra_base = self.extra_base.max(other.extra_base);
        self.less_base = self.less_base.max(other.less_base);
    }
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
            if group.break_closes.iter().any(|name| {
                name == &group.name
                    || if name == OTHERS_GROUP {
                        self.others.is_none()
                    } else {
                        !self.groups.iter().any(|g| &g.name == name)
                    }
            }) {
                return Err(ConfigError::BadBreakCloses(group.name.clone()));
            }
            let mut seen = BTreeSet::new();
            for rule in &group.by_days {
                if rule.days.is_empty()
                    || rule
                        .days
                        .iter()
                        .any(|d| !seen.insert(d.num_days_from_monday()))
                {
                    return Err(ConfigError::BadDayRules(group.name.clone()));
                }
                if rule.daily_minutes > 24 * 60 {
                    return Err(ConfigError::DailyOutOfRange(rule.daily_minutes));
                }
            }
            for sessions in
                std::iter::once(&group.sessions).chain(group.by_days.iter().map(|r| &r.sessions))
            {
                if let Some(s) = sessions
                    && (!(1..=24).contains(&s.per_day)
                        || !(1..=24 * 60).contains(&s.minutes)
                        || !(1..=24 * 60).contains(&s.break_minutes))
                {
                    return Err(ConfigError::SessionsOutOfRange(group.name.clone()));
                }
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

    /// Puts websites their owner sorted into groups. The rules come first:
    /// a site already in a group stays there.
    pub fn with_own_sites(mut self, sites: &BTreeMap<String, String>) -> Limits {
        for (site, name) in sites {
            if self.group_of(site).is_none()
                && let Some(group) = self.groups.iter_mut().find(|g| &g.name == name)
            {
                group.apps.push(site.clone());
            }
        }
        self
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
                sessions: None,
                by_days: Vec::new(),
                break_closes: Vec::new(),
                public: false,
            });
        }
        all
    }

    /// The rules as they apply on the budget day `day`: each group with
    /// its limit for that day of the week.
    pub fn on(&self, day: NaiveDate) -> Limits {
        let mut limits = self.clone();
        for group in &mut limits.groups {
            *group = group.on(day.weekday());
        }
        limits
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
    /// A group that's only counted: no limit, nothing to warn about.
    pub fn unlimited(name: &str, apps: Vec<String>) -> Group {
        Group {
            name: name.to_owned(),
            apps,
            daily_minutes: NO_LIMIT,
            counting: Counting::default(),
            warn_minutes: default_warn_minutes(),
            grace_minutes: 0,
            sessions: None,
            by_days: Vec::new(),
            break_closes: Vec::new(),
            public: false,
        }
    }

    /// Whether someone may put their own websites in it without asking: it
    /// isn't public, and has a limit every day.
    pub fn takes_own_sites(&self) -> bool {
        !self.public
            && !self.is_unlimited()
            && self
                .by_days
                .iter()
                .all(|r| r.sessions.is_some() || r.daily_minutes < NO_LIMIT)
    }

    /// Whether the group's own limit is none. Its day rules may still have
    /// some: ask on the result of [`Group::on`].
    pub fn is_unlimited(&self) -> bool {
        self.sessions.is_none() && self.daily_minutes >= NO_LIMIT
    }

    /// The group as it applies on `weekday`, with no day rules left.
    pub fn on(&self, weekday: Weekday) -> Group {
        let mut group = self.clone();
        if let Some(rule) = self.by_days.iter().find(|r| r.days.contains(&weekday)) {
            group.daily_minutes = rule.daily_minutes;
            group.sessions = rule.sessions;
        }
        group.by_days.clear();
        group
    }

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
    Warning {
        group: String,
        minutes_left: u32,
    },
    LimitReached {
        group: String,
        grace_minutes: u32,
    },
    /// The same, for the running session of a group used in sessions.
    SessionWarning {
        group: String,
        minutes_left: u32,
    },
    SessionOver {
        group: String,
        grace_minutes: u32,
    },
    /// A session's time is up and its apps close: they open again at
    /// `until` (Unix time), or tomorrow when that was the last one.
    BreakStarted {
        group: String,
        until: Option<i64>,
    },
    /// `group` closes while `during` is on a break, until `until`.
    ClosedForBreak {
        group: String,
        during: String,
        until: i64,
    },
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
    /// Sessions of groups used in sessions, as far as any device knows.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sessions: BTreeMap<String, Session>,
    /// More time the person took themselves today, from their allowance,
    /// with when: for groups used in sessions, time taken well into a break
    /// waits for the next session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taken: Vec<Taken>,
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

/// More time someone took themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taken {
    pub group: String,
    pub seconds: u64,
    /// When, in Unix time.
    pub at: i64,
}

/// Time someone takes themselves this soon after a session ends goes on
/// with it: the apps open again at once. Taken later in the break, it waits
/// for the next session.
pub const ADD_TO_SESSION_FOR: i64 = 5 * 60;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Default, PartialEq)]
pub struct Review {
    pub notices: Vec<Notice>,
    /// Groups whose apps must be closed now, and on every later launch today.
    pub closed: Vec<String>,
    /// Of those, the ones closed for another group's break: which group,
    /// and until when.
    pub for_break: BTreeMap<String, (String, i64)>,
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
            sessions: BTreeMap::new(),
            taken: Vec::new(),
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

    /// Decides what to say and what to close at `now` (Unix time). Notices
    /// only go to groups in use right now, so nobody is warned about an app
    /// they haven't opened.
    pub fn review(&mut self, limits: &Limits, active: &BTreeSet<String>, now: i64) -> Review {
        let mut review = Review::default();
        for group in &limits.budgets() {
            if let Some(rule) = group.sessions {
                self.review_session(group, rule, active, now, &mut review);
                continue;
            }
            if group.is_unlimited() {
                continue;
            }
            let used = self.used(&group.name);
            let in_use = active.contains(&group.name);
            let (limit, close) = self.daily_bounds(group);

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
        self.close_for_breaks(limits, active, now, &mut review);
        review
    }

    /// Closes the groups a group in sessions closes during its breaks.
    fn close_for_breaks(
        &mut self,
        limits: &Limits,
        active: &BTreeSet<String>,
        now: i64,
        review: &mut Review,
    ) {
        for group in &limits.groups {
            if group.break_closes.is_empty() {
                continue;
            }
            let Some(Some(until)) = self.break_until(limits, &group.name, now) else {
                continue;
            };
            if until <= now {
                continue;
            }
            for name in &group.break_closes {
                if review.for_break.contains_key(name) {
                    continue;
                }
                if !review.closed.contains(name) {
                    review.closed.push(name.clone());
                }
                review
                    .for_break
                    .insert(name.clone(), (group.name.clone(), until));
                if active.contains(name)
                    && self
                        .announced
                        .insert(format!("{name}\u{1f}break\u{1f}{until}"))
                {
                    review.notices.push(Notice::ClosedForBreak {
                        group: name.clone(),
                        during: group.name.clone(),
                        until,
                    });
                }
            }
        }
    }
}

impl Ledger {
    /// Starts a session where one may start, and counts `seconds` of use
    /// toward the running one, for groups used in sessions. Called with the
    /// groups in use, as for [`Ledger::add`].
    pub fn track_sessions(
        &mut self,
        limits: &Limits,
        active: &BTreeSet<String>,
        seconds: u64,
        now: i64,
    ) {
        for group in &limits.groups {
            let Some(rule) = group.sessions else {
                continue;
            };
            if !active.contains(&group.name) {
                continue;
            }
            let state = self.session(&group.name);
            if state.begun() == 0 || state.ended.is_some() {
                let next = if state.begun() == 0 || self.regular_due(rule, &state, now) {
                    // A regular session; time given since the last one
                    // makes it longer.
                    Session {
                        number: state.number + 1,
                        extra_only: false,
                        ..state
                    }
                } else if self.pending(group, rule, &state) > 0 {
                    // More time while the apps were closed: a session of
                    // just that, now.
                    Session {
                        extras: state.extras + 1,
                        extra_only: true,
                        ..state
                    }
                } else {
                    // On a break: the apps are being closed.
                    continue;
                };
                self.sessions.insert(
                    group.name.clone(),
                    Session {
                        used: 0,
                        ended: None,
                        ..next
                    },
                );
                self.warned.remove(&group.name);
                self.announced.remove(&group.name);
            }
            if let Some(session) = self.sessions.get_mut(&group.name) {
                session.used += seconds;
            }
        }
    }

    /// Takes in the sessions other devices know of.
    pub fn merge_sessions(&mut self, others: &BTreeMap<String, Session>) {
        for (group, other) in others {
            let mine = self.sessions.entry(group.clone()).or_default();
            let before = mine.begun();
            mine.merge(other);
            if mine.begun() != before {
                self.warned.remove(group);
                self.announced.remove(group);
            }
        }
    }

    /// The group's session today; number 0 before the first.
    pub fn session(&self, group: &str) -> Session {
        self.sessions.get(group).copied().unwrap_or_default()
    }

    /// When the group's apps open again, for a group on a break: None when
    /// it's open, `Some(None)` when there's no session left today.
    pub fn break_until(&self, limits: &Limits, group: &str, now: i64) -> Option<Option<i64>> {
        let g = limits.groups.iter().find(|g| g.name == group)?;
        let rule = g.sessions?;
        let state = self.session(group);
        let ended = state.ended?;
        if self.may_start(g, rule, &state, now) {
            return None;
        }
        Some(self.next_start(rule, &state, ended))
    }

    /// Seconds of a group's daily limit and of when its apps close, with the
    /// time given and taken away today.
    fn daily_bounds(&self, group: &Group) -> (u64, u64) {
        let extra = self.extra(&group.name);
        let less = self.less(&group.name);
        let limit = (group.limit_seconds() + extra).saturating_sub(less);
        // Time to finish comes once, after the daily limit, and counts as
        // used. More time extends the day from the limit: it doesn't add
        // another time to finish, and never ends sooner than the first.
        // Less time brings both closer.
        let close = group
            .close_seconds()
            .saturating_sub(less.saturating_sub(extra))
            .max(limit);
        (limit, close)
    }

    /// When the group's apps would close, as Unix time, if used without a
    /// pause from `now` or from when they open again. None for a group with
    /// no limit, or closed for the rest of the day.
    pub fn playable_until(&self, limits: &Limits, group: &str, now: i64) -> Option<i64> {
        let g = limits.groups.iter().find(|g| g.name == group)?;
        let seconds = |s: u64| i64::try_from(s).unwrap_or(i64::MAX);
        let Some(rule) = g.sessions else {
            if g.is_unlimited() {
                return None;
            }
            let (_, close) = self.daily_bounds(g);
            return Some(now + seconds(close.saturating_sub(self.used(group))));
        };
        let state = self.session(group);
        let regular = |state: &Session| Session {
            number: state.number + 1,
            extra_only: false,
            used: 0,
            ended: None,
            ..*state
        };
        let length = |state: &Session| seconds(self.session_bounds(g, rule, state).1);
        if state.begun() == 0 {
            return Some(now + length(&regular(&state)));
        }
        let Some(ended) = state.ended else {
            let (_, close) = self.session_bounds(g, rule, &state);
            return Some(now + seconds(close.saturating_sub(state.used)));
        };
        if self.regular_due(rule, &state, now) {
            return Some(now + length(&regular(&state)));
        }
        if self.pending(g, rule, &state) > 0 {
            let extra = Session {
                extras: state.extras + 1,
                extra_only: true,
                used: 0,
                ended: None,
                ..state
            };
            return Some(now + length(&extra));
        }
        let start = self.next_start(rule, &state, ended)?;
        Some(start + length(&regular(&state)))
    }

    /// Seconds of the session's limit and of when it closes: its minutes,
    /// and the time to finish, with the time given and taken away since the
    /// last one ended. An extra session is only the time given.
    pub fn session_bounds(&self, group: &Group, rule: Sessions, state: &Session) -> (u64, u64) {
        let regular = !state.extra_only;
        let base = if regular {
            u64::from(rule.minutes) * 60
        } else {
            0
        };
        let grace = if regular {
            u64::from(group.grace_minutes) * 60
        } else {
            0
        };
        let given = self.given_since(&group.name, state);
        let limit = base.saturating_add_signed(given);
        let close = (base + grace)
            .saturating_add_signed(given.min(0))
            .max(limit);
        (limit, close)
    }

    /// Seconds given since the last session ended, below zero when more was
    /// taken away. Devices get the day's total, where time taken away lowers
    /// what was given: it can drop below what earlier sessions had, and time
    /// given after that must still count in full.
    fn given_since(&self, group: &str, state: &Session) -> i64 {
        let net = |given: u64, taken: u64| {
            i64::try_from(given).unwrap_or(i64::MAX) - i64::try_from(taken).unwrap_or(i64::MAX)
        };
        net(self.extra(group), self.less(group)) - net(state.extra_base, state.less_base)
    }

    /// More time to use in an extra session, given while the apps are closed.
    /// Time the person took themselves well into a break waits for the next
    /// session instead, when the day has one.
    fn pending(&self, group: &Group, rule: Sessions, state: &Session) -> u64 {
        let given = self.given_since(&group.name, state);
        let waiting = self.waiting(group, rule, state);
        u64::try_from(given - i64::try_from(waiting).unwrap_or(i64::MAX)).unwrap_or(0)
    }

    /// Seconds the person took themselves since the last session ended, more
    /// than [`ADD_TO_SESSION_FOR`] into the break: they go to the next
    /// session. None after the last one, when there's no next session.
    pub fn waiting(&self, group: &Group, rule: Sessions, state: &Session) -> u64 {
        let Some(ended) = state.ended else {
            return 0;
        };
        if state.number >= rule.per_day {
            return 0;
        }
        self.taken
            .iter()
            .filter(|t| t.group == group.name && t.at > ended + ADD_TO_SESSION_FOR)
            .map(|t| t.seconds)
            .sum()
    }

    /// Whether the next regular session may begin: the break is over and
    /// the day has one left.
    fn regular_due(&self, rule: Sessions, state: &Session, now: i64) -> bool {
        state.ended.is_some_and(|ended| {
            state.number < rule.per_day && now >= ended + i64::from(rule.break_minutes) * 60
        })
    }

    /// Whether a session may begin now, for a group whose last one ended:
    /// the next regular one, or an extra one for more time given since.
    fn may_start(&self, group: &Group, rule: Sessions, state: &Session, now: i64) -> bool {
        state.ended.is_some()
            && (self.regular_due(rule, state, now) || self.pending(group, rule, state) > 0)
    }

    /// When the next regular session may begin, if the day has one left.
    fn next_start(&self, rule: Sessions, state: &Session, ended: i64) -> Option<i64> {
        (state.number < rule.per_day).then_some(ended + i64::from(rule.break_minutes) * 60)
    }

    fn review_session(
        &mut self,
        group: &Group,
        rule: Sessions,
        active: &BTreeSet<String>,
        now: i64,
        review: &mut Review,
    ) {
        let name = &group.name;
        let state = self.session(name);
        if state.begun() == 0 {
            return;
        }
        if state.ended.is_some() {
            if !self.may_start(group, rule, &state, now) {
                review.closed.push(name.clone());
            }
            return;
        }
        let in_use = active.contains(name);
        let (limit, close) = self.session_bounds(group, rule, &state);
        let used = state.used;
        if used >= limit {
            if in_use && self.announced.insert(name.clone()) {
                review.notices.push(Notice::SessionOver {
                    group: name.clone(),
                    grace_minutes: u32::try_from(close.saturating_sub(used).div_ceil(60))
                        .unwrap_or(u32::MAX),
                });
            }
            if used >= close {
                let extra = self.extra(name);
                let less = self.less(name);
                let ended = Session {
                    ended: Some(now),
                    extra_base: extra,
                    less_base: less,
                    ..state
                };
                self.sessions.insert(name.clone(), ended);
                review.notices.push(Notice::BreakStarted {
                    group: name.clone(),
                    until: self.next_start(rule, &ended, now),
                });
                review.closed.push(name.clone());
            }
            return;
        }
        if !in_use {
            return;
        }
        let remaining = limit - used;
        let Some(threshold) = group
            .warn_minutes
            .iter()
            .copied()
            .filter(|&minutes| u64::from(minutes) * 60 >= remaining)
            .min()
        else {
            return;
        };
        if self
            .warned
            .get(name)
            .is_some_and(|&given| threshold >= given)
        {
            return;
        }
        self.warned.insert(name.clone(), threshold);
        review.notices.push(Notice::SessionWarning {
            group: name.clone(),
            minutes_left: u32::try_from(remaining.div_ceil(60)).unwrap_or(u32::MAX),
        });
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
            sessions: None,
            by_days: Vec::new(),
            break_closes: Vec::new(),
            public: false,
        }
    }

    #[test]
    fn a_group_with_no_limit_is_counted_but_never_closed() {
        let limits = Limits {
            groups: vec![Group::unlimited("Games", vec!["game.exe".into()])],
            ..Limits::default()
        };
        limits.validate().unwrap();
        let mut ledger = Ledger::new(NaiveDate::from_ymd_opt(2026, 12, 15).unwrap());
        // Two devices at once can add up to more than a day.
        ledger.add("Games", 30 * 3600);
        let active = BTreeSet::from(["Games".to_owned()]);
        assert_eq!(ledger.review(&limits, &active, 0), Review::default());
        assert_eq!(ledger.used("Games"), 30 * 3600);
    }

    #[test]
    fn day_rules_replace_the_limit_on_their_days() {
        use chrono::Weekday::{Fri, Sat, Sun};
        let mut games = group("Games", 60, 10);
        games.by_days = vec![DayRule {
            days: vec![Sat, Sun],
            daily_minutes: 120,
            sessions: Some(Sessions {
                per_day: 2,
                minutes: 60,
                break_minutes: 60,
            }),
        }];
        let l = limits(vec![games]);
        l.validate().unwrap();
        // 2026-12-12 is a Saturday, 2026-12-14 a Monday.
        let saturday = l.on(NaiveDate::from_ymd_opt(2026, 12, 12).unwrap());
        assert_eq!(saturday.groups[0].daily_minutes, 120);
        assert_eq!(saturday.groups[0].sessions.map(|s| s.per_day), Some(2));
        assert_eq!(saturday.groups[0].grace_minutes, 10);
        let monday = l.on(NaiveDate::from_ymd_opt(2026, 12, 14).unwrap());
        assert_eq!(monday.groups[0].daily_minutes, 60);
        assert_eq!(monday.groups[0].sessions, None);
        assert!(monday.groups[0].by_days.is_empty());

        // A day in two rules, or a rule with no day, is refused.
        let mut twice = l.clone();
        twice.groups[0].by_days.push(DayRule {
            days: vec![Fri, Sun],
            daily_minutes: 90,
            sessions: None,
        });
        assert!(matches!(twice.validate(), Err(ConfigError::BadDayRules(_))));
        let mut empty = l.clone();
        empty.groups[0].by_days[0].days.clear();
        assert!(matches!(empty.validate(), Err(ConfigError::BadDayRules(_))));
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
        assert_eq!(ledger.review(&l, &games, 0), Review::default());

        ledger.add("Games", minutes(1));
        // In the warning zone but not in use: nothing, and nothing is spent.
        assert_eq!(ledger.review(&l, &active(&[]), 0), Review::default());
        assert_eq!(
            ledger.review(&l, &games, 0).notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 15
            }]
        );
        assert_eq!(ledger.review(&l, &games, 0), Review::default());

        ledger.add("Games", minutes(10) + 30);
        assert_eq!(
            ledger.review(&l, &games, 0).notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 5
            }]
        );
        assert_eq!(ledger.review(&l, &games, 0), Review::default());
    }

    #[test]
    fn grace_gives_extra_time_before_closing() {
        let l = limits(vec![group("Games", 60, 30)]);
        let mut ledger = Ledger::new(day(4));
        let games = active(&["Games"]);
        ledger.add("Games", minutes(56));
        ledger.review(&l, &games, 0);

        ledger.add("Games", minutes(4));
        let review = ledger.review(&l, &games, 0);
        assert_eq!(
            review.notices,
            vec![Notice::LimitReached {
                group: "Games".into(),
                grace_minutes: 30
            }]
        );
        assert!(review.closed.is_empty());

        ledger.add("Games", minutes(29));
        assert_eq!(ledger.review(&l, &games, 0), Review::default());

        ledger.add("Games", minutes(1));
        let review = ledger.review(&l, &games, 0);
        assert!(review.notices.is_empty(), "announced only once");
        assert_eq!(review.closed, vec!["Games".to_owned()]);
    }

    #[test]
    fn closing_continues_even_when_not_in_use() {
        let l = limits(vec![group("Games", 10, 0)]);
        let mut ledger = Ledger::new(day(4));
        ledger.add("Games", minutes(10));
        assert_eq!(
            ledger.review(&l, &active(&[]), 0).closed,
            vec!["Games".to_owned()]
        );
    }

    #[test]
    fn zero_minutes_blocks_from_the_start() {
        let l = limits(vec![group("Games", 0, 0)]);
        let mut ledger = Ledger::new(day(4));
        let review = ledger.review(&l, &active(&["Games"]), 0);
        assert_eq!(review.closed, vec!["Games".to_owned()]);
        assert_eq!(review.notices.len(), 1);
    }

    #[test]
    fn opening_late_in_the_budget_gives_one_warning_with_the_real_time_left() {
        let l = limits(vec![group("Games", 60, 0)]);
        let mut ledger = Ledger::new(day(4));
        ledger.add("Games", minutes(57) + 30);
        assert_eq!(
            ledger.review(&l, &active(&["Games"]), 0).notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 3
            }]
        );
        assert_eq!(ledger.review(&l, &active(&["Games"]), 0), Review::default());
    }

    #[test]
    fn notices_given_survive_saving_and_loading() {
        let l = limits(vec![group("Games", 60, 0)]);
        let mut ledger = Ledger::new(day(4));
        ledger.add("Games", minutes(50));
        assert_eq!(ledger.review(&l, &active(&["Games"]), 0).notices.len(), 1);

        let json = serde_json::to_string(&ledger).unwrap();
        let mut loaded: Ledger = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded, ledger);
        assert_eq!(loaded.review(&l, &active(&["Games"]), 0), Review::default());
    }

    #[test]
    fn groups_are_independent() {
        let l = limits(vec![group("Games", 60, 0), group("Video", 10, 0)]);
        let mut ledger = Ledger::new(day(4));
        ledger.add("Video", minutes(10));
        let review = ledger.review(&l, &active(&["Games"]), 0);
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
        assert!(ledger.review(&limits, &active, 0).closed.is_empty());
        ledger.others.insert("Games".into(), 40 * 60);
        assert_eq!(ledger.own("Games"), 20 * 60);
        assert_eq!(ledger.used("Games"), 60 * 60);
        assert_eq!(ledger.review(&limits, &active, 0).closed, ["Games"]);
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
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(review.closed, vec!["Games".to_owned()]);

        ledger.set_extra([("Games".to_owned(), minutes(20))].into());
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert!(review.closed.is_empty());
        ledger.add("Games", minutes(16));
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(
            review.notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 4
            }]
        );
        ledger.add("Games", minutes(4));
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(review.closed, vec!["Games".to_owned()]);
        assert!(matches!(review.notices[0], Notice::LimitReached { .. }));
    }

    #[test]
    fn more_time_counts_the_time_to_finish_and_adds_none() {
        // 30 minutes, then 10 to finish.
        let limits = limits(vec![group("Games", 30, 10)]);
        let mut ledger = Ledger::new(day(1));
        ledger.add("Games", minutes(40));
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(review.closed, vec!["Games".to_owned()]);

        // 15 more minutes: the 10 taken to finish count, so 5 are left,
        // and none to finish after them.
        ledger.set_extra([("Games".to_owned(), minutes(15))].into());
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert!(review.closed.is_empty());
        assert_eq!(
            review.notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 5
            }]
        );
        ledger.add("Games", minutes(5));
        let review = ledger.review(&limits, &active(&["Games"]), 0);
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
        ledger.review(&limits, &active(&["Games"]), 0);
        // The limit moves to 35; closing stays at 40, as before.
        ledger.set_extra([("Games".to_owned(), minutes(5))].into());
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert!(review.closed.is_empty());
        ledger.add("Games", minutes(2));
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(
            review.notices,
            vec![Notice::LimitReached {
                group: "Games".into(),
                grace_minutes: 5
            }]
        );
        ledger.add("Games", minutes(5));
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(review.closed, vec!["Games".to_owned()]);
    }

    #[test]
    fn less_time_brings_the_limit_and_the_time_to_finish_closer() {
        // 30 minutes, then 10 to finish; 15 taken away today.
        let limits = limits(vec![group("Games", 30, 10)]);
        let mut ledger = Ledger::new(day(1));
        ledger.add("Games", minutes(10));
        ledger.set_less([("Games".to_owned(), minutes(15))].into());
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(
            review.notices,
            vec![Notice::Warning {
                group: "Games".into(),
                minutes_left: 5
            }]
        );
        ledger.add("Games", minutes(5));
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(
            review.notices,
            vec![Notice::LimitReached {
                group: "Games".into(),
                grace_minutes: 10
            }]
        );
        ledger.add("Games", minutes(10));
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(review.closed, vec!["Games".to_owned()]);
    }

    #[test]
    fn taking_away_more_than_is_left_closes_without_time_to_finish() {
        // 105 minutes, then 15 to finish; 66 used, then 105 taken away.
        let limits = limits(vec![group("Games", 105, 15)]);
        let mut ledger = Ledger::new(day(1));
        ledger.add("Games", minutes(66));
        ledger.set_less([("Games".to_owned(), minutes(105))].into());
        let review = ledger.review(&limits, &active(&["Games"]), 0);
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
                .review(&limits, &active(&["Games"]), 0)
                .closed
                .is_empty()
        );
        ledger.add("Games", minutes(1));
        let review = ledger.review(&limits, &active(&["Games"]), 0);
        assert_eq!(review.closed, vec!["Games".to_owned()]);
    }

    fn sessions_group() -> Limits {
        let mut games = group("Games", 120, 15);
        games.warn_minutes = vec![5];
        games.sessions = Some(Sessions {
            per_day: 3,
            minutes: 30,
            break_minutes: 60,
        });
        limits(vec![games])
    }

    /// Plays `minutes` one at a time from `start`, returning the notices
    /// and whether the apps were closed at the end.
    fn play(
        ledger: &mut Ledger,
        l: &Limits,
        start: i64,
        minutes_played: u64,
    ) -> (Vec<Notice>, bool) {
        let games = active(&["Games"]);
        let mut notices = Vec::new();
        let mut closed = false;
        for m in 0..minutes_played {
            let now = start + i64::try_from(m).unwrap() * 60;
            ledger.track_sessions(l, &games, 60, now);
            ledger.add("Games", 60);
            let review = ledger.review(l, &games, now);
            notices.extend(review.notices);
            closed = !review.closed.is_empty();
        }
        (notices, closed)
    }

    #[test]
    fn sessions_close_after_their_time_to_finish_then_need_a_break() {
        let l = sessions_group();
        let mut ledger = Ledger::new(day(10));
        // 10:00: the first session. 30 minutes, then 15 to finish.
        let ten = 10 * 3600;
        let (notices, closed) = play(&mut ledger, &l, ten, 45);
        assert!(closed);
        assert_eq!(
            notices,
            vec![
                Notice::SessionWarning {
                    group: "Games".into(),
                    minutes_left: 5
                },
                Notice::SessionOver {
                    group: "Games".into(),
                    grace_minutes: 15
                },
                Notice::BreakStarted {
                    group: "Games".into(),
                    until: Some(ten + 44 * 60 + 3600)
                },
            ]
        );
        // The daily limit (2 hours) doesn't apply; the session does.
        assert_eq!(ledger.session("Games").number, 1);

        // Half an hour later, still on a break: closed, nothing counted.
        let during = ten + 75 * 60;
        ledger.track_sessions(&l, &active(&["Games"]), 60, during);
        assert_eq!(ledger.session("Games").used, 45 * 60);
        assert_eq!(
            ledger.review(&l, &active(&["Games"]), during).closed,
            vec!["Games".to_owned()]
        );
        assert_eq!(
            ledger.break_until(&l, "Games", during),
            Some(Some(ten + 44 * 60 + 3600))
        );

        // After the hour, the second session.
        let after = ten + 44 * 60 + 3600;
        assert_eq!(ledger.review(&l, &active(&[]), after), Review::default());
        assert_eq!(ledger.break_until(&l, "Games", after), None);
        let (_, closed) = play(&mut ledger, &l, after, 10);
        assert!(!closed);
        assert_eq!(ledger.session("Games").number, 2);
        assert_eq!(ledger.session("Games").used, 10 * 60);
    }

    #[test]
    fn a_break_closes_the_groups_it_lists_until_it_ends() {
        let mut l = sessions_group();
        let mut video = group("Video", 120, 0);
        video.apps = vec!["video.exe".into()];
        l.groups.push(video);
        l.groups[0].break_closes = vec!["Video".into(), OTHERS_GROUP.into()];
        // Other programs only with their budget on.
        assert!(matches!(l.validate(), Err(ConfigError::BadBreakCloses(_))));
        l.others = Some(Others {
            daily_minutes: 600,
            warn_minutes: vec![],
            grace_minutes: 0,
            allowed: vec![],
        });
        l.validate().unwrap();
        let mut ledger = Ledger::new(day(10));

        // Before any session, Video is open.
        assert!(ledger.review(&l, &active(&["Video"]), 0).closed.is_empty());
        // The first session, then its break.
        play(&mut ledger, &l, 0, 45);
        let until = ledger.break_until(&l, "Games", 45 * 60).unwrap().unwrap();
        let review = ledger.review(&l, &active(&["Video"]), 50 * 60);
        assert!(review.closed.contains(&"Video".to_owned()));
        assert!(review.closed.contains(&OTHERS_GROUP.to_owned()));
        assert_eq!(
            review.for_break.get("Video"),
            Some(&("Games".to_owned(), until))
        );
        assert_eq!(
            review.notices,
            vec![Notice::ClosedForBreak {
                group: "Video".into(),
                during: "Games".into(),
                until
            }]
        );
        // Said once per break.
        assert!(
            ledger
                .review(&l, &active(&["Video"]), 51 * 60)
                .notices
                .is_empty()
        );
        // After the break, Video opens again.
        assert!(
            ledger
                .review(&l, &active(&["Video"]), until)
                .closed
                .is_empty()
        );

        // Only other groups, or Other programs.
        let mut bad = l.clone();
        bad.groups[0].break_closes = vec!["Games".into()];
        assert!(matches!(
            bad.validate(),
            Err(ConfigError::BadBreakCloses(_))
        ));
        bad.groups[0].break_closes = vec!["Nope".into()];
        assert!(matches!(
            bad.validate(),
            Err(ConfigError::BadBreakCloses(_))
        ));
    }

    #[test]
    fn stopping_early_keeps_the_session_and_the_last_one_closes_for_the_day() {
        let l = sessions_group();
        let mut ledger = Ledger::new(day(10));
        // 20 minutes, a long pause, then 25 more: still the first session.
        play(&mut ledger, &l, 0, 20);
        let (notices, closed) = play(&mut ledger, &l, 4 * 3600, 25);
        assert_eq!(ledger.session("Games").number, 1);
        assert!(closed, "20 + 25 is the session and its time to finish");
        assert!(
            notices
                .iter()
                .any(|n| matches!(n, Notice::BreakStarted { .. }))
        );

        let mut start = 4 * 3600 + 25 * 60 + 3600;
        for _ in 0..2 {
            play(&mut ledger, &l, start, 45);
            start += 45 * 60 + 3600;
        }
        assert_eq!(ledger.session("Games").number, 3);
        let ended = ledger.session("Games").ended.unwrap();
        // No session left: closed for the rest of the day.
        let later = ended + 5 * 3600;
        assert_eq!(ledger.break_until(&l, "Games", later), Some(None));
        assert_eq!(
            ledger.review(&l, &active(&["Games"]), later).closed,
            vec!["Games".to_owned()]
        );
    }

    #[test]
    fn playable_until_is_when_the_apps_would_close() {
        // Daily: 120 minutes with 15 to finish, 30 used, 20 given.
        let daily = limits(vec![group("Games", 120, 15)]);
        let mut ledger = Ledger::new(day(5));
        ledger.add("Games", minutes(30));
        ledger.set_extra([("Games".to_owned(), minutes(20))].into());
        assert_eq!(
            ledger.playable_until(&daily, "Games", 0),
            Some(60 * (120 + 20 - 30)),
            "more time doesn't add a second time to finish"
        );
        assert_eq!(ledger.playable_until(&daily, "Nope", 0), None);

        // Sessions of 30 with 15 to finish and an hour's break.
        let l = sessions_group();
        let mut ledger = Ledger::new(day(5));
        assert_eq!(
            ledger.playable_until(&l, "Games", 0),
            Some(minutes(45) as i64)
        );
        play(&mut ledger, &l, 0, 10);
        assert_eq!(
            ledger.playable_until(&l, "Games", 600),
            Some(600 + minutes(35) as i64)
        );
        play(&mut ledger, &l, 600, 35);
        let ended = ledger.session("Games").ended.unwrap();
        // On a break: the next session, after it.
        assert_eq!(
            ledger.playable_until(&l, "Games", ended + 60),
            Some(ended + 3600 + minutes(45) as i64)
        );
        // Unless more time opens an extra session now.
        ledger.set_extra([("Games".to_owned(), minutes(10))].into());
        assert_eq!(
            ledger.playable_until(&l, "Games", ended + 60),
            Some(ended + 60 + minutes(10) as i64)
        );
    }

    #[test]
    fn time_taken_late_in_a_break_waits_for_the_next_session() {
        let l = sessions_group();
        let mut ledger = Ledger::new(day(5));
        let (_, closed) = play(&mut ledger, &l, 0, 45);
        assert!(closed);
        let ended = ledger.session("Games").ended.unwrap();
        let take = |ledger: &mut Ledger, minutes_taken: u64, at: i64| {
            ledger.taken.push(Taken {
                group: "Games".into(),
                seconds: minutes(minutes_taken),
                at,
            });
            let total = ledger.taken.iter().map(|t| t.seconds).sum();
            ledger.set_extra([("Games".to_owned(), total)].into());
        };

        // Taken 3 minutes into the break: the apps open again at once.
        take(&mut ledger, 10, ended + 180);
        assert_eq!(ledger.break_until(&l, "Games", ended + 181), None);
        play(&mut ledger, &l, ended + 181, 10);
        let session = ledger.session("Games");
        assert_eq!((session.number, session.extras), (1, 1));
        let ended = session.ended.unwrap();

        // Taken 20 minutes into the next break: closed until the break
        // ends, then the next session is that much longer.
        take(&mut ledger, 15, ended + 1200);
        assert_eq!(
            ledger.break_until(&l, "Games", ended + 1201),
            Some(Some(ended + 3600))
        );
        ledger.track_sessions(&l, &active(&["Games"]), 60, ended + 1201);
        assert_eq!(ledger.session("Games").extras, 1, "no extra session");
        ledger.track_sessions(&l, &active(&["Games"]), 60, ended + 3600);
        let session = ledger.session("Games");
        assert_eq!(session.number, 2);
        let group = &l.groups[0];
        let bounds = ledger.session_bounds(group, group.sessions.unwrap(), &session);
        assert_eq!(
            bounds,
            (minutes(45), minutes(45)),
            "30 + 15, then 15 to finish"
        );

        // After the last session there's nothing to wait for.
        let last = Session {
            number: 3,
            ended: Some(10_000),
            extra_base: ledger.extra("Games"),
            ..session
        };
        ledger.sessions.insert("Games".into(), last);
        take(&mut ledger, 15, 20_000);
        assert_eq!(ledger.break_until(&l, "Games", 20_001), None);
    }

    #[test]
    fn time_given_in_a_later_session_counts_after_some_was_taken_away() {
        let l = sessions_group();
        let mut ledger = Ledger::new(day(5));
        let give = |ledger: &mut Ledger, minutes_given: u64, minutes_taken: u64| {
            ledger.set_extra([("Games".to_owned(), minutes(minutes_given))].into());
            ledger.set_less([("Games".to_owned(), minutes(minutes_taken))].into());
        };
        let bounds = |ledger: &Ledger| {
            let group = &l.groups[0];
            let (limit, close) =
                ledger.session_bounds(group, group.sessions.unwrap(), &ledger.session("Games"));
            (limit / 60, close / 60)
        };
        // The first session is given 30 minutes and uses them all.
        give(&mut ledger, 30, 0);
        ledger.sessions.insert(
            "Games".to_owned(),
            Session {
                number: 1,
                used: minutes(60),
                ended: Some(0),
                extra_base: minutes(30),
                ..Session::default()
            },
        );
        // 10 minutes less during the break: 20 for the day. The apps stay
        // closed, and the next session is 10 minutes shorter.
        give(&mut ledger, 20, 0);
        assert_eq!(ledger.break_until(&l, "Games", 60), Some(Some(3600)));
        ledger.track_sessions(&l, &active(&["Games"]), 60, 3600);
        assert_eq!(ledger.session("Games").number, 2);
        assert_eq!(bounds(&ledger), (20, 35));
        // Each 15 minutes given then counts in full, from the first.
        give(&mut ledger, 35, 0);
        assert_eq!(bounds(&ledger), (35, 45));
        give(&mut ledger, 50, 0);
        assert_eq!(bounds(&ledger), (50, 50));
        // Also when more was taken away than given over the day.
        give(&mut ledger, 0, 5);
        assert_eq!(bounds(&ledger), (0, 10));
        give(&mut ledger, 10, 0);
        assert_eq!(bounds(&ledger), (10, 25));
    }

    #[test]
    fn more_time_lengthens_the_session_or_opens_one_during_a_break() {
        let l = sessions_group();
        let mut ledger = Ledger::new(day(10));
        play(&mut ledger, &l, 0, 20);
        // +20 during the session: it runs to 50. As with daily limits, the
        // time to finish counts toward it: it doesn't come on top.
        ledger.set_extra([("Games".to_owned(), minutes(20))].into());
        let (_, closed) = play(&mut ledger, &l, 20 * 60, 29);
        assert!(!closed);
        let (_, closed) = play(&mut ledger, &l, 49 * 60, 1);
        assert!(closed);

        // +10 during the break: a session of just those 10 minutes, now,
        // with no time to finish, then a new break.
        let ended = ledger.session("Games").ended.unwrap();
        ledger.set_extra([("Games".to_owned(), minutes(30))].into());
        let soon = ended + 10 * 60;
        assert_eq!(
            ledger.break_until(&l, "Games", soon),
            None,
            "open for the extra time"
        );
        let (notices, closed) = play(&mut ledger, &l, soon, 9);
        assert!(!closed);
        assert!(notices.contains(&Notice::SessionWarning {
            group: "Games".into(),
            minutes_left: 5
        }));
        let (notices, closed) = play(&mut ledger, &l, soon + 9 * 60, 1);
        assert!(closed);
        let session = ledger.session("Games");
        assert_eq!(
            (session.number, session.extras, session.extra_only),
            (1, 1, true)
        );
        let extra_ended = session.ended.unwrap();
        assert!(notices.contains(&Notice::BreakStarted {
            group: "Games".into(),
            until: Some(extra_ended + 3600)
        }));

        // Then the second regular session: 30 and 15 to finish.
        let start = extra_ended + 3600;
        let (_, closed) = play(&mut ledger, &l, start, 44);
        assert!(!closed);
        let (_, closed) = play(&mut ledger, &l, start + 44 * 60, 1);
        assert!(closed);
        assert_eq!(ledger.session("Games").number, 2);

        // +20 given during a break but used only once it's over: the next
        // regular session is that much longer (30 + 20, the time to finish
        // counting toward it).
        let ended = ledger.session("Games").ended.unwrap();
        ledger.set_extra([("Games".to_owned(), minutes(50))].into());
        let start = ended + 3600;
        let (_, closed) = play(&mut ledger, &l, start, 49);
        assert!(!closed);
        let (_, closed) = play(&mut ledger, &l, start + 49 * 60, 1);
        assert!(closed);
        assert_eq!(ledger.session("Games").number, 3);
        assert!(!ledger.session("Games").extra_only);

        // After the last session, more time also opens a session straight away.
        let ended = ledger.session("Games").ended.unwrap();
        assert_eq!(ledger.break_until(&l, "Games", ended + 7200), Some(None));
        ledger.set_extra([("Games".to_owned(), minutes(60))].into());
        assert_eq!(ledger.break_until(&l, "Games", ended + 60), None);
        let (_, closed) = play(&mut ledger, &l, ended + 60, 9);
        assert!(!closed);
        let (_, closed) = play(&mut ledger, &l, ended + 60 + 9 * 60, 1);
        assert!(closed, "10 minutes given, with no time to finish");
        let after = ledger.session("Games").ended.unwrap() + 7200;
        assert_eq!(ledger.break_until(&l, "Games", after), Some(None));
    }

    #[test]
    fn devices_share_sessions_the_furthest_along_winning() {
        let l = sessions_group();
        let mut pc = Ledger::new(day(10));
        play(&mut pc, &l, 0, 45);
        // The phone hears of the PC's session, ended: closed on it too.
        let mut phone = Ledger::new(day(10));
        phone.merge_sessions(&pc.sessions);
        assert_eq!(
            phone.review(&l, &active(&["Games"]), 50 * 60).closed,
            vec!["Games".to_owned()]
        );
        // Within a session, the larger count wins.
        let mut a = Session {
            number: 2,
            used: 600,
            ..Session::default()
        };
        a.merge(&Session {
            number: 2,
            used: 900,
            ..Session::default()
        });
        assert_eq!(a.used, 900);
        a.merge(&Session {
            number: 1,
            used: 2000,
            ended: Some(5),
            ..Session::default()
        });
        assert_eq!((a.number, a.used, a.ended), (2, 900, None));
    }

    #[test]
    fn sessions_are_checked() {
        let mut l = sessions_group();
        assert!(l.validate().is_ok());
        l.groups[0].sessions = Some(Sessions {
            per_day: 0,
            minutes: 30,
            break_minutes: 60,
        });
        assert!(l.validate().is_err());
        // Rules without sessions read and write as before.
        let json = serde_json::to_value(group("Games", 60, 0)).unwrap();
        assert!(json.get("sessions").is_none());
    }
}
