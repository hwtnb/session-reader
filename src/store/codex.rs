//! Codex: an SQLite index of threads, and one or more rollout files each.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use regex::Regex;
use rusqlite::Connection;
use serde_json::{Map, Value};

use super::{
    Index, IndexFailure, Kept, Listed, Lookup, Query, Store, UUID_FULL_RE, UUID_RE,
    session_from_path, sqlite,
};
use crate::error::{Error, Result};
use crate::event::{
    Call, Conversation, Detail, Earlier, Entry, Event, ToolResult, content_field, flatten_content,
};
use crate::files::{Blocked, env_or, glob, home, is_file, modified, wildcard};
use crate::json::{self, Filter, Want, as_text, is_set, str_field, text_or};
use crate::lines::JsonLines;
use crate::session::{Origin, Session};
use crate::text::{dedupe, is_space, one_line, trim, trim_start};
use crate::time;

/// Context the client injects as role=user messages. Only the tags seen in
/// real rollouts are listed, because a user may well start a message with a
/// tag of their own.
const INJECTED_TAGS: [&str; 7] = [
    "environment_context",
    "user_instructions",
    "skill",
    "recommended_plugins",
    "codex_internal_context",
    "external_codex_apps_open_page",
    "in-app-browser-context",
];
/// Injected too, but worth a line from tools detail.
const NOTABLE_TAGS: [&str; 3] = ["turn_aborted", "subagent_notification", "heartbeat"];
const INJECTED_HEADING: &str = "# AGENTS.md instructions";
const CALL_TYPES: [&str; 5] = [
    "function_call",
    "custom_tool_call",
    "local_shell_call",
    "web_search_call",
    "tool_search_call",
];

/// Id of a conversation, as rollout files are named after it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct ThreadId(String);

/// Id of one rollout file. A thread has several once it has been edited.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LogId(String);

impl LogId {
    fn parse(text: &str) -> Option<Self> {
        UUID_FULL_RE
            .is_match(text)
            .then(|| Self(text.to_lowercase()))
    }
}

/// The ids in a rollout's name. A thread's first log is named after the
/// thread; a log that continues or replaces it is `<thread id>_<log id>`.
fn log_ids(path: &Path) -> Option<(ThreadId, LogId)> {
    let name = path.file_name()?.to_string_lossy();
    let mut ids = UUID_RE
        .find_iter(&name)
        .map(|id| id.as_str().to_lowercase());
    let thread = ids.next()?;
    let log = ids.last().unwrap_or_else(|| thread.clone());
    Some((ThreadId(thread), LogId(log)))
}

struct Rollout {
    thread: ThreadId,
    log: LogId,
    path: PathBuf,
}

/// The names a recorded log may have now: the index keeps the original
/// .jsonl path even after the file has been compressed to .jsonl.zst.
fn forms(recorded: &Path) -> Vec<PathBuf> {
    if recorded.as_os_str().is_empty() {
        return Vec::new();
    }
    let mut compressed = recorded.as_os_str().to_owned();
    compressed.push(".zst");
    let mut forms = vec![recorded.to_path_buf(), PathBuf::from(compressed)];
    if recorded.to_string_lossy().ends_with(".zst") {
        forms.push(recorded.with_extension(""));
    }
    forms
}

/// True when text starts with `<name>` or `<name ...>` for one of the names;
/// `<name-more>` is a different tag.
fn opens_with_tag(text: &str, names: &[&str]) -> bool {
    let Some(text) = trim_start(text).strip_prefix('<') else {
        return false;
    };
    names.iter().any(|name| {
        text.strip_prefix(name)
            .and_then(|after| after.chars().next())
            .is_some_and(|after| after == '>' || is_space(after))
    })
}

