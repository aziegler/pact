//! What the agent keeps between restarts: today's usage, finished days and
//! events the server hasn't received yet, and when it was last alive.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use chrono::{NaiveDate, NaiveTime};
use pact_core::{Delay, EventKind, Ledger};
use serde::{Deserialize, Serialize};

use crate::files::write_atomic;

/// Kept if the server is out of reach for a long time; older ones are dropped.
pub const MAX_EVENTS: usize = 500;
/// The server takes at most 31 days per report: today and 30 finished ones.
pub const MAX_UNSENT_DAYS: usize = 30;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// Counts up, so confirmed events can be forgotten exactly.
    #[serde(default)]
    pub seq: u64,
    /// Unix seconds.
    pub at: i64,
    #[serde(default, skip_serializing_if = "EventKind::is_info")]
    pub kind: EventKind,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    pub ledger: Ledger,
    /// Finished days not yet confirmed by the server, oldest first.
    #[serde(default)]
    pub unsent_days: Vec<Ledger>,
    /// Events not yet confirmed by the server, oldest first.
    #[serde(default)]
    pub events: Vec<Event>,
    /// Unix seconds, saved regularly, to notice when the agent wasn't running.
    #[serde(default)]
    pub alive_at: Option<i64>,
    /// `alive_at` with the counter since the device started, in
    /// milliseconds, at that moment: lets other programs, such as Windows'
    /// helpers, tell the time without trusting the device's clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alive_boot_ms: Option<u64>,
    /// The household's time zone, once the server has said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<crate::clock::Zone>,
    /// Unix seconds of the last report the server accepted.
    #[serde(default)]
    pub synced_at: Option<i64>,
    /// Events dropped because the queue was full, not yet reported.
    #[serde(default)]
    pub dropped: usize,
    #[serde(default)]
    pub next_seq: u64,
    /// This device's name on the server, once it has said.
    #[serde(default)]
    pub device_name: Option<String>,
    /// The person this device belongs to on the server, once it has said.
    #[serde(default)]
    pub owner: Option<i64>,
    /// The build that last ran, to notice updates and for `status`.
    #[serde(default)]
    pub program: Option<String>,
    /// Whether the agent last ended by being asked to stop, rather than
    /// being killed or losing power.
    #[serde(default)]
    pub clean_stop: bool,
    /// The server the rules in force came from, to notice a move to another.
    #[serde(default)]
    pub rules_from: Option<String>,
    /// Minutes night mode starts later, per budget day ("later tonight").
    /// Kept past the day's end: that night may still be going on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub night_delays: BTreeMap<NaiveDate, u32>,
    /// Whether the owner can take more time themselves, as the server last
    /// said: if not, no "More time…" or "Later tonight…" buttons. Unknown
    /// (older servers) shows them.
    #[serde(default)]
    pub more_time: Option<bool>,
    /// From the server: false when this device is held at its build.
    #[serde(default)]
    pub updates: Option<bool>,
    /// Websites the owner sorted into groups themselves, from the server.
    /// Not in the rules, which everyone can read.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sites: BTreeMap<String, String>,
}

impl State {
    pub fn new(today: NaiveDate) -> Self {
        State {
            ledger: Ledger::new(today),
            unsent_days: Vec::new(),
            events: Vec::new(),
            alive_at: None,
            alive_boot_ms: None,
            zone: None,
            synced_at: None,
            dropped: 0,
            next_seq: 0,
            device_name: None,
            owner: None,
            program: None,
            clean_stop: false,
            rules_from: None,
            night_delays: BTreeMap::new(),
            more_time: None,
            updates: None,
            sites: BTreeMap::new(),
        }
    }

    /// The nights moved later, for [`pact_core::Schedule::delayed`].
    pub fn delays(&self, day_starts: NaiveTime) -> Vec<Delay> {
        self.night_delays
            .iter()
            .filter_map(|(day, minutes)| Delay::for_day(*day, day_starts, *minutes))
            .collect()
    }

    /// Whether to show buttons for taking more time.
    pub fn offers_more_time(&self) -> bool {
        self.more_time != Some(false)
    }

    /// The dashboard page to move tonight's night mode later, once the
    /// device knows its server and owner.
    pub fn later_tonight_url(&self) -> Option<String> {
        if !self.offers_more_time() {
            return None;
        }
        let base = self.rules_from.as_deref()?.trim_end_matches('/');
        let owner = self.owner?;
        Some(format!("{base}/?user={owner}&more=Night%20mode"))
    }

    /// The saved state, or a fresh one with the reason it couldn't be read.
    pub fn load(path: &Path, today: NaiveDate) -> (Self, Option<String>) {
        match fs::read_to_string(path) {
            Err(_) => (State::new(today), None),
            Ok(text) => match serde_json::from_str(&text) {
                Ok(state) => (state, None),
                Err(error) => (
                    State::new(today),
                    Some(format!(
                        "saved usage unreadable, starting from zero: {error}"
                    )),
                ),
            },
        }
    }

