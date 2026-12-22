//! Claude Code: transcripts under `projects/`, and the desktop app's record
//! of which of them it started.

use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use memchr::memmem::Finder;
use memchr::{memchr, memrchr};
use regex::Regex;
use serde_json::{Map, Value, json};

use super::{Kept, Listed, Older, Query, Store, UUID_RE, Window, session_from_path};
use crate::error::{Error, Result};
use crate::event::{
    Call, Conversation, Detail, Elsewhere, Entry, Event, ToolResult, content_field, flatten_content,
};
use crate::files::{
    Blocked, env_or, glob, home, is_file, read_each, too_many_open_files, try_modified,
};
use crate::json::{self, Filter, Want, is_set, parse_record, str_field, text_or};
use crate::lines::JsonLines;
use crate::session::{Origin, Session};
use crate::text::{dedupe, one_line, trim, trim_start};
use crate::time;

const TITLE_FILE: &str = "custom-title.json";

static REMINDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<system-reminder>.*?</system-reminder>\s*").unwrap());

/// User messages that start like this are the harness speaking.
const HARNESS_PREFIXES: [&str; 7] = [
    "<task-notification",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
    "<bash-stdout>",
    "<bash-stderr>",
    "<system-reminder>",
];

pub struct Claude {
    root: PathBuf,
    /// The desktop app's data folder.
    desktop: PathBuf,
}

/// What a transcript says about itself.
#[derive(Default)]
struct Meta {
    custom_title: Option<String>,
    ai_title: Option<String>,
    agent_name: Option<String>,
    cwd: Option<String>,
    preview: Option<String>,
}

fn non_empty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    memchr::memmem::find(haystack, needle).is_some()
}

/// Read the transcript's head and tail. Title records are re-appended as the
/// session grows, so the current one sits near the end.
fn read_ends(path: &Path) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    const HEAD: u64 = 262_144;
    const TAIL: u64 = 1_048_576;
    let size = fs::metadata(path)?.len();
    let mut file = fs::File::open(path)?;
    let mut head = Vec::with_capacity(size.min(HEAD) as usize);
    (&mut file).take(HEAD).read_to_end(&mut head)?;
    if size > HEAD + TAIL {
        file.seek(SeekFrom::Start(size - TAIL))?;
    }
    let mut tail = Vec::with_capacity(size.saturating_sub(HEAD).min(TAIL) as usize);
    file.read_to_end(&mut tail)?;

    Ok((head, tail))
}

/// The lines that hold one of the needles, in order.
struct LinesWith<'a, const N: usize> {
    chunk: &'a [u8],
    /// Where the next line starts.
    at: usize,
    needles: [Finder<'static>; N],
    /// Where each needle is next, from `at` on.
    next: [Option<usize>; N],
}

impl<'a, const N: usize> LinesWith<'a, N> {
    fn new(chunk: &'a [u8], needles: [&'static str; N]) -> Self {
        let needles = needles.map(Finder::new);
        let next = needles.each_ref().map(|needle| needle.find(chunk));
        Self {
            chunk,
            at: 0,
            needles,
            next,
        }
    }
}

impl<'a, const N: usize> Iterator for LinesWith<'a, N> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let found = self.next.iter().flatten().min().copied()?;
        let start =
            memrchr(b'\n', &self.chunk[self.at..found]).map_or(self.at, |at| self.at + at + 1);
        let end = memchr(b'\n', &self.chunk[found..]).map_or(self.chunk.len(), |at| found + at);
        self.at = end;
        for (needle, next) in self.needles.iter().zip(&mut self.next) {
            if next.is_some_and(|at| at < end) {
                *next = needle.find(&self.chunk[end..]).map(|at| end + at);
            }
        }
        Some(&self.chunk[start..end])
    }
}

