//! Antigravity: one folder per conversation under `brain/`, with titles in a
//! database of summaries.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::{Index, IndexFailure, Kept, Listed, Query, Store, session_from_path, sqlite};
use crate::error::Result;
use crate::event::{Call, Conversation, Detail, Entry, Event, ToolResult};
use crate::files::{Blocked, env_or, glob, home, is_file, modified};
use crate::json::{as_text, is_set, str_field, text_or};
use crate::lines::JsonLines;
use crate::session::{Origin, Session};
use crate::text::{dedupe, trim, url_unquote};
use crate::time;

pub struct Antigravity {
    root: PathBuf,
}

/// What the database of summaries says of each conversation, by id.
#[derive(Default)]
struct Summaries {
    titles: HashMap<String, String>,
    workspaces: HashMap<String, String>,
    /// There is no database, or it could not be read to the end.
    unavailable: bool,
    failure: Option<IndexFailure>,
}

/// `title:"..."` from a protobuf text file; non-ASCII bytes are octal-escaped.
fn pbtxt_title(path: &Path) -> Option<String> {
    static TITLE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"title:\s*"((?:[^"\\]|\\.)*)""#).unwrap());
    let bytes = fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let found = TITLE_RE.captures(&text)?;
    let escaped = found[1].as_bytes();
    let mut raw = Vec::with_capacity(escaped.len());
    let mut index = 0;
    while index < escaped.len() {
        if escaped[index] != b'\\' || index + 1 >= escaped.len() {
            raw.push(escaped[index]);
            index += 1;
            continue;
        }
        let digits = escaped[index + 1..]
            .iter()
            .take(3)
            .take_while(|byte| (b'0'..=b'7').contains(byte))
            .count();
        if digits > 0 {
            let value = escaped[index + 1..index + 1 + digits]
                .iter()
                .fold(0u32, |sum, byte| sum * 8 + u32::from(byte - b'0'));
            raw.push(value as u8);
            index += 1 + digits;
        } else {
            raw.push(match escaped[index + 1] {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                other => other,
            });
            index += 2;
        }
    }
    Some(String::from_utf8_lossy(&raw).into_owned())
}

impl Antigravity {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn from_env() -> Self {
        Self::new(env_or("SESSION_READER_ANTIGRAVITY_DIR", || {
            home().join(".gemini").join("antigravity")
        }))
    }

    fn summaries_file(&self) -> PathBuf {
        self.root.join("conversation_summaries.db")
    }

    /// The folders of the conversations whose id starts so.
    fn folders(&self, id_prefix: &str, blocked: &mut Blocked) -> Vec<PathBuf> {
        let name = format!("{id_prefix}*");
        glob(&self.root.join("brain"), &[&name], blocked)
    }

    /// A conversation's transcripts, the complete one first: transcript.jsonl
    /// is the same log with long fields truncated.
    fn logs(folder: &Path) -> [PathBuf; 2] {
        ["transcript_full.jsonl", "transcript.jsonl"]
            .map(|name| folder.join(".system_generated").join("logs").join(name))
    }

    fn summaries(&self) -> Summaries {
        static URI_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"file://[^\s",\]]+"#).unwrap());
        let mut summaries = Summaries {
            unavailable: true,
            ..Summaries::default()
        };
        let path = self.summaries_file();
        if !path.is_file() {
            return summaries;
        }
        let con = match sqlite::open(&path) {
            Ok(con) => con,
            Err(error) => {
                summaries.failure = Some(IndexFailure::opening(
                    Index::AntigravitySummaries,
                    &path,
                    sqlite::reason(&error),
                ));
                return summaries;
            }
        };
        let mut read = || -> rusqlite::Result<()> {
            let mut statement = con.prepare(
                "select conversation_id, title, workspace_uris from conversation_summaries",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let id = sqlite::text(row.get_ref(0)?);
                let uris = sqlite::text(row.get_ref(2)?);
                let workspace = URI_RE
                    .find(&uris)
                    .map(|found| url_unquote(&found.as_str()["file://".len()..]))
                    .unwrap_or_default();
                summaries
                    .titles
                    .insert(id.clone(), sqlite::text(row.get_ref(1)?));
                summaries.workspaces.insert(id, workspace);
            }
            Ok(())
        };
        match read() {
            Ok(()) => summaries.unavailable = false,
            Err(error) => {
                summaries.failure = Some(IndexFailure::query(
                    Index::AntigravitySummaries,
                    sqlite::reason(&error),
                ));
            }
        }
        summaries
    }
}

impl Store for Antigravity {
    fn sessions(&self, query: Query<'_>, blocked: &mut Blocked) -> Listed {
        let summaries = self.summaries();
        let named = |id: &str, names: &HashMap<String, String>| {
            names.get(id).filter(|name| !name.is_empty()).cloned()
        };
        let mut sessions = Vec::new();
        for folder in self.folders(query.id_prefix, blocked) {
            let Some(id) = folder
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
            else {
                continue;
            };
            let Some(log) = Self::logs(&folder)
                .into_iter()
                .find(|log| is_file(log, blocked))
            else {
                continue;
            };
            let title = named(&id, &summaries.titles).or_else(|| {
                pbtxt_title(&self.root.join("annotations").join(format!("{id}.pbtxt")))
            });
            let cwd = named(&id, &summaries.workspaces);
            let updated = modified(&log);
            let mut session = Session::new(Origin::Antigravity, id, Some(log));
            session.names = dedupe(title);
            session.cwds_incomplete = cwd.is_none() && summaries.unavailable;
            session.cwd = cwd;
            session.updated = updated;
            sessions.push(session);
        }
        Listed {
            sessions,
            failure: summaries.failure,
        }
    }

    fn session_at(&self, path: &Path) -> Result<Session> {
        Ok(session_from_path(Origin::Antigravity, path))
    }

    fn read(&self, log: &Path, detail: Detail) -> Result<Conversation> {
        static REQUEST_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?s)<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>").unwrap());
        static METADATA_RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?s)<ADDITIONAL_METADATA>\s*(.*?)\s*</ADDITIONAL_METADATA>").unwrap()
        });
        static LOCAL_TIME_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\AThe current local time is:[^\n]*\n*").unwrap());
        let mut entries = Vec::new();
        // Tool results carry no call id; they follow their calls in order.
        let mut pending: VecDeque<String> = VecDeque::new();
        for record in JsonLines::open(log)? {
            let record = record?;
            let at = time::parse(str_field(&record, "created_at"));
            let mut push = |event| entries.push(Entry { at, event });
            let content = str_field(&record, "content");
            match str_field(&record, "type") {
                "USER_INPUT" => {
                    pending.clear();
                    let mut text = match REQUEST_RE.captures(content) {
                        Some(wrapped) if detail != Detail::Full => {
                            let mut text = wrapped[1].to_string();
                            // The metadata block holds what @[Quote]-style
                            // mentions and uploads refer to.
                            let extra = METADATA_RE
                                .captures(content)
                                .map(|meta| trim(&LOCAL_TIME_RE.replace(&meta[1], "")).to_string());
                            if let Some(extra) = extra.filter(|extra| !extra.is_empty()) {
                                text.push_str("\n\n[attached context]\n");
                                text.push_str(&extra);
                            }
                            text
                        }
                        _ => content.to_string(),
                    };
                    if is_set(record.get("media")) {
                        text.push_str("\n[media attached]");
                    }
                    push(Event::User(text));
                }
                "PLANNER_RESPONSE" => {
                    pending.clear();
                    let thinking = str_field(&record, "thinking");
                    if !thinking.is_empty() {
                        push(Event::thinking(thinking, detail));
                    }
                    if !trim(content).is_empty() {
                        push(Event::Assistant(content.to_string()));
                    }
                    let step = text_or(&record, "step_index", "?");
                    let calls = record
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    for (position, call) in calls.iter().enumerate() {
                        let id = format!("step{step}-{position}");
                        let name = call
                            .as_object()
                            .map_or_else(|| "?".to_string(), |call| text_or(call, "name", "?"));
                        push(Event::Call(Call::new(call.get("args"), name, &id, detail)));
                        pending.push_back(id);
                    }
                }
                "GENERIC" => {
                    let call = pending.pop_front().unwrap_or_default();
                    push(Event::Result(ToolResult::new(&call, detail, || {
                        let output = match record.get("error").filter(|error| is_set(Some(error))) {
                            Some(error) => format!("{content}\n[error] {}", as_text(error)),
                            None => content.to_string(),
                        };
                        (output.into(), None)
                    })));
                }
                _ if !trim(content).is_empty() => {
                    push(Event::note(detail.summarized(content), Detail::Tools));
                }
                _ => {}
            }
        }
        Ok(Conversation::whole(entries, log.to_path_buf()))
    }

    fn keep(&self, kept: &mut Kept) {
        let unreported = &mut Blocked::default();
        kept.root(&self.root);
        for folder in self.folders("", unreported) {
            for log in Self::logs(&folder) {
                kept.file(&self.root, &log);
            }
        }
        for annotation in glob(&self.root, &["annotations", "*.pbtxt"], unreported) {
            kept.file(&self.root, &annotation);
        }
        kept.file(&self.root, &self.summaries_file());
        kept.database(&self.summaries_file());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_unescaped() {
        let folder =
            std::env::temp_dir().join(format!("session-reader-pbtxt-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.pbtxt");
        let escaped: String = "題 \"x\""
            .bytes()
            .map(|byte| match byte {
                b'"' => "\\\"".to_string(),
                0x80.. => format!("\\{byte:03o}"),
                _ => (byte as char).to_string(),
            })
            .collect();
        fs::write(
            &file,
            format!("title:\"{escaped}\"  last_user_view_time:{{seconds:1}}"),
        )
        .unwrap();
        let title = pbtxt_title(&file);
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(title.as_deref(), Some("題 \"x\""));
        assert_eq!(pbtxt_title(&folder.join("none.pbtxt")), None);
    }
}
