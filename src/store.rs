//! Where each tool keeps its sessions, and how a reference resolves to one.
//! `skills/session-reader/references/formats.md` records the layouts assumed here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::util::{
    self, EXIT_AMBIGUOUS, EXIT_NOT_FOUND, Identity, ReaderError, Result, dedupe, display, env_or,
    epoch_time, glob, home, identity, is_file, json_lines, mtime, norm, one_line, parse_record,
    py_trim, str_field, truthy, url_quote, url_unquote, warn,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum Tool {
    Claude,
    Codex,
    Antigravity,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Claude, Tool::Codex, Tool::Antigravity];

    pub fn as_str(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::Codex => "codex",
            Tool::Antigravity => "antigravity",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tool::Claude => "Claude Code",
            Tool::Codex => "Codex",
            Tool::Antigravity => "Antigravity",
        }
    }

    fn from_scheme(scheme: &str) -> Option<Tool> {
        match scheme {
            "codex" => Some(Tool::Codex),
            "claude" => Some(Tool::Claude),
            "antigravity" | "gemini" => Some(Tool::Antigravity),
            _ => None,
        }
    }
}

const UUID: &str = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
static UUID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("(?i){UUID}")).unwrap());
static UUID_FULL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i)^(?:{UUID})$")).unwrap());
static LOCAL_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i)^local_(?:{UUID})$")).unwrap());
static ID_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("(?i)^[0-9a-f]{8}(-[0-9a-f-]*)?$").unwrap());
static SCHEME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("(?i)^([a-z][a-z0-9+.-]*)://").unwrap());
pub static REMINDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<system-reminder>.*?</system-reminder>\s*").unwrap());

// ---- Locations

fn claude_root() -> PathBuf {
    env_or("CLAUDE_CONFIG_DIR", || home().join(".claude"))
}

fn claude_desktop_root() -> PathBuf {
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
    })
}

fn codex_root() -> PathBuf {
    env_or("CODEX_HOME", || home().join(".codex"))
}

fn antigravity_root() -> PathBuf {
    env_or("SESSION_READER_ANTIGRAVITY_DIR", || {
        home().join(".gemini").join("antigravity")
    })
}

// ---- Sessions

#[derive(Clone, Debug)]
pub struct Session {
    pub tool: Tool,
    pub id: String,
    pub path: String,
    /// Every known name, most user-facing first.
    pub names: Vec<String>,
    pub cwd: String,
    pub updated: i64,
    pub note: String,
    /// Start of the first user message; matched like a name, shown only as a fallback title.
    pub preview: String,
    /// Earlier working directories, matched by --cwd.
    pub other_cwds: Vec<String>,
}

impl Session {
    fn new(tool: Tool, id: String, path: String) -> Self {
        Self {
            tool,
            id,
            path,
            names: Vec::new(),
            cwd: String::new(),
            updated: 0,
            note: String::new(),
            preview: String::new(),
            other_cwds: Vec::new(),
        }
    }

    pub fn in_cwd(&self, wanted: &str) -> bool {
        std::iter::once(&self.cwd)
            .chain(&self.other_cwds)
            .any(|cwd| cwd.to_lowercase().contains(wanted))
    }

    pub fn title(&self) -> &str {
        match self.names.first() {
            Some(name) => name,
            None if !self.preview.is_empty() => &self.preview,
            None => "(untitled)",
        }
    }

    pub fn matches(&self, wanted: &str, exact: bool) -> bool {
        self.names
            .iter()
            .chain(std::iter::once(&self.preview))
            .filter(|name| !name.is_empty())
            .any(|name| {
                let candidate = norm(name);
                if exact {
                    candidate == wanted
                } else {
                    candidate.contains(wanted)
                }
            })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "tool": self.tool.as_str(),
            "id": self.id,
            "title": self.title(),
            "names": self.names,
            "cwd": self.cwd,
            "updated": epoch_time(self.updated),
            "path": self.path,
            "note": self.note,
        })
    }
}

pub fn sort_newest_first(sessions: &mut [Session]) {
    sessions.sort_by(|a, b| {
        b.updated
            .cmp(&a.updated)
            .then_with(|| a.tool.as_str().cmp(b.tool.as_str()))
            .then_with(|| a.id.cmp(&b.id))
    });
}