fn scan_meta(head: &[u8], tail: &[u8]) -> Meta {
    const TITLES: [&str; 2] = ["-title\"", "\"agent-name\""];

    let mut meta = Meta::default();
    let record_of = |raw: &[u8]| std::str::from_utf8(raw).ok().and_then(parse_record);
    for chunk in [head, tail] {
        for record in LinesWith::new(chunk, TITLES).filter_map(record_of) {
            let (slot, key) = match str_field(&record, "type") {
                "custom-title" => (&mut meta.custom_title, "customTitle"),
                "ai-title" => (&mut meta.ai_title, "aiTitle"),
                "agent-name" => (&mut meta.agent_name, "agentName"),
                _ => continue,
            };
            if let Some(value) = non_empty(str_field(&record, key)) {
                *slot = Some(value);
            }
        }
    }
    let is_title = |raw: &[u8]| TITLES.iter().any(|title| contains(raw, title.as_bytes()));
    for raw in LinesWith::new(head, ["\"cwd\""]) {
        if meta.cwd.is_some() && meta.preview.is_some() {
            break;
        }
        let Some(record) = Some(raw).filter(|raw| !is_title(raw)).and_then(record_of) else {
            continue;
        };
        if meta.cwd.is_none() {
            meta.cwd = non_empty(str_field(&record, "cwd"));
        }
        let content = record
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str);
        if let Some(content) = content
            && meta.preview.is_none()
            && str_field(&record, "type") == "user"
            && !is_set(record.get("isMeta"))
            && !content.starts_with('<')
        {
            meta.preview = non_empty(&one_line(&REMINDER_RE.replace_all(content, ""), 100));
        }
    }
    meta
}

impl Meta {
    fn read_title_file(&mut self, path: &Path) -> io::Result<()> {
        let text = fs::read_to_string(title_file(path))?;
        if let Ok(Value::Object(record)) = serde_json::from_str::<Value>(&text)
            && let Some(value) = non_empty(str_field(&record, "customTitle"))
        {
            self.custom_title = Some(value);
        }
        Ok(())
    }
}

struct LogMetadata {
    updated: io::Result<Option<time::Time>>,
    fields: io::Result<Option<Meta>>,
    retry_title: bool,
}

fn needs_retry<T>(result: &io::Result<T>) -> bool {
    result.as_ref().is_err_and(too_many_open_files)
}

impl LogMetadata {
    fn read(
        path: &Path,
        window: Window,
        updated: io::Result<Option<time::Time>>,
        read_title: impl FnOnce(&mut Meta) -> io::Result<()>,
    ) -> Self {
        let fields = Self::read_fields(path, window, &updated);
        let mut log = Self {
            updated,
            fields,
            retry_title: false,
        };
        log.read_title(read_title);
        log
    }

    fn read_fields(
        path: &Path,
        window: Window,
        updated: &io::Result<Option<time::Time>>,
    ) -> io::Result<Option<Meta>> {
        let date = match updated {
            Ok(Some(date)) => *date,
            _ => time::Time::UNIX_EPOCH,
        };
        // Keep the fields when the date may still be recovered. The list
        // applies the date filter again with the final modification time.
        let include = needs_retry(updated) || window.since.is_none_or(|since| date >= since);
        if !include && window.older == Older::KeepUnread {
            return Ok(None);
        }
        read_ends(path).map(|(head, tail)| include.then(|| scan_meta(&head, &tail)))
    }

    fn read_title(&mut self, read: impl FnOnce(&mut Meta) -> io::Result<()>) {
        if let Ok(Some(meta)) = &mut self.fields {
            self.retry_title = needs_retry(&read(meta));
        }
    }

    fn retry(&mut self, path: &Path, window: Window) {
        if needs_retry(&self.updated) {
            self.updated = try_modified(path);
        }
        if needs_retry(&self.fields) {
            self.fields = Self::read_fields(path, window, &self.updated);
        } else if !self.retry_title {
            return;
        }
        self.read_title(|meta| meta.read_title_file(path));
    }
}

/// Keeps directory order for ties.
fn read_log_metadata(paths: &[PathBuf], window: Window) -> Vec<LogMetadata> {
    let mut logs = read_each(paths, |path| {
        LogMetadata::read(path, window, try_modified(path), |meta| {
            meta.read_title_file(path)
        })
    });
    for (log, path) in logs.iter_mut().zip(paths) {
        log.retry(path, window);
    }
    logs
}

