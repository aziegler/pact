use chrono::{Datelike, Days, NaiveDateTime, NaiveTime, Weekday};
use serde::{Deserialize, Serialize};

use crate::budget::Limits;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Must increase with every signed change, so an older config can't
    /// replace a newer one.
    pub version: u64,
    pub night: Schedule,
    /// Daily budgets for groups of apps. Optional, so older configs still load.
    #[serde(default)]
    pub limits: Limits,
}

/// A config as people edit it, without the version, which the server assigns
/// when it signs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    pub night: Schedule,
    #[serde(default)]
    pub limits: Limits,
}

impl Rules {
    pub fn into_config(self, version: u64) -> Config {
        Config {
            version,
            night: self.night,
            limits: self.limits,
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        self.clone().into_config(1).validate()
    }
}

impl From<Config> for Rules {
    fn from(config: Config) -> Rules {
        Rules {
            night: config.night,
            limits: config.limits,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// An empty list is valid and means night mode is switched off.
    pub windows: Vec<NightWindow>,
    /// Minutes before night mode at which to warn, such as `[15, 5, 1]`.
    pub warn_minutes: Vec<u32>,
    /// How often to lock again during night mode. This is also how long
    /// someone gets after unlocking, which leaves time for an emergency.
    pub relock_seconds: u32,
    /// Nights moved later ("later tonight"), given day by day. Never part of
    /// the signed rules.
    #[serde(skip)]
    pub delays: Vec<Delay>,
}

/// Nights starting from `from` and before `until` start `minutes` later. A
/// night delayed past its end doesn't happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delay {
    pub from: NaiveDateTime,
    pub until: NaiveDateTime,
    pub minutes: u32,
}

impl Delay {
    /// For the night that starts during the budget day `day`, which begins
    /// at `day_starts` (04:00 by default) and lasts until the next one.
    pub fn for_day(day: chrono::NaiveDate, day_starts: NaiveTime, minutes: u32) -> Option<Delay> {
        let from = day.and_time(day_starts);
        Some(Delay {
            from,
            until: from.checked_add_days(Days::new(1))?,
            minutes,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NightWindow {
    /// The days on which the window *starts*.
    pub days: Vec<Weekday>,
    #[serde(with = "hhmm")]
    pub start: NaiveTime,
    /// If this is at or before `start`, the window ends the next day.
    #[serde(with = "hhmm")]
    pub end: NaiveTime,
    /// The devices it applies to, by name. Empty means every device. Left out
    /// of the JSON when empty, so configs without it still suit older agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<String>,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ConfigError {
    #[error("version must be at least 1")]
    VersionZero,
    #[error("window {0} has no days")]
    NoDays(usize),
    #[error("window {0} starts and ends at the same time")]
    EmptyWindow(usize),
    #[error("relock_seconds must be between 10 and 3600, got {0}")]
    RelockOutOfRange(u32),
    #[error("warn_minutes must each be between 1 and 120, got {0}")]
    WarnOutOfRange(u32),
    #[error("idle_minutes must be between 1 and 60, got {0}")]
    IdleOutOfRange(u32),
    #[error("a group has an empty name")]
    EmptyGroupName,
    #[error("{0:?} is kept for programs in no group")]
    ReservedGroupName(String),
    #[error("two groups are called {0:?}")]
    DuplicateGroup(String),
    #[error("group {0:?} needs at least one app, with no empty names")]
    NoApps(String),
    #[error("{0:?} is needed by Windows or Pact and can't be in a group")]
    ProtectedApp(String),
    #[error("daily_minutes must be at most 1440, got {0}")]
    DailyOutOfRange(u32),
    #[error("grace_minutes must be at most 120, got {0}")]
    GraceOutOfRange(u32),
    #[error(
        "group {0:?}: sessions need 1 to 24 a day, of 1 to 1440 minutes, with a break of 1 to 1440 minutes"
    )]
    SessionsOutOfRange(String),
    #[error(
        "group {0:?}: each day can only be in one of its day rules, and each rule needs at least one day"
    )]
    BadDayRules(String),
    #[error(
        "group {0:?}: what closes during its breaks must be other groups, or Other programs when they have a budget"
    )]
    BadBreakCloses(String),
    #[error("window {0} lists an empty or repeated device name")]
    BadDevices(usize),
}

