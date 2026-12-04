//! What a search found, as the text it prints and its exit status.

use std::fmt;
use std::path::PathBuf;

use super::candidates::Candidate;
use super::matching::Hits;
use crate::error::{self, Exit, Result};
use crate::text::{one_line, thousands};
use crate::time;

/// Turn numbers listed in full; of more, the first and last few.
const LISTED: usize = 10;

/// What reading one candidate found.
pub struct Scanned {
    /// Where its transcript was.
    pub log: PathBuf,
    pub hits: Hits,
    /// Why parts of its earlier history could not be read.
    pub gaps: Vec<String>,
}

/// A candidate that holds the phrase.
struct Found<'a> {
    candidate: &'a Candidate,
    log: PathBuf,
    hits: Hits,
}

/// The candidates read so far, in order.
pub struct Report<'a> {
    /// Matching sessions to stop at; 0 for all.
    limit: usize,
    examined: usize,
    unreadable: usize,
    found: Vec<Found<'a>>,
}

impl<'a> Report<'a> {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            examined: 0,
            unreadable: 0,
            found: Vec::new(),
        }
    }

    /// Count one candidate, and warn about what of it could not be read.
    pub fn add(&mut self, candidate: &'a Candidate, result: Result<Scanned>) {
        self.examined += 1;
        let scanned = match result {
            Ok(scanned) => scanned,
            Err(error) => {
                error::warn(error);
                self.unreadable += 1;
                return;
            }
        };
        if !scanned.gaps.is_empty() {
            self.unreadable += 1;
            for gap in scanned.gaps {
                error::warn(gap);
            }
        }
        if !scanned.hits.is_empty() {
            self.found.push(Found {
                candidate,
                log: scanned.log,
                hits: scanned.hits,
            });
        }
    }

    pub fn examined(&self) -> usize {
        self.examined
    }

    pub fn matched(&self) -> usize {
        self.found.len()
    }

    pub fn limit_reached(&self) -> bool {
        self.limit != 0 && self.found.len() == self.limit
    }

    /// Whether the search got as far as position `at`: it did not stop at
    /// `--limit`, or it stopped after reading that far. What lies beyond
    /// where it stopped could not have changed the result.
    pub fn reached(&self, at: usize) -> bool {
        !self.limit_reached() || at < self.examined
    }

    /// `total` candidates there were; `incomplete` when places that could
    /// hold matches were not searched.
    pub fn finish(self, query: &str, total: usize, incomplete: bool) -> (String, Exit) {
        let matched = self.found.len();
        let hits = if matched == 0 {
            "No session".to_string()
        } else {
            counted(matched, "session")
        };
        let mut detail = if self.examined < total {
            format!(
                "{} of {} examined; stopped at --limit {}",
                thousands(self.examined),
                counted(total, "session"),
                self.limit
            )
        } else {
            format!("{} examined", counted(self.examined, "session"))
        };
        if self.unreadable > 0 {
            detail.push_str(&format!(
                "; {} could not be read",
                thousands(self.unreadable)
            ));
        }
        if incomplete {
            detail.push_str("; some locations could not be searched");
        }
        let exit = if matched > 0 {
            Exit::Done
        } else if self.unreadable > 0 || incomplete {
            Exit::Failed
        } else {
            Exit::NotFound
        };
        let mut text = format!(
            "# Search: {}\n\n{hits} matched ({detail}).\n",
            one_line(query, 0)
        );
        for found in &self.found {
            text.push_str(&found.to_string());
        }
        (text, exit)
    }
}

fn counted(n: usize, noun: &str) -> String {
    format!("{} {noun}{}", thousands(n), if n == 1 { "" } else { "s" })
}

impl fmt::Display for Found<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let session = &self.candidate.session;
        write!(
            out,
            "\n## {}\n- tool: {}\n- id: {}\n",
            session.title(),
            session.tool().label(),
            session.id
        )?;
        if let Some(cwd) = &session.cwd {
            writeln!(out, "- cwd: {cwd}")?;
        }
        if let Some(updated) = session.updated {
            writeln!(out, "- updated: {}", time::local(updated))?;
        }
        if self.candidate.show_source {
            writeln!(out, "- source: {}", self.log.display())?;
        }
        write!(out, "{}", self.hits)
    }
}

impl fmt::Display for Hits {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        for hit in &self.first {
            writeln!(out, "- Turn {}, {}: {}", hit.turn, hit.role, hit.excerpt)?;
        }
        let count = self.later.len();
        if count == 0 {
            return Ok(());
        }
        let number = |turn: &usize| turn.to_string();
        let listed: Vec<String> = if count > LISTED {
            let half = LISTED / 2;
            let first = self.later[..half].iter().map(number);
            let last = self.later[count - half..].iter().map(number);
            first.chain(["…".to_string()]).chain(last).collect()
        } else {
            self.later.iter().map(number).collect()
        };
        let noun = if count == 1 { "turn" } else { "turns" };
        writeln!(
            out,
            "- {} more {noun}: {}",
            thousands(count),
            listed.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::matching::{Hit, Role};
    use super::*;

    fn later(turns: impl IntoIterator<Item = usize>) -> String {
        let hits = Hits {
            first: vec![Hit {
                turn: 1,
                role: Role::Assistant,
                excerpt: "x".into(),
            }],
            later: turns.into_iter().collect(),
        };
        hits.to_string()
    }

    #[test]
    fn later_turns_are_listed_in_full_up_to_ten() {
        assert_eq!(later([]), "- Turn 1, assistant: x\n");
        assert_eq!(later(4..=4), "- Turn 1, assistant: x\n- 1 more turn: 4\n");
        assert_eq!(
            later(4..=13),
            "- Turn 1, assistant: x\n- 10 more turns: 4, 5, 6, 7, 8, 9, 10, 11, 12, 13\n"
        );
        assert_eq!(
            later(4..=1003),
            "- Turn 1, assistant: x\n- 1,000 more turns: 4, 5, 6, 7, 8, …, 999, 1000, 1001, 1002, 1003\n"
        );
    }
}
