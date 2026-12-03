//! Where each tool keeps its sessions, and how a reference resolves to one.
//! `skills/session-reader/references/formats.md` records the layouts assumed
//! by the tools' modules.

// Every variant of an enum is named where one is matched, here and in the
// tools' modules, so adding a variant shows each place that has to decide
// about it.
#![warn(clippy::wildcard_enum_match_arm)]

mod antigravity;
mod claude;
mod codex;
mod kept;
mod sqlite;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::error::{Error, Result};
use crate::event::{Conversation, Detail};
use crate::files::{Blocked, expand_user, is_file, modified};
use crate::json::str_field;
use crate::lines::JsonLines;
use crate::session::{Origin, Session, Tool, sort_newest_first};
use crate::text::{norm, trim};
use crate::time::Time;

use antigravity::Antigravity;
use claude::Claude;
use codex::Codex;
pub use kept::Kept;

const UUID: &str = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
static UUID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("(?i){UUID}")).unwrap());
static UUID_FULL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i)^(?:{UUID})$")).unwrap());

/// What looking for one thing came to. Not finding it is told apart from not
/// having been allowed to look, because the fix for that is access.
#[must_use]
#[derive(Debug)]
pub enum Lookup<T> {
    Found(T),
    Missing,
    /// A folder on the way could not be entered.
    Blocked(PathBuf),
}

impl<T> Lookup<T> {
    fn of(found: Option<T>, blocked: &Blocked) -> Self {
        match (found, blocked.first()) {
            (Some(found), _) => Lookup::Found(found),
            (None, Some(folder)) => Lookup::Blocked(folder.to_path_buf()),
            (None, None) => Lookup::Missing,
        }
    }
}

/// How a reference was understood.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchedBy {
    Path,
    Id,
    IdPrefix,
    Name,
    NameSubstring,
}

impl fmt::Display for MatchedBy {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            MatchedBy::Path => "path",
            MatchedBy::Id => "id",
            MatchedBy::IdPrefix => "id-prefix",
            MatchedBy::Name => "name",
            MatchedBy::NameSubstring => "name-substring",
        })
    }
}

/// The sessions a reference matched.
#[derive(Debug)]
pub struct Matches {
    pub sessions: Vec<Session>,
    pub by: MatchedBy,
}

/// A session and its transcript, which was a file when it was looked for.
#[derive(Debug)]
pub struct Located {
    pub session: Session,
    pub log: PathBuf,
}

/// Which sessions to list.
#[derive(Clone, Copy)]
struct Query<'a> {
    /// Start of the id; empty for every session.
    id_prefix: &'a str,
    /// Whether Codex subagent threads are wanted when no id is given.
    subagents: bool,
    /// Earliest update wanted by list. Older logs need no names.
    since: Option<Time>,
}

/// What every tool's store can do. Each is a type of its own and is called
/// through `Stores`, which knows all three: nothing is dispatched at run time.
trait Store {
    /// Sessions found by the store's own search; `blocked` collects the
    /// folders it could not enter.
    fn sessions(&self, query: Query<'_>, blocked: &mut Blocked) -> Vec<Session>;

    /// The session whose transcript is at `path`, known by nothing else.
    fn session_at(&self, path: &Path) -> Result<Session>;

    /// Where a session's transcript is now: a file that is there.
    fn locate(&self, session: &Session) -> Lookup<PathBuf> {
        let mut blocked = Blocked::default();
        let found = session.log.clone().filter(|log| is_file(log, &mut blocked));
        Lookup::of(found, &blocked)
    }

    fn read(&self, log: &Path, detail: Detail) -> Result<Conversation>;

    /// Add what `--out` must not replace.
    fn keep(&self, kept: &mut Kept);
}

/// A session known by its transcript's path alone: named after the file.
fn session_from_path(origin: Origin, path: &Path) -> Session {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let id = UUID_RE
        .find_iter(&name)
        .last()
        .map_or_else(|| name.clone(), |found| found.as_str().to_lowercase());
    let mut session = Session::new(origin, id, Some(path.to_path_buf()));
    session.updated = modified(path);
    session
}

/// A reference that is not a path.
#[derive(Debug, PartialEq, Eq)]
enum Reference {
    /// A session of the Claude desktop app, `local_<uuid>`.
    DesktopId(String),
    /// A complete id, perhaps from a deep link that names the tool.
    Id { id: String, hint: Option<Tool> },
    /// A name, a part of one, or the start of an id.
    Text(String),
}

impl Reference {
    fn parse(text: &str) -> Result<Self> {
        static SCHEME_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new("(?i)^([a-z][a-z0-9+.-]*)://").unwrap());
        static LOCAL_ID_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&format!("(?i)^local_(?:{UUID})$")).unwrap());
        if let Some(scheme) = SCHEME_RE.captures(text) {
            let id = UUID_RE
                .find_iter(text)
                .last()
                .ok_or_else(|| Error::LinkWithoutId(text.to_string()))?;
            return Ok(Reference::Id {
                id: id.as_str().to_lowercase(),
                hint: Tool::from_scheme(&scheme[1].to_lowercase()),
            });
        }
        Ok(if LOCAL_ID_RE.is_match(text) {
            Reference::DesktopId(text.to_lowercase())
        } else if UUID_FULL_RE.is_match(text) {
            Reference::Id {
                id: text.to_lowercase(),
                hint: None,
            }
        } else {
            Reference::Text(text.to_string())
        })
    }
}

