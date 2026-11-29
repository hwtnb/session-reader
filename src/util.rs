//! Helpers shared by discovery, parsing and rendering.
//!
//! Output must match `skills/session-reader/scripts/session_reader.py` byte
//! for byte, so several helpers reproduce Python semantics (whitespace
//! handling, `json.dumps` formatting, glob rules) rather than Rust defaults.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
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

pub fn warn(message: &str) {
    eprintln!("session-reader: {message}");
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

pub fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn mtime(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

// ---- Python-compatible text handling

/// Python's `str.isspace`, which also counts the four ASCII separators.
fn is_py_space(c: char) -> bool {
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

/// Key for name comparison: NFKC, lower case, single spaces.
pub fn norm(text: &str) -> String {
    one_line(&text.nfkc().collect::<String>().to_lowercase(), 0)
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
        .and_then(|date| date.and_hms_opt(part(4), part(5), part(6)))
        .map(|naive| {
            Utc.from_utc_datetime(&naive)
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

pub fn epoch_time(epoch: f64) -> String {
    if epoch == 0.0 {
        return String::new();
    }
    Local
        .timestamp_opt(epoch.floor() as i64, 0)
        .single()
        .map(|time| time.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// Local midnight of `YYYY-MM-DD` as epoch seconds.
pub fn local_midnight(date: &str) -> Option<f64> {
    let naive = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()?
        .and_hms_opt(0, 0, 0)?;
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|time| time.timestamp() as f64)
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

/// `str(value)` for the scalar cases that reach output.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        other => py_json(other),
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
    let failed = |reason: String| {
        ReaderError::new(format!("cannot decompress {}: {reason}", path.display()))
    };
    let data = fs::read(path).map_err(|error| failed(error.to_string()))?;
    let mut rest = &data[..];
    let mut out = Vec::new();
    while !rest.is_empty() {
        let mut decoder =
            StreamingDecoder::new(&mut rest).map_err(|error| failed(error.to_string()))?;
        decoder
            .read_to_end(&mut out)
            .map_err(|error| failed(error.to_string()))?;
    }
    Ok(out)
}

pub struct JsonLines {
    reader: Box<dyn BufRead>,
    buffer: Vec<u8>,
}

/// Iterate the JSON objects of a JSONL transcript, skipping anything else.
pub fn json_lines(path: &Path) -> Result<JsonLines> {
    let reader: Box<dyn BufRead> = if path.extension().is_some_and(|ext| ext == "zst") {
        Box::new(Cursor::new(read_zst(path)?))
    } else {
        let file = File::open(path).map_err(|error| {
            ReaderError::new(format!("cannot open {}: {error}", path.display()))
        })?;
        Box::new(BufReader::with_capacity(1 << 20, file))
    };
    Ok(JsonLines {
        reader,
        buffer: Vec::new(),
    })
}

impl Iterator for JsonLines {
    type Item = Map<String, Value>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.buffer.clear();
            if self.reader.read_until(b'\n', &mut self.buffer).ok()? == 0 {
                return None;
            }
            let text = String::from_utf8_lossy(&self.buffer);
            let line = py_trim(&text);
            if line.is_empty() {
                continue;
            }
            if let Some(map) = parse_record(line) {
                return Some(map);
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

/// Paths under `base` whose components match `segments` in turn.
pub fn glob(base: &Path, segments: &[&str]) -> Vec<PathBuf> {
    let Some((segment, rest)) = segments.split_first() else {
        return vec![base.to_path_buf()];
    };
    let mut found = Vec::new();
    if !segment.contains('*') {
        let next = base.join(segment);
        if next.exists() {
            found.extend(glob(&next, rest));
        }
        return found;
    }
    let Ok(entries) = fs::read_dir(base) else {
        return found;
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
    fn url_round_trip() {
        assert_eq!(url_quote("/a b/é.db"), "/a%20b/%C3%A9.db");
        assert_eq!(url_unquote("/a%20b/%C3%A9.db"), "/a b/é.db");
    }
}
