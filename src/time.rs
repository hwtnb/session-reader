//! Times as they are shown: local, to the minute.

use std::sync::LazyLock;

use chrono::{Local, NaiveDate, TimeZone, Utc};
use regex::Regex;

/// Times are kept in nanoseconds, as files have them; 0 is none.
pub const SECOND: i64 = 1_000_000_000;

static STAMP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d{4})-(\d\d)-(\d\d)[T ](\d\d):(\d\d):(\d\d)").unwrap());

/// ISO-8601 UTC timestamp -> local `YYYY-MM-DD HH:MM`.
pub fn local_time(stamp: &str) -> String {
    let Some(found) = STAMP_RE.captures(stamp) else {
        return String::new();
    };
    let part = |index: usize| found[index].parse::<u32>().unwrap_or(0);
    NaiveDate::from_ymd_opt(part(1) as i32, part(2), part(3))
        .filter(|_| part(1) > 0)
        .and_then(|date| date.and_hms_opt(part(4), part(5), part(6)))
        .map(|naive| {
            Utc.from_utc_datetime(&naive)
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

pub fn epoch_time(epoch: i64) -> String {
    if epoch == 0 {
        return String::new();
    }
    Local
        .timestamp_opt(epoch.div_euclid(SECOND), 0)
        .single()
        .map(|time| time.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// Local midnight of `YYYY-MM-DD`.
pub fn local_midnight(date: &str) -> Option<i64> {
    let naive = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()?
        .and_hms_opt(0, 0, 0)?;
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|time| time.timestamp().saturating_mul(SECOND))
}