/// The first eight or more characters of an id.
fn as_id_prefix(text: &str) -> Option<String> {
    static ID_PREFIX_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("(?i)^[0-9a-f]{8}(-[0-9a-f-]*)?$").unwrap());
    ID_PREFIX_RE.is_match(text).then(|| text.to_lowercase())
}

fn sniff_tool(path: &Path) -> Result<Tool> {
    let mut lines = JsonLines::open(path)?;
    let mut tool = None;
    for record in lines.by_ref().take(22) {
        let record = record?;
        tool = if record.contains_key("step_index") {
            Some(Tool::Antigravity)
        } else if record.contains_key("payload")
            || matches!(
                str_field(&record, "type"),
                "session_meta" | "response_item" | "event_msg"
            )
        {
            Some(Tool::Codex)
        } else if record.contains_key("sessionId") || record.contains_key("parentUuid") {
            Some(Tool::Claude)
        } else {
            continue;
        };
        break;
    }
    lines.finish_prefix()?;
    tool.ok_or_else(|| Error::NotATranscript(path.to_path_buf()))
}

/// The three tools' stores.
pub struct Stores {
    claude: Claude,
    codex: Codex,
    antigravity: Antigravity,
}

impl Stores {
    /// The stores where the environment and the tools' defaults put them.
    pub fn from_env() -> Self {
        Self {
            claude: Claude::from_env(),
            codex: Codex::from_env(),
            antigravity: Antigravity::from_env(),
        }
    }

    /// Sessions of one tool or of all, with the folders that could not be
    /// entered: what was found is listed all the same.
    pub fn list(
        &self,
        only: Option<Tool>,
        subagents: bool,
        since: Option<Time>,
    ) -> (Vec<Session>, Blocked) {
        let query = Query {
            id_prefix: "",
            since,
            subagents,
        };
        let mut blocked = Blocked::default();
        let mut sessions = self.sessions(only, query, &mut blocked);
        if let Some(since) = since {
            sessions.retain(|session| session.updated_or_epoch() >= since);
        }
        (sessions, blocked)
    }

    fn sessions(
        &self,
        only: Option<Tool>,
        query: Query<'_>,
        blocked: &mut Blocked,
    ) -> Vec<Session> {
        let mut sessions = Vec::new();
        for tool in Tool::ALL {
            if only.is_some_and(|only| only != tool) {
                continue;
            }
            sessions.extend(match tool {
                Tool::Claude => self.claude.sessions(query, blocked),
                Tool::Codex => self.codex.sessions(query, blocked),
                Tool::Antigravity => self.antigravity.sessions(query, blocked),
            });
        }
        sessions
    }

    fn session_at(&self, tool: Tool, path: &Path) -> Result<Session> {
        match tool {
            Tool::Claude => self.claude.session_at(path),
            Tool::Codex => self.codex.session_at(path),
            Tool::Antigravity => self.antigravity.session_at(path),
        }
    }

    /// Resolve a reference: a transcript path, a session id (bare,
    /// `local_<uuid>`, inside a deep link, or an 8+ character prefix), or a
    /// name. Finding nothing is an error only where part of a store could
    /// not be searched.
    pub fn resolve(&self, reference: &str, only: Option<Tool>, subagents: bool) -> Result<Matches> {
        let text = trim(reference).trim_matches(['`', '"', '\'']);
        if text.is_empty() {
            return Err(Error::EmptyReference);
        }
        let mut blocked = Blocked::default();
        let path = expand_user(text);
        let matches = if is_file(&path, &mut blocked) {
            let tool = match only {
                Some(tool) => tool,
                None => sniff_tool(&path)?,
            };
            Matches {
                sessions: vec![self.session_at(tool, &path)?],
                by: MatchedBy::Path,
            }
        } else {
            self.find(Reference::parse(text)?, only, subagents, &mut blocked)?
        };
        match blocked.first() {
            Some(folder) if matches.sessions.is_empty() => {
                Err(Error::Unreadable(folder.to_path_buf()))
            }
            _ => Ok(matches),
        }
    }

