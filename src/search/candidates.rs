//! The sessions a search reads, newest first, and where in that order the
//! places it could not look would have come.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::files::Blocked;
use crate::session::{Placed, Session, Tool, sort_newest_first};
use crate::time::Time;
use crate::{ListFilters, given};

pub struct Candidate {
    pub session: Session,
    /// Whether to show its transcript's path: another file holds the same
    /// session.
    pub show_source: bool,
}

/// Where each thing the search could not look at would have been read,
/// counted in candidates before it. One the search did not get to before it
/// stopped at `--limit` could not have changed the result.
pub struct Gaps {
    /// Folders and transcripts that could not be read, in the order of their
    /// names. One that no candidate can be placed by is at position 0.
    pub unreadable: Vec<(PathBuf, usize)>,
    /// The first session left out by `--cwd` whose folders are not all known.
    pub unknown_cwd: Option<usize>,
    /// The first Antigravity session that is, or may be, a candidate: from
    /// there on, failed summaries could have hidden names and folders.
    pub first_antigravity: Option<usize>,
}

pub fn prepare(
    mut sessions: Vec<Session>,
    blocked: &Blocked,
    filters: &ListFilters,
    since: Option<Time>,
) -> Result<(Vec<Candidate>, Gaps)> {
    let places = blocked.folders();
    let mut positions: HashMap<&Path, usize> = places.iter().map(|&place| (place, 0)).collect();
    // Counted before the date filter, which can leave out a copy.
    let mut copies: HashMap<String, usize> = HashMap::new();
    for session in &sessions {
        if session.tool() == Tool::Claude {
            *copies.entry(session.id.clone()).or_default() += 1;
        }
        // A transcript outside the dates is not needed, readable or not.
        if since.is_some_and(|date| session.updated_or_epoch() < date)
            && let Some(log) = &session.log
        {
            positions.remove(log.as_path());
        }
    }
    filters.retain_since(&mut sessions, since)?;
    sort_newest_first(&mut sessions);

    let cwd = given(&filters.cwd).map(str::to_lowercase);
    let mut candidates = Vec::new();
    let mut unknown_cwd: Option<usize> = None;
    let mut first_antigravity = None;
    for session in sessions {
        let placed = cwd
            .as_deref()
            .map_or(Placed::Inside, |cwd| session.in_cwd(cwd));
        let at = candidates.len();
        // A session of unknown date sorts last, but could belong anywhere.
        let position = if session.tool() == Tool::Antigravity || session.updated.is_some() {
            at
        } else {
            0
        };
        if session.tool() == Tool::Antigravity && placed != Placed::Outside {
            first_antigravity.get_or_insert(at);
        }
        if let Some(log) = &session.log {
            match placed {
                Placed::Inside => {
                    positions.remove(log.as_path());
                }
                Placed::Outside | Placed::Unknown => {
                    if let Some(place) = positions.get_mut(log.as_path()) {
                        *place = position;
                    }
                }
            }
        }
        match placed {
            Placed::Inside => {
                let show_source = session.tool() == Tool::Claude
                    && copies.get(&session.id).is_some_and(|&count| count > 1);
                candidates.push(Candidate {
                    session,
                    show_source,
                });
            }
            Placed::Unknown => {
                unknown_cwd = Some(unknown_cwd.map_or(position, |first| first.min(position)));
            }
            Placed::Outside => {}
        }
    }
    let unreadable = places
        .into_iter()
        .filter_map(|place| Some((place.to_path_buf(), *positions.get(place)?)))
        .collect();
    let gaps = Gaps {
        unreadable,
        unknown_cwd,
        first_antigravity,
    };
    Ok((candidates, gaps))
}