/// (text, exit code) of a tool output in any of its recorded shapes.
fn output(output: Option<&Value>) -> (Cow<'_, str>, Option<i64>) {
    let text = match output {
        Some(Value::Array(_)) => flatten_content(output).into(),
        Some(value @ Value::Object(_)) => json::compact(value).into(),
        Some(Value::String(text)) => {
            if text.starts_with('{')
                && let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(text)
                && let Some(inner) = parsed.get("output").and_then(Value::as_str)
            {
                let code = parsed
                    .get("metadata")
                    .and_then(|metadata| metadata.get("exit_code"))
                    .and_then(Value::as_i64);
                return (inner.to_string().into(), code);
            }
            text.into()
        }
        Some(Value::Null) | None => "".into(),
        Some(other @ (Value::Bool(_) | Value::Number(_))) => as_text(other).into(),
    };
    (text, None)
}

fn first_set<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .find_map(|key| map.get(*key).filter(|value| is_set(Some(value))))
}

/// One rollout file. Ordinals number a conversation's records across the
/// logs that hold it, so a log that continues another starts where it left.
struct Log {
    entries: Vec<Entry>,
    base: Base,
    first_ordinal: Option<u64>,
    next_ordinal: u64,
}

/// What a log says it continues.
enum Base {
    None,
    /// That log, up to the first ordinal not shared with it.
    Log(LogId, u64),
    /// One, but not in a form known here.
    Unknown,
}

/// Even a record without events may set a boundary of the shared history.
fn transcript_record(line: &str, detail: Detail) -> Option<Map<String, Value>> {
    fn filter(kind: Option<&str>, key: &str, item: Filter) -> Want {
        match (key, kind) {
            ("ordinal" | "timestamp", _) | ("payload", None) => Want::Whole,
            ("payload", Some("session_meta")) => Want::Fields(meta_field),
            ("payload", Some("event_msg")) => Want::Fields(event_field),
            ("payload", Some("response_item")) => Want::Fields(item),
            _ => Want::Nothing,
        }
    }
    json::select_record(
        line,
        match detail {
            Detail::Final | Detail::Messages => {
                |kind, key| filter(kind, key, item_field_of_messages)
            }
            Detail::Dialogue | Detail::Tools | Detail::Full => {
                |kind, key| filter(kind, key, item_field)
            }
        },
    )
}

fn only(wanted: bool) -> Want {
    if wanted { Want::Whole } else { Want::Nothing }
}

fn meta_field(_: Option<&str>, key: &str) -> Want {
    only(key == "history_base")
}

fn event_field(_: Option<&str>, key: &str) -> Want {
    only(key == "reason")
}

/// The fields `events` reads of an item. What is left out is large: encrypted
/// reasoning, and images.
fn item_field(kind: Option<&str>, key: &str) -> Want {
    match kind {
        Some("message") => match key {
            "content" => Want::Items(content_field),
            _ => only(key == "role"),
        },
        Some("reasoning") => match key {
            "summary" | "content" => Want::Items(content_field),
            _ => Want::Nothing,
        },
        Some("function_call" | "custom_tool_call" | "local_shell_call") => only(matches!(
            key,
            "name" | "call_id" | "arguments" | "input" | "action"
        )),
        Some(kind) if kind.ends_with("_output") => match key {
            "output" => Want::Items(content_field),
            _ => only(key == "call_id"),
        },
        // Of the other calls, the whole item can be shown.
        _ => Want::Whole,
    }
}

/// Messages only count the calls and their results.
fn item_field_of_messages(kind: Option<&str>, key: &str) -> Want {
    match kind {
        Some("function_call" | "custom_tool_call" | "local_shell_call") => {
            only(matches!(key, "name" | "call_id"))
        }
        Some(kind) if kind.ends_with("_output") => only(key == "call_id"),
        _ => item_field(kind, key),
    }
}