    fn find(
        &self,
        reference: Reference,
        only: Option<Tool>,
        subagents: bool,
        blocked: &mut Blocked,
    ) -> Result<Matches> {
        let by_id = |id_prefix: &str, only, blocked: &mut Blocked| {
            let query = Query {
                id_prefix,
                since: None,
                subagents,
            };
            self.sessions(only, query, blocked)
        };
        let text = match reference {
            Reference::DesktopId(id) => {
                // Only Claude has such ids, so another --tool finds nothing.
                let sessions = match only {
                    None | Some(Tool::Claude) => self.claude.by_desktop_id(&id, blocked)?,
                    Some(Tool::Codex | Tool::Antigravity) => Vec::new(),
                };
                return Ok(Matches {
                    sessions,
                    by: MatchedBy::Id,
                });
            }
            Reference::Id { id, hint } => {
                return Ok(Matches {
                    sessions: by_id(&id, only.or(hint), blocked),
                    by: MatchedBy::Id,
                });
            }
            Reference::Text(text) => text,
        };
        if let Some(prefix) = as_id_prefix(&text) {
            let sessions = by_id(&prefix, only, blocked);
            if !sessions.is_empty() {
                return Ok(Matches {
                    sessions,
                    by: MatchedBy::IdPrefix,
                });
            }
        }
        let wanted = norm(&text);
        let (exact, rest): (Vec<Session>, Vec<Session>) = by_id("", only, blocked)
            .into_iter()
            .partition(|session| session.matches(&wanted, true));
        Ok(if exact.is_empty() {
            Matches {
                sessions: rest
                    .into_iter()
                    .filter(|session| session.matches(&wanted, false))
                    .collect(),
                by: MatchedBy::NameSubstring,
            }
        } else {
            Matches {
                sessions: exact,
                by: MatchedBy::Name,
            }
        })
    }

    /// The one session a reference means, with its transcript.
    pub fn resolve_one(
        &self,
        reference: &str,
        only: Option<Tool>,
        subagents: bool,
    ) -> Result<Located> {
        let Matches { mut sessions, by } = self.resolve(reference, only, subagents)?;
        if sessions.len() > 1 {
            sort_newest_first(&mut sessions);
            return Err(Error::Ambiguous {
                reference: reference.to_string(),
                by,
                sessions,
            });
        }
        let Some(session) = sessions.pop() else {
            return Err(Error::NoMatch(reference.to_string()));
        };
        match self.locate(&session) {
            Lookup::Found(log) => Ok(Located { session, log }),
            Lookup::Blocked(folder) => Err(Error::Unreadable(folder)),
            Lookup::Missing => Err(Error::LogMissing {
                tool: session.tool(),
                id: session.id,
            }),
        }
    }

    /// Where a session's transcript is now.
    pub fn locate(&self, session: &Session) -> Lookup<PathBuf> {
        match session.tool() {
            Tool::Claude => self.claude.locate(session),
            Tool::Codex => self.codex.locate(session),
            Tool::Antigravity => self.antigravity.locate(session),
        }
    }

    pub fn read(&self, located: &Located, detail: Detail) -> Result<Conversation> {
        match located.session.tool() {
            Tool::Claude => self.claude.read(&located.log, detail),
            Tool::Codex => self.codex.read(&located.log, detail),
            Tool::Antigravity => self.antigravity.read(&located.log, detail),
        }
    }