pub fn format_table(sessions: &[Session]) -> String {
    let mut lines = Vec::with_capacity(sessions.len());
    for session in sessions {
        let mut cells = vec![
            session.tool.as_str().to_string(),
            session.id.clone(),
            epoch_time(session.updated),
            one_line(session.title(), 70),
        ];
        if !session.cwd.is_empty() {
            cells.push(session.cwd.clone());
        }
        if !session.note.is_empty() {
            cells.push(format!("[{}]", session.note));
        }
        lines.push(cells.join("  "));
    }
    lines.join("\n")
}

// ---- SQLite

/// Open read-only. Falls back to immutable mode, which a WAL database needs
/// when its directory is not writable (sandboxes).
fn open_db(path: &Path, report: bool) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let mut last = String::new();
    for mode in ["mode=ro", "immutable=1"] {
        let uri = format!("file:{}?{mode}", url_quote(&display(path)));
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
        let opened = Connection::open_with_flags(&uri, flags).and_then(|con| {
            con.busy_timeout(Duration::from_secs(2))?;
            con.query_row("select count(*) from sqlite_master", [], |row| {
                row.get::<_, i64>(0)
            })?;
            Ok(con)
        });
        match opened {
            Ok(con) => return Some(con),
            Err(error) => last = error.to_string(),
        }
    }
    if report {
        warn(&format!(
            "cannot open {} ({last}); falling back to file scan",
            path.display()
        ));
    }
    None
}

fn column_text(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
        ValueRef::Null | ValueRef::Blob(_) => String::new(),
    }
}

fn column_number(value: ValueRef<'_>) -> f64 {
    match value {
        ValueRef::Integer(number) => number as f64,
        ValueRef::Real(number) => number,
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).parse().unwrap_or(0.0),
        ValueRef::Null | ValueRef::Blob(_) => 0.0,
    }
}

/// Seconds, as a database has them, in nanoseconds.
fn column_time(value: ValueRef<'_>) -> i64 {
    match value {
        ValueRef::Integer(seconds) => seconds.saturating_mul(util::SECOND),
        // The cast stops at the ends of the range and takes NaN for 0.
        other => (column_number(other) * 1e9) as i64,
    }
}

// ---- Claude Code

const CLAUDE_TITLE_FILE: &str = "custom-title.json";

fn claude_logs(id_prefix: &str) -> Vec<PathBuf> {
    glob(
        &claude_root().join("projects"),
        &["*", &format!("{id_prefix}*.jsonl")],
    )
}

fn claude_title_file(log: &Path) -> PathBuf {
    log.with_extension("").join(CLAUDE_TITLE_FILE)
}

fn claude_desktop_records() -> Vec<PathBuf> {
    glob(
        &claude_desktop_root().join("claude-code-sessions"),
        &["*", "*", "local_*.json"],
    )
}

