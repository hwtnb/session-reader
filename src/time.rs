//! Times: read from transcripts and files, shown local and to the minute.

use std::sync::LazyLock;

use jiff::Timestamp;
use jiff::civil::{self, Date};
use jiff::tz::TimeZone;
use regex::Regex;

pub type Time = Timestamp;

/// The start of an ISO-8601 timestamp in UTC, as transcripts record them.
pub fn parse(stamp: &str) -> Option<Time> {
    static STAMP_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})[T ]([0-9]{2}):([0-9]{2}):([0-9]{2})")
            .unwrap()
    });
    let found = STAMP_RE.captures(stamp)?;
    let part = |index: usize| found[index].parse::<i8>().ok();
    let year = found[1].parse::<i16>().ok().filter(|year| *year > 0)?;
    let date = Date::new(year, part(2)?, part(3)?).ok()?;
    let time = civil::Time::new(part(4)?, part(5)?, part(6)?, 0).ok()?;
    TimeZone::UTC.to_timestamp(date.to_datetime(time)).ok()
}

/// Nanoseconds since 1970, as files and databases count; 0 is no time.
pub fn from_nanos(nanos: i64) -> Option<Time> {
    (nanos != 0).then(|| Timestamp::from_nanosecond(nanos.into()).ok())?
}

/// `YYYY-MM-DD HH:MM`, local.
pub fn local(time: Time) -> String {
    time.to_zoned_datetime(TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

/// Local midnight of `YYYY-MM-DD`.
pub fn local_midnight(date: &str) -> Option<Time> {
    let date = Date::strptime("%Y-%m-%d", date).ok()?;
    let midnight = TimeZone::system().to_timestamp(date.at(0, 0, 0, 0));
    // A day at either end of the calendar can fall outside what a time holds.
    let end = if date.year() > 0 {
        Time::MAX
    } else {
        Time::MIN
    };
    Some(midnight.unwrap_or(end))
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
            parse("2026-01-02T03:04:05Z").unwrap().as_second(),
            1_767_323_045
        );
        for stamp in [
            "",
            "soon",
            "2026-13-01T00:00:00Z",
            "2026-02-30T00:00:00Z",
            "2026-01-02T24:00:00Z",
            "2026-01-02T23:59:60Z",
            "0000-01-02T03:04:05Z",
        ] {
            assert_eq!(parse(stamp), None, "{stamp}");
        }
    }

    #[test]
    fn a_day_at_the_end_of_the_calendar_is_still_a_day() {
        assert!(local_midnight("2026-06-01").is_some());
        assert!(local_midnight("9999-12-31").is_some());
        for date in ["", "soon", "2026-02-30", "2026-06-01x"] {
            assert_eq!(local_midnight(date), None, "{date}");
        }
    }

    #[test]
    fn no_time_is_not_the_epoch() {
        assert_eq!(from_nanos(0), None);
        assert_eq!(
            from_nanos(1_500_000_000).unwrap().subsec_nanosecond(),
            500_000_000
        );
    }
}
