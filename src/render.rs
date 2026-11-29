//! Events -> turns -> Markdown, plus the per-turn line index.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::parse::{Detail, Ev, Kind, RESULT_EXCERPT, parse};
use crate::store::Session;
use crate::util::{
    ReaderError, Result, char_len, epoch_time, local_time, one_line, py_trim, take_chars, thousands,
};

/// Turn 0 holds anything before the first user message; a new turn starts at
/// each user message that follows assistant activity.
fn split_turns(events: Vec<Ev>) -> Vec<Vec<Ev>> {
    let mut turns: Vec<Vec<Ev>> = vec![Vec::new()];
    for event in events {
        let current = turns.last().expect("turns starts non-empty");
        let answered = current
            .iter()
            .any(|earlier| !matches!(earlier.kind, Kind::User | Kind::Note));
        if event.kind == Kind::User && (turns.len() == 1 || answered) {
            turns.push(Vec::new());
        }
        turns
            .last_mut()
            .expect("turns starts non-empty")
            .push(event);
    }
    turns
}

fn fence(text: &str, indent: &str) -> String {
    static TICKS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new("`+").unwrap());
    let longest = TICKS_RE
        .find_iter(text)
        .map(|run| run.as_str().len())
        .max()
        .unwrap_or(0);
    let ticks = "`".repeat(longest.saturating_add(1).max(3));
    let body = text
        .split('\n')
        .map(|line| format!("{indent}{line}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("{indent}{ticks}\n{body}\n{indent}{ticks}")
}

/// The local time of the first event that has a readable one.
fn first_stamp(events: &[Ev]) -> String {
    events
        .iter()
        .map(|event| local_time(&event.ts))
        .find(|stamp| !stamp.is_empty())
        .unwrap_or_default()
}

fn render_turn(
    number: usize,
    events: &[Ev],
    detail: Detail,
    results: &HashMap<&str, &Ev>,
    called: &HashSet<&str>,
) -> String {
    let level = detail.level();
    let excerpt = |text: &str| {
        if detail == Detail::Tools {
            take_chars(text, RESULT_EXCERPT).to_string()
        } else {
            text.to_string()
        }
    };
    // (is a compact call line, text); adjacent call lines join without a blank line
    let mut blocks: Vec<(bool, String)> = Vec::new();
    let mut role = "";
    for event in events {
        if event.level > level {
            continue;
        }
        match event.kind {
            Kind::Result => {
                if called.contains(event.call_id.as_str()) || level == 0 {
                    continue;
                }
                let status = event
                    .exit_code
                    .map(|code| format!(", exit code {code}"))
                    .unwrap_or_default();
                blocks.push((
                    false,
                    format!(
                        "← tool result ({} chars{status})\n\n{}",
                        thousands(event.size),
                        fence(&excerpt(&event.text), "")
                    ),
                ));
                continue;
            }
            Kind::Note => {
                blocks.push((
                    false,
                    format!("> [note] {}", event.text.replace('\n', "\n> ")),
                ));
                continue;
            }
            _ => {}
        }
        let wanted = if event.kind == Kind::User {
            "User"
        } else {
            "Assistant"
        };
        if wanted != role {
            role = wanted;
            blocks.push((false, format!("### {role}")));
        }
        match event.kind {
            Kind::Thinking => blocks.push((
                false,
                format!(
                    "> [thinking] {}",
                    py_trim(&event.text).replace('\n', "\n> ")
                ),
            )),
            Kind::Call => {
                let mut line = format!("- → {}: {}", event.name, event.text);
                let result = if event.call_id.is_empty() {
                    None
                } else {
                    results.get(event.call_id.as_str())
                };
                if level == 0 {
                    if let Some(result) = result {
                        let failed = match result.exit_code {
                            Some(code) if code != 0 => format!("exit {code}, "),
                            _ => String::new(),
                        };
                        line.push_str(&format!(
                            "  ({failed}output {} chars, not shown)",
                            thousands(result.size)
                        ));
                    }
                    blocks.push((true, line));
                    continue;
                }
                if !event.raw.is_empty() && one_line(&event.raw, 0) != event.text {
                    line.push('\n');
                    line.push_str(&fence(&event.raw, "  "));
                }
                if let Some(result) = result.filter(|result| result.size > 0) {
                    let shown = excerpt(&result.text);
                    line.push('\n');
                    line.push_str(&fence(&shown, "  "));
                    let shown_len = char_len(&shown);
                    if shown_len < result.size {
                        line.push_str(&format!(
                            "\n  … ({} of {} chars shown)",
                            thousands(shown_len),
                            thousands(result.size)
                        ));
                    }
                }
                if let Some(code) = result.and_then(|result| result.exit_code) {
                    line.push_str(&format!("\n  [exit code {code}]"));
                }
                blocks.push((false, line));
            }
            _ => blocks.push((false, event.text.trim_matches('\n').to_string())),
        }
    }
    if blocks.is_empty() {
        return String::new();
    }
    let stamp = first_stamp(events);
    let mut out = if number > 0 {
        format!("## Turn {number}")
    } else {
        "## Before the first user message".to_string()
    };
    if !stamp.is_empty() {
        out.push_str(" — ");
        out.push_str(&stamp);
    }
    let mut previous_call = false;
    for (is_call, text) in blocks {
        out.push_str(if is_call && previous_call {
            "\n"
        } else {
            "\n\n"
        });
        out.push_str(&text);
        previous_call = is_call;
    }
    out
}

/// The turns asked for with `--turns`: N, A-B, A- or -B.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnRange {
    first: Option<u64>,
    last: Option<u64>,
    /// Written with a `-`, so a side left out reaches the end.
    open: bool,
}