impl Log {
    /// Records of one rollout, or only those before the given ordinal.
    fn read(path: &Path, detail: Detail, before: Option<u64>) -> Result<Self> {
        let mut log = Log {
            entries: Vec::new(),
            base: Base::None,
            first_ordinal: None,
            next_ordinal: 0,
        };
        let mut seen_meta = false;
        let mut lines = JsonLines::open(path)?;
        while let Some(record) = lines.next_with(|line| transcript_record(line, detail)) {
            let record = record?;
            if let Some(ordinal) = record.get("ordinal").and_then(Value::as_u64) {
                log.next_ordinal = ordinal.saturating_add(1);
                log.first_ordinal.get_or_insert(ordinal);
            }
            let kind = str_field(&record, "type");
            if !seen_meta && kind == "session_meta" {
                seen_meta = true;
                let shared = record
                    .get("payload")
                    .and_then(|payload| payload.get("history_base"));
                let known = shared.and_then(|shared| {
                    let log = LogId::parse(shared.get("thread_id")?.as_str()?)?;
                    Some(Base::Log(
                        log,
                        shared.get("end_ordinal_exclusive")?.as_u64()?,
                    ))
                });
                log.base = match (known, shared) {
                    (Some(base), _) => base,
                    (None, Some(shared)) if !shared.is_null() => Base::Unknown,
                    (None, _) => Base::None,
                };
            }
            if before.is_some_and(|before| log.next_ordinal > before) {
                lines.finish_prefix()?;
                break;
            }
            let at = time::parse(str_field(&record, "timestamp"));
            let payload = record.get("payload");
            log.entries.extend(
                events(kind, payload, detail)
                    .into_iter()
                    .map(|event| Entry { at, event }),
            );
        }
        Ok(log)
    }

    /// What is wrong with where the log starts. Every log numbers its records
    /// on from the end of the one it continues, or from 0.
    fn start_gap(&self, path: &Path, before: u64) -> Option<String> {
        let expected = match self.base {
            Base::Unknown => {
                return Some(format!(
                    "{} has a history_base this version cannot read",
                    path.display()
                ));
            }
            Base::Log(_, end) => end,
            Base::None => 0,
        };
        let first = self.first_ordinal?;
        // As it should be, or after the part that is used.
        if first == expected || first.min(expected) >= before {
            return None;
        }
        Some(format!(
            "{} starts at record {first}, not {expected}",
            path.display()
        ))
    }
}

/// The events of one record.
fn events(kind: &str, payload: Option<&Value>, detail: Detail) -> Vec<Event> {
    let empty = Map::new();
    let fields = payload.and_then(Value::as_object).unwrap_or(&empty);
    let ptype = str_field(fields, "type");
    let mut events = Vec::new();
    if kind == "compacted" {
        events.push(Event::compacted());
    } else if kind == "event_msg" && ptype == "turn_aborted" {
        let reason = text_or(fields, "reason", "interrupted");
        events.push(Event::note(
            format!("turn aborted ({reason})"),
            Detail::Final,
        ));
    }
    if kind != "response_item" {
        return events;
    }
    let non_blank = |text: String| Some(text).filter(|text| !trim(text).is_empty());
    events.extend(match ptype {
        "message" => non_blank(flatten_content(fields.get("content")))
            .and_then(|text| message(fields, text, detail)),
        "agent_message" => {
            let mut text = flatten_content(fields.get("content"));
            if text.is_empty() {
                text = first_set(fields, &["message", "text"])
                    .map(as_text)
                    .unwrap_or_default();
            }
            non_blank(text).map(|text| {
                Event::note(
                    format!("agent message: {}", detail.summarized(&text)),
                    Detail::Tools,
                )
            })
        }
        "reasoning" => {
            let mut text = flatten_content(fields.get("summary"));
            if text.is_empty() {
                text = flatten_content(fields.get("content"));
            }
            non_blank(text).map(|text| Event::thinking(&text, detail))
        }
        _ if CALL_TYPES.contains(&ptype) => {
            let (name, input) = match ptype {
                "function_call" => (text_or(fields, "name", "?"), fields.get("arguments")),
                "custom_tool_call" => (text_or(fields, "name", "?"), fields.get("input")),
                "local_shell_call" => ("shell".to_string(), fields.get("action")),
                other => (
                    other.strip_suffix("_call").unwrap_or(other).to_string(),
                    first_set(fields, &["action", "arguments"]).or(payload),
                ),
            };
            let id = str_field(fields, "call_id");
            Some(Event::Call(Call::new(input, name, id, detail)))
        }
        _ if ptype.ends_with("_output") => Some(Event::Result(ToolResult::new(
            str_field(fields, "call_id"),
            detail,
            || output(fields.get("output")),
        ))),
        _ => None,
    });
    events
}

