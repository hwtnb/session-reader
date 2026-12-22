//! What every transcript format is read into: one flat list of events.

// Every variant of this crate's enums is named where one is matched, so
// adding a variant shows each place that has to decide about it.
#![warn(clippy::wildcard_enum_match_arm)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::Value;

use crate::json::{self, Want, as_text, text_or};
use crate::text::{char_len, one_line, take_chars};
use crate::time::Time;

/// Characters of a tool output shown at `Detail::Tools`.
pub const RESULT_EXCERPT: usize = 600;
const CALL_SUMMARY: usize = 200;
const NOTE_SUMMARY: usize = 300;

/// How much of a session is shown. Each level adds to the one before.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum Detail {
    /// Each request and the messages its answer ended on
    Final,
    /// Messages and a count of tool calls
    Messages,
    /// Messages and one line per tool call
    Dialogue,
    /// Adds an excerpt of each tool output
    Tools,
    /// Everything, including thinking and injected context
    Full,
}

impl Detail {
    pub fn as_str(self) -> &'static str {
        match self {
            Detail::Final => "final",
            Detail::Messages => "messages",
            Detail::Dialogue => "dialogue",
            Detail::Tools => "tools",
            Detail::Full => "full",
        }
    }

    /// A note, on one line unless everything is shown.
    pub fn summarized(self, text: &str) -> String {
        match self {
            Detail::Full => text.to_string(),
            Detail::Final | Detail::Messages | Detail::Dialogue | Detail::Tools => {
                one_line(text, NOTE_SUMMARY)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    User(String),
    Assistant(String),
    /// Recorded at every level, so that where turns begin does not depend on
    /// the level; the text is kept only where it is shown.
    Thinking(Option<String>),
    Call(Call),
    Result(ToolResult),
    /// Anything else worth a line, from the level that shows it.
    Note {
        text: String,
        from: Detail,
    },
}

impl Event {
    pub fn thinking(text: &str, detail: Detail) -> Self {
        Event::Thinking((detail == Detail::Full).then(|| text.to_string()))
    }

    /// Where the tool replaced the context with a summary of it.
    pub fn compacted() -> Self {
        Event::note(
            "context compacted here; earlier turns above remain in this transcript",
            Detail::Final,
        )
    }

    /// The same where the file holds nothing before the summary: the tool
    /// went on in a new file.
    pub fn starts_from_summary() -> Self {
        Event::note(
            "this transcript starts from a summary; the earlier turns are not in this file",
            Detail::Final,
        )
    }

    pub fn note(text: impl Into<String>, from: Detail) -> Self {
        Event::Note {
            text: text.into(),
            from,
        }
    }

    pub fn shown_at(&self, detail: Detail) -> bool {
        match self {
            Event::User(_) | Event::Assistant(_) | Event::Call(_) => true,
            Event::Thinking(_) => detail == Detail::Full,
            Event::Result(_) => detail >= Detail::Tools,
            Event::Note { from, .. } => detail >= *from,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Call {
    /// Of the tool.
    pub name: String,
    /// What its result refers to it by.
    pub id: Option<String>,
    /// One line that identifies it: its most telling argument. None below
    /// `Detail::Dialogue`, where calls are only counted.
    pub summary: Option<String>,
    /// The complete input, kept at full detail only.
    pub input: Option<String>,
}

impl Call {
    pub fn new(input: Option<&Value>, name: String, id: &str, detail: Detail) -> Self {
        let input = input.unwrap_or(&Value::Null);
        let complete = || match input {
            Value::String(text) => text.clone(),
            other @ (Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Array(_)
            | Value::Object(_)) => json::pretty(other),
        };
        Self {
            name,
            id: some_id(id),
            summary: (detail >= Detail::Dialogue).then(|| summarize_input(input)),
            input: (detail == Detail::Full)
                .then(complete)
                .filter(|complete| !complete.is_empty()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolResult {
    /// The call it answers.
    pub call: Option<String>,
    /// What the tool gave back. None below `Detail::Dialogue`: there, results
    /// only mark where turns end, so the output is not even decoded.
    pub output: Option<Output>,
}

impl ToolResult {
    /// `decode` gives the output text and exit status.
    pub fn new<'a>(
        call: &str,
        detail: Detail,
        decode: impl FnOnce() -> (Cow<'a, str>, Option<i64>),
    ) -> Self {
        Self {
            call: some_id(call),
            output: (detail >= Detail::Dialogue).then(|| {
                let (text, exit_code) = decode();
                Output::new(&text, exit_code, detail)
            }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Output {
    /// Length of the whole text, known even when the text is not kept.
    pub chars: usize,
    /// As much of the text as the detail level shows.
    pub text: Option<String>,
    /// When the transcript records one.
    pub exit_code: Option<i64>,
}

impl Output {
    fn new(text: &str, exit_code: Option<i64>, detail: Detail) -> Self {
        Self {
            chars: char_len(text),
            text: match detail {
                Detail::Final | Detail::Messages | Detail::Dialogue => None,
                Detail::Tools => Some(take_chars(text, RESULT_EXCERPT).to_string()),
                Detail::Full => Some(text.to_string()),
            },
            exit_code,
        }
    }
}

fn some_id(id: &str) -> Option<String> {
    (!id.is_empty()).then(|| id.to_string())
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub at: Option<Time>,
    pub event: Event,
}

/// What is known of the part of a conversation held by other files.
#[derive(Clone, Debug)]
pub enum Earlier {
    /// The file the records before this ordinal were read from.
    Continues { log: PathBuf, before: u64 },
    /// Why the start of the conversation could not be read in full.
    Incomplete(String),
}

/// Another session that holds a part of the same conversation. Its turns
/// are not read: the session is only named.
#[derive(Clone, Debug, PartialEq)]
pub enum Elsewhere {
    /// The session this one went on from.
    Follows(String),
    /// A session that went on from this one.
    FollowedBy(String),
}

pub struct Conversation {
    pub entries: Vec<Entry>,
    /// Every file it was read from.
    pub sources: Vec<PathBuf>,
    /// About the files other than the first, oldest first.
    pub earlier: Vec<Earlier>,
    /// The sessions before and after this one, in that order.
    pub elsewhere: Vec<Elsewhere>,
}

impl Conversation {
    /// One that a single file holds.
    pub fn whole(entries: Vec<Entry>, source: PathBuf) -> Self {
        Self {
            entries,
            sources: vec![source],
            earlier: Vec::new(),
            elsewhere: Vec::new(),
        }
    }

    pub fn is_complete(&self) -> bool {
        !self
            .earlier
            .iter()
            .any(|earlier| matches!(earlier, Earlier::Incomplete(_)))
    }
}

/// Arguments that say what a call does, most telling first.
const SALIENT_KEYS: [&str; 14] = [
    "command",
    "commandline",
    "cmd",
    "file_path",
    "path",
    "absolutepath",
    "targetfile",
    "pattern",
    "query",
    "url",
    "prompt",
    "description",
    "skill",
    "message",
];

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

fn summarize_input(value: &Value) -> String {
    let parsed;
    let value = match value {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(inner) => {
                parsed = inner;
                &parsed
            }
            Err(_) => return one_line(text, CALL_SUMMARY),
        },
        other @ (Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::Array(_)
        | Value::Object(_)) => other,
    };
    if let Value::Object(map) = value {
        // When two keys differ only by case, the later one counts.
        let lowered: HashMap<String, &Value> = map
            .iter()
            .map(|(key, item)| (key.to_lowercase(), item))
            .collect();
        let picked = SALIENT_KEYS
            .iter()
            .find_map(|key| lowered.get(*key).copied().filter(|item| !is_blank(item)));
        match picked {
            // ["bash", "-lc", "<script>"] -> the script
            Some(Value::Array(items))
                if items.len() == 3 && matches!(items[1].as_str(), Some("-lc" | "-c")) =>
            {
                return telling(&items[2]);
            }
            Some(Value::Array(items)) => {
                let words: Vec<String> = items.iter().map(as_text).collect();
                return one_line(&words.join(" "), CALL_SUMMARY);
            }
            Some(other) => return telling(other),
            None => {}
        }
    }
    one_line(&json::compact(value), CALL_SUMMARY)
}

fn telling(picked: &Value) -> String {
    if picked.is_object() {
        summarize_input(picked)
    } else {
        one_line(&as_text(picked), CALL_SUMMARY)
    }
}

/// The fields `flatten_content` reads of a block.
pub fn content_field(_: Option<&str>, key: &str) -> Want {
    if matches!(key, "text" | "tool_name") {
        Want::Whole
    } else {
        Want::Nothing
    }
}

/// Text of a content value that may be a string or a list of typed blocks.
pub fn flatten_content(content: Option<&Value>) -> String {
    let items = match content {
        Some(Value::String(text)) => return text.clone(),
        Some(Value::Array(items)) => items,
        _ => return String::new(),
    };
    let mut parts: Vec<String> = Vec::new();
    for block in items {
        match block {
            Value::String(text) => parts.push(text.clone()),
            Value::Object(map) => {
                if let Some(text) = map.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                } else if text_or(map, "type", "").contains("image") {
                    parts.push("[image]".to_string());
                } else if text_or(map, "type", "") == "tool_reference" {
                    parts.push(format!("[tool: {}]", text_or(map, "tool_name", "?")));
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => {}
        }
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_level_shows_what_the_one_before_does() {
        let note = |from| Event::note("", from);
        let events = [
            (Event::User(String::new()), Detail::Dialogue),
            (
                Event::Call(Call::new(None, String::new(), "", Detail::Full)),
                Detail::Dialogue,
            ),
            (note(Detail::Dialogue), Detail::Dialogue),
            (
                Event::Result(ToolResult::new("", Detail::Full, || ("".into(), None))),
                Detail::Tools,
            ),
            (note(Detail::Tools), Detail::Tools),
            (Event::thinking("", Detail::Full), Detail::Full),
            (note(Detail::Full), Detail::Full),
        ];
        for (event, from) in events {
            for detail in [Detail::Dialogue, Detail::Tools, Detail::Full] {
                assert_eq!(
                    event.shown_at(detail),
                    detail >= from,
                    "{event:?} at {detail:?}"
                );
            }
        }
    }

    #[test]
    fn text_is_kept_only_where_it_is_shown() {
        let long = "x".repeat(RESULT_EXCERPT + 50);
        let output = |detail| ToolResult::new("id", detail, || (long.as_str().into(), None)).output;
        let kept = |detail| output(detail).and_then(|output| output.text.map(|text| text.len()));
        assert!(output(Detail::Messages).is_none());
        assert_eq!(kept(Detail::Dialogue), None);
        assert_eq!(kept(Detail::Tools), Some(RESULT_EXCERPT));
        assert_eq!(kept(Detail::Full), Some(long.len()));
        assert_eq!(
            output(Detail::Dialogue).map(|output| output.chars),
            Some(long.len())
        );
        assert!(matches!(
            Event::thinking("t", Detail::Tools),
            Event::Thinking(None)
        ));
        let input = json!({"command": "ls"});
        assert_eq!(
            Call::new(Some(&input), "Bash".into(), "", Detail::Tools).input,
            None
        );
        assert!(
            Call::new(Some(&input), "Bash".into(), "", Detail::Full)
                .input
                .is_some()
        );
    }

    #[test]
    fn a_call_is_summarized_by_its_most_telling_argument() {
        let summary = |input| {
            Call::new(Some(&input), String::new(), "", Detail::Dialogue)
                .summary
                .unwrap()
        };
        assert_eq!(
            summary(json!({"description": "d", "command": "ls -l"})),
            "ls -l"
        );
        assert_eq!(
            summary(json!({"command": ["bash", "-lc", "make  test"]})),
            "make test"
        );
        assert_eq!(
            summary(json!({"command": ["a", null, true, 2]})),
            "a null true 2"
        );
        assert_eq!(summary(json!({"Path": "upper", "path": "lower"})), "lower");
        assert_eq!(summary(json!({"query": {"url": "u"}})), "u");
        assert_eq!(summary(json!("{\"cmd\": \"x\"}")), "x");
        assert_eq!(summary(json!("not json")), "not json");
        assert_eq!(summary(json!({"other": 1})), "{\"other\": 1}");
    }
}