impl std::str::FromStr for TurnRange {
    type Err = ReaderError;

    fn from_str(spec: &str) -> Result<Self> {
        static RANGE_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(\d*)(-?)(\d*)$").unwrap());
        let found = RANGE_RE
            .captures(spec)
            .filter(|found| !found[1].is_empty() || !found[3].is_empty())
            .ok_or_else(|| {
                ReaderError::new(format!("--turns expects N, A-B, A- or -B (got \"{spec}\")"))
            })?;
        // Only digits, so what does not fit is too large.
        let number =
            |digits: &str| (!digits.is_empty()).then(|| digits.parse().unwrap_or(u64::MAX));
        Ok(Self {
            first: number(&found[1]),
            last: number(&found[3]),
            open: !found[2].is_empty(),
        })
    }
}

impl std::fmt::Display for TurnRange {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(first) = self.first {
            write!(out, "{first}")?;
        }
        if self.open {
            out.write_str("-")?;
        }
        if let Some(last) = self.last {
            write!(out, "{last}")?;
        }
        Ok(())
    }
}

impl TurnRange {
    /// The first and last turn it covers of `total`.
    fn within(self, total: usize) -> (usize, usize) {
        let turn = |number: u64| usize::try_from(number).unwrap_or(usize::MAX);
        let first = self.first.map_or(1, turn);
        let last = match self.last {
            Some(last) => turn(last),
            None if self.open => total,
            None => first,
        };
        (first.max(1), last.min(total))
    }
}

pub struct Section {
    pub number: usize,
    pub text: String,
    pub preview: String,
    pub stamp: String,
}

pub struct Document {
    pub header: String,
    pub sections: Vec<Section>,
    /// Every file it was read from.
    pub sources: Vec<PathBuf>,
}