/// A message by its role: only what the user typed is a user message.
fn message(fields: &Map<String, Value>, text: String, detail: Detail) -> Option<Event> {
    let role = text_or(fields, "role", "?");
    match role.as_str() {
        "assistant" => Some(Event::Assistant(text)),
        "user" => {
            let notable = opens_with_tag(&text, &NOTABLE_TAGS);
            let injected = opens_with_tag(&text, &INJECTED_TAGS)
                || trim_start(&text).starts_with(INJECTED_HEADING);
            Some(if notable {
                Event::note(detail.summarized(&text), Detail::Tools)
            } else if injected {
                Event::note(detail.summarized(&text), Detail::Full)
            } else {
                Event::User(text)
            })
        }
        _ => {
            (detail == Detail::Full).then(|| Event::note(format!("[{role}] {text}"), Detail::Full))
        }
    }
}

/// One rollout for each file name, in name order.
fn best_copies(paths: Vec<PathBuf>, blocked: &mut Blocked) -> Vec<Rollout> {
    let mut found: BTreeMap<String, Rollout> = BTreeMap::new();
    for path in paths {
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stem = file_name.strip_suffix(".zst").unwrap_or(&file_name);
        let Some((thread, log)) = log_ids(&path).filter(|_| stem.ends_with(".jsonl")) else {
            continue;
        };
        let mut rank = |path: &Path| {
            let text = path.to_string_lossy().into_owned();
            (!is_file(path, blocked), text.ends_with(".zst"), text)
        };
        if found
            .get(stem)
            .is_none_or(|known| rank(&path) < rank(&known.path))
        {
            found.insert(stem.to_string(), Rollout { thread, log, path });
        }
    }
    found.into_values().collect()
}

pub struct Codex {
    root: PathBuf,
    /// All rollouts there were when one was first looked for; none if a
    /// folder could not be listed in full then.
    listed: OnceLock<Option<Vec<PathBuf>>>,
}

