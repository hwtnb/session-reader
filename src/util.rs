//! Helpers shared by discovery, parsing and rendering.
//!
//! Output must match `skills/session-reader/scripts/session_reader.py` byte
//! for byte, so several helpers reproduce Python semantics (whitespace
//! handling, `json.dumps` formatting, glob rules) rather than Rust defaults.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use chrono::{Local, NaiveDate, TimeZone, Utc};
use regex::Regex;
use ruzstd::decoding::StreamingDecoder;
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

pub const EXIT_ERROR: i32 = 1;
pub const EXIT_AMBIGUOUS: i32 = 2;
pub const EXIT_NOT_FOUND: i32 = 3;

#[derive(Debug)]
pub struct ReaderError {
    pub message: String,
    pub code: i32,
}

impl ReaderError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_ERROR,
        }
    }

    pub fn with_code(message: impl Into<String>, code: i32) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
}

pub type Result<T> = std::result::Result<T, ReaderError>;

/// `eprintln!`, which would panic when stderr cannot be written either.
pub fn complain(message: &str) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

pub fn warn(message: &str) {
    complain(&format!("session-reader: {message}"));
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// `os.environ.get(name) or default`: an empty value counts as unset.
pub fn env_or(name: &str, default: impl FnOnce() -> PathBuf) -> PathBuf {
    match std::env::var_os(name) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => default(),
    }
}

pub fn expand_user(text: &str) -> PathBuf {
    if text == "~" {
        home()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(text)
    }
}

pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    fs::canonicalize(path).map(without_verbatim_prefix)
}

/// Windows resolves a path to its `\\?\` form, which spells it differently
/// from Python and takes a device such as `NUL` for an ordinary file name.
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(rest) if rest.get(1..2) == Some(":") => PathBuf::from(rest),
        _ => path,
    }
}

pub fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Times are kept in nanoseconds, as files have them; 0 is none.
pub const SECOND: i64 = 1_000_000_000;

pub fn mtime(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
        })
}

// ---- Python-compatible text handling

/// Python's `str.isspace`, which also counts the four ASCII separators.
pub fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub fn py_trim(text: &str) -> &str {
    text.trim_matches(is_py_space)
}

pub fn py_trim_start(text: &str) -> &str {
    text.trim_start_matches(is_py_space)
}

/// Collapse whitespace runs; `limit` 0 means no truncation.
pub fn one_line(text: &str, limit: usize) -> String {
    let joined = text
        .split(is_py_space)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if limit > 0 && joined.chars().count() > limit {
        let mut cut: String = joined.chars().take(limit - 1).collect();
        cut.push('…');
        cut
    } else {
        joined
    }
}

pub fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// `text[:count]` by characters.
pub fn take_chars(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// Key for name comparison: NFKC, full case folding, single spaces.
pub fn norm(text: &str) -> String {
    // Lower, upper, lower folds case fully (ß, ẞ and SS all meet), as the
    // Python script does. It would also merge the dotless ı with i, and
    // lowercasing makes the sigma that ends a word a different one.
    let folded = text
        .nfkc()
        .collect::<String>()
        .split('ı')
        .map(|part| part.to_lowercase().to_uppercase().to_lowercase())
        .collect::<Vec<_>>()
        .join("ı")
        .replace('ς', "σ");
    one_line(&folded, 0)
}

pub fn dedupe<I: IntoIterator<Item = String>>(values: I) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let value = py_trim(&value).to_string();
        if !value.is_empty() && !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

/// `format(n, ",")`.
pub fn thousands(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

// ---- Time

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

// ---- JSON

/// Python truthiness of a JSON value.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

pub fn str_field<'a>(map: &'a Map<String, Value>, key: &str) -> &'a str {
    map.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `json.dumps(value, ensure_ascii=False)`: `, ` and `: ` separators.
pub fn py_json(value: &Value) -> String {
    let mut out = String::new();
    write_py_json(value, &mut out);
    out
}

fn write_py_json(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_py_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push_str(": ");
                write_py_json(item, out);
            }
            out.push('}');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// `json.dumps(value, ensure_ascii=False, indent=2)`.
pub fn py_json_pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// Any JSON value as text: a string as it is, anything else as JSON.
pub fn as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => py_json(other),
    }
}

/// The value as text, or the default when it is missing or null.
pub fn text_or(map: &Map<String, Value>, key: &str, default: &str) -> String {
    match map.get(key) {
        None | Some(Value::Null) => default.to_string(),
        Some(value) => as_text(value),
    }
}