/// Parse a session and render its header and the selected turns.
pub fn build_document(
    session: &Session,
    detail: Detail,
    range: Option<TurnRange>,
    tail: usize,
) -> Result<Document> {
    let conversation = parse(session.tool, Path::new(&session.path), detail)?;
    let turns = split_turns(conversation.events);
    let mut results: HashMap<&str, &Ev> = HashMap::new();
    let mut called: HashSet<&str> = HashSet::new();
    for event in turns
        .iter()
        .flatten()
        .filter(|event| !event.call_id.is_empty())
    {
        match event.kind {
            Kind::Result => {
                results.insert(&event.call_id, event);
            }
            Kind::Call => {
                called.insert(&event.call_id);
            }
            _ => {}
        }
    }
    let total = turns.len() - 1;
    let (mut first, mut last) = (1, total);
    if let Some(range) = range {
        (first, last) = range.within(total);
    } else if tail > 0 {
        first = (total + 1).saturating_sub(tail).max(1);
    }
    let whole = range.is_none() && tail == 0;

    let mut header = vec![
        format!("# {}", session.title()),
        String::new(),
        format!("- tool: {}", session.tool.label()),
    ];
    let desktop = if session.tool == crate::store::Tool::Claude && !session.note.is_empty() {
        format!(" (desktop: {})", session.note)
    } else {
        String::new()
    };
    header.push(format!("- id: {}{desktop}", session.id));
    if session.names.len() > 1 {
        let others: Vec<String> = session.names[1..]
            .iter()
            .map(|name| one_line(name, 80))
            .collect();
        header.push(format!("- also known as: {}", others.join(" / ")));
    }
    if !session.cwd.is_empty() {
        header.push(format!("- cwd: {}", session.cwd));
    }
    if session.updated != 0 {
        header.push(format!("- updated: {}", epoch_time(session.updated)));
    }
    header.push(format!("- source: {}", session.path));
    header.extend(conversation.history);
    let shown = if whole {
        format!("all {total}")
    } else {
        format!("{first}-{last} of {total}")
    };
    let gap = if conversation.complete {
        ""
    } else {
        " (earlier history missing)"
    };
    header.push(format!(
        "- turns: {shown}{gap} · detail: {}",
        detail.as_str()
    ));

    let mut sections = Vec::new();
    let start = if whole { 0 } else { first };
    for (number, turn) in turns.iter().enumerate().take(last + 1).skip(start) {
        let text = render_turn(number, turn, detail, &results, &called);
        if text.is_empty() {
            continue;
        }
        let preview = turn
            .iter()
            .find(|event| event.kind == Kind::User)
            .map(|event| one_line(&event.text, 70))
            .unwrap_or_default();
        sections.push(Section {
            number,
            text,
            preview,
            stamp: first_stamp(turn),
        });
    }
    Ok(Document {
        header: header.join("\n"),
        sections,
        sources: conversation.sources,
    })
}

/// Join the document and record each turn's line span for the index.
pub fn assemble(header: &str, sections: &[Section]) -> (String, Vec<String>) {
    let mut parts = vec![header];
    let mut index = Vec::with_capacity(sections.len());
    let mut line = header.matches('\n').count() + 1;
    for section in sections {
        let start = line + 2; // one blank line between sections
        let end = start + section.text.matches('\n').count();
        index.push(format!(
            "- Turn {} · L{start}-L{end} · {} chars · {} · {}",
            section.number,
            thousands(char_len(&section.text)),
            section.stamp,
            section.preview
        ));
        parts.push(&section.text);
        line = end;
    }
    (parts.join("\n\n") + "\n", index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_ranges() {
        let within = |spec: &str| spec.parse::<TurnRange>().map(|range| range.within(10));
        assert_eq!(within("3").unwrap(), (3, 3));
        assert_eq!(within("3-5").unwrap(), (3, 5));
        assert_eq!(within("3-").unwrap(), (3, 10));
        assert_eq!(within("-5").unwrap(), (1, 5));
        assert_eq!(within("8-20").unwrap(), (8, 10));
        assert_eq!(within("0").unwrap(), (1, 0));
        assert_eq!(within("99999999999999999999999").unwrap().1, 10);
        assert!(within("-").is_err());
        assert!(within("a-b").is_err());
        for (spec, text) in [("03-005", "3-5"), ("3-", "3-"), ("-5", "-5"), ("7", "7")] {
            assert_eq!(spec.parse::<TurnRange>().unwrap().to_string(), text);
        }
    }

    #[test]
    fn fence_outgrows_backticks_in_the_body() {
        assert_eq!(fence("a", ""), "```\na\n```");
        assert_eq!(fence("x ``` y", "  "), "  ````\n  x ``` y\n  ````");
    }
}