impl Codex {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            listed: OnceLock::new(),
        }
    }

    pub fn from_env() -> Self {
        Self::new(env_or("CODEX_HOME", || home().join(".codex")))
    }

    fn indexes(&self, blocked: &mut Blocked) -> Vec<PathBuf> {
        glob(&self.root, &["state_*.sqlite"], blocked)
    }

    /// The fallback for thread names.
    fn names_file(&self) -> PathBuf {
        self.root.join("session_index.jsonl")
    }

    /// The index with the highest version; none when there is none.
    fn index(
        &self,
        blocked: &mut Blocked,
    ) -> std::result::Result<Option<Connection>, IndexFailure> {
        static NAME_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"state_([0-9]+)\.sqlite$").unwrap());
        let path = self
            .indexes(blocked)
            .into_iter()
            .filter_map(|path| {
                let version = NAME_RE.captures(&path.to_string_lossy())?[1]
                    .parse::<u64>()
                    .ok()?;
                Some((version, path))
            })
            .max_by_key(|(version, _)| *version);
        let Some((_, path)) = path else {
            return Ok(None);
        };
        match path.metadata() {
            Ok(attrs) if attrs.is_file() => {}
            // Let SQLite report an inaccessible target through the usual fallback.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
            _ => return Ok(None),
        }
        sqlite::open(&path)
            .map(Some)
            .map_err(|error| IndexFailure::opening(Index::Codex, &path, sqlite::reason(&error)))
    }

    /// Where rollouts are, with the pattern that finds `name` there.
    fn rollout_folders<'a>(&self, name: &'a str) -> [(PathBuf, Vec<&'a str>); 2] {
        [
            (self.root.join("sessions"), vec!["*", "*", "*", name]),
            (self.root.join("archived_sessions"), vec![name]),
        ]
    }

    /// Rollout files whose name matches, in name order (which starts with
    /// the time), so a thread's newest log comes last. Keep its name even
    /// if the file is missing. Among existing copies, prefer the plain
    /// file, which is complete even while the compressed one is being written.
    fn rollouts(&self, name: &str, blocked: &mut Blocked) -> Vec<Rollout> {
        best_copies(self.rollout_paths(name, blocked), blocked)
    }

    fn rollout_paths(&self, name: &str, blocked: &mut Blocked) -> Vec<PathBuf> {
        self.rollout_folders(name)
            .iter()
            .flat_map(|(base, segments)| glob(base, segments, blocked))
            .collect()
    }

    /// Path of the log with this id (of this thread), wherever it is now.
    fn find_log(
        &self,
        id: &LogId,
        thread: Option<&ThreadId>,
        blocked: &mut Blocked,
    ) -> Option<PathBuf> {
        let name = format!("rollout-*{}.jsonl*", id.0);
        let pick = |rollouts: Vec<Rollout>, blocked: &mut Blocked| {
            rollouts
                .into_iter()
                .find(|rollout| {
                    rollout.log == *id
                        && thread.is_none_or(|thread| rollout.thread == *thread)
                        && is_file(&rollout.path, blocked)
                })
                .map(|rollout| rollout.path)
        };
        // A search follows many forks back, and each time the walk through the
        // folders of all days would take longer than reading most logs.
        // With a gap in the list, an outdated copy could pass for the log.
        let listed = self.listed.get_or_init(|| {
            let mut blocked = Blocked::default();
            let paths = self.rollout_paths("rollout-*.jsonl*", &mut blocked);
            (!blocked.has_gap()).then_some(paths)
        });
        let known: Vec<PathBuf> = listed
            .iter()
            .flatten()
            .filter(|path| {
                path.file_name()
                    .is_some_and(|file| wildcard(&name, &file.to_string_lossy()))
            })
            .cloned()
            .collect();
        // If a copy is gone, the log may have moved, and one left behind may be
        // outdated.
        if known.iter().all(|path| is_file(path, blocked))
            && let Some(path) = pick(best_copies(known, blocked), blocked)
        {
            return Some(path);
        }
        pick(self.rollouts(&name, blocked), blocked)
    }

    /// Thread names from the file Codex keeps beside the index.
    fn names(&self) -> HashMap<String, String> {
        let mut names = HashMap::new();
        let file = self.names_file();
        if file.is_file()
            && let Ok(records) = JsonLines::open(&file)
        {
            // Names are optional, so an unreadable file is not an error.
            for record in records.map_while(Result::ok) {
                let (id, name) = (str_field(&record, "id"), str_field(&record, "thread_name"));
                if !id.is_empty() && !name.is_empty() {
                    names.insert(id.to_string(), name.to_string());
                }
            }
        }
        names
    }

    /// Threads as the rollout files alone tell of them.
    fn threads_in_files(&self, id_prefix: &str, blocked: &mut Blocked) -> Vec<Session> {
        let wanted = id_prefix.to_lowercase();
        let mut newest: BTreeMap<ThreadId, PathBuf> = BTreeMap::new();
        for rollout in self.rollouts(&format!("rollout-*-{id_prefix}*"), blocked) {
            if rollout.thread.0.starts_with(&wanted) {
                newest.insert(rollout.thread, rollout.path);
            }
        }
        if newest.is_empty() {
            return Vec::new();
        }
        let names = self.names();
        newest
            .into_iter()
            .map(|(ThreadId(id), path)| {
                let origin = Origin::Codex {
                    archived: false,
                    subagent: false,
                };
                let updated = modified(&path);
                let names = dedupe(names.get(&id).cloned());
                let mut session = Session::new(origin, id, Some(path));
                session.names = names;
                session.cwds_incomplete = true;
                session.updated = updated;
                session
            })
            .collect()
    }

    /// Threads as the index tells of them; the reason when it cannot.
    fn threads_in_index(
        con: &Connection,
        query: Query<'_>,
    ) -> std::result::Result<Vec<Session>, String> {
        let reason = |error: rusqlite::Error| sqlite::reason(&error);
        let columns = Self::thread_columns(con).map_err(reason)?;
        if !["id", "rollout_path"]
            .iter()
            .all(|needed| columns.iter().any(|column| column == needed))
        {
            return Err("threads table has no id/rollout_path".to_string());
        }
        Self::read_threads(con, query, &columns).map_err(reason)
    }

    fn thread_columns(con: &Connection) -> rusqlite::Result<Vec<String>> {
        let mut columns = Vec::new();
        let mut info = con.prepare("pragma table_info(threads)")?;
        let mut rows = info.query([])?;
        while let Some(row) = rows.next()? {
            columns.push(sqlite::text(row.get_ref(1)?));
        }
        Ok(columns)
    }

    fn read_threads(
        con: &Connection,
        query: Query<'_>,
        columns: &[String],
    ) -> rusqlite::Result<Vec<Session>> {
        // Older versions of the index lack some of these.
        let col = |name: &str, default: &str| {
            if columns.iter().any(|column| column == name) {
                name.to_string()
            } else {
                format!("{default} as {name}")
            }
        };
        let sql = format!(
            "select id, rollout_path, {}, {}, {}, {}, {}, {}, {}, {} from threads",
            col("name", "''"),
            col("title", "''"),
            col("first_user_message", "''"),
            col("cwd", "''"),
            col("updated_at", "0"),
            col("archived", "0"),
            col("source", "''"),
            col("updated_at_ms", "null"),
        );
        let mut args: Vec<String> = Vec::new();
        let mut statement = if query.id_prefix.is_empty() {
            con.prepare(&sql)?
        } else {
            args.push(format!("{}%", query.id_prefix.to_lowercase()));
            let plain = format!("{sql} where id like ?");
            // A column of that name would stand for something else. Generated
            // ones are not among `columns`.
            let hidden = con
                .prepare(
                    "select 1 from pragma_table_xinfo('threads') where name = 'rowid' collate nocase",
                )?
                .exists([])?;
            if hidden {
                con.prepare(&plain)?
            } else {
                // An index holds the ids and is much smaller than the table,
                // whose rows hold messages. The order is the table's either way.
                con.prepare(&format!(
                    "{sql} where rowid in (select rowid from threads where id like ?)"
                ))
                // A table can be without row ids.
                .or_else(|_| con.prepare(&plain))?
            }
        };
        let mut rows = statement.query(rusqlite::params_from_iter(args))?;
        let mut sessions = Vec::new();
        let non_empty = |text: String| Some(text).filter(|text| !text.is_empty());
        while let Some(row) = rows.next()? {
            let text = |index: usize| row.get_ref(index).map(sqlite::text);
            let (id, rollout, name, title, first, cwd) =
                (text(0)?, text(1)?, text(2)?, text(3)?, text(4)?, text(5)?);
            // Newer indexes also keep the time to the millisecond.
            let updated = match sqlite::millis_as_nanos(row.get_ref(9)?) {
                Some(nanos) => nanos,
                None => sqlite::nanos(row.get_ref(6)?),
            };
            let updated = time::from_nanos(updated);
            let archived = sqlite::number(row.get_ref(7)?) != 0.0;
            // A subagent's source is a JSON object that names its parent.
            let subagent = text(8)?.starts_with('{');
            if subagent && !query.subagents && query.id_prefix.is_empty() {
                continue;
            }
            // An unnamed thread's title is just its first message.
            let preview = one_line(if first.is_empty() { &title } else { &first }, 100);
            let short_title = one_line(&title, 100);
            let origin = Origin::Codex { archived, subagent };
            let mut session = Session::new(origin, id, non_empty(rollout).map(PathBuf::from));
            session.names = dedupe(
                [name]
                    .into_iter()
                    .chain((short_title != preview).then_some(short_title)),
            );
            session.cwd = non_empty(cwd);
            session.cwds_incomplete = session.cwd.is_none();
            session.updated = updated;
            session.preview = non_empty(preview);
            sessions.push(session);
        }
        Ok(sessions)
    }

    /// Every rollout path in the index, which can be outside Codex's folder.
    fn recorded(&self) -> Vec<PathBuf> {
        let read = |con: Connection| -> rusqlite::Result<Vec<PathBuf>> {
            let mut statement = con.prepare("select rollout_path from threads")?;
            let mut rows = statement.query([])?;
            let mut paths = Vec::new();
            while let Some(row) = rows.next()? {
                paths.push(PathBuf::from(sqlite::text(row.get_ref(0)?)));
            }
            Ok(paths)
        };
        match self.index(&mut Blocked::default()) {
            Ok(Some(con)) => read(con).unwrap_or_default(),
            Ok(None) | Err(_) => Vec::new(),
        }
    }
}