/// The id of the session a transcript holds: the one in its name, as when a
/// session is found by its path.
fn session_id(log: &Path) -> String {
    let name = log
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    UUID_RE
        .find_iter(&name)
        .last()
        .map_or(name.clone(), |found| found.as_str().to_lowercase())
}

/// The session a `derived-from` record says this one went on from. The
/// record lists what the process did, oldest first, and not only this
/// session's ancestors. A session is continued in a new file by compacting
/// it and forking the result, so the parent is the `P` of
/// `{"id": P, "via": "compact"}, {"id": P, "via": "fork"}`, and only where
/// that ends the list or the start of this session comes right after it.
fn continued_from(record: &Map<String, Value>, own_id: &str) -> Option<String> {
    let steps: Vec<&Map<String, Value>> = record
        .get("sessions")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_object)
        .collect();
    let did = |step: &Map<String, Value>, via: &str, id: &str| {
        str_field(step, "via") == via && str_field(step, "id") == id
    };
    let starts_this = |step: &Map<String, Value>| {
        str_field(step, "via") == "launch" && str_field(step, "started") == own_id
    };
    (1..steps.len()).rev().find_map(|index| {
        let parent = str_field(steps[index], "id");
        let is_parent = !parent.is_empty()
            && parent != own_id
            && did(steps[index], "fork", parent)
            && did(steps[index - 1], "compact", parent)
            && steps.get(index + 1).is_none_or(|next| starts_this(next));
        is_parent.then(|| parent.to_string())
    })
}

/// Listing metadata such as title and cwd is read separately.
fn transcript_record(line: &str, detail: Detail) -> Option<Map<String, Value>> {
    fn filter(kind: Option<&str>, key: &str, message: Filter) -> Want {
        match (key, kind) {
            ("sessions", None | Some("derived-from")) => Want::Whole,
            ("message", None | Some("user" | "assistant")) => Want::Fields(message),
            (
                "timestamp" | "isSidechain" | "isCompactSummary" | "isMeta",
                None | Some("user" | "assistant"),
            ) => Want::Whole,
            _ => Want::Nothing,
        }
    }
    json::select_record(
        line,
        match detail {
            Detail::Final | Detail::Messages => {
                |kind, key| filter(kind, key, |_, key| content_of(key, block_field_of_messages))
            }
            Detail::Dialogue | Detail::Tools | Detail::Full => {
                |kind, key| filter(kind, key, |_, key| content_of(key, block_field))
            }
        },
    )
}

fn content_of(key: &str, block: Filter) -> Want {
    match key {
        "content" => Want::Items(block),
        _ => Want::Nothing,
    }
}

/// The fields `said`, `received` and `flatten_content` read of a block. What
/// is left out is large: images, and the signatures of thinking.
fn block_field(kind: Option<&str>, key: &str) -> Want {
    match (kind, key) {
        (None, _)
        | (Some("thinking"), "thinking")
        | (Some("tool_use" | "server_tool_use"), "input" | "name" | "id")
        | (Some("tool_result"), "tool_use_id") => Want::Whole,
        (Some("tool_result"), "content") => Want::Items(content_field),
        _ => content_field(kind, key),
    }
}

/// Messages only count the calls and their results.
fn block_field_of_messages(kind: Option<&str>, key: &str) -> Want {
    match (kind, key) {
        (Some("tool_use" | "server_tool_use"), "input") | (Some("tool_result"), "content") => {
            Want::Nothing
        }
        _ => block_field(kind, key),
    }
}