impl Config {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.version == 0 {
            return Err(ConfigError::VersionZero);
        }
        self.night.validate()?;
        self.limits.validate()
    }
}

impl Schedule {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(10..=3600).contains(&self.relock_seconds) {
            return Err(ConfigError::RelockOutOfRange(self.relock_seconds));
        }
        if let Some(&m) = self.warn_minutes.iter().find(|m| !(1..=120).contains(*m)) {
            return Err(ConfigError::WarnOutOfRange(m));
        }
        for (i, window) in self.windows.iter().enumerate() {
            if window.days.is_empty() {
                return Err(ConfigError::NoDays(i));
            }
            if window.start == window.end {
                return Err(ConfigError::EmptyWindow(i));
            }
            let mut names = std::collections::BTreeSet::new();
            if window
                .devices
                .iter()
                .any(|name| name.trim().is_empty() || !names.insert(name.to_lowercase()))
            {
                return Err(ConfigError::BadDevices(i));
            }
        }
        Ok(())
    }

    /// The windows that apply to the device called `device`. A device that
    /// doesn't know its name yet gets them all: better too strict than none.
    pub fn for_device(&self, device: Option<&str>) -> Schedule {
        let mut schedule = self.clone();
        if let Some(device) = device {
            schedule.windows.retain(|window| {
                window.devices.is_empty()
                    || window
                        .devices
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(device))
            });
        }
        schedule
    }

    /// The same schedule with nights moved later.
    pub fn delayed(mut self, delays: Vec<Delay>) -> Schedule {
        self.delays = delays;
        self
    }

    /// A window's night starting on `date`, moved by any delay.
    fn occurrence(
        &self,
        window: &NightWindow,
        date: chrono::NaiveDate,
    ) -> Option<(NaiveDateTime, NaiveDateTime)> {
        let (start, end) = window.occurrence_on(date)?;
        let minutes: u32 = self
            .delays
            .iter()
            .filter(|delay| delay.from <= start && start < delay.until)
            .map(|delay| delay.minutes)
            .sum();
        let start = start + chrono::Duration::minutes(i64::from(minutes));
        (start < end).then_some((start, end))
    }

    /// Whether `now` (local wall-clock time) falls inside night mode.
    pub fn is_night(&self, now: NaiveDateTime) -> bool {
        // Yesterday matters because a window can run past midnight.
        let yesterday = now.date().checked_sub_days(Days::new(1));
        self.windows.iter().any(|window| {
            [yesterday, Some(now.date())]
                .into_iter()
                .flatten()
                .filter_map(|date| self.occurrence(window, date))
                .any(|(start, end)| start <= now && now < end)
        })
    }

    /// The next time a window starts strictly after `now`.
    pub fn next_start(&self, now: NaiveDateTime) -> Option<NaiveDateTime> {
        self.windows
            .iter()
            .flat_map(|window| {
                // Every weekday appears within 8 days, including today's
                // weekday next week if today's start has already passed.
                (0..=7).filter_map(move |offset| {
                    let date = now.date().checked_add_days(Days::new(offset))?;
                    self.occurrence(window, date).map(|(start, _)| start)
                })
            })
            .filter(|start| *start > now)
            .min()
    }
}