    /// The places `--out` must not write in.
    pub fn kept(&self) -> Kept {
        let mut kept = Kept::default();
        self.claude.keep(&mut kept);
        self.codex.keep(&mut kept);
        self.antigravity.keep(&mut kept);
        kept
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::error::Exit;
    use crate::render::{Document, Selection};

    /// Stores in a folder of their own, removed when the test ends.
    struct Fixture {
        root: PathBuf,
        stores: Stores,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "session-reader-store-{name}-{}",
                std::process::id()
            ));
            let stores = Stores {
                claude: Claude::new(root.join("claude"), root.join("desktop")),
                codex: Codex::new(root.join("codex")),
                antigravity: Antigravity::new(root.join("antigravity")),
            };
            Self { root, stores }
        }

        fn write(&self, relative: &str, lines: &[&str]) -> PathBuf {
            let path = self.root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, lines.join("\n")).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_codex_thread_is_read_from_where_its_log_is_now() {
        let fixture = Fixture::new("codex");
        let id = "0f900000-0000-7000-8000-000000000001";
        let name = format!("rollout-2026-01-02T03-04-05-{id}.jsonl");
        let archived = fixture.write(
            &format!("codex/archived_sessions/{name}"),
            &[r#"{"timestamp":"2026-01-02T03:04:05Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello there"}]}}"#],
        );
        let stores = &fixture.stores;

        // The index would still name the folder the log was in before.
        let origin = Origin::Codex {
            archived: true,
            subagent: false,
        };
        let recorded = fixture.root.join("codex/sessions/2026/01/02").join(&name);
        let indexed = Session::new(origin.clone(), id.to_string(), Some(recorded));
        assert!(matches!(stores.locate(&indexed), Lookup::Found(log) if log == archived));
        let unknown = Session::new(origin, id.replace('1', "2"), None);
        assert!(matches!(stores.locate(&unknown), Lookup::Missing));

        let located = stores.resolve_one(&id[..8], None, false).unwrap();
        assert_eq!((located.session.id.as_str(), &located.log), (id, &archived));
        let conversation = stores.read(&located, Detail::Dialogue).unwrap();
        let document = Document::new(&located, &conversation, Detail::Dialogue, Selection::All);
        assert!(document.text().contains("### User\n\nhello there"));
        assert!(
            document
                .header()
                .contains("- turns: all 1 · detail: dialogue")
        );

        let kept = stores.kept();
        assert!(kept.holds(&fixture.root.join("codex")));
        assert!(!kept.holds(&fixture.root));
    }

    #[test]
    fn a_name_that_two_sessions_share_is_ambiguous() {
        let fixture = Fixture::new("claude");
        let ids = [
            "aaaaaaaa-0000-4000-8000-000000000001",
            "aaaaaaaa-0000-4000-8000-000000000002",
        ];
        for id in ids {
            fixture.write(
                &format!("claude/projects/-work/{id}.jsonl"),
                &[
                    r#"{"type":"user","cwd":"/work","message":{"role":"user","content":"hello"}}"#,
                    r#"{"type":"custom-title","customTitle":"Parser  Plan"}"#,
                ],
            );
        }
        let stores = &fixture.stores;
        let matches = stores.resolve("parser plan", None, false).unwrap();
        assert_eq!((matches.sessions.len(), matches.by), (2, MatchedBy::Name));
        assert_eq!(
            stores.resolve("parser", None, false).unwrap().by,
            MatchedBy::NameSubstring
        );
        assert_eq!(
            stores.resolve("aaaaaaaa", None, false).unwrap().by,
            MatchedBy::IdPrefix
        );
        assert_eq!(
            stores
                .resolve(ids[0], Some(Tool::Codex), false)
                .unwrap()
                .sessions
                .len(),
            0
        );

        let error = stores.resolve_one("Parser Plan", None, false).unwrap_err();
        assert!(matches!(&error, Error::Ambiguous { sessions, .. } if sessions.len() == 2));
        assert_eq!(error.exit(), Exit::Ambiguous);
        let error = stores
            .resolve_one("no such session", None, false)
            .unwrap_err();
        assert!(matches!(&error, Error::NoMatch(reference) if reference == "no such session"));
        assert_eq!(error.exit(), Exit::NotFound);
        assert_eq!(stores.list(None, false, None).0.len(), 2);
        assert_eq!(stores.list(Some(Tool::Antigravity), false, None).0.len(), 0);
    }

    #[test]
    fn references_are_told_apart_by_their_form() {
        let id = "01A2B3C4-d5e6-7f00-8a9b-c0d1e2f3a4b5";
        let lower = id.to_lowercase();
        let parse = |text: &str| Reference::parse(text).unwrap();
        assert_eq!(
            parse(id),
            Reference::Id {
                id: lower.clone(),
                hint: None
            }
        );
        for (scheme, tool) in [
            ("codex", Some(Tool::Codex)),
            ("GEMINI", Some(Tool::Antigravity)),
            ("https", None),
        ] {
            assert_eq!(
                parse(&format!("{scheme}://threads/{id}?x=1")),
                Reference::Id {
                    id: lower.clone(),
                    hint: tool
                }
            );
        }
        assert_eq!(
            parse(&format!("LOCAL_{id}")),
            Reference::DesktopId(format!("local_{lower}"))
        );
        for text in ["01a2b3c4", "Parser plan", &format!("{id} and more")] {
            assert_eq!(parse(text), Reference::Text(text.to_string()));
        }
        assert!(matches!(
            Reference::parse("codex://threads/none"),
            Err(Error::LinkWithoutId(_))
        ));
        assert_eq!(as_id_prefix("01A2B3C4-D5"), Some("01a2b3c4-d5".to_string()));
        assert_eq!(as_id_prefix("01a2b3c"), None);
        assert_eq!(as_id_prefix("parser01"), None);
    }

    #[test]
    fn nothing_found_is_blocked_only_where_a_folder_was() {
        let mut blocked = Blocked::default();
        assert!(matches!(Lookup::<()>::of(None, &blocked), Lookup::Missing));
        assert!(!is_file(Path::new("/nonexistent/file"), &mut blocked));
        assert!(matches!(Lookup::<()>::of(None, &blocked), Lookup::Missing));
    }
}