/// What a record of the conversation says, but for a summary of earlier
/// turns: that is told apart by where it is.
fn events_of(record: &Map<String, Value>, detail: Detail) -> Vec<Event> {
    let content = record
        .get("message")
        .and_then(|message| message.get("content"));
    // A plain string is one block of text.
    let wrapped;
    let blocks: &[Value] = match content {
        Some(Value::Array(items)) => items,
        Some(Value::String(text)) => {
            wrapped = [json!({"type": "text", "text": text})];
            &wrapped
        }
        _ => &[],
    };
    let blocks = blocks.iter().filter_map(Value::as_object);
    if str_field(record, "type") == "assistant" {
        blocks.filter_map(|block| said(block, detail)).collect()
    } else {
        let is_meta = is_set(record.get("isMeta"));
        blocks
            .filter_map(|block| received(block, is_meta, detail))
            .collect()
    }
}

/// Whether events are of the conversation itself and not only the harness
/// speaking, which a transcript shows as notes.
fn speak(events: &[Event]) -> bool {
    events
        .iter()
        .any(|event| !matches!(event, Event::Note { .. }))
}

/// Whether a record can be the first of the conversation itself: one of the
/// main conversation that is a summary of earlier turns or says something.
fn opens_conversation(record: &Map<String, Value>) -> bool {
    matches!(str_field(record, "type"), "user" | "assistant")
        && !is_set(record.get("isSidechain"))
        && (is_set(record.get("isCompactSummary")) || speak(&events_of(record, Detail::Dialogue)))
}

/// The session a transcript went on from: the one its `derived-from` record
/// names, if what it then opens with is a summary. A fork without one holds
/// its parent's turns, so nothing of it is elsewhere.
fn went_on_from(log: &Path, own_id: &str) -> Option<String> {
    let mut parent = None;
    for record in JsonLines::open(log).ok()?.map_while(|record| record.ok()) {
        if str_field(&record, "type") == "derived-from" && parent.is_none() {
            parent = continued_from(&record, own_id);
        }
        if opens_conversation(&record) {
            return parent.filter(|_| is_set(record.get("isCompactSummary")));
        }
    }
    None
}

/// Sessions in the same folder that went on from this one, by id, with their
/// transcripts. The record that says so is at the start of a transcript, so
/// only the transcripts that name this one there are read further.
fn followers(log: &Path, own_id: &str) -> Vec<(String, PathBuf)> {
    const HEAD: u64 = 8192;
    if own_id.is_empty() {
        return Vec::new();
    }
    // A bare file name has an empty parent.
    let folder = match log.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    let others = glob(folder, &["*.jsonl"], &mut Blocked::default());
    let names_this = |other: &PathBuf| -> io::Result<bool> {
        // Opening anything but a file can wait for ever.
        if session_id(other) == own_id || !fs::metadata(other)?.is_file() {
            return Ok(false);
        }
        let mut head = Vec::new();
        fs::File::open(other)?.take(HEAD).read_to_end(&mut head)?;
        Ok(contains(&head, own_id.as_bytes()))
    };
    let named = read_each(&others, names_this);
    let mut found: Vec<_> = others
        .into_iter()
        .zip(named)
        .filter(|(other, named)| match named {
            Ok(named) => *named,
            Err(error) => too_many_open_files(error) && names_this(other).unwrap_or(false),
        })
        .map(|(other, _)| (session_id(&other), other))
        .filter(|(id, other)| went_on_from(other, id).as_deref() == Some(own_id))
        .collect();
    found.sort();
    found
}

/// Where a session's title is when it is kept beside the transcript.
fn title_file(log: &Path) -> PathBuf {
    log.with_extension("").join(TITLE_FILE)
}

/// A desktop app session: its `local_<uuid>` id and what the app records.
struct DesktopRecord {
    id: String,
    record: Value,
}

#[derive(Default)]
struct DesktopIndex {
    records: Vec<DesktopRecord>,
    incomplete: bool,
}

impl DesktopRecord {
    fn text(&self, key: &str) -> Option<String> {
        self.record
            .get(key)
            .and_then(Value::as_str)
            .and_then(non_empty)
    }
}

impl Claude {
    pub fn new(root: PathBuf, desktop: PathBuf) -> Self {
        Self { root, desktop }
    }

