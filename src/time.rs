//! Times: read from transcripts and files, shown local and to the minute.

use std::sync::LazyLock;

use jiff::Timestamp;
use jiff::civil::{self, Date};
use jiff::tz::TimeZone;
use regex::Regex;

pub type Time = Timestamp;

/// The start of an ISO-8601 timestamp in UTC, as transcripts record them:
/// `YYYY-MM-DDTHH:MM:SS`, or with a space for the `T`. Every record has one.
pub fn parse(stamp: &str) -> Option<Time> {
    let stamp = stamp.as_bytes().first_chunk::<19>()?;
    let separated = [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')]
        .iter()
        .all(|&(at, separator)| stamp[at] == separator);
    if !separated || !matches!(stamp[10], b'T' | b' ') {
        return None;
    }
    let digit = |at: usize| stamp[at].is_ascii_digit().then(|| stamp[at] - b'0');
    let part = |at: usize| i8::try_from(digit(at)? * 10 + digit(at + 1)?).ok();
    let year = i16::from(part(0)?) * 100 + i16::from(part(2)?);
    let date = Date::new(year, part(5)?, part(8)?)
        .ok()
        .filter(|_| year > 0)?;
    let time = civil::Time::new(part(11)?, part(14)?, part(17)?, 0).ok()?;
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

/// Local midnight of `YYYY-MM-DD`. The month and the day may be one digit,
/// and such a day may be padded with a space, as `date +%e` prints it.
pub fn local_midnight(date: &str) -> Option<Time> {
    static DATE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([0-9]{4})-([0-9]{1,2})-([0-9]{1,2}| [0-9])$").unwrap());
    let found = DATE_RE.captures(date.trim_matches(|c: char| c.is_ascii_whitespace()))?;
    let part = |index: usize| found[index].trim_start().parse::<i8>().ok();
    let year = found[1].parse::<i16>().ok().filter(|year| *year > 0)?;
    let date = Date::new(year, part(2)?, part(3)?).ok()?;
    let midnight = TimeZone::system().to_timestamp(date.at(0, 0, 0, 0));
    // The last day of the calendar can fall outside what a time holds.
    Some(midnight.unwrap_or(Time::MAX))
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
            "2026-01-02T03:04:0",
            "2026-01-02t03:04:05Z",
            "2026-01-02T03-04-05Z",
            "2026-01-02T03:04:/5Z",
            "+026-01-02T03:04:05Z",
            "２026-01-02T03:04:05Z",
        ] {
            assert_eq!(parse(stamp), None, "{stamp}");
        }
    }

    #[test]
    fn a_day_at_the_end_of_the_calendar_is_still_a_day() {
        let day = local_midnight("2026-06-01");
        assert!(day.is_some());
        for date in [
            "2026-6-1",
            "2026-06-1",
            "2026-06- 1",
            " 2026-06-01",
            "2026-06-01\n",
        ] {
            assert_eq!(local_midnight(date), day, "{date:?}");
        }
        assert!(local_midnight("0001-01-01") < day);
        assert!(local_midnight("9999-12-31") > day);
        for date in [
            "",
            "soon",
            "2026-02-30",
            "2026-06-01x",
            "+2026-06-01",
            "26-06-01",
            "0000-01-01",
            "2026-06-001",
            "2026 -06-01",
            "2026-06- 01",
            "2026-06-  1",
            "2026- 6-01",
        ] {
            assert_eq!(local_midnight(date), None, "{date:?}");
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
