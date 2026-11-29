//! Each transcript format becomes one flat list of events.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::store::{REMINDER_RE, Tool};
use crate::util::{
    Result, char_len, json_lines, one_line, py_json, py_json_pretty, py_str, py_trim,
    py_trim_start, str_field, take_chars, truthy,
};

pub const RESULT_EXCERPT: usize = 600;
const CALL_SUMMARY: usize = 200;
const NOTE_SUMMARY: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Detail {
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
            Detail::Dialogue => "dialogue",
            Detail::Tools => "tools",
            Detail::Full => "full",
        }
    }

    pub fn level(self) -> u8 {
        match self {
            Detail::Dialogue => 0,
            Detail::Tools => 1,
            Detail::Full => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    User,
    Assistant,
    Thinking,
    Call,
    Result,
    Note,
}

#[derive(Clone, Debug)]
pub struct Ev {
    pub kind: Kind,
    pub text: String,
    pub ts: String,
    /// Tool name, for calls.
    pub name: String,
    pub call_id: String,
    /// Full length of a result, kept even when its text is not.
    pub size: usize,
    /// Lowest detail level that shows it: 0 dialogue, 1 tools, 2 full.
    pub level: u8,
    /// Complete call input, kept at full detail only.
    pub raw: String,
}

impl Ev {
    fn new(kind: Kind, text: impl Into<String>, ts: &str) -> Self {
        Self {
            kind,
            text: text.into(),
            ts: ts.to_string(),
            name: String::new(),
            call_id: String::new(),
            size: 0,
            level: 0,
            raw: String::new(),
        }
    }

    fn at(mut self, level: u8) -> Self {
        self.level = level;
        self
    }

    fn call(input: Option<&Value>, ts: &str, name: &str, call_id: &str, detail: Detail) -> Self {
        let input = input.unwrap_or(&Value::Null);
        let mut event = Ev::new(Kind::Call, summarize_input(input), ts);
        event.name = name.to_string();
        event.call_id = call_id.to_string();
        if detail == Detail::Full {
            event.raw = match input {
                Value::String(text) => text.clone(),
                other => py_json_pretty(other),
            };
        }
        event
    }

    fn result(text: &str, call_id: &str, ts: &str, detail: Detail) -> Self {
        let kept = match detail {
            Detail::Full => text,
            Detail::Tools => take_chars(text, RESULT_EXCERPT + 1),
            Detail::Dialogue => "",
        };
        let mut event = Ev::new(Kind::Result, kept, ts).at(1);
        event.call_id = call_id.to_string();
        event.size = char_len(text);
        event
    }
}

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
        _ => false,
    }
}

/// One line that identifies a tool call: its most telling argument.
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
        other => other,
    };
    if let Value::Object(map) = value {
        // Later keys win when two differ only by case, as in a Python dict rebuild.
        let lowered: Map<String, Value> = map
            .iter()
            .map(|(key, item)| (key.to_lowercase(), item.clone()))
            .collect();
        for key in SALIENT_KEYS {
            let Some(picked) = lowered.get(key).filter(|picked| !is_blank(picked)) else {
                continue;
            };
            let picked = match picked {
                // ["bash", "-lc", "<script>"] -> the script
                Value::Array(items)
                    if items.len() == 3 && matches!(items[1].as_str(), Some("-lc" | "-c")) =>
                {
                    items[2].clone()
                }
                Value::Array(items) => {
                    Value::String(items.iter().map(py_str).collect::<Vec<_>>().join(" "))
                }
                other => other.clone(),
            };
            if picked.is_object() {
                return summarize_input(&picked);
            }
            return one_line(&py_str(&picked), CALL_SUMMARY);
        }
    }
    one_line(&py_json(value), CALL_SUMMARY)
}

/// Text of a content value that may be a string or a list of typed blocks.
fn flatten_content(content: Option<&Value>) -> String {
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
                let kind = map.get("type").map(py_str).unwrap_or_default();
                if let Some(text) = map.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                } else if kind.contains("image") {
                    parts.push("[image]".to_string());
                } else if kind == "tool_reference" {
                    parts.push(format!(
                        "[tool: {}]",
                        map.get("tool_name").map_or_else(|| "?".to_string(), py_str)
                    ));
                }
            }
            _ => {}
        }
    }
    parts.join("\n")
}

