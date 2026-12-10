//! What can go wrong, and how the command ends.

// Every variant of this crate's enums is named where one is matched, so
// adding a variant shows each place that has to decide about it.
#![warn(clippy::wildcard_enum_match_arm)]

use std::fmt;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use crate::session::{Row, Session, Tool, table};
use crate::store::MatchedBy;

/// How the command ends. `SKILL.md` tells agents what each code means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Done = 0,
    Failed = 1,
    /// Invalid usage or a reference that matched several sessions.
    Usage = 2,
    NotFound = 3,
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        ExitCode::from(exit as u8)
    }
}

#[derive(Debug)]
pub enum Error {
    ArgumentsNotUtf8,
    EmptyReference,
    EmptyQuery,
    LinkWithoutId(String),
    NotATranscript(PathBuf),
    NoMatch(String),
    /// The sessions a reference matched, newest first.
    Ambiguous {
        reference: String,
        by: MatchedBy,
        sessions: Vec<Session>,
    },
    DesktopSessionWithoutLog {
        id: String,
        title: String,
        projects: PathBuf,
    },
    /// A session that is listed where no transcript file is.
    LogMissing {
        tool: Tool,
        id: String,
    },
    /// A file or folder of a store that exists but may not be read.
    Unreadable(PathBuf),
    OpenFileLimit(PathBuf),
    Damaged(PathBuf),
    Turns(String),
    /// A `--turns`, as it was typed, that covers none of the session's turns.
    NoTurn {
        turns: String,
        total: usize,
    },
    Since,
    OutIsSource(PathBuf),
    OutInStores(PathBuf),
    CannotWrite(PathBuf),
}

/// Candidates listed when a reference matched several sessions.
const LISTED: usize = 30;

impl Error {
    pub fn exit(&self) -> Exit {
        match self {
            Error::NoMatch(_)
            | Error::DesktopSessionWithoutLog { .. }
            | Error::LogMissing { .. } => Exit::NotFound,
            Error::Ambiguous { .. } | Error::EmptyQuery => Exit::Usage,
            Error::ArgumentsNotUtf8
            | Error::EmptyReference
            | Error::LinkWithoutId(_)
            | Error::NotATranscript(_)
            | Error::OpenFileLimit(_)
            | Error::Unreadable(_)
            | Error::Damaged(_)
            | Error::Turns(_)
            | Error::NoTurn { .. }
            | Error::Since
            | Error::OutIsSource(_)
            | Error::OutInStores(_)
            | Error::CannotWrite(_) => Exit::Failed,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::ArgumentsNotUtf8 => out.write_str("arguments must be valid UTF-8"),
            Error::EmptyQuery => out.write_str("search query is empty"),
            Error::EmptyReference => out.write_str("empty session reference"),
            Error::LinkWithoutId(link) => write!(out, "no session id found in link: {link}"),
            Error::NotATranscript(path) => write!(
                out,
                "{} does not look like a Claude, Codex or Antigravity transcript",
                path.display()
            ),
            Error::NoMatch(reference) => write!(
                out,
                "no session matches \"{reference}\". Try `list --query <part of the name>`, or pass --tool."
            ),
            Error::Ambiguous {
                reference,
                by,
                sessions,
            } => write!(
                out,
                "{} sessions match \"{reference}\" ({by}). Pick one and pass its id:\n{}",
                sessions.len(),
                table(sessions.iter().take(LISTED).map(Row::listed))
            ),
            Error::DesktopSessionWithoutLog {
                id,
                title,
                projects,
            } => write!(
                out,
                "Claude desktop session {id} ({title}) has no transcript file under {}",
                projects.display()
            ),
            Error::LogMissing { tool, id } => write!(
                out,
                "{} session {id} is listed but its transcript file is missing",
                tool.label()
            ),
            Error::OpenFileLimit(path) | Error::Unreadable(path) => write!(
                out,
                "cannot read {}; check that this process may read it",
                path.display()
            ),
            Error::Damaged(path) => write!(
                out,
                "cannot decompress {}; the file may be damaged",
                path.display()
            ),
            Error::Turns(spec) => {
                write!(out, "--turns expects N, A-B, A- or -B (got \"{spec}\")")
            }
            Error::NoTurn { turns, total } => write!(
                out,
                "--turns {turns} selects no turn (the session has {total} turn{})",
                if *total == 1 { "" } else { "s" }
            ),
            Error::Since => out.write_str("--since expects YYYY-MM-DD"),
            Error::OutIsSource(source) => write!(
                out,
                "--out points at the transcript being read ({}); choose another path",
                source.display()
            ),
            Error::OutInStores(out_path) => write!(
                out,
                "--out points at a file of the session stores ({}); choose another path",
                out_path.display()
            ),
            Error::CannotWrite(path) => write!(
                out,
                "cannot write the transcript to {}; pass --out <writable path>",
                path.display()
            ),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// `eprintln!`, which would panic when stderr cannot be written either.
pub fn complain(message: impl fmt::Display) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

pub fn warn(message: impl fmt::Display) {
    complain(format_args!("session-reader: {message}"));
}
