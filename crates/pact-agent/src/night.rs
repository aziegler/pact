//! Night mode: warnings before, and locking during.

use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use pact_core::{Schedule, WarningTracker};

use crate::platform::{Link, Platform};

#[derive(Default)]
pub struct Night {
    tracker: WarningTracker,
    last_lock: Option<Instant>,
}

pub enum NightStep {
    Nothing,
    Warned(String),
}

impl Night {
    pub fn tick(
        &mut self,
        schedule: &Schedule,
        now: NaiveDateTime,
        at: Instant,
        platform: &mut dyn Platform,
        later: Option<&Link>,
    ) -> NightStep {
        if schedule.is_night(now) {
            let every = Duration::from_secs(u64::from(schedule.relock_seconds.max(1)));
            if self
                .last_lock
                .is_none_or(|last| at.saturating_duration_since(last) >= every)
            {
                self.last_lock = Some(at);
                platform.lock();
            }
            return NightStep::Nothing;
        }
        // The next night should lock straight away.
        self.last_lock = None;
        match self.tracker.poll(schedule, now) {
            Some(warning) => {
                let minutes = warning.minutes_left;
                let unit = if minutes == 1 { "minute" } else { "minutes" };
                let text = format!(
                    "Night mode starts in {minutes} {unit}, at {}. The screen will lock then.",
                    warning.starts_at.format("%H:%M"),
                );
                match later {
                    Some(link) => platform.notify_with_link(&text, link),
                    None => platform.notify(&text),
                }
                NightStep::Warned(text)
            }
            None => NightStep::Nothing,
        }
    }
}