/// Desktop app sessions as (local_<uuid>, record with cliSessionId and title).
fn claude_desktop_index() -> Vec<(String, Value)> {
    let mut index = Vec::new();
    for path in claude_desktop_records() {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let fallback = || {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let id = record
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map_or_else(fallback, str::to_string);
        index.push((id, record));
    }
    index
}

#[derive(Default)]
struct ClaudeMeta {
    custom_title: String,
    ai_title: String,
    agent_name: String,
    cwd: String,
    preview: String,
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Names and cwd from the head and tail of a transcript, without reading all
/// of it (some are hundreds of megabytes). Title records are re-appended as
/// the session grows, so the current one sits near the end.
fn claude_meta(path: &Path) -> std::io::Result<ClaudeMeta> {
    const HEAD: u64 = 262_144;
    const TAIL: u64 = 1_048_576;
    let size = fs::metadata(path)?.len();
    let mut file = fs::File::open(path)?;
    let mut head = Vec::new();
    (&mut file).take(HEAD).read_to_end(&mut head)?;
    if size > HEAD + TAIL {
        file.seek(SeekFrom::Start(size - TAIL))?;
    }
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;

    let mut meta = ClaudeMeta::default();
    for (is_head, chunk) in [(true, &head), (false, &tail)] {
        for raw in chunk.split(|byte| *byte == b'\n') {
            if contains(raw, b"-title\"") || contains(raw, b"\"agent-name\"") {
                let Some(record) = std::str::from_utf8(raw).ok().and_then(parse_record) else {
                    continue;
                };
                let (slot, key) = match str_field(&record, "type") {
                    "custom-title" => (&mut meta.custom_title, "customTitle"),
                    "ai-title" => (&mut meta.ai_title, "aiTitle"),
                    "agent-name" => (&mut meta.agent_name, "agentName"),
                    _ => continue,
                };
                let value = str_field(&record, key);
                if !value.is_empty() {
                    *slot = value.to_string();
                }
            } else if is_head
                && (meta.cwd.is_empty() || meta.preview.is_empty())
                && contains(raw, b"\"cwd\"")
            {
                let Some(record) = std::str::from_utf8(raw).ok().and_then(parse_record) else {
                    continue;
                };
                if meta.cwd.is_empty() {
                    meta.cwd = str_field(&record, "cwd").to_string();
                }
                let content = record
                    .get("message")
                    .and_then(|message| message.get("content"))
                    .and_then(Value::as_str);
                if let Some(content) = content
                    && meta.preview.is_empty()
                    && str_field(&record, "type") == "user"
                    && !truthy(record.get("isMeta"))
                    && !content.starts_with('<')
                {
                    meta.preview = one_line(&REMINDER_RE.replace_all(content, ""), 100);
                }
            }
        }
    }
    if let Ok(text) = fs::read_to_string(claude_title_file(path))
        && let Ok(Value::Object(record)) = serde_json::from_str::<Value>(&text)
    {
        let value = str_field(&record, "customTitle");
        if !value.is_empty() {
            meta.custom_title = value.to_string();
        }
    }
    Ok(meta)
}

fn claude_sessions(id_prefix: &str, desktop: &[(String, Value)]) -> Vec<Session> {
    let mut by_cli: HashMap<&str, (&str, &Value)> = HashMap::new();
    for (local_id, record) in desktop {
        if let Some(cli_id) = record
            .get("cliSessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            by_cli.insert(cli_id, (local_id, record));
        }
    }
    let mut sessions = Vec::new();
    for path in claude_logs(id_prefix) {
        let Some(sid) = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
        else {
            continue;
        };
        // An unreadable file is still a session: reporting it lets the read
        // fail with the real reason.
        let meta = claude_meta(&path).unwrap_or_default();
        let (local_id, record) = by_cli
            .get(sid.as_str())
            .copied()
            .unwrap_or(("", &Value::Null));
        let record_text = |key: &str| {
            record
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let mut session = Session::new(Tool::Claude, sid, display(&path));
        session.names = dedupe([
            meta.custom_title,
            record_text("title"),
            meta.ai_title,
            meta.agent_name,
        ]);
        // The transcript starts in the folder the session began in; the app
        // records where it is now.
        let mut cwds = dedupe([record_text("cwd"), meta.cwd, record_text("originCwd")]).into_iter();
        session.cwd = cwds.next().unwrap_or_default();
        session.other_cwds = cwds.collect();
        session.updated = mtime(&path);
        session.note = local_id.to_string();
        session.preview = meta.preview;
        sessions.push(session);
    }
    sessions
}

fn claude_by_desktop_id(local_id: &str) -> Result<Vec<Session>> {
    let desktop = claude_desktop_index();
    let Some((_, record)) = desktop.iter().rev().find(|(id, _)| id == local_id) else {
        return Ok(Vec::new());
    };
    let cli_id = record
        .get("cliSessionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let found = if cli_id.is_empty() {
        Vec::new()
    } else {
        claude_sessions(cli_id, &desktop)
    };
    if found.is_empty() {
        let title = record
            .get("title")
            .and_then(Value::as_str)
            .filter(|title| !title.is_empty())
            .unwrap_or("untitled");
        return Err(ReaderError::with_code(
            format!(
                "Claude desktop session {local_id} ({title}) has no transcript file under {}",
                claude_root().join("projects").display()
            ),
            EXIT_NOT_FOUND,
        ));
    }
    Ok(found)
}

// ---- Codex

fn codex_indexes() -> Vec<PathBuf> {
    glob(&codex_root(), &["state_*.sqlite"])
}

fn codex_names_file() -> PathBuf {
    codex_root().join("session_index.jsonl")
}

fn codex_db(report: bool) -> Option<Connection> {
    static NAME_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"state_(\d+)\.sqlite$").unwrap());
    codex_indexes()
        .into_iter()
        .filter_map(|path| {
            let version = NAME_RE.captures(&display(&path))?[1].parse::<u64>().ok()?;
            Some((version, path))
        })
        .max_by_key(|(version, _)| *version)
        .and_then(|(_, path)| open_db(&path, report))
}

fn codex_rollout_folders(name: &str) -> [(PathBuf, Vec<&str>); 2] {
    let root = codex_root();
    [
        (root.join("sessions"), vec!["*", "*", "*", name]),
        (root.join("archived_sessions"), vec![name]),
    ]
}

/// Id of a conversation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThreadId(String);

/// Id of one rollout file. A thread has several once it has been edited.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LogId(String);

impl ThreadId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl LogId {
    pub fn parse(text: &str) -> Option<Self> {
        UUID_FULL_RE
            .is_match(text)
            .then(|| Self(text.to_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The ids in a rollout's name. A thread's first log is named after the
/// thread; a log that continues or replaces it is `<thread id>_<log id>`.
pub fn codex_log_ids(path: &Path) -> Option<(ThreadId, LogId)> {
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

/// Rollout files whose name matches, in name order (which starts with the
/// time), so a thread's newest log comes last. Of one log's two forms, the
/// uncompressed is complete even while the other is being written.
fn codex_rollouts(name: &str) -> Vec<Rollout> {
    let mut found: BTreeMap<String, Rollout> = BTreeMap::new();
    for (base, segments) in codex_rollout_folders(name) {
        for path in glob(&base, &segments) {
            let file_name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let stem = file_name.strip_suffix(".zst").unwrap_or(&file_name);
            let Some((thread, log)) = codex_log_ids(&path).filter(|_| stem.ends_with(".jsonl"))
            else {
                continue;
            };
            let rank = |path: &Path| (display(path).ends_with(".zst"), display(path));
            if found
                .get(stem)
                .is_none_or(|known| rank(&path) < rank(&known.path))
            {
                found.insert(stem.to_string(), Rollout { thread, log, path });
            }
        }
    }
    found.into_values().collect()
}

/// Path of the log with this id (of this thread), wherever it is now.
pub fn codex_find_log(id: &LogId, thread: Option<&ThreadId>) -> Option<PathBuf> {
    codex_rollouts(&format!("rollout-*{}.jsonl*", id.as_str()))
        .into_iter()
        .find(|rollout| rollout.log == *id && thread.is_none_or(|thread| rollout.thread == *thread))
        .map(|rollout| rollout.path)
}

/// The names a recorded log may have now: the index keeps the original .jsonl
/// path even after the file has been compressed to .jsonl.zst.
fn codex_forms(recorded: &str) -> Vec<PathBuf> {
    if recorded.is_empty() {
        return Vec::new();
    }
    let mut forms = vec![recorded.into(), format!("{recorded}.zst").into()];
    forms.extend(recorded.strip_suffix(".zst").map(PathBuf::from));
    forms
}

/// Where a thread's log is. The recorded path may be out of date, as the file
/// can have been compressed or archived since. It also says which of a
/// thread's logs is current: another one is not a substitute.
pub fn codex_locate(sid: &str, recorded: &str) -> String {
    if let Some(found) = codex_forms(recorded).iter().find(|path| is_file(path)) {
        return display(found);
    }
    let found = match codex_log_ids(Path::new(recorded)) {
        Some((thread, log)) => codex_find_log(&log, Some(&thread)),
        None => codex_rollouts(&format!("rollout-*-{sid}*"))
            .into_iter()
            .rfind(|rollout| rollout.thread.as_str() == sid)
            .map(|rollout| rollout.path),
    };
    found.map(|path| display(&path)).unwrap_or_default()
}

fn codex_from_files(id_prefix: &str) -> Vec<Session> {
    let mut names: HashMap<String, String> = HashMap::new();
    let index = codex_names_file();
    if index.is_file()
        && let Ok(records) = json_lines(&index)
    {
        // Names are optional, so an unreadable index is not an error.
        for record in records.map_while(Result::ok) {
            let (id, name) = (str_field(&record, "id"), str_field(&record, "thread_name"));
            if !id.is_empty() && !name.is_empty() {
                names.insert(id.to_string(), name.to_string());
            }
        }
    }
    let wanted = id_prefix.to_lowercase();
    let mut newest: BTreeMap<String, PathBuf> = BTreeMap::new();
    for rollout in codex_rollouts(&format!("rollout-*-{id_prefix}*")) {
        if rollout.thread.as_str().starts_with(&wanted) {
            newest.insert(rollout.thread.0, rollout.path);
        }
    }
    newest
        .into_iter()
        .map(|(sid, path)| {
            let mut session = Session::new(Tool::Codex, sid.clone(), display(&path));
            session.names = dedupe(names.get(&sid).cloned());
            session.updated = mtime(&path);
            session
        })
        .collect()
}

fn codex_query(
    con: &Connection,
    id_prefix: &str,
    include_subagents: bool,
) -> rusqlite::Result<Vec<Session>> {
    let mut columns = Vec::new();
    let mut info = con.prepare("pragma table_info(threads)")?;
    let mut rows = info.query([])?;
    while let Some(row) = rows.next()? {
        columns.push(column_text(row.get_ref(1)?));
    }
    if !["id", "rollout_path"]
        .iter()
        .all(|needed| columns.iter().any(|column| column == needed))
    {
        return Err(rusqlite::Error::InvalidColumnName(
            "threads table has no id/rollout_path".to_string(),
        ));
    }
    let col = |name: &str, default: &str| {
        if columns.iter().any(|column| column == name) {
            name.to_string()
        } else {
            format!("{default} as {name}")
        }
    };
    let mut sql = format!(
        "select id, rollout_path, {}, {}, {}, {}, {}, {}, {} from threads",
        col("name", "''"),
        col("title", "''"),
        col("first_user_message", "''"),
        col("cwd", "''"),
        col("updated_at", "0"),
        col("archived", "0"),
        col("source", "''"),
    );
    let mut args: Vec<String> = Vec::new();
    if !id_prefix.is_empty() {
        sql.push_str(" where id like ?");
        args.push(format!("{}%", id_prefix.to_lowercase()));
    }
    let mut statement = con.prepare(&sql)?;
    let mut rows = statement.query(rusqlite::params_from_iter(args))?;
    let mut sessions = Vec::new();
    while let Some(row) = rows.next()? {
        let text = |index: usize| row.get_ref(index).map(column_text);
        let (sid, rollout, name, title, first, cwd) =
            (text(0)?, text(1)?, text(2)?, text(3)?, text(4)?, text(5)?);
        let updated = column_time(row.get_ref(6)?);
        let archived = column_number(row.get_ref(7)?) != 0.0;
        let subagent = text(8)?.starts_with('{');
        if subagent && !include_subagents && id_prefix.is_empty() {
            continue;
        }
        let notes: Vec<&str> = [("archived", archived), ("subagent", subagent)]
            .iter()
            .filter(|(_, on)| *on)
            .map(|(note, _)| *note)
            .collect();
        // An unnamed thread's title is just its first message.
        let preview = one_line(if first.is_empty() { &title } else { &first }, 100);
        let short_title = one_line(&title, 100);
        let mut session = Session::new(Tool::Codex, sid, rollout);
        session.names = dedupe(
            [name]
                .into_iter()
                .chain((short_title != preview).then_some(short_title)),
        );
        session.cwd = cwd;
        session.updated = updated;
        session.note = notes.join(", ");
        session.preview = preview;
        sessions.push(session);
    }
    Ok(sessions)
}

fn codex_sessions(id_prefix: &str, include_subagents: bool) -> Vec<Session> {
    let Some(con) = codex_db(true) else {
        return codex_from_files(id_prefix);
    };
    match codex_query(&con, id_prefix, include_subagents) {
        Ok(mut sessions) => {
            if !id_prefix.is_empty() {
                // Threads the index has not caught up with still count, or a
                // prefix could look unique when it is not.
                let unindexed: Vec<Session> = codex_from_files(id_prefix)
                    .into_iter()
                    .filter(|found| sessions.iter().all(|session| session.id != found.id))
                    .collect();
                sessions.extend(unindexed);
            }
            sessions
        }
        Err(error) => {
            warn(&format!(
                "Codex index query failed ({error}); falling back to file scan"
            ));
            codex_from_files(id_prefix)
        }
    }
}

// ---- Antigravity

/// title:"..." from a protobuf text file; non-ASCII bytes are octal-escaped.
fn pbtxt_title(path: &Path) -> String {
    static TITLE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"title:\s*"((?:[^"\\]|\\.)*)""#).unwrap());
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let Some(found) = TITLE_RE.captures(&text) else {
        return String::new();
    };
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
    String::from_utf8_lossy(&raw).into_owned()
}

fn antigravity_summaries_file() -> PathBuf {
    antigravity_root().join("conversation_summaries.db")
}

fn antigravity_folders(id_prefix: &str) -> Vec<PathBuf> {
    glob(
        &antigravity_root().join("brain"),
        &[&format!("{id_prefix}*")],
    )
}

/// transcript.jsonl is the same log with long fields truncated.
fn antigravity_logs(folder: &Path) -> [PathBuf; 2] {
    ["transcript_full.jsonl", "transcript.jsonl"]
        .map(|name| folder.join(".system_generated").join("logs").join(name))
}

fn antigravity_summaries() -> (HashMap<String, String>, HashMap<String, String>) {
    static URI_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"file://[^\s",\]]+"#).unwrap());
    let (mut titles, mut workspaces) = (HashMap::new(), HashMap::new());
    let Some(con) = open_db(&antigravity_summaries_file(), true) else {
        return (titles, workspaces);
    };
    let mut read = || -> rusqlite::Result<()> {
        let mut statement = con
            .prepare("select conversation_id, title, workspace_uris from conversation_summaries")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let id = column_text(row.get_ref(0)?);
            let uris = column_text(row.get_ref(2)?);
            let workspace = URI_RE
                .find(&uris)
                .map(|found| url_unquote(&found.as_str()[7..]))
                .unwrap_or_default();
            titles.insert(id.clone(), column_text(row.get_ref(1)?));
            workspaces.insert(id, workspace);
        }
        Ok(())
    };
    if let Err(error) = read() {
        warn(&format!("Antigravity summaries query failed ({error})"));
    }
    (titles, workspaces)
}

fn antigravity_sessions(id_prefix: &str) -> Vec<Session> {
    let root = antigravity_root();
    let (titles, workspaces) = antigravity_summaries();
    let mut sessions = Vec::new();
    for folder in antigravity_folders(id_prefix) {
        let Some(cid) = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let Some(path) = antigravity_logs(&folder)
            .into_iter()
            .find(|path| is_file(path))
        else {
            continue;
        };
        let title = match titles.get(&cid).filter(|title| !title.is_empty()) {
            Some(title) => title.clone(),
            None => pbtxt_title(&root.join("annotations").join(format!("{cid}.pbtxt"))),
        };
        let mut session = Session::new(Tool::Antigravity, cid.clone(), display(&path));
        session.names = dedupe([title]);
        session.cwd = workspaces.get(&cid).cloned().unwrap_or_default();
        session.updated = mtime(&path);
        sessions.push(session);
    }
    sessions
}

// ---- What --out must not replace

/// (root, path) of the files read above, found by the same searches.
fn store_files() -> Vec<(PathBuf, PathBuf)> {
    let mut files = Vec::new();
    let mut add = |root: PathBuf, paths: Vec<PathBuf>| {
        files.extend(paths.into_iter().map(|path| (root.clone(), path)));
    };
    let logs = claude_logs("");
    // Also tells where the session's own folder is, title or not.
    add(
        claude_root(),
        logs.iter().map(|log| claude_title_file(log)).collect(),
    );
    add(claude_root(), logs);
    let subagents = ["projects", "*", "*", "subagents", "*.jsonl"];
    add(claude_root(), glob(&claude_root(), &subagents));
    add(claude_desktop_root(), claude_desktop_records());
    for (base, segments) in codex_rollout_folders("rollout-*.jsonl*") {
        add(codex_root(), glob(&base, &segments));
    }
    for recorded in codex_recorded() {
        add(codex_root(), codex_forms(&recorded));
    }
    add(codex_root(), codex_indexes());
    add(codex_root(), vec![codex_names_file()]);
    for folder in antigravity_folders("") {
        add(antigravity_root(), antigravity_logs(&folder).to_vec());
    }
    add(
        antigravity_root(),
        glob(&antigravity_root(), &["annotations", "*.pbtxt"]),
    );
    add(antigravity_root(), vec![antigravity_summaries_file()]);
    files
}

/// Every rollout path in the index, which can be outside Codex's folder.
fn codex_recorded() -> Vec<String> {
    let read = |con: Connection| -> rusqlite::Result<Vec<String>> {
        let mut statement = con.prepare("select rollout_path from threads")?;
        let mut rows = statement.query([])?;
        let mut paths = Vec::new();
        while let Some(row) = rows.next()? {
            paths.push(column_text(row.get_ref(0)?));
        }
        Ok(paths)
    };
    codex_db(false)
        .and_then(|con| read(con).ok())
        .unwrap_or_default()
}

/// The places --out must not write in: the tools' folders, and wherever their
/// files are when a link or the index leads elsewhere. A link that leads to
/// none of them protects nothing: a conversation's own files can link to any
/// folder.
pub fn places() -> HashSet<Identity> {
    let roots = [
        claude_root(),
        claude_desktop_root(),
        codex_root(),
        antigravity_root(),
    ];
    let mut places: HashSet<Identity> = roots.iter().filter_map(|root| identity(root)).collect();
    let mut seen = HashSet::new();
    for (root, path) in store_files() {
        let exists = is_file(&path);
        if !path.starts_with(&root) {
            if exists {
                places.extend(identity(&path));
            }
            continue;
        }
        // A title may be missing, but not the folder it would be in.
        if !exists && !path.ends_with(CLAUDE_TITLE_FILE) {
            continue;
        }
        for part in path.ancestors().take_while(|part| *part != root) {
            if !seen.insert(part.to_path_buf()) {
                break;
            }
            if part.is_symlink() {
                places.extend(identity(part));
            }
        }
    }
    for database in codex_indexes()
        .into_iter()
        .chain([antigravity_summaries_file()])
    {
        let Ok(real) = fs::canonicalize(database) else {
            continue;
        };
        // SQLite's, beside the file itself.
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut companion = real.clone().into_os_string();
            companion.push(suffix);
            places.extend(identity(Path::new(&companion)));
        }
    }
    places
}

// ---- Resolution

pub fn all_sessions(tools: &[Tool], id_prefix: &str, include_subagents: bool) -> Vec<Session> {
    let mut sessions = Vec::new();
    if tools.contains(&Tool::Claude) {
        sessions.extend(claude_sessions(id_prefix, &claude_desktop_index()));
    }
    if tools.contains(&Tool::Codex) {
        sessions.extend(codex_sessions(id_prefix, include_subagents));
    }
    if tools.contains(&Tool::Antigravity) {
        sessions.extend(antigravity_sessions(id_prefix));
    }
    sessions
}

fn sniff_tool(path: &Path) -> Result<Tool> {
    for (count, record) in json_lines(path)?.enumerate() {
        let record = record?;
        if record.contains_key("step_index") {
            return Ok(Tool::Antigravity);
        }
        if record.contains_key("payload")
            || matches!(
                str_field(&record, "type"),
                "session_meta" | "response_item" | "event_msg"
            )
        {
            return Ok(Tool::Codex);
        }
        if record.contains_key("sessionId") || record.contains_key("parentUuid") {
            return Ok(Tool::Claude);
        }
        if count > 20 {
            break;
        }
    }
    Err(ReaderError::new(format!(
        "{} does not look like a Claude, Codex or Antigravity transcript",
        path.display()
    )))
}

/// Resolve a reference: a transcript path, a session id (bare, local_<uuid>,
/// inside a deep link, or an 8+ character prefix), or a name.
pub fn resolve(
    reference: &str,
    tool: Option<Tool>,
    include_subagents: bool,
) -> Result<(Vec<Session>, &'static str)> {
    let mut reference = py_trim(reference)
        .trim_matches(['`', '"', '\''])
        .to_string();
    if reference.is_empty() {
        return Err(ReaderError::new("empty session reference"));
    }
    let mut tools: Vec<Tool> = tool.map_or_else(|| Tool::ALL.to_vec(), |tool| vec![tool]);

    let expanded = util::expand_user(&reference);
    if is_file(&expanded) {
        let file_name = expanded
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let sid = UUID_RE
            .find_iter(&file_name)
            .last()
            .map_or(file_name.clone(), |found| found.as_str().to_lowercase());
        let tool = match tool {
            Some(tool) => tool,
            None => sniff_tool(&expanded)?,
        };
        let mut session = Session::new(tool, sid, display(&expanded));
        session.updated = mtime(&expanded);
        if tool == Tool::Codex
            && let Some((thread, _)) = codex_log_ids(&expanded)
        {
            session.id = thread.0;
        }
        if tool == Tool::Claude && file_name.ends_with(".jsonl") {
            let meta = claude_meta(&expanded).map_err(|_| util::unreadable(&expanded))?;
            session.names = dedupe([meta.custom_title, meta.ai_title, meta.agent_name]);
            session.cwd = meta.cwd;
            session.preview = meta.preview;
        }
        return Ok((vec![session], "path"));
    }

    if let Some(scheme) = SCHEME_RE.captures(&reference) {
        let Some(id) = UUID_RE
            .find_iter(&reference)
            .last()
            .map(|found| found.as_str().to_string())
        else {
            return Err(ReaderError::new(format!(
                "no session id found in link: {reference}"
            )));
        };
        if tool.is_none()
            && let Some(hinted) = Tool::from_scheme(&scheme[1].to_lowercase())
        {
            tools = vec![hinted];
        }
        reference = id;
    }

    if LOCAL_ID_RE.is_match(&reference) {
        return Ok((claude_by_desktop_id(&reference.to_lowercase())?, "id"));
    }
    if UUID_FULL_RE.is_match(&reference) {
        return Ok((
            all_sessions(&tools, &reference.to_lowercase(), include_subagents),
            "id",
        ));
    }
    if ID_PREFIX_RE.is_match(&reference) {
        let found = all_sessions(&tools, &reference.to_lowercase(), include_subagents);
        if !found.is_empty() {
            return Ok((found, "id-prefix"));
        }
    }

    let wanted = norm(&reference);
    let sessions = all_sessions(&tools, "", include_subagents);
    let (exact, rest): (Vec<Session>, Vec<Session>) = sessions
        .into_iter()
        .partition(|session| session.matches(&wanted, true));
    if !exact.is_empty() {
        return Ok((exact, "name"));
    }
    Ok((
        rest.into_iter()
            .filter(|session| session.matches(&wanted, false))
            .collect(),
        "name-substring",
    ))
}

pub fn resolve_one(
    reference: &str,
    tool: Option<Tool>,
    include_subagents: bool,
) -> Result<Session> {
    let (mut sessions, how) = resolve(reference, tool, include_subagents)?;
    if sessions.is_empty() {
        if let Some(error) = util::unreadable_folder(0) {
            return Err(error);
        }
        return Err(ReaderError::with_code(
            format!(
                "no session matches \"{reference}\". Try `list --query <part of the name>`, or pass --tool."
            ),
            EXIT_NOT_FOUND,
        ));
    }
    if sessions.len() > 1 {
        sort_newest_first(&mut sessions);
        let shown = &sessions[..sessions.len().min(30)];
        return Err(ReaderError::with_code(
            format!(
                "{} sessions match \"{reference}\" ({how}). Pick one and pass its id:\n{}",
                sessions.len(),
                format_table(shown)
            ),
            EXIT_AMBIGUOUS,
        ));
    }
    let mut session = sessions.remove(0);
    if session.tool == Tool::Codex {
        let mark = util::unreadable_count();
        let located = codex_locate(&session.id, &session.path);
        if located.is_empty() {
            if let Some(error) = util::unreadable_folder(mark) {
                return Err(error);
            }
            return Err(ReaderError::with_code(
                format!(
                    "Codex thread {} is indexed but its rollout file is missing",
                    session.id
                ),
                EXIT_NOT_FOUND,
            ));
        }
        session.path = located;
    }
    Ok(session)
}