impl Store for Codex {
    fn sessions(&self, query: Query<'_>, blocked: &mut Blocked) -> Listed {
        let con = match self.index(blocked) {
            Ok(Some(con)) => con,
            Ok(None) => return self.threads_in_files(query.id_prefix, blocked).into(),
            Err(failure) => {
                return Listed {
                    sessions: self.threads_in_files(query.id_prefix, blocked),
                    failure: Some(failure),
                };
            }
        };
        match Self::threads_in_index(&con, query) {
            Ok(mut sessions) => {
                if !query.id_prefix.is_empty() {
                    // An indexed exact ID already accounts for every rollout of that thread.
                    if UUID_FULL_RE.is_match(query.id_prefix)
                        && sessions.iter().any(|session| session.id == query.id_prefix)
                    {
                        return sessions.into();
                    }
                    // Threads the index has not caught up with still count,
                    // or a prefix could look unique when it is not.
                    let unindexed: Vec<Session> = self
                        .threads_in_files(query.id_prefix, blocked)
                        .into_iter()
                        .filter(|found| sessions.iter().all(|session| session.id != found.id))
                        .collect();
                    sessions.extend(unindexed);
                }
                sessions.into()
            }
            Err(reason) => Listed {
                sessions: self.threads_in_files(query.id_prefix, blocked),
                failure: Some(IndexFailure::query(Index::Codex, reason)),
            },
        }
    }