fn summarized(text: &str, detail: Detail) -> String {
    if detail == Detail::Full {
        text.to_string()
    } else {
        one_line(text, NOTE_SUMMARY)
    }
}

// ---- Claude Code

const CLAUDE_HARNESS_PREFIXES: [&str; 7] = [
    "<task-notification",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
    "<bash-stdout>",
    "<bash-stderr>",
    "<system-reminder>",
];

fn claude_user_text(text: &str, is_meta: bool, ts: &str, detail: Detail) -> Option<Ev> {
    static NAME_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<command-name>(.*?)</command-name>").unwrap());
    static ARGS_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<command-args>(.*?)</command-args>").unwrap());
    let stripped = py_trim_start(text);
    if stripped.starts_with("[Request interrupted") {
        return Some(Ev::new(Kind::Note, stripped, ts));
    }
    if is_meta {
        return Some(Ev::new(Kind::Note, text, ts).at(2));
    }
    if CLAUDE_HARNESS_PREFIXES
        .iter()
        .any(|prefix| stripped.starts_with(prefix))
    {
        return Some(Ev::new(Kind::Note, summarized(text, detail), ts).at(1));
    }
    let mut text = text.to_string();
    if (stripped.starts_with("<command-name>") || stripped.starts_with("<command-message>"))
        && let Some(name) = NAME_RE.captures(&text)
    {
        let args = ARGS_RE
            .captures(&text)
            .map(|found| py_trim(&found[1]).to_string())
            .unwrap_or_default();
        text = py_trim(&format!("{} {args}", py_trim(&name[1]))).to_string();
    }
    if detail != Detail::Full {
        text = py_trim(&REMINDER_RE.replace_all(&text, "")).to_string();
    }
    (!text.is_empty()).then(|| Ev::new(Kind::User, text, ts))
}

fn parse_claude(path: &Path, detail: Detail) -> Result<Vec<Ev>> {
    const COMPACTED: &str = "context compacted here; earlier turns above remain in this transcript";
    let mut events = Vec::new();
    for record in json_lines(path)? {
        let kind = str_field(&record, "type");
        if !matches!(kind, "user" | "assistant") || truthy(record.get("isSidechain")) {
            continue;
        }
        let ts = str_field(&record, "timestamp");
        let content = record
            .get("message")
            .and_then(|message| message.get("content"));
        let as_text_block = |text: &str| vec![serde_json::json!({"type": "text", "text": text})];
        let blocks: Vec<Value> = match content {
            Some(Value::Array(items)) => items.clone(),
            Some(Value::String(text)) => as_text_block(text),
            _ => Vec::new(),
        };
        if kind == "assistant" {
            for block in blocks.iter().filter_map(Value::as_object) {
                match str_field(block, "type") {
                    "text" if !py_trim(str_field(block, "text")).is_empty() => {
                        events.push(Ev::new(Kind::Assistant, str_field(block, "text"), ts));
                    }
                    "thinking"
                        if detail == Detail::Full
                            && !py_trim(str_field(block, "thinking")).is_empty() =>
                    {
                        events
                            .push(Ev::new(Kind::Thinking, str_field(block, "thinking"), ts).at(2));
                    }
                    "tool_use" | "server_tool_use" => {
                        let name = block.get("name").map_or_else(|| "?".to_string(), py_str);
                        events.push(Ev::call(
                            block.get("input"),
                            ts,
                            &name,
                            str_field(block, "id"),
                            detail,
                        ));
                    }
                    _ => {}
                }
            }
            continue;
        }
        if truthy(record.get("isCompactSummary")) {
            events.push(Ev::new(Kind::Note, COMPACTED, ts));
            if detail == Detail::Full {
                events.push(Ev::new(Kind::Note, flatten_content(content), ts).at(2));
            }
            continue;
        }
        for block in blocks.iter().filter_map(Value::as_object) {
            match str_field(block, "type") {
                "text" => events.extend(claude_user_text(
                    str_field(block, "text"),
                    truthy(record.get("isMeta")),
                    ts,
                    detail,
                )),
                "tool_result" => {
                    let text = flatten_content(block.get("content"));
                    events.push(Ev::result(
                        &text,
                        str_field(block, "tool_use_id"),
                        ts,
                        detail,
                    ));
                }
                "image" => events.push(Ev::new(Kind::User, "[image]", ts)),
                _ => {}
            }
        }
    }
    Ok(events)
}