/// Python's `json` accepts `\uD83D` with no low surrogate after it and
/// `serde_json` does not; such escapes appear where a tool cut its output in
/// the middle of an emoji. Replace them with U+FFFD so the record survives.
fn repair_lone_surrogates(line: &str) -> String {
    fn hex4(bytes: &[u8]) -> Option<u32> {
        if bytes.len() < 4 {
            return None;
        }
        std::str::from_utf8(&bytes[..4])
            .ok()
            .and_then(|text| u32::from_str_radix(text, 16).ok())
    }
    let bytes = line.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'\\' || index + 1 >= bytes.len() {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        if bytes[index + 1] != b'u' {
            out.extend_from_slice(&bytes[index..index + 2]);
            index += 2;
            continue;
        }
        match hex4(&bytes[index + 2..]) {
            Some(0xD800..=0xDBFF) => {
                let low = (bytes.get(index + 6) == Some(&b'\\')
                    && bytes.get(index + 7) == Some(&b'u'))
                .then(|| hex4(&bytes[index + 8..]))
                .flatten();
                if matches!(low, Some(0xDC00..=0xDFFF)) {
                    out.extend_from_slice(&bytes[index..index + 12]);
                    index += 12;
                } else {
                    out.extend_from_slice(b"\\ufffd");
                    index += 6;
                }
            }
            Some(0xDC00..=0xDFFF) => {
                out.extend_from_slice(b"\\ufffd");
                index += 6;
            }
            _ => {
                out.extend_from_slice(&bytes[index..index + 2]);
                index += 2;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse one transcript line; `None` unless it is a JSON object.
pub fn parse_record(line: &str) -> Option<Map<String, Value>> {
    let parsed = serde_json::from_str::<Value>(line)
        .or_else(|_| serde_json::from_str::<Value>(&repair_lone_surrogates(line)));
    match parsed {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

// ---- Transcript reading

/// Decompress every frame of a .zst file. `StreamingDecoder` stops after one.
fn read_zst(path: &Path) -> Result<Vec<u8>> {
    let failed = || {
        ReaderError::new(format!(
            "cannot decompress {}; the file may be damaged",
            path.display()
        ))
    };
    let data = fs::read(path).map_err(|_| unreadable(path))?;
    let mut rest = &data[..];
    let mut out = Vec::new();
    if rest.is_empty() {
        return Err(failed());
    }
    while !rest.is_empty() {
        let mut decoder = StreamingDecoder::new(&mut rest).map_err(|_| failed())?;
        decoder.read_to_end(&mut out).map_err(|_| failed())?;
    }
    Ok(out)
}

/// The one message for a store file that exists but cannot be read.
pub fn unreadable(path: &Path) -> ReaderError {
    ReaderError::new(format!(
        "cannot read {}; check that this process may read it",
        path.display()
    ))
}

/// FNV-1a, 32 bits, as eight hex digits. Shared with the Python script so
/// both name output files alike.
pub fn fnv1a(text: &str) -> String {
    let mut value: u32 = 0x811C_9DC5;
    for byte in text.bytes() {
        value = (value ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }
    format!("{value:08x}")
}

pub struct JsonLines {
    reader: Box<dyn BufRead>,
    path: PathBuf,
    buffer: Vec<u8>,
}

/// Iterate the JSON objects of a JSONL transcript, skipping anything else.
/// A read that fails part-way is an error, not the end of the transcript.
pub fn json_lines(path: &Path) -> Result<JsonLines> {
    let reader: Box<dyn BufRead> = if path.extension().is_some_and(|ext| ext == "zst") {
        Box::new(Cursor::new(read_zst(path)?))
    } else {
        let file = File::open(path).map_err(|_| unreadable(path))?;
        Box::new(BufReader::with_capacity(1 << 20, file))
    };
    Ok(JsonLines {
        reader,
        path: path.to_path_buf(),
        buffer: Vec::new(),
    })
}

impl Iterator for JsonLines {
    type Item = Result<Map<String, Value>>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.buffer.clear();
            match self.reader.read_until(b'\n', &mut self.buffer) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(_) => return Some(Err(unreadable(&self.path))),
            }
            let text = String::from_utf8_lossy(&self.buffer);
            let line = py_trim(&text);
            if line.is_empty() {
                continue;
            }
            if let Some(map) = parse_record(line) {
                return Some(Ok(map));
            }
        }
    }
}

// ---- Globbing

/// `fnmatch` restricted to `*`. Like Python's glob, a leading dot in the name
/// must be matched by a literal dot in the pattern.
pub fn wildcard(pattern: &str, name: &str) -> bool {
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else {
        return rest.is_empty();
    };
    for part in parts {
        match rest.find(part) {
            Some(found) => rest = &rest[found + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// Folders a search could not enter; they turn "not found" into an error.
static UNREADABLE: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn note_unreadable(folder: &Path) {
    UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(display(folder));
}

/// `Path::is_file`, except that a folder that may not be entered is remembered.
pub fn is_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.is_file(),
        Err(error) => {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                note_unreadable(path.parent().unwrap_or(path));
            }
            false
        }
    }
}

/// What two paths of one file have in common, hard links included.
#[cfg(unix)]
pub type Identity = (u64, u64);
#[cfg(not(unix))]
pub type Identity = PathBuf;

#[cfg(unix)]
pub fn identity(path: &Path) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
pub fn identity(path: &Path) -> Option<Identity> {
    fs::canonicalize(path).ok()
}

/// How many unreadable folders have been met so far.
pub fn unreadable_count() -> usize {
    UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len()
}

/// Nothing matched, but part of the store could not be searched: say so,
/// because the fix is access, not a different reference. `since` is the
/// count from before the search in question.
pub fn unreadable_folder(since: usize) -> Option<ReaderError> {
    let folders = UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    folders[since..]
        .iter()
        .min()
        .map(|folder| unreadable(Path::new(folder)))
}

/// Paths under `base` whose components match `segments` in turn. A folder
/// that may not be listed is remembered, not ignored.
pub fn glob(base: &Path, segments: &[&str]) -> Vec<PathBuf> {
    let Some((segment, rest)) = segments.split_first() else {
        return vec![base.to_path_buf()];
    };
    let mut found = Vec::new();
    if !segment.contains('*') {
        let next = base.join(segment);
        if next.symlink_metadata().is_ok() {
            found.extend(glob(&next, rest));
        }
        return found;
    }
    let entries = match fs::read_dir(base) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                note_unreadable(base);
            }
            return found;
        }
    };
    for entry in entries.flatten() {
        if wildcard(segment, &entry.file_name().to_string_lossy()) {
            found.extend(glob(&entry.path(), rest));
        }
    }
    found
}

// ---- URLs

/// `urllib.parse.quote`: everything but unreserved characters and `/`.
pub fn url_quote(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~/".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn url_unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let decoded = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match decoded {
            Some(byte) => {
                out.push(byte);
                index += 3;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_collapses_and_truncates_by_character() {
        assert_eq!(one_line("  a\n\tb  c ", 0), "a b c");
        assert_eq!(one_line("日本語のテキスト", 4), "日本語…");
        assert_eq!(one_line("abcd", 4), "abcd");
    }

    #[test]
    fn thousands_groups_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1234), "1,234");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn wildcard_follows_glob_rules() {
        assert!(wildcard(
            "rollout-*-abc*.jsonl*",
            "rollout-2026-01-02T03-04-05-abcdef.jsonl.zst"
        ));
        assert!(wildcard("*.jsonl", "x.jsonl"));
        assert!(!wildcard("*.jsonl", "x.json"));
        assert!(!wildcard("*", ".DS_Store"));
        assert!(wildcard("local_*.json", "local_1.json"));
        assert!(!wildcard("state_*.sqlite", "state_5.sqlite-wal"));
    }

    #[test]
    fn py_json_uses_python_separators() {
        let value: Value = serde_json::from_str(r#"{"a":[1,"é",null],"b":{"c":true}}"#).unwrap();
        assert_eq!(
            py_json(&value),
            r#"{"a": [1, "é", null], "b": {"c": true}}"#
        );
    }

    #[test]
    fn lone_surrogates_become_replacement_characters() {
        let line = r#"{"a":"x\ud83d","b":"\ud83d\ude00","c":"\\ud83d","d":"\ude00y"}"#;
        assert!(serde_json::from_str::<Value>(line).is_err());
        let value: Value = serde_json::from_str(&repair_lone_surrogates(line)).unwrap();
        assert_eq!(value["a"], "x\u{fffd}");
        assert_eq!(value["b"], "😀");
        assert_eq!(value["c"], "\\ud83d");
        assert_eq!(value["d"], "\u{fffd}y");
    }

    #[test]
    fn fnv1a_matches_reference_vectors() {
        assert_eq!(fnv1a(""), "811c9dc5");
        assert_eq!(fnv1a("a"), "e40c292c");
        assert_eq!(fnv1a("foobar"), "bf9cf968");
    }

    #[test]
    fn a_failed_read_is_not_the_end_of_the_transcript() {
        struct Failing;
        impl Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("device error"))
            }
        }
        let good = Cursor::new(b"{\"a\": 1}\n".to_vec());
        let mut lines = JsonLines {
            reader: Box::new(BufReader::new(good.chain(Failing))),
            path: PathBuf::from("some.jsonl"),
            buffer: Vec::new(),
        };
        assert!(lines.next().unwrap().is_ok());
        let error = lines.next().unwrap().unwrap_err();
        assert_eq!(error.message, unreadable(Path::new("some.jsonl")).message);
    }

    #[test]
    fn norm_folds_case_and_width() {
        assert_ne!(norm("Isı"), norm("Isi"));
        assert!(norm("ΟΔΟΣ1").contains(&norm("οδος")));
        assert_eq!(norm("Straße  PLAN"), norm("STRASSE plan"));
        assert_eq!(norm("STRAẞE"), norm("strasse"));
        assert_eq!(norm("ｐａｒｓｅｒ"), "parser");
    }

    #[test]
    fn a_drive_loses_the_windows_verbatim_prefix() {
        for (given, expected) in [
            (r"\\?\C:\日本語\a b", r"C:\日本語\a b"),
            (r"\\?\UNC\server\a", r"\\?\UNC\server\a"),
            (r"C:\a", r"C:\a"),
            ("/a/b", "/a/b"),
        ] {
            assert_eq!(
                without_verbatim_prefix(PathBuf::from(given)),
                PathBuf::from(expected)
            );
        }
    }

    #[test]
    fn url_round_trip() {
        assert_eq!(url_quote("/a b/é.db"), "/a%20b/%C3%A9.db");
        assert_eq!(url_unquote("/a%20b/%C3%A9.db"), "/a b/é.db");
    }
}