    /// Now, in Unix seconds, from the agent's last save rather than the
    /// device's clock, if this device has a counter since it started and
    /// hasn't restarted since that save.
    pub fn now(&self) -> Option<i64> {
        let (alive, saved) = (self.alive_at?, self.alive_boot_ms?);
        let boot = u64::try_from(crate::clock::since_boot()?.as_millis()).ok()?;
        let since = boot.checked_sub(saved)?;
        Some(alive + i64::try_from(since / 1000).ok()?)
    }

    /// Local time, in the household's zone once known.
    pub fn local(&self, unix: i64) -> chrono::NaiveDateTime {
        crate::clock::local(unix, self.zone.as_ref())
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(path, &text).map_err(|e| e.to_string())
    }

    pub fn push_event(&mut self, at: i64, kind: EventKind, message: impl Into<String>) {
        if self.events.len() >= MAX_EVENTS {
            self.events.remove(0);
            self.dropped += 1;
        }
        self.next_seq += 1;
        self.events.push(Event {
            seq: self.next_seq,
            at,
            kind,
            message: message.into(),
        });
    }

    /// Forgets what the server confirmed.
    pub fn confirmed(&mut self, days: &[NaiveDate], last_event: Option<u64>, dropped: usize) {
        self.unsent_days
            .retain(|ledger| !days.contains(&ledger.day));
        if let Some(last) = last_event {
            self.events.retain(|event| event.seq > last);
        }
        self.dropped = self.dropped.saturating_sub(dropped);
    }

    /// Moves to `today`, queueing the finished day for the server. Returns
    /// whether the day changed.
    pub fn roll_to(&mut self, today: NaiveDate) -> bool {
        if today < self.ledger.day {
            // The clock went back, as when the server corrects a clock that
            // was ahead. That day's count carries on where it was, and the
            // time counted since really belongs to it: a day already
            // counted never starts again from zero.
            let restored = self
                .unsent_days
                .iter()
                .position(|l| l.day == today)
                .map(|i| self.unsent_days.remove(i));
            let ahead = std::mem::replace(
                &mut self.ledger,
                restored.unwrap_or_else(|| pact_core::Ledger::new(today)),
            );
            for (group, &seconds) in &ahead.seconds {
                self.ledger.add(group, seconds);
            }
            for (app, &seconds) in &ahead.apps {
                self.ledger.add_app(app, seconds);
            }
            return true;
        }
        let Some(finished) = self.ledger.roll_to(today) else {
            return false;
        };
        if finished.seconds.values().any(|&s| s > 0) || !finished.apps.is_empty() {
            self.unsent_days.push(finished);
            if self.unsent_days.len() > MAX_UNSENT_DAYS {
                self.unsent_days.remove(0);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
    }

    #[test]
    fn a_clock_set_back_a_day_carries_on_counting_that_day() {
        let mut state = State::new(day(1));
        state.ledger.add("Games", 3600);
        // Ahead to the 2nd: the 1st is finished, and a fresh day starts.
        assert!(state.roll_to(day(2)));
        state.ledger.add("Games", 600);
        // Back to the 1st: its hour is back, with the 10 minutes since.
        assert!(state.roll_to(day(1)));
        assert_eq!(state.ledger.day, day(1));
        assert_eq!(state.ledger.seconds["Games"], 4200);
        assert!(state.unsent_days.is_empty());
        // And forward again: the 1st is finished once, not twice.
        assert!(state.roll_to(day(2)));
        assert_eq!(state.unsent_days.len(), 1);
        assert_eq!(state.unsent_days[0].seconds["Games"], 4200);
        assert!(state.ledger.seconds.is_empty());
    }

    #[test]
    fn full_event_queue_drops_the_oldest_and_counts_it() {
        let mut state = State::new(day(1));
        for i in 0..MAX_EVENTS + 3 {
            state.push_event(i as i64, EventKind::Info, format!("e{i}"));
        }
        assert_eq!(state.events.len(), MAX_EVENTS);
        assert_eq!(state.events[0].message, "e3");
        assert_eq!(state.dropped, 3);
    }

    #[test]
    fn rolling_queues_days_with_usage_only() {
        let mut state = State::new(day(1));
        assert!(state.roll_to(day(2)));
        assert!(state.unsent_days.is_empty());
        state.ledger.add("Games", 60);
        assert!(!state.roll_to(day(2)));
        assert!(state.roll_to(day(3)));
        assert_eq!(state.unsent_days.len(), 1);
        assert_eq!(state.unsent_days[0].day, day(2));
    }

    #[test]
    fn unsent_days_are_capped() {
        let mut state = State::new(day(1));
        let start = day(1);
        for i in 1..=40 {
            state.ledger.add("Games", 1);
            state.roll_to(start + chrono::Days::new(i));
        }
        assert_eq!(state.unsent_days.len(), MAX_UNSENT_DAYS);
        assert_eq!(state.unsent_days[0].day, start + chrono::Days::new(10));
    }
}