// ---- Codex

/// Context the client injects as role=user messages. Real user text starts
/// with a lowercase snake_case tag far less often than these do.
static CODEX_INJECTED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(<[a-z][a-z0-9_]*[\s>]|# AGENTS\.md instructions)").unwrap());
const CODEX_NOTABLE_TAGS: [&str; 2] = ["<turn_aborted>", "<subagent_notification"];
const CODEX_CALL_TYPES: [&str; 5] = [
    "function_call",
    "custom_tool_call",
    "local_shell_call",
    "web_search_call",
    "tool_search_call",
];

fn codex_output_text(output: Option<&Value>) -> String {
    match output {
        Some(Value::Array(_)) => flatten_content(output),
        Some(value @ Value::Object(_)) => py_json(value),
        Some(Value::String(text)) => {
            if text.starts_with('{')
                && let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(text)
                && let Some(inner) = parsed.get("output").and_then(Value::as_str)
            {
                return inner.to_string();
            }
            text.clone()
        }
        Some(Value::Null) | None => String::new(),
        Some(other) => py_str(other),
    }
}

fn first_truthy<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .find_map(|key| map.get(*key).filter(|value| truthy(Some(value))))
}

fn parse_codex(path: &Path, detail: Detail) -> Result<Vec<Ev>> {
    const COMPACTED: &str = "context compacted here; earlier turns above remain in this transcript";
    let empty = Map::new();
    let mut events = Vec::new();
    for record in json_lines(path)? {
        let kind = str_field(&record, "type");
        let ts = str_field(&record, "timestamp");
        let payload = record
            .get("payload")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let ptype = str_field(payload, "type");
        if kind == "compacted" {
            events.push(Ev::new(Kind::Note, COMPACTED, ts));
        } else if kind == "event_msg" && ptype == "turn_aborted" {
            let reason = payload
                .get("reason")
                .map_or_else(|| "interrupted".to_string(), py_str);
            events.push(Ev::new(Kind::Note, format!("turn aborted ({reason})"), ts));
        }
        if kind != "response_item" {
            continue;
        }
        if ptype == "message" {
            let role = payload
                .get("role")
                .map_or_else(|| "None".to_string(), py_str);
            let text = flatten_content(payload.get("content"));
            if py_trim(&text).is_empty() {
                continue;
            }
            if role == "assistant" {
                events.push(Ev::new(Kind::Assistant, text, ts));
            } else if role == "user" {
                if CODEX_INJECTED_RE.is_match(&text) {
                    let notable = CODEX_NOTABLE_TAGS
                        .iter()
                        .any(|tag| py_trim_start(&text).starts_with(tag));
                    events.push(
                        Ev::new(Kind::Note, summarized(&text, detail), ts).at(if notable {
                            1
                        } else {
                            2
                        }),
                    );
                } else {
                    events.push(Ev::new(Kind::User, text, ts));
                }
            } else if detail == Detail::Full {
                events.push(Ev::new(Kind::Note, format!("[{role}] {text}"), ts).at(2));
            }
        } else if ptype == "agent_message" {
            let mut text = flatten_content(payload.get("content"));
            if text.is_empty() {
                text = first_truthy(payload, &["message", "text"])
                    .map(py_str)
                    .unwrap_or_default();
            }
            if !py_trim(&text).is_empty() {
                events.push(
                    Ev::new(
                        Kind::Note,
                        format!("agent message: {}", summarized(&text, detail)),
                        ts,
                    )
                    .at(1),
                );
            }
        } else if ptype == "reasoning" && detail == Detail::Full {
            let mut text = flatten_content(payload.get("summary"));
            if text.is_empty() {
                text = flatten_content(payload.get("content"));
            }
            if !py_trim(&text).is_empty() {
                events.push(Ev::new(Kind::Thinking, text, ts).at(2));
            }
        } else if CODEX_CALL_TYPES.contains(&ptype) {
            let tool_name = || payload.get("name").map_or_else(|| "?".to_string(), py_str);
            let whole = Value::Object(payload.clone());
            let (name, value) = match ptype {
                "function_call" => (tool_name(), payload.get("arguments")),
                "custom_tool_call" => (tool_name(), payload.get("input")),
                "local_shell_call" => ("shell".to_string(), payload.get("action")),
                other => (
                    other.strip_suffix("_call").unwrap_or(other).to_string(),
                    Some(first_truthy(payload, &["action", "arguments"]).unwrap_or(&whole)),
                ),
            };
            events.push(Ev::call(
                value,
                ts,
                &name,
                str_field(payload, "call_id"),
                detail,
            ));
        } else if ptype.ends_with("_output") {
            let text = codex_output_text(payload.get("output"));
            events.push(Ev::result(&text, str_field(payload, "call_id"), ts, detail));
        }
    }
    Ok(events)
}

