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
}

impl State {
    pub fn new(today: NaiveDate) -> Self {
        State {
            ledger: Ledger::new(today),
            unsent_days: Vec::new(),
            events: Vec::new(),
            alive_at: None,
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