    pub fn from_env() -> Self {
        Self::new(
            env_or("CLAUDE_CONFIG_DIR", || home().join(".claude")),
            env_or("SESSION_READER_CLAUDE_DESKTOP_DIR", || {
                if cfg!(target_os = "macos") {
                    home()
                        .join("Library")
                        .join("Application Support")
                        .join("Claude")
                } else if cfg!(windows) {
                    env_or("APPDATA", home).join("Claude")
                } else {
                    env_or("XDG_CONFIG_HOME", || home().join(".config")).join("Claude")
                }
            }),
        )
    }

    fn projects(&self) -> PathBuf {
        self.root.join("projects")
    }

    fn logs(&self, id_prefix: &str, blocked: &mut Blocked) -> Vec<PathBuf> {
        let name = format!("{id_prefix}*.jsonl");
        glob(&self.projects(), &["*", &name], blocked)
    }

    fn desktop_files(&self, blocked: &mut Blocked) -> Vec<PathBuf> {
        glob(
            &self.desktop.join("claude-code-sessions"),
            &["*", "*", "local_*.json"],
            blocked,
        )
    }

    fn desktop_records(files: Vec<PathBuf>) -> DesktopIndex {
        // Each record is some 40 KB, most of it settings.
        fn field(_: Option<&str>, key: &str) -> Want {
            match key {
                "sessionId" | "cliSessionId" | "title" | "cwd" | "originCwd" => Want::Whole,
                _ => Want::Nothing,
            }
        }
        let read = |path: &PathBuf| -> io::Result<Option<Value>> {
            let text = fs::read_to_string(path)?;
            Ok(json::select_fields(&text, field)
                .map(Value::Object)
                .or_else(|| serde_json::from_str(&text).ok()))
        };
        let mut index = DesktopIndex::default();
        let records = read_each(&files, read);
        for (path, record) in files.into_iter().zip(records) {
            let record = match record {
                Err(error) if too_many_open_files(&error) => read(&path),
                record => record,
            };
            let Ok(Some(record)) = record else {
                index.incomplete = true;
                continue;
            };
            index.incomplete |= !record.is_object();
            let named_after_file = || {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            let id = record
                .get("sessionId")
                .and_then(Value::as_str)
                .and_then(non_empty)
                .unwrap_or_else(named_after_file);
            index.records.push(DesktopRecord { id, record });
        }
        index
    }

    fn sessions_with(
        &self,
        paths: Vec<PathBuf>,
        window: Window,
        desktop: &DesktopIndex,
        blocked: &mut Blocked,
    ) -> Vec<Session> {
        let mut by_cli: HashMap<String, &DesktopRecord> = HashMap::new();
        for record in &desktop.records {
            if let Some(cli_id) = record.text("cliSessionId") {
                by_cli.insert(cli_id, record);
            }
        }
        let mut sessions = Vec::new();
        let logs = read_log_metadata(&paths, window);
        for (path, log) in paths.into_iter().zip(logs) {
            let Some(id) = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
            else {
                continue;
            };
            // An unreadable file is still a session: reporting it lets the
            // read fail with the real reason. Its names are not known, though,
            // so a search by name has not seen all there is.
            let cwds_incomplete = desktop.incomplete || log.fields.is_err();
            let meta = match log.fields {
                Ok(Some(meta)) => meta,
                // Older than the window.
                Ok(None) => match window.older {
                    Older::KeepUnread => Meta::default(),
                    Older::Check => continue,
                },
                Err(error) => {
                    if error.kind() == ErrorKind::PermissionDenied && is_file(&path, blocked) {
                        blocked.note(&path);
                    }
                    Meta::default()
                }
            };
            let app = by_cli.get(&id).copied();
            let from_app = |key: &str| app.and_then(|record| record.text(key));
            let origin = Origin::Claude {
                desktop_id: app.map(|record| record.id.clone()),
            };
            let mut session = Session::new(origin, id, Some(path));
            session.names = dedupe(
                [
                    meta.custom_title,
                    from_app("title"),
                    meta.ai_title,
                    meta.agent_name,
                ]
                .into_iter()
                .flatten(),
            );
            // The transcript starts in the folder the session began in; the
            // app records where it is now.
            let mut cwds = dedupe(
                [from_app("cwd"), meta.cwd, from_app("originCwd")]
                    .into_iter()
                    .flatten(),
            )
            .into_iter();
            session.cwds_incomplete = cwds_incomplete;
            session.cwd = cwds.next();
            session.other_cwds = cwds.collect();
            session.updated = log.updated.ok().flatten();
            session.preview = meta.preview;
            sessions.push(session);
        }
        sessions
    }

    /// The session the desktop app knows as `local_<uuid>`; none when the app
    /// has no such record.
    pub fn by_desktop_id(&self, local_id: &str, blocked: &mut Blocked) -> Result<Vec<Session>> {
        let desktop = Self::desktop_records(self.desktop_files(blocked));
        let Some(record) = desktop
            .records
            .iter()
            .rev()
            .find(|record| record.id == local_id)
        else {
            return Ok(Vec::new());
        };
        let found = match record.text("cliSessionId") {
            Some(cli_id) => {
                self.sessions_with(self.logs(&cli_id, blocked), Window::ALL, &desktop, blocked)
            }
            None => Vec::new(),
        };
        if found.is_empty() {
            return Err(Error::DesktopSessionWithoutLog {
                id: local_id.to_string(),
                title: record
                    .text("title")
                    .unwrap_or_else(|| "untitled".to_string()),
                projects: self.projects(),
            });
        }
        Ok(found)
    }
}

impl Store for Claude {
    fn sessions(&self, query: Query<'_>, blocked: &mut Blocked) -> Listed {
        let paths = self.logs(query.id_prefix, blocked);
        // Listing the folders still reports an inaccessible desktop store on a miss.
        let files = self.desktop_files(blocked);
        if paths.is_empty() {
            return Vec::new().into();
        }
        let desktop = Self::desktop_records(files);
        self.sessions_with(paths, query.window, &desktop, blocked)
            .into()
    }