// ---- Antigravity

fn parse_antigravity(path: &Path, detail: Detail) -> Result<Vec<Ev>> {
    static REQUEST_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>").unwrap());
    static METADATA_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)<ADDITIONAL_METADATA>\s*(.*?)\s*</ADDITIONAL_METADATA>").unwrap()
    });
    static LOCAL_TIME_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\AThe current local time is:[^\n]*\n*").unwrap());
    let mut events = Vec::new();
    let mut pending: VecDeque<String> = VecDeque::new();
    for record in json_lines(path)? {
        let kind = str_field(&record, "type");
        let ts = str_field(&record, "created_at");
        let mut content = str_field(&record, "content").to_string();
        match kind {
            "USER_INPUT" => {
                pending.clear();
                let mut text = content.clone();
                if detail != Detail::Full
                    && let Some(wrapped) = REQUEST_RE.captures(&content)
                {
                    text = wrapped[1].to_string();
                    // The metadata block holds what @[Quote]-style mentions and uploads refer to.
                    let extra = METADATA_RE
                        .captures(&content)
                        .map(|meta| py_trim(&LOCAL_TIME_RE.replace(&meta[1], "")).to_string())
                        .unwrap_or_default();
                    if !extra.is_empty() {
                        text.push_str("\n\n[attached context]\n");
                        text.push_str(&extra);
                    }
                }
                if truthy(record.get("media")) {
                    text.push_str("\n[media attached]");
                }
                events.push(Ev::new(Kind::User, text, ts));
            }
            "PLANNER_RESPONSE" => {
                pending.clear();
                let thinking = str_field(&record, "thinking");
                if !thinking.is_empty() && detail == Detail::Full {
                    events.push(Ev::new(Kind::Thinking, thinking, ts).at(2));
                }
                if !py_trim(&content).is_empty() {
                    events.push(Ev::new(Kind::Assistant, content, ts));
                }
                let step = record
                    .get("step_index")
                    .map_or_else(|| "None".to_string(), py_str);
                let calls = record
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                for (position, call) in calls.iter().enumerate() {
                    let call_id = format!("step{step}-{position}");
                    let name = call.get("name").map_or_else(|| "?".to_string(), py_str);
                    events.push(Ev::call(call.get("args"), ts, &name, &call_id, detail));
                    pending.push_back(call_id);
                }
            }
            "GENERIC" => {
                // Tool results carry no call id; they follow their calls in order.
                let call_id = pending.pop_front().unwrap_or_default();
                if let Some(error) = record.get("error").filter(|error| truthy(Some(error))) {
                    content.push_str(&format!("\n[error] {}", py_str(error)));
                }
                events.push(Ev::result(&content, &call_id, ts, detail));
            }
            _ if !py_trim(&content).is_empty() => {
                events.push(Ev::new(Kind::Note, summarized(&content, detail), ts).at(1));
            }
            _ => {}
        }
    }
    Ok(events)
}

pub fn parse(tool: Tool, path: &Path, detail: Detail) -> Result<Vec<Ev>> {
    match tool {
        Tool::Claude => parse_claude(path, detail),
        Tool::Codex => parse_codex(path, detail),
        Tool::Antigravity => parse_antigravity(path, detail),
    }
}