    fn session_at(&self, path: &Path) -> Result<Session> {
        let origin = Origin::Codex {
            archived: false,
            subagent: false,
        };
        let mut session = session_from_path(origin, path);
        if let Some((ThreadId(thread), _)) = log_ids(path) {
            session.id = thread;
        }
        Ok(session)
    }

    /// The recorded path may be out of date, as the file can have been
    /// compressed or archived since. It also says which of a thread's logs
    /// is current: another one is not a substitute.
    fn locate(&self, session: &Session) -> Lookup<PathBuf> {
        let mut blocked = Blocked::default();
        let recorded = session.log.as_deref();
        let found = recorded
            .into_iter()
            .flat_map(forms)
            .find(|path| is_file(path, &mut blocked))
            .or_else(|| match recorded.and_then(log_ids) {
                Some((thread, log)) => self.find_log(&log, Some(&thread), &mut blocked),
                None => {
                    let logs = self.rollouts(&format!("rollout-*-{}*", session.id), &mut blocked);
                    let newest = logs
                        .iter()
                        .rfind(|rollout| rollout.thread.0 == session.id)?;
                    logs.iter()
                        .rfind(|rollout| {
                            rollout.thread == newest.thread
                                && rollout.log == newest.log
                                && is_file(&rollout.path, &mut blocked)
                        })
                        .map(|rollout| rollout.path.clone())
                }
            });
        Lookup::of(found, &blocked)
    }