    fn session_at(&self, path: &Path) -> Result<Session> {
        let mut session = session_from_path(Origin::Claude { desktop_id: None }, path);
        let is_jsonl = |name: &std::ffi::OsStr| name.to_string_lossy().ends_with(".jsonl");
        if path.file_name().is_some_and(is_jsonl) {
            let (head, tail) =
                read_ends(path).map_err(|_| Error::Unreadable(path.to_path_buf()))?;
            let mut meta = scan_meta(&head, &tail);
            let _ = meta.read_title_file(path);
            session.names = dedupe(
                [meta.custom_title, meta.ai_title, meta.agent_name]
                    .into_iter()
                    .flatten(),
            );
            session.cwd = meta.cwd;
            session.preview = meta.preview;
        }
        Ok(session)
    }

    fn read(&self, log: &Path, detail: Detail) -> Result<Conversation> {
        // Each event with whether it came from a sidechain record.
        let mut entries: Vec<(bool, Entry)> = Vec::new();
        let own_id = session_id(log);
        let mut follows = None;
        let mut starts_from_summary = false;
        let mut opened = false;
        let mut lines = JsonLines::open(log)?;
        while let Some(record) = lines.next_with(|line| transcript_record(line, detail)) {
            let record = record?;
            let kind = str_field(&record, "type");
            // As in `went_on_from`, which reads no further than this.
            if kind == "derived-from" && follows.is_none() && !opened {
                follows = continued_from(&record, &own_id);
            }
            if !matches!(kind, "user" | "assistant") {
                continue;
            }
            let side = is_set(record.get("isSidechain"));
            let at = time::parse(str_field(&record, "timestamp"));
            let mut push = |event| entries.push((side, Entry { at, event }));
            if kind == "user" && is_set(record.get("isCompactSummary")) {
                // The first record of the conversation itself: the tool went
                // on in a new file.
                if !side && !std::mem::replace(&mut opened, true) {
                    starts_from_summary = true;
                    push(Event::starts_from_summary());
                } else {
                    push(Event::compacted());
                }
                if detail == Detail::Full {
                    let content = record
                        .get("message")
                        .and_then(|message| message.get("content"));
                    push(Event::note(flatten_content(content), Detail::Full));
                }
            } else {
                let events = events_of(&record, detail);
                opened |= !side && speak(&events);
                events.into_iter().for_each(push);
            }
        }
        let main_has_conversation = entries
            .iter()
            .any(|(side, entry)| !side && !matches!(entry.event, Event::Note { .. }));
        if main_has_conversation {
            entries.retain(|(side, _)| !side);
        }
        // Otherwise this is a subagent transcript: its conversation is
        // sidechain records only, so everything is kept.
        let entries = entries.into_iter().map(|(_, entry)| entry).collect();
        let mut conversation = Conversation::whole(entries, log.to_path_buf());
        // A session that starts from a summary went on from another one, and
        // only such a session is named: a plain fork holds its parent's turns.
        if starts_from_summary {
            conversation
                .elsewhere
                .extend(follows.map(Elsewhere::Follows));
        }
        Ok(conversation)
    }

