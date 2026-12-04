//! A session as its tool's store describes it, and how sessions are listed.

// Every variant of this crate's enums is named where one is matched, so
// adding a variant shows each place that has to decide about it.
#![warn(clippy::wildcard_enum_match_arm)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::text::{norm, one_line};
use crate::time::{self, Time};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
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

    /// The tool a deep link such as `codex://threads/<id>` names.
    pub fn from_scheme(scheme: &str) -> Option<Tool> {
        match scheme {
            "codex" => Some(Tool::Codex),
            "claude" => Some(Tool::Claude),
            "antigravity" | "gemini" => Some(Tool::Antigravity),
            _ => None,
        }
    }
}

/// The tool a session is of, with what only that tool records about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Claude {
        /// Its `local_…` id in the desktop app, when it was started there.
        desktop_id: Option<String>,
    },
    Codex {
        archived: bool,
        subagent: bool,
    },
    Antigravity,
}

/// Whether a session was in a folder, as far as its store could tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placed {
    Inside,
    Outside,
    /// Not in a known folder, but its store could not tell all of them.
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub origin: Origin,
    /// As the store spells it; not always a UUID, as a transcript read by
    /// path is named after its file.
    pub id: String,
    /// Where the store says its transcript is. Codex's index can be out of
    /// date or name none; `Stores::locate` finds where it is now.
    pub log: Option<PathBuf>,
    /// Every known name, most user-facing first.
    pub names: Vec<String>,
    /// Start of the first user message; matched like a name, shown only as a
    /// fallback title.
    pub preview: Option<String>,
    pub cwd: Option<String>,
    /// Earlier working directories, matched by `--cwd`.
    pub other_cwds: Vec<String>,
    /// Whether it may have been in folders besides these: a source the store
    /// reads them from could not be read. Each store sets it where it knows
    /// that: Claude when a desktop record or the transcript could not be read,
    /// Codex when its index lacks the folder or could not be used, and
    /// Antigravity when it has no folder and its summaries are missing or
    /// could not be read.
    pub cwds_incomplete: bool,
    pub updated: Option<Time>,
}

impl Session {
    pub fn new(origin: Origin, id: String, log: Option<PathBuf>) -> Self {
        Self {
            origin,
            id,
            log,
            names: Vec::new(),
            preview: None,
            cwd: None,
            other_cwds: Vec::new(),
            cwds_incomplete: false,
            updated: None,
        }
    }

    pub fn tool(&self) -> Tool {
        match self.origin {
            Origin::Claude { .. } => Tool::Claude,
            Origin::Codex { .. } => Tool::Codex,
            Origin::Antigravity => Tool::Antigravity,
        }
    }

    pub fn title(&self) -> &str {
        self.names
            .first()
            .or(self.preview.as_ref())
            .map_or("(untitled)", String::as_str)
    }

    /// Whether a name is, or contains, text already passed through `norm`.
    pub fn matches(&self, wanted: &str, exact: bool) -> bool {
        self.names.iter().chain(&self.preview).any(|name| {
            let candidate = norm(name);
            if exact {
                candidate == wanted
            } else {
                candidate.contains(wanted)
            }
        })
    }

    /// Whether it is, or was, in a folder whose path contains lowercase text.
    pub fn in_cwd(&self, wanted: &str) -> Placed {
        if self
            .cwd
            .iter()
            .chain(&self.other_cwds)
            .any(|cwd| cwd.to_lowercase().contains(wanted))
        {
            Placed::Inside
        } else if self.cwds_incomplete {
            Placed::Unknown
        } else {
            Placed::Outside
        }
    }

    /// When it was updated, for ordering and `--since`: a session with no
    /// known time counts as one from 1970.
    pub fn updated_or_epoch(&self) -> Time {
        self.updated.unwrap_or(Time::UNIX_EPOCH)
    }

    /// What its tool records about it, as shown in listings.
    fn note(&self) -> String {
        match &self.origin {
            Origin::Claude { desktop_id } => desktop_id.clone().unwrap_or_default(),
            Origin::Codex { archived, subagent } => {
                [("archived", archived), ("subagent", subagent)]
                    .iter()
                    .filter(|(_, on)| **on)
                    .map(|(note, _)| *note)
                    .collect::<Vec<_>>()
                    .join(", ")
            }
            Origin::Antigravity => String::new(),
        }
    }
}

pub fn sort_newest_first(sessions: &mut [Session]) {
    sessions.sort_by(|a, b| {
        b.updated_or_epoch()
            .cmp(&a.updated_or_epoch())
            .then_with(|| a.tool().as_str().cmp(b.tool().as_str()))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// A session as one line of a listing.
#[derive(Clone, Copy)]
pub struct Row<'a> {
    session: &'a Session,
    /// Where its transcript is, as far as is known.
    log: Option<&'a Path>,
    /// It was looked for and is nowhere.
    missing: bool,
}

impl<'a> Row<'a> {
    /// As the store describes it.
    pub fn listed(session: &'a Session) -> Self {
        Self {
            session,
            log: session.log.as_deref(),
            missing: false,
        }
    }

    /// With its transcript where it was found.
    pub fn found(session: &'a Session, log: &'a Path) -> Self {
        Self {
            session,
            log: Some(log),
            missing: false,
        }
    }

    pub fn missing(session: &'a Session) -> Self {
        Self {
            session,
            log: None,
            missing: true,
        }
    }

    pub fn log(&self) -> Option<&'a Path> {
        self.log
    }

    fn note(&self) -> String {
        let mut note = self.session.note();
        if self.missing {
            if !note.is_empty() {
                note.push_str(", ");
            }
            note.push_str("missing");
        }
        note
    }

    fn updated(&self) -> String {
        self.session.updated.map(time::local).unwrap_or_default()
    }

    pub fn to_json(self) -> Value {
        let session = self.session;
        json!({
            "tool": session.tool().as_str(),
            "id": session.id,
            "title": session.title(),
            "names": session.names,
            "cwd": session.cwd.as_deref().unwrap_or(""),
            "updated": self.updated(),
            "path": self.log.map(|log| log.display().to_string()).unwrap_or_default(),
            "note": self.note(),
        })
    }

    fn line(self) -> String {
        let session = self.session;
        let mut cells = vec![
            session.tool().as_str().to_string(),
            session.id.clone(),
            self.updated(),
            one_line(session.title(), 70),
        ];
        cells.extend(session.cwd.clone());
        let note = self.note();
        if !note.is_empty() {
            cells.push(format!("[{note}]"));
        }
        cells.join("  ")
    }
}

pub fn table<'a>(rows: impl IntoIterator<Item = Row<'a>>) -> String {
    rows.into_iter()
        .map(Row::line)
        .collect::<Vec<_>>()
        .join("\n")
}
