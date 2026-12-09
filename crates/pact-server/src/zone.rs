//! The household's time zone. Devices take local time from it rather than
//! from their own settings, so changing the time zone on a device moves
//! neither night mode nor the day's limits.

use chrono::{DateTime, NaiveDate, Offset, TimeZone, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

/// When none was chosen, nor set with `PACT_TIME_ZONE`.
pub const DEFAULT: &str = "Europe/Paris";

/// How far ahead to look for the next change of offset, such as summer time.
const LOOK_AHEAD_DAYS: i64 = 400;

pub fn get(db: &Connection) -> Tz {
    let chosen: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE name = 'time_zone'",
            [],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    chosen
        .or_else(|| std::env::var("PACT_TIME_ZONE").ok())
        .and_then(|name| name.parse().ok())
        .unwrap_or(chrono_tz::Europe::Paris)
}

/// Refuses names that aren't time zones, such as "Paris".
pub fn set(db: &Connection, name: &str) -> Result<Tz, String> {
    let zone: Tz = name
        .parse()
        .map_err(|_| format!("{name:?} isn't a time zone, such as Europe/Paris"))?;
    db.execute(
        "INSERT OR REPLACE INTO settings (name, value) VALUES ('time_zone', ?1)",
        params![zone.name()],
    )
    .map_err(|e| e.to_string())?;
    Ok(zone)
}

/// Today's date there.
pub fn today(zone: Tz) -> NaiveDate {
    Utc::now().with_timezone(&zone).date_naive()
}

fn offset(zone: Tz, unix: i64) -> i32 {
    let at = DateTime::from_timestamp(unix, 0)
        .unwrap_or_default()
        .naive_utc();
    zone.offset_from_utc_datetime(&at).fix().local_minus_utc()
}

/// What a device needs to tell local time without the zone's rules: the
/// offset now, and the next change and the offset after it, so summer time
/// still starts on time on a device that's offline for a while.
pub fn for_device(zone: Tz, unix: i64) -> Value {
    let now = offset(zone, unix);
    let mut next = None;
    let mut day = unix;
    for _ in 0..LOOK_AHEAD_DAYS {
        let later = day + 86_400;
        if offset(zone, later) != now {
            // The change is within this day: find its second.
            let (mut low, mut high) = (day, later);
            while high - low > 1 {
                let middle = low + (high - low) / 2;
                if offset(zone, middle) == now {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            next = Some(json!({ "at": high, "offset": offset(zone, high) }));
            break;
        }
        day = later;
    }
    json!({ "name": zone.name(), "offset": now, "next": next })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_when_summer_time_starts_in_paris() {
        // 1 March 2027, 12:00 UTC: winter time, until 28 March 01:00 UTC.
        let zone = for_device(chrono_tz::Europe::Paris, 1_803_902_400);
        assert_eq!(zone["offset"], 3600);
        assert_eq!(zone["next"]["at"], 1_806_195_600);
        assert_eq!(zone["next"]["offset"], 7200);
    }

    #[test]
    fn zones_without_changes_have_no_next() {
        let zone = for_device(chrono_tz::UTC, 1_803_902_400);
        assert_eq!(zone["offset"], 0);
        assert!(zone["next"].is_null());
    }
}
