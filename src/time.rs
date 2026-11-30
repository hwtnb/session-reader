//! Times: read from transcripts and files, shown local and to the minute.

use std::sync::LazyLock;

use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use regex::Regex;

pub type Time = DateTime<Utc>;

/// The start of an ISO-8601 timestamp in UTC, as transcripts record them.
pub fn parse(stamp: &str) -> Option<Time> {
    static STAMP_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})[T ]([0-9]{2}):([0-9]{2}):([0-9]{2})")
            .unwrap()
    });
    let found = STAMP_RE.captures(stamp)?;
    let part = |index: usize| found[index].parse::<u32>().unwrap_or(0);
    let year = i32::try_from(part(1)).ok().filter(|year| *year > 0)?;
    let naive =
        NaiveDate::from_ymd_opt(year, part(2), part(3))?.and_hms_opt(part(4), part(5), part(6))?;
    Some(Utc.from_utc_datetime(&naive))
}

/// Nanoseconds since 1970, as files and databases count; 0 is no time.
pub fn from_nanos(nanos: i64) -> Option<Time> {
    (nanos != 0).then(|| DateTime::from_timestamp_nanos(nanos))
}

/// `YYYY-MM-DD HH:MM`, local.
pub fn local(time: Time) -> String {
    time.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// Local midnight of `YYYY-MM-DD`.
pub fn local_midnight(date: &str) -> Option<Time> {
    let naive = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()?
        .and_hms_opt(0, 0, 0)?;
    let midnight = Local.from_local_datetime(&naive).earliest()?;
    Some(midnight.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dates_that_exist_are_read() {
        assert_eq!(
            parse("2026-01-02T03:04:05.678Z"),
            parse("2026-01-02 03:04:05")
        );
        assert_eq!(
            parse("2026-01-02T03:04:05Z").unwrap().timestamp(),
            1_767_323_045
        );
        for stamp in [
            "",
            "soon",
            "2026-13-01T00:00:00Z",
            "2026-02-30T00:00:00Z",
            "2026-01-02T24:00:00Z",
            "0000-01-02T03:04:05Z",
        ] {
            assert_eq!(parse(stamp), None, "{stamp}");
        }
    }

    #[test]
    fn no_time_is_not_the_epoch() {
        assert_eq!(from_nanos(0), None);
        assert_eq!(
            from_nanos(1_500_000_000).unwrap().timestamp_subsec_nanos(),
            500_000_000
        );
    }
}