    /// A log and, before it, the part it shares with the logs it continues.
    fn read(&self, path: &Path, detail: Detail) -> Result<Conversation> {
        let mut source = path.to_path_buf();
        let mut log = Log::read(path, detail, None)?;
        let mut parts = Vec::new();
        let mut sources = Vec::new();
        // Newest first while the logs are followed back.
        let mut earlier = Vec::new();
        let mut seen: HashSet<LogId> = log_ids(path).map(|(_, id)| id).into_iter().collect();
        let mut before = u64::MAX;
        loop {
            earlier.extend(log.start_gap(&source, before).map(Earlier::Incomplete));
            parts.push(std::mem::take(&mut log.entries));
            sources.push(source);
            let Base::Log(id, end) = log.base else {
                break;
            };
            before = before.min(end);
            let found = if seen.contains(&id) {
                Lookup::Missing
            } else {
                let mut blocked = Blocked::default();
                Lookup::of(self.find_log(&id, None, &mut blocked), &blocked)
            };
            let found = match found {
                Lookup::Found(found) => found,
                Lookup::Blocked(folder) => return Err(Error::Unreadable(folder)),
                Lookup::OpenFileLimit(path) => return Err(Error::OpenFileLimit(path)),
                Lookup::Missing => {
                    earlier.push(Earlier::Incomplete(format!(
                        "log {} (records before {before}) was not found",
                        id.0
                    )));
                    break;
                }
            };
            seen.insert(id);
            log = Log::read(&found, detail, Some(before))?;
            if !log.entries.is_empty() {
                earlier.push(Earlier::Continues {
                    log: found.clone(),
                    before,
                });
            }
            if log.next_ordinal < before {
                earlier.push(Earlier::Incomplete(format!(
                    "{} ends at record {}",
                    found.display(),
                    log.next_ordinal
                )));
                parts.push(log.entries);
                sources.push(found);
                break;
            }
            source = found;
        }
        earlier.reverse();
        Ok(Conversation {
            entries: parts.into_iter().rev().flatten().collect(),
            sources,
            earlier,
            elsewhere: Vec::new(),
        })
    }

    fn keep(&self, kept: &mut Kept) {
        let unreported = &mut Blocked::default();
        kept.root(&self.root);
        for (base, segments) in self.rollout_folders("rollout-*.jsonl*") {
            for rollout in glob(&base, &segments, unreported) {
                kept.file(&self.root, &rollout);
            }
        }
        for recorded in self.recorded() {
            for form in forms(&recorded) {
                kept.file(&self.root, &form);
            }
        }
        for index in self.indexes(unreported) {
            kept.file(&self.root, &index);
            kept.database(&index);
        }
        kept.file(&self.root, &self.names_file());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rollout_is_named_after_its_thread_and_its_log() {
        let thread = "0F900000-0000-7000-8000-000000000001";
        let log = "0f900000-0000-7000-8000-00000000000a";
        let ids = |name: String| log_ids(Path::new(&name)).map(|(thread, log)| (thread.0, log.0));
        let lower = thread.to_lowercase();
        assert_eq!(
            ids(format!("rollout-2026-01-02T03-04-05-{thread}.jsonl")),
            Some((lower.clone(), lower.clone()))
        );
        assert_eq!(
            ids(format!(
                "a/rollout-2026-01-02T03-04-05-{thread}_{log}.jsonl.zst"
            )),
            Some((lower, log.to_string()))
        );
        assert_eq!(ids("rollout-notes.jsonl".to_string()), None);
    }

    #[test]
    fn a_recorded_log_may_have_been_compressed_since() {
        let forms = |recorded: &str| forms(Path::new(recorded));
        assert_eq!(
            forms("a/r.jsonl"),
            [Path::new("a/r.jsonl"), Path::new("a/r.jsonl.zst")]
        );
        assert_eq!(
            forms("r.jsonl.zst"),
            [
                Path::new("r.jsonl.zst"),
                Path::new("r.jsonl.zst.zst"),
                Path::new("r.jsonl")
            ]
        );
    }

    #[test]
    fn only_known_tags_are_injected_context() {
        assert!(opens_with_tag("  <skill>x", &INJECTED_TAGS));
        assert!(opens_with_tag("<skill name=\"a\">", &INJECTED_TAGS));
        assert!(!opens_with_tag("<skills>", &INJECTED_TAGS));
        assert!(!opens_with_tag("<heartbeat-monitor>", &NOTABLE_TAGS));
        assert!(!opens_with_tag("<div>a question</div>", &INJECTED_TAGS));
    }
}