    fn followers(&self, log: &Path) -> Vec<(String, PathBuf)> {
        followers(log, &session_id(log))
    }

    fn keep(&self, kept: &mut Kept) {
        let unreported = &mut Blocked::default();
        kept.root(&self.root);
        kept.root(&self.desktop);
        for log in self.logs("", unreported) {
            // The title may be missing, but not the folder it would be in,
            // which is the session's own.
            kept.way_to(&self.root, &title_file(&log));
            kept.file(&self.root, &log);
        }
        let subagents = ["projects", "*", "*", "subagents", "*.jsonl"];
        for log in glob(&self.root, &subagents, unreported) {
            kept.file(&self.root, &log);
        }
        for record in self.desktop_files(unreported) {
            kept.file(&self.desktop, &record);
        }
    }
}

/// One block of an assistant record.
fn said(block: &Map<String, Value>, detail: Detail) -> Option<Event> {
    let text = |key| Some(str_field(block, key)).filter(|text| !trim(text).is_empty());
    match str_field(block, "type") {
        "text" => text("text").map(|text| Event::Assistant(text.to_string())),
        "thinking" => text("thinking").map(|text| Event::thinking(text, detail)),
        "tool_use" | "server_tool_use" => Some(Event::Call(Call::new(
            block.get("input"),
            text_or(block, "name", "?"),
            str_field(block, "id"),
            detail,
        ))),
        _ => None,
    }
}

/// One block of a user record.
fn received(block: &Map<String, Value>, is_meta: bool, detail: Detail) -> Option<Event> {
    match str_field(block, "type") {
        "text" => typed(str_field(block, "text"), is_meta, detail),
        "tool_result" => Some(Event::Result(ToolResult::new(
            str_field(block, "tool_use_id"),
            detail,
            || (flatten_content(block.get("content")).into(), None),
        ))),
        "image" => Some(Event::User("[image]".to_string())),
        _ => None,
    }
}

/// Text of a user record: what the user typed, or what the harness put there.
fn typed(text: &str, is_meta: bool, detail: Detail) -> Option<Event> {
    static NAME_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<command-name>(.*?)</command-name>").unwrap());
    static ARGS_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<command-args>(.*?)</command-args>").unwrap());
    let stripped = trim_start(text);
    if stripped.starts_with("[Request interrupted") {
        return Some(Event::note(stripped, Detail::Final));
    }
    if is_meta {
        return Some(Event::note(text, Detail::Full));
    }
    if HARNESS_PREFIXES
        .iter()
        .any(|prefix| stripped.starts_with(prefix))
    {
        return Some(Event::note(detail.summarized(text), Detail::Tools));
    }
    let mut text = text.to_string();
    if (stripped.starts_with("<command-name>") || stripped.starts_with("<command-message>"))
        && let Some(name) = NAME_RE.captures(&text)
    {
        let args = ARGS_RE
            .captures(&text)
            .map(|found| trim(&found[1]).to_string())
            .unwrap_or_default();
        text = trim(&format!("{} {args}", trim(&name[1]))).to_string();
    }
    // Whether this is a user message must not depend on the detail level, or
    // turn numbers would differ between levels.
    let visible = trim(&REMINDER_RE.replace_all(&text, "")).to_string();
    if visible.is_empty() {
        return (!trim(&text).is_empty()).then(|| Event::note(text, Detail::Full));
    }
    Some(Event::User(if detail == Detail::Full {
        text
    } else {
        visible
    }))
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    fn descriptor_error() -> io::Error {
        #[cfg(unix)]
        let code = libc::ENFILE;
        #[cfg(windows)]
        let code = 4; // ERROR_TOO_MANY_OPEN_FILES
        io::Error::from_raw_os_error(code)
    }

    fn write_log(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "session-reader-{name}-{}.jsonl",
            std::process::id()
        ));
        fs::write(
            &path,
            concat!(
                r#"{"type":"custom-title","customTitle":"in the log"}"#,
                "\n",
                r#"{"type":"user","cwd":"/work","message":{"content":"message"}}"#,
            ),
        )
        .unwrap();
        path
    }

    #[test]
    fn lines_are_found_by_what_they_hold() {
        let lines = |text: &'static str| -> Vec<&str> {
            LinesWith::new(text.as_bytes(), ["ab", "cd"])
                .map(|line| std::str::from_utf8(line).unwrap())
                .collect()
        };
        assert_eq!(lines(""), [""; 0]);
        assert_eq!(lines("x\n\ny"), [""; 0]);
        assert_eq!(lines("ab"), ["ab"]);
        assert_eq!(
            lines("1 cd ab ab\nx\n2 ab\n\n3 cd\nab"),
            ["1 cd ab ab", "2 ab", "3 cd", "ab"]
        );
        // Not across lines.
        assert_eq!(lines("a\nb\nc\nd\ncd\n"), ["cd"]);
    }

    #[test]
    fn retrying_the_title_file_keeps_the_log_fields() {
        let path = write_log("retry-title");
        let read = || {
            LogMetadata::read(&path, Window::ALL, try_modified(&path), |_| {
                Err(descriptor_error())
            })
        };
        let mut log = read();
        let mut with_title = read();
        fs::remove_file(&path).unwrap();

        log.retry(&path, Window::ALL);
        let meta = log.fields.unwrap().unwrap();
        assert_eq!(meta.custom_title.as_deref(), Some("in the log"));
        assert_eq!(meta.cwd.as_deref(), Some("/work"));

        let title = title_file(&path);
        fs::create_dir_all(title.parent().unwrap()).unwrap();
        fs::write(&title, r#"{"customTitle":"beside the log"}"#).unwrap();
        with_title.retry(&path, Window::ALL);
        fs::remove_file(&title).unwrap();
        fs::remove_dir(title.parent().unwrap()).unwrap();
        let meta = with_title.fields.unwrap().unwrap();
        assert_eq!(meta.custom_title.as_deref(), Some("beside the log"));
        assert_eq!(meta.cwd.as_deref(), Some("/work"));
    }

    #[test]
    fn retrying_the_date_keeps_a_log_that_matches_since() {
        let path = write_log("retry-date");
        let window = Window {
            since: time::from_nanos(1),
            older: Older::Check,
        };
        let mut log = LogMetadata::read(&path, window, Err(descriptor_error()), |meta| {
            meta.read_title_file(&path)
        });
        fs::write(&path, b"").unwrap();
        let updated = try_modified(&path).unwrap().unwrap();
        log.retry(&path, window);
        fs::remove_file(&path).unwrap();
        assert_eq!(log.updated.unwrap(), Some(updated));
        assert_eq!(
            log.fields.unwrap().unwrap().custom_title.as_deref(),
            Some("in the log")
        );
    }
}
