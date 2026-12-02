//! JSON values of a transcript, read leniently: the formats are private and
//! change, so a value of another type than expected counts as absent.

use std::fmt;

use serde_core::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

/// Whether a value is there and is not false, zero or empty.
pub fn is_set(value: Option<&Value>) -> bool {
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

/// On one line, with a space after each `,` and `:`.
pub fn compact(value: &Value) -> String {
    let mut out = String::new();
    write_compact(value, &mut out);
    out
}

fn write_compact(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_compact(item, out);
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
                write_compact(item, out);
            }
            out.push('}');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// Indented by two spaces.
pub fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// Any JSON value as text: a string as it is, anything else as JSON.
pub fn as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => compact(other),
    }
}

/// The value as text, or the default when it is missing or null.
pub fn text_or(map: &Map<String, Value>, key: &str, default: &str) -> String {
    match map.get(key) {
        None | Some(Value::Null) => default.to_string(),
        Some(value) => as_text(value),
    }
}

/// `serde_json` rejects `\uD83D` with no low surrogate after it; such
/// escapes appear where a tool cut its output in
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

/// Read only the fields used by a transcript reader. Before the type is
/// known the reader must keep any field it might need. Unusual records use
/// the ordinary parser, including its surrogate repair and last-key-wins rule.
pub fn select_record(
    line: &str,
    keep: impl Fn(Option<&str>, &str) -> bool,
) -> Option<Map<String, Value>> {
    struct Fields<F>(F);

    impl<'de, F: Fn(Option<&str>, &str) -> bool> Visitor<'de> for Fields<F> {
        type Value = Map<String, Value>;

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("a transcript record")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Self::Value, A::Error> {
            let mut record = Map::new();
            while let Some(key) = fields.next_key::<&str>()? {
                let kind = record.get("type").and_then(Value::as_str);
                if key == "type" {
                    let next: String = fields.next_value()?;
                    if kind.is_some_and(|kind| kind != next) {
                        return Err(de::Error::duplicate_field("type"));
                    }
                    record.insert(key.to_owned(), Value::String(next));
                } else if (self.0)(kind, key) {
                    record.insert(key.to_owned(), fields.next_value()?);
                } else {
                    fields.next_value_seed(Discard)?;
                }
            }
            Ok(record)
        }
    }

    let mut parser = serde_json::Deserializer::from_str(line);
    if let Ok(record) = (&mut parser).deserialize_map(Fields(keep))
        && parser.end().is_ok()
    {
        return Some(record);
    }
    drop(parser);
    parse_record(line)
}

/// Validate the same strings, numbers and nesting as Value, without building
/// a tree. IgnoredAny also accepts out-of-range numbers and deeper nesting,
/// which would make a malformed line count towards a Codex log's ordinals.
struct Discard;

impl<'de> DeserializeSeed<'de> for Discard {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, parser: D) -> Result<(), D::Error> {
        parser.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Discard {
    type Value = ();

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
        while items.next_element_seed(Discard)?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<(), A::Error> {
        while fields.next_key_seed(Discard)?.is_some() {
            fields.next_value_seed(Discard)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_escaped_key_in_a_discarded_object_keeps_the_record_selective() {
        let line = r#"{"data":{"p\u0061th":true},"ordinal":7}"#;
        let record = select_record(line, |_, key| key == "ordinal").unwrap();
        assert_eq!(Value::Object(record), serde_json::json!({"ordinal": 7}));
    }

    #[test]
    fn repeating_the_same_type_does_not_restore_discarded_fields() {
        let line = r#"{"type":"progress","data":true,"type":"progress"}"#;
        let record = select_record(line, |_, _| false).unwrap();
        assert_eq!(
            Value::Object(record),
            serde_json::json!({"type": "progress"})
        );
    }

    #[test]
    fn a_discarded_field_cannot_make_an_invalid_record_count() {
        let too_deep = format!("{}null{}", "[".repeat(128), "]".repeat(128));
        for payload in ["1e400", &too_deep] {
            let line = format!(r#"{{"ordinal":7,"payload":{payload}}}"#);
            assert!(parse_record(&line).is_none());
            assert!(select_record(&line, |_, key| key == "ordinal").is_none());
        }
    }

    #[test]
    fn compact_puts_a_space_after_separators() {
        let value: Value = serde_json::from_str(r#"{"a":[1,"é",null],"b":{"c":true}}"#).unwrap();
        assert_eq!(
            compact(&value),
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
}
