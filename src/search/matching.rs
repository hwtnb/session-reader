//! The turns whose messages hold the phrase, with an excerpt of the first few.

use std::collections::HashMap;
use std::fmt;

use memchr::memmem::Finder;

use crate::event::{Entry, Event};
use crate::render::split_turns;
use crate::text::{norm, one_line};

/// Matches shown with an excerpt; the turns of later ones are only listed.
const SHOWN: usize = 3;
/// Characters of an excerpt before the match, and in all.
const BEFORE: usize = 24;
const WIDTH: usize = 96;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

impl fmt::Display for Role {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        })
    }
}

/// The first message of a turn that holds the phrase.
#[derive(Debug, PartialEq, Eq)]
pub struct Hit {
    pub turn: usize,
    pub role: Role,
    pub excerpt: String,
}

/// The turns of one conversation that hold the phrase, in order.
#[derive(Debug, Default)]
pub struct Hits {
    pub first: Vec<Hit>,
    /// The numbers of the turns after the first few.
    pub later: Vec<usize>,
}

impl Hits {
    /// `wanted` has been passed through `norm`.
    pub fn find(entries: &[Entry], wanted: &str) -> Self {
        let mut hits = Hits::default();
        let phrase = Finder::new(wanted);
        for (turn, entries) in split_turns(entries).into_iter().enumerate().skip(1) {
            let Some((role, text, folded, at)) = entries.iter().find_map(|entry| {
                let (role, text) = match &entry.event {
                    Event::User(text) => (Role::User, text),
                    Event::Assistant(text) => (Role::Assistant, text),
                    Event::Thinking(_) | Event::Call(_) | Event::Result(_) | Event::Note { .. } => {
                        return None;
                    }
                };
                let folded = norm(text);
                let at = phrase.find(folded.as_bytes())?;
                Some((role, text, folded, at))
            }) else {
                continue;
            };
            if hits.first.len() < SHOWN {
                hits.first.push(Hit {
                    turn,
                    role,
                    excerpt: excerpt(text, &folded, at),
                });
            } else {
                hits.later.push(turn);
            }
        }
        hits
    }

    pub fn is_empty(&self) -> bool {
        self.first.is_empty()
    }
}

/// Recover the original character that produced the first byte of a match.
/// Composition across characters can prevent such a mapping.
fn original_start(original: &str, folded: &str, at: usize) -> Option<usize> {
    if original.is_ascii() {
        return Some(at);
    }
    // `norm` is costly, and a message repeats most of its characters.
    let mut folds: HashMap<char, String> = HashMap::new();
    let mut offset = 0;
    let mut start = None;
    for (i, ch) in original.chars().enumerate() {
        let mut buf = [0; 4];
        let piece: &str = if ch.is_ascii() {
            ch.to_ascii_lowercase().encode_utf8(&mut buf)
        } else {
            folds
                .entry(ch)
                .or_insert_with(|| norm(ch.encode_utf8(&mut buf)))
        };
        if !folded[offset..].starts_with(piece) {
            return None;
        }
        let next = offset + piece.len();
        if (offset..next).contains(&at) {
            start = Some(i);
        }
        offset = next;
    }
    start.filter(|_| offset == folded.len())
}

/// The text around a match on one line, in its original spelling when the
/// match can be traced back to it.
fn excerpt(text: &str, folded: &str, at: usize) -> String {
    let original = one_line(text, 0);
    let (display, at) = match original_start(&original, folded, at) {
        Some(i) => (original.as_str(), i),
        None => (folded, folded[..at].chars().count()),
    };
    let start = at.saturating_sub(BEFORE);
    let mut rest = display.chars().skip(start);
    let mut snippet = String::new();
    if start > 0 {
        snippet.push('…');
    }
    snippet.extend(rest.by_ref().take(WIDTH));
    if rest.next().is_some() {
        snippet.push('…');
    }
    snippet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation(messages: &[&str]) -> Vec<Entry> {
        messages
            .iter()
            .flat_map(|message| {
                [
                    Event::User((*message).to_string()),
                    Event::Assistant("ok".to_string()),
                ]
            })
            .map(|event| Entry { at: None, event })
            .collect()
    }

    #[test]
    fn the_first_matches_have_excerpts_and_the_rest_are_numbered() {
        let messages: Vec<String> = (1..=14)
            .map(|n| {
                if n == 2 {
                    "other".into()
                } else {
                    format!("Needle {n}")
                }
            })
            .collect();
        let messages: Vec<&str> = messages.iter().map(String::as_str).collect();
        let hits = Hits::find(&conversation(&messages), "needle");
        let turns: Vec<_> = hits.first.iter().map(|hit| hit.turn).collect();
        assert_eq!(turns, [1, 3, 4]);
        assert_eq!(hits.first[0].role, Role::User);
        assert_eq!(hits.first[0].excerpt, "Needle 1");
        assert_eq!(hits.later, (5..=14).collect::<Vec<_>>());
        assert!(Hits::find(&conversation(&messages), "absent").is_empty());
    }

    #[test]
    fn an_excerpt_keeps_the_original_spelling_where_it_can() {
        let text = format!("{}ＡＢＣ　置換後の本文です", "前".repeat(30));
        let folded = norm(&text);
        let at = folded.find("abc").unwrap();
        let snippet = excerpt(&text, &folded, at);
        assert!(snippet.starts_with('…'));
        assert!(snippet.contains("ＡＢＣ"));
        // A ligature folds to two letters, which still map to it.
        let folded = norm("ﬁle");
        assert_eq!(original_start("ﬁle", &folded, 1), Some(0));
        assert_eq!(original_start("ﬁle", &folded, 2), Some(1));
    }
}
