//! The tools' SQLite databases, opened so that nothing is written.

use std::path::Path;
use std::time::Duration;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

use crate::text::url_quote;

/// Open read-only. Falls back to immutable mode, which a WAL database needs
/// when its directory is not writable (sandboxes); the error is that mode's.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let open = |mode: &str| {
        let uri = format!("file:{}?{mode}", url_quote(&path.to_string_lossy()));
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
        let con = Connection::open_with_flags(&uri, flags)?;
        con.busy_timeout(Duration::from_secs(2))?;
        con.query_row("select count(*) from sqlite_master", [], |row| {
            row.get::<_, i64>(0)
        })?;
        Ok(con)
    };
    open("mode=ro").or_else(|_| open("immutable=1"))
}

/// What SQLite said, without what rusqlite adds: the URI of a database that
/// cannot be opened, or the statement and offset of a query that failed.
pub fn reason(error: &rusqlite::Error) -> String {
    if let rusqlite::Error::SqliteFailure(failure, _) = error
        && failure.code == rusqlite::ErrorCode::CannotOpen
    {
        return rusqlite::ffi::code_to_str(failure.extended_code.get()).to_string();
    }
    if let rusqlite::Error::SqlInputError { msg, .. } = error {
        return msg.clone();
    }
    error.to_string()
}

/// A column that should hold text, whatever it holds.
pub fn text(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
        ValueRef::Null | ValueRef::Blob(_) => String::new(),
    }
}

/// A column that should hold a number, whatever it holds.
pub fn number(value: ValueRef<'_>) -> f64 {
    match value {
        ValueRef::Integer(number) => number as f64,
        ValueRef::Real(number) => number,
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).parse().unwrap_or(0.0),
        ValueRef::Null | ValueRef::Blob(_) => 0.0,
    }
}

/// A column of milliseconds since 1970, in nanoseconds, when it holds any.
pub fn millis_as_nanos(value: ValueRef<'_>) -> Option<i64> {
    match value {
        ValueRef::Integer(0) => None,
        ValueRef::Integer(millis) => Some(millis.saturating_mul(1_000_000)),
        ValueRef::Null | ValueRef::Real(_) | ValueRef::Text(_) | ValueRef::Blob(_) => None,
    }
}

/// A column of seconds since 1970, in nanoseconds.
pub fn nanos(value: ValueRef<'_>) -> i64 {
    match value {
        ValueRef::Integer(seconds) => seconds.saturating_mul(1_000_000_000),
        // The cast stops at the ends of the range and takes NaN for 0.
        other @ (ValueRef::Null | ValueRef::Real(_) | ValueRef::Text(_) | ValueRef::Blob(_)) => {
            (number(other) * 1e9) as i64
        }
    }
}