impl NightWindow {
    fn occurrence_on(&self, date: chrono::NaiveDate) -> Option<(NaiveDateTime, NaiveDateTime)> {
        if !self.days.contains(&date.weekday()) {
            return None;
        }
        let start = date.and_time(self.start);
        let end_date = if self.end <= self.start {
            date.checked_add_days(Days::new(1))?
        } else {
            date
        };
        Some((start, end_date.and_time(self.end)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Warning {
    /// Whole minutes left until night mode, rounded up.
    pub minutes_left: u32,
    pub starts_at: NaiveDateTime,
}

/// Decides when to warn, so that each threshold fires once per night and a PC
/// turned on late still gets a single warning.
#[derive(Debug, Default)]
pub struct WarningTracker {
    last: Option<(NaiveDateTime, u32)>,
}

impl WarningTracker {
    pub fn poll(&mut self, schedule: &Schedule, now: NaiveDateTime) -> Option<Warning> {
        if schedule.is_night(now) {
            return None;
        }
        let starts_at = schedule.next_start(now)?;
        let seconds_left = (starts_at - now).num_seconds();
        let threshold = schedule
            .warn_minutes
            .iter()
            .copied()
            .filter(|&minutes| i64::from(minutes) * 60 >= seconds_left)
            .min()?;
        if let Some((last_start, last_threshold)) = self.last
            && last_start == starts_at
            && threshold >= last_threshold
        {
            return None;
        }
        self.last = Some((starts_at, threshold));
        Some(Warning {
            minutes_left: u32::try_from((seconds_left + 59) / 60).unwrap_or(u32::MAX),
            starts_at,
        })
    }
}

pub(crate) mod hhmm {
    use chrono::NaiveTime;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    const FORMAT: &str = "%H:%M";

    pub fn serialize<S: Serializer>(time: &NaiveTime, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&time.format(FORMAT).to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NaiveTime, D::Error> {
        let text = String::deserialize(deserializer)?;
        NaiveTime::parse_from_str(&text, FORMAT).map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use chrono::Weekday::{Fri, Mon, Sat, Sun, Thu, Tue, Wed};

    /// 2026-11-02 is a Monday.
    fn at(day: u32, hour: u32, minute: u32, second: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, day)
            .unwrap()
            .and_hms_opt(hour, minute, second)
            .unwrap()
    }

    fn time(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
    }

    fn schedule(days: Vec<Weekday>, start: NaiveTime, end: NaiveTime) -> Schedule {
        Schedule {
            windows: vec![NightWindow {
                days,
                start,
                end,
                devices: vec![],
            }],
            warn_minutes: vec![15, 5, 1],
            relock_seconds: 60,
            delays: vec![],
        }
    }

    #[test]
    fn a_delay_moves_that_night_only() {
        // Monday 2026-11-30, 22:30 to 06:30; the budget day starts at 04:00.
        let monday = chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let at = |d: u32, h: u32, m: u32| {
            chrono::NaiveDate::from_ymd_opt(2026, 11, d)
                .or_else(|| chrono::NaiveDate::from_ymd_opt(2026, 12, d - 30))
                .unwrap()
                .and_time(time(h, m))
        };
        let mut every_day = schedule(vec![Mon, Tue], time(22, 30), time(6, 30));
        every_day = every_day.delayed(vec![Delay::for_day(monday, time(4, 0), 60).unwrap()]);
        assert!(!every_day.is_night(at(30, 23, 0)));
        assert!(every_day.is_night(at(30, 23, 30)));
        assert_eq!(every_day.next_start(at(30, 21, 0)), Some(at(30, 23, 30)));
        // Past the budget day's end it's still Monday's night.
        assert!(every_day.is_night(at(31, 5, 0)));
        // Tuesday's night isn't moved.
        assert_eq!(every_day.next_start(at(31, 12, 0)), Some(at(31, 22, 30)));

        let skipped = schedule(vec![Mon], time(22, 30), time(6, 30))
            .delayed(vec![Delay::for_day(monday, time(4, 0), 12 * 60).unwrap()]);
        assert!(!skipped.is_night(at(30, 23, 0)));
        assert!(!skipped.is_night(at(31, 5, 0)));
    }

    fn overnight_monday() -> Schedule {
        schedule(vec![Mon], time(22, 30), time(6, 30))
    }

    #[test]
    fn overnight_window_covers_both_sides_of_midnight() {
        let s = overnight_monday();
        assert!(!s.is_night(at(2, 22, 29, 59)));
        assert!(s.is_night(at(2, 22, 30, 0)));
        assert!(s.is_night(at(3, 0, 0, 0)));
        assert!(s.is_night(at(3, 6, 29, 59)));
        assert!(!s.is_night(at(3, 6, 30, 0)));
    }

    #[test]
    fn overnight_window_only_applies_to_its_start_day() {
        let s = overnight_monday();
        // Sunday night into Monday morning isn't covered: Sunday isn't listed.
        assert!(!s.is_night(at(2, 1, 0, 0)));
        // Tuesday night isn't covered either.
        assert!(!s.is_night(at(3, 23, 0, 0)));
    }

    #[test]
    fn same_day_window_ends_the_same_day() {
        let s = schedule(vec![Mon], time(13, 0), time(14, 0));
        assert!(s.is_night(at(2, 13, 30, 0)));
        assert!(!s.is_night(at(2, 14, 0, 0)));
        assert!(!s.is_night(at(3, 13, 30, 0)));
    }

    #[test]
    fn window_ending_at_midnight_is_handled() {
        let s = schedule(vec![Mon], time(22, 0), time(0, 0));
        assert!(s.is_night(at(2, 23, 59, 59)));
        assert!(!s.is_night(at(3, 0, 0, 0)));
    }

    #[test]
    fn overlapping_windows_are_night_if_any_matches() {
        let mut s = overnight_monday();
        s.windows.push(NightWindow {
            days: vec![Tue],
            start: time(5, 0),
            end: time(8, 0),
            devices: vec![],
        });
        assert!(s.is_night(at(3, 6, 45, 0)));
        assert!(!s.is_night(at(3, 8, 0, 0)));
    }

    #[test]
    fn windows_can_be_for_some_devices_only() {
        let mut s = overnight_monday();
        s.windows.push(NightWindow {
            days: vec![Mon],
            start: time(20, 0),
            end: time(22, 30),
            devices: vec!["Gaming PC".into()],
        });
        let early = at(2, 21, 0, 0);
        assert!(s.for_device(Some("gaming pc")).is_night(early));
        assert!(!s.for_device(Some("Laptop")).is_night(early));
        // Windows for every device still apply to both.
        assert!(s.for_device(Some("Laptop")).is_night(at(2, 23, 0, 0)));
        // Not knowing its name yet, a device takes every window.
        assert!(s.for_device(None).is_night(early));
    }

    #[test]
    fn device_lists_must_be_clean() {
        let mut s = overnight_monday();
        s.windows[0].devices = vec!["PC".into(), "pc".into()];
        assert_eq!(s.validate(), Err(ConfigError::BadDevices(0)));
        s.windows[0].devices = vec![" ".into()];
        assert_eq!(s.validate(), Err(ConfigError::BadDevices(0)));
        s.windows[0].devices = vec!["PC".into()];
        assert_eq!(s.validate(), Ok(()));
    }

    #[test]
    fn device_lists_are_left_out_when_empty() {
        let json = serde_json::to_value(overnight_monday()).unwrap();
        assert!(json["windows"][0].get("devices").is_none());
    }

    #[test]
    fn empty_schedule_is_never_night_and_has_no_next_start() {
        let mut s = overnight_monday();
        s.windows.clear();
        assert!(!s.is_night(at(2, 23, 0, 0)));
        assert_eq!(s.next_start(at(2, 23, 0, 0)), None);
    }

    #[test]
    fn next_start_finds_today_later_or_next_week() {
        let s = overnight_monday();
        assert_eq!(s.next_start(at(2, 12, 0, 0)), Some(at(2, 22, 30, 0)));
        // Exactly at the start, the next one is a week later.
        assert_eq!(s.next_start(at(2, 22, 30, 0)), Some(at(9, 22, 30, 0)));
        assert_eq!(s.next_start(at(3, 12, 0, 0)), Some(at(9, 22, 30, 0)));
    }

    #[test]
    fn next_start_picks_the_earliest_across_days() {
        let s = schedule(
            vec![Mon, Tue, Wed, Thu, Fri, Sat, Sun],
            time(22, 30),
            time(6, 30),
        );
        assert_eq!(s.next_start(at(5, 7, 0, 0)), Some(at(5, 22, 30, 0)));
    }

    #[test]
    fn each_warning_fires_once_in_order() {
        let s = overnight_monday();
        let mut tracker = WarningTracker::default();
        assert_eq!(tracker.poll(&s, at(2, 22, 14, 59)), None);

        let first = tracker.poll(&s, at(2, 22, 15, 0)).unwrap();
        assert_eq!(first.minutes_left, 15);
        assert_eq!(first.starts_at, at(2, 22, 30, 0));
        assert_eq!(tracker.poll(&s, at(2, 22, 15, 1)), None);
        assert_eq!(tracker.poll(&s, at(2, 22, 24, 59)), None);

        assert_eq!(tracker.poll(&s, at(2, 22, 25, 0)).unwrap().minutes_left, 5);
        assert_eq!(tracker.poll(&s, at(2, 22, 26, 0)), None);

        assert_eq!(tracker.poll(&s, at(2, 22, 29, 0)).unwrap().minutes_left, 1);
        assert_eq!(tracker.poll(&s, at(2, 22, 29, 30)), None);
        assert_eq!(tracker.poll(&s, at(2, 22, 30, 0)), None);
    }

    #[test]
    fn starting_late_gives_one_warning_with_the_real_time_left() {
        let s = overnight_monday();
        let mut tracker = WarningTracker::default();
        // 3m30s left is inside the 5-minute threshold and rounds up to 4.
        assert_eq!(tracker.poll(&s, at(2, 22, 26, 30)).unwrap().minutes_left, 4);
        assert_eq!(tracker.poll(&s, at(2, 22, 26, 31)), None);
    }

    #[test]
    fn warnings_fire_again_for_the_next_night() {
        let s = schedule(vec![Mon, Tue], time(22, 30), time(6, 30));
        let mut tracker = WarningTracker::default();
        assert!(tracker.poll(&s, at(2, 22, 29, 0)).is_some());
        assert_eq!(tracker.poll(&s, at(3, 12, 0, 0)), None);
        assert_eq!(tracker.poll(&s, at(3, 22, 15, 0)).unwrap().minutes_left, 15);
    }

    #[test]
    fn no_warning_during_night_or_without_thresholds() {
        let mut s = overnight_monday();
        let mut tracker = WarningTracker::default();
        assert_eq!(tracker.poll(&s, at(2, 23, 0, 0)), None);
        s.warn_minutes.clear();
        assert_eq!(tracker.poll(&s, at(2, 22, 29, 0)), None);
    }

    #[test]
    fn validation_rejects_bad_values() {
        let good = Config {
            version: 1,
            night: overnight_monday(),
            limits: Limits::default(),
        };
        assert_eq!(good.validate(), Ok(()));

        let mut c = good.clone();
        c.version = 0;
        assert_eq!(c.validate(), Err(ConfigError::VersionZero));

        let mut c = good.clone();
        c.night.relock_seconds = 5;
        assert_eq!(c.validate(), Err(ConfigError::RelockOutOfRange(5)));

        let mut c = good.clone();
        c.night.warn_minutes = vec![0];
        assert_eq!(c.validate(), Err(ConfigError::WarnOutOfRange(0)));

        let mut c = good.clone();
        c.night.windows[0].days.clear();
        assert_eq!(c.validate(), Err(ConfigError::NoDays(0)));

        let mut c = good;
        c.night.windows[0].end = c.night.windows[0].start;
        assert_eq!(c.validate(), Err(ConfigError::EmptyWindow(0)));
    }

    #[test]
    fn config_json_uses_readable_days_and_times() {
        let json = r#"{
            "version": 3,
            "night": {
                "windows": [{"days": ["Mon", "Sun"], "start": "22:30", "end": "06:30"}],
                "warn_minutes": [15, 5, 1],
                "relock_seconds": 60
            }
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.version, 3);
        assert_eq!(config.night.windows[0].days, vec![Mon, Sun]);
        assert_eq!(config.night.windows[0].start, time(22, 30));

        let back = serde_json::to_string(&config).unwrap();
        assert!(back.contains(r#""start":"22:30""#), "{back}");
        assert_eq!(serde_json::from_str::<Config>(&back).unwrap(), config);
    }

    #[test]
    fn config_json_rejects_typos() {
        let json = r#"{"version": 1, "night": {"windows": [], "warn_minutes": [],
            "relock_seconds": 60, "relock_secs": 10}}"#;
        assert!(serde_json::from_str::<Config>(json).is_err());
    }
}
