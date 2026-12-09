//! Time the person can't move by changing the device's clock or time zone
//! settings: the server's time, carried forward by a counter that runs from
//! when the device started, sleep included, which setting the clock doesn't
//! touch. Until the server answers, the device's clock at start is used,
//! never earlier than the last time Pact saw.

use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};

/// The counter since the device started, sleep included. `None` where the
/// system has none, and then the device's clock is used.
pub fn since_boot() -> Option<Duration> {
    boot::read()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod boot {
    use std::time::Duration;

    pub fn read() -> Option<Duration> {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `time` is a valid timespec for the call to fill.
        let status = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) };
        (status == 0).then(|| {
            Duration::new(
                u64::try_from(time.tv_sec).unwrap_or(0),
                u32::try_from(time.tv_nsec).unwrap_or(0),
            )
        })
    }
}

#[cfg(windows)]
mod boot {
    use std::time::Duration;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Milliseconds since Windows started, sleep and hibernation included.
        fn GetTickCount64() -> u64;
    }

    pub fn read() -> Option<Duration> {
        // SAFETY: takes nothing and can't fail.
        Some(Duration::from_millis(unsafe { GetTickCount64() }))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
mod boot {
    pub fn read() -> Option<std::time::Duration> {
        None
    }
}

/// The household's time zone, as the server sends it: enough to tell local
/// time without the zone's rules, until the next change of offset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Zone {
    pub name: String,
    /// Seconds ahead of UTC.
    pub offset: i32,
    #[serde(default)]
    pub next: Option<ZoneChange>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneChange {
    pub at: i64,
    pub offset: i32,
}

impl Zone {
    pub fn offset_at(&self, unix: i64) -> i32 {
        match &self.next {
            Some(change) if unix >= change.at => change.offset,
            _ => self.offset,
        }
    }
}

/// Local time at a Unix time: in the household's zone once the server has
/// said which, otherwise in the device's.
pub fn local(unix: i64, zone: Option<&Zone>) -> NaiveDateTime {
    let utc = DateTime::from_timestamp(unix, 0).unwrap_or_default();
    match zone {
        Some(zone) => utc.naive_utc() + chrono::Duration::seconds(i64::from(zone.offset_at(unix))),
        None => utc.with_timezone(&Local).naive_local(),
    }
}

/// Unix seconds at a reading of the counter.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    unix: i64,
    boot: Duration,
}

#[derive(Debug)]
pub struct Clock {
    anchor: Option<Anchor>,
    /// The anchor is the server's time, not the device's.
    from_server: bool,
    /// Never earlier than this: the last time Pact saw before starting.
    floor: i64,
}

impl Clock {
    /// Starts from the device's clock, but not before `floor`.
    pub fn start(floor: Option<i64>) -> Clock {
        Clock::start_at(floor, Utc::now().timestamp(), since_boot())
    }

    fn start_at(floor: Option<i64>, device: i64, boot: Option<Duration>) -> Clock {
        let floor = floor.unwrap_or(i64::MIN);
        Clock {
            anchor: boot.map(|boot| Anchor {
                unix: device.max(floor),
                boot,
            }),
            from_server: false,
            floor,
        }
    }

    /// Now, in Unix seconds.
    pub fn now(&self) -> i64 {
        self.now_at(Utc::now().timestamp(), since_boot())
    }

    fn now_at(&self, device: i64, boot: Option<Duration>) -> i64 {
        match (self.anchor, boot) {
            (Some(anchor), Some(boot)) => {
                let since = boot.saturating_sub(anchor.boot).as_secs();
                anchor.unix + i64::try_from(since).unwrap_or(i64::MAX / 2)
            }
            // No counter: only the floor protects against going back.
            _ => device.max(self.floor),
        }
    }

    /// Whether the time comes from the server.
    pub fn from_server(&self) -> bool {
        self.from_server
    }

    /// Takes the server's time, `server` Unix seconds at the counter reading
    /// `boot`. Returns by how many seconds that moved this clock.
    pub fn set_from_server(&mut self, server: i64, boot: Option<Duration>) -> i64 {
        let Some(boot) = boot else {
            // Without a counter it couldn't be carried forward.
            return 0;
        };
        let before = self.now_at(Utc::now().timestamp(), Some(boot));
        self.anchor = Some(Anchor { unix: server, boot });
        self.from_server = true;
        self.floor = self.floor.min(server);
        server - before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(s: u64) -> Option<Duration> {
        Some(Duration::from_secs(s))
    }

    #[test]
    fn changing_the_device_clock_changes_nothing() {
        let clock = Clock::start_at(None, 1_000_000, secs(50));
        // An hour later on the counter, whatever the device's clock says.
        assert_eq!(clock.now_at(1_000_000 - 86_400, secs(3_650)), 1_003_600);
        assert_eq!(clock.now_at(1_000_000 + 86_400, secs(3_650)), 1_003_600);
    }

    #[test]
    fn a_clock_set_back_before_starting_is_held_at_the_last_time_seen() {
        let clock = Clock::start_at(Some(2_000_000), 1_000_000, secs(10));
        assert_eq!(clock.now_at(1_000_000, secs(70)), 2_000_060);
    }

    #[test]
    fn the_server_time_wins_and_is_carried_forward() {
        let mut clock = Clock::start_at(None, 5_000_000, secs(100));
        clock.set_from_server(1_000_000, secs(160));
        assert!(clock.from_server());
        assert_eq!(clock.now_at(9_999_999, secs(220)), 1_000_060);
    }

    #[test]
    fn local_time_follows_the_household_zone_and_its_next_change() {
        let zone = Zone {
            name: "Europe/Paris".into(),
            offset: 3600,
            next: Some(ZoneChange {
                at: 1_806_195_600,
                offset: 7200,
            }),
        };
        let text = |unix| local(unix, Some(&zone)).format("%d %H:%M").to_string();
        assert_eq!(text(1_806_195_599), "28 01:59");
        assert_eq!(text(1_806_195_600), "28 03:00");
    }

    #[test]
    fn without_a_counter_the_floor_still_holds() {
        let clock = Clock::start_at(Some(2_000_000), 1_000_000, None);
        assert_eq!(clock.now_at(1_500_000, None), 2_000_000);
        assert_eq!(clock.now_at(2_500_000, None), 2_500_000);
    }
}
