//! Events -> turns -> Markdown, plus the per-turn line index. Nothing here
//! reads a file or can fail: a conversation that was read can be shown.

// Every variant of this crate's enums is named where one is matched, so
// adding a variant shows each place that has to decide about it.
#![warn(clippy::wildcard_enum_match_arm)]

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::LazyLock;

use regex::Regex;

use crate::error::Error;
use crate::event::{Call, Conversation, Detail, Earlier, Elsewhere, Entry, Event, ToolResult};
use crate::session::{Origin, Session};
use crate::store::Located;
use crate::text::{char_len, one_line, thousands, trim};
use crate::time;

/// Index entries printed from each end of a very long session.
const INDEX_EDGE: usize = 40;

/// The turns asked for with `--turns`: N, A-B, A- or -B.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnRange {
    first: Option<u64>,
    last: Option<u64>,
    /// Written with a `-`, so a side left out reaches the end.
    open: bool,
}

impl FromStr for TurnRange {
    type Err = Error;

    fn from_str(spec: &str) -> Result<Self, Error> {
        static RANGE_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^([0-9]*)(-?)([0-9]*)$").unwrap());
        let found = RANGE_RE
            .captures(spec)
            .filter(|found| !found[1].is_empty() || !found[3].is_empty())
            .ok_or_else(|| Error::Turns(spec.to_string()))?;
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

impl fmt::Display for TurnRange {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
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

/// Which turns of a session to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    All,
    Turns(TurnRange),
    /// The last so many.
    Tail(NonZeroUsize),
}

impl Selection {
    /// `--turns` counts before `--tail`; a tail of 0 is none.
    pub fn new(turns: Option<TurnRange>, tail: usize) -> Self {
        match (turns, NonZeroUsize::new(tail)) {
            (Some(range), _) => Selection::Turns(range),
            (None, Some(tail)) => Selection::Tail(tail),
            (None, None) => Selection::All,
        }
    }

    fn within(self, total: usize) -> (usize, usize) {
        match self {
            Selection::All => (1, total),
            Selection::Turns(range) => range.within(total),
            Selection::Tail(tail) => ((total + 1).saturating_sub(tail.get()).max(1), total),
        }
    }
}

/// Turn 0 holds anything before the first user message; a new turn starts at
/// each user message that follows assistant activity.
pub fn split_turns(entries: &[Entry]) -> Vec<&[Entry]> {
    let mut turns = Vec::new();
    let mut start = 0;
    let mut answered = false;
    for (index, entry) in entries.iter().enumerate() {
        match entry.event {
            Event::User(_) if turns.is_empty() || answered => {
                turns.push(&entries[start..index]);
                start = index;
                answered = false;
            }
            Event::User(_) | Event::Note { .. } => {}
            Event::Assistant(_) | Event::Thinking(_) | Event::Call(_) | Event::Result(_) => {
                answered = true;
            }
        }
    }
    turns.push(&entries[start..]);
    turns
}

/// Which entries of a turn are the messages the assistant ended on: its last
/// one, and any other that a note or a result of no call comes right after.
/// Those set the assistant to work again after its report, as when a
/// background task ends or another thread sends a request. A message can be
/// recorded in pieces, so each is everything said since the tool call before
/// it.
fn closing_messages(entries: &[Entry], results: &Results) -> Vec<bool> {
    let mut closing = vec![false; entries.len()];
    let mut ends_here = true;
    let mut in_message = false;
    let mut found = false;
    for (entry, closing) in entries.iter().zip(&mut closing).rev() {
        match &entry.event {
            Event::Note { .. } => ends_here = true,
            Event::Result(result) if !results.shown_with_call(result) => ends_here = true,
            Event::Assistant(_) => {
                in_message |= ends_here;
                ends_here = false;
                found = true;
                *closing = in_message;
            }
            Event::Call(_) => {
                in_message = false;
                ends_here = !found;
            }
            Event::Result(_) => ends_here = !found,
            Event::User(_) | Event::Thinking(_) => {}
        }
    }
    closing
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

/// The local time of the first event that has one; empty when none has.
fn first_stamp(entries: &[Entry]) -> String {
    entries
        .iter()
        .find_map(|entry| entry.at)
        .map(time::local)
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
}

enum Block {
    /// A tool call on one line; those that follow one another are not set
    /// apart by a blank line.
    CallLine(String),
    /// What is counted rather than shown.
    Hidden {
        messages: usize,
        calls: usize,
    },
    Paragraph(String),
}

/// The tool results of a session, by the call they answer.
struct Results<'a> {
    by_call: HashMap<&'a str, &'a ToolResult>,
    /// Ids of the calls there are, whose results are shown with them.
    called: HashSet<&'a str>,
}

impl<'a> Results<'a> {
    fn of(entries: &'a [Entry]) -> Self {
        let mut results = Results {
            by_call: HashMap::new(),
            called: HashSet::new(),
        };
        for entry in entries {
            match &entry.event {
                Event::Result(result) => {
                    if let Some(call) = &result.call {
                        results.by_call.insert(call, result);
                    }
                }
                Event::Call(call) => results.called.extend(call.id.as_deref()),
                Event::User(_) | Event::Assistant(_) | Event::Thinking(_) | Event::Note { .. } => {}
            }
        }
        results
    }

    fn answering(&self, call: &Call) -> Option<&'a ToolResult> {
        self.by_call.get(call.id.as_deref()?).copied()
    }

    /// Whether a result is shown with its call rather than by itself.
    fn shown_with_call(&self, result: &ToolResult) -> bool {
        result
            .call
            .as_deref()
            .is_some_and(|call| self.called.contains(call))
    }
}

/// One turn being put together.
struct Turn<'a> {
    detail: Detail,
    results: &'a Results<'a>,
    blocks: Vec<Block>,
    /// Who the last block was by.
    role: Option<Role>,
}

impl Turn<'_> {
    fn paragraph(&mut self, text: String) {
        self.blocks.push(Block::Paragraph(text));
    }

    /// Put a heading where the speaker changes.
    fn says(&mut self, role: Role) {
        if self.role != Some(role) {
            self.role = Some(role);
            self.paragraph(format!(
                "### {}",
                match role {
                    Role::User => "User",
                    Role::Assistant => "Assistant",
                }
            ));
        }
    }

    /// Count something the assistant did, with what was counted just before.
    fn hide(&mut self, more_messages: usize, more_calls: usize) {
        self.says(Role::Assistant);
        if let Some(Block::Hidden { messages, calls }) = self.blocks.last_mut() {
            *messages += more_messages;
            *calls += more_calls;
        } else {
            self.blocks.push(Block::Hidden {
                messages: more_messages,
                calls: more_calls,
            });
        }
    }

    fn add(&mut self, event: &Event) {
        if !event.shown_at(self.detail) {
            return;
        }
        match event {
            Event::Result(result) => {
                if let Some(output) = &result.output
                    && !self.results.shown_with_call(result)
                {
                    let status = output
                        .exit_code
                        .map(|code| format!(", exit code {code}"))
                        .unwrap_or_default();
                    self.paragraph(format!(
                        "← tool result ({} chars{status})\n\n{}",
                        thousands(output.chars),
                        fence(output.text.as_deref().unwrap_or(""), "")
                    ));
                }
            }
            Event::Note { text, .. } => {
                self.paragraph(format!("> [note] {}", text.replace('\n', "\n> ")));
            }
            Event::User(text) => {
                self.says(Role::User);
                self.paragraph(text.trim_matches('\n').to_string());
            }
            Event::Assistant(text) => {
                self.says(Role::Assistant);
                self.paragraph(text.trim_matches('\n').to_string());
            }
            Event::Thinking(text) => {
                self.says(Role::Assistant);
                let text = trim(text.as_deref().unwrap_or(""));
                self.paragraph(format!("> [thinking] {}", text.replace('\n', "\n> ")));
            }
            Event::Call(call) => {
                if self.detail <= Detail::Messages {
                    self.hide(0, 1);
                } else {
                    self.says(Role::Assistant);
                    let block = self.call(call);
                    self.blocks.push(block);
                }
            }
        }
    }

    fn call(&self, call: &Call) -> Block {
        let summary = call.summary.as_deref().unwrap_or_default();
        let mut line = format!("- → {}: {summary}", call.name);
        let output = self
            .results
            .answering(call)
            .and_then(|result| result.output.as_ref());
        if self.detail == Detail::Dialogue {
            if let Some(output) = output {
                let failed = match output.exit_code {
                    Some(code) if code != 0 => format!("exit {code}, "),
                    _ => String::new(),
                };
                line.push_str(&format!(
                    "  ({failed}output {} chars, not shown)",
                    thousands(output.chars)
                ));
            }
            return Block::CallLine(line);
        }
        if let Some(input) = &call.input
            && one_line(input, 0) != summary
        {
            line.push('\n');
            line.push_str(&fence(input, "  "));
        }
        if let Some(output) = output.filter(|output| output.chars > 0) {
            let shown = output.text.as_deref().unwrap_or("");
            line.push('\n');
            line.push_str(&fence(shown, "  "));
            let shown_chars = char_len(shown);
            if shown_chars < output.chars {
                line.push_str(&format!(
                    "\n  … ({} of {} chars shown)",
                    thousands(shown_chars),
                    thousands(output.chars)
                ));
            }
        }
        if let Some(code) = output.and_then(|output| output.exit_code) {
            line.push_str(&format!("\n  [exit code {code}]"));
        }
        Block::Paragraph(line)
    }

    /// The turn as Markdown; `None` when nothing of it is shown.
    fn finish(self, number: usize, stamp: &str) -> Option<String> {
        if self.blocks.is_empty() {
            return None;
        }
        let mut out = if number > 0 {
            format!("## Turn {number}")
        } else {
            "## Before the first user message".to_string()
        };
        if !stamp.is_empty() {
            out.push_str(" — ");
            out.push_str(stamp);
        }
        let mut after_call_line = false;
        for block in self.blocks {
            let (text, is_call_line) = match block {
                Block::Hidden { messages, calls } => {
                    let counted: Vec<String> = [(messages, "message"), (calls, "tool call")]
                        .into_iter()
                        .filter(|(count, _)| *count > 0)
                        .map(|(count, noun)| {
                            let plural = if count == 1 { "" } else { "s" };
                            format!("{} {noun}{plural}", thousands(count))
                        })
                        .collect();
                    (format!("- → {}, not shown", counted.join(" and ")), false)
                }
                Block::CallLine(text) => (text, true),
                Block::Paragraph(text) => (text, false),
            };
            out.push_str(if is_call_line && after_call_line {
                "\n"
            } else {
                "\n\n"
            });
            out.push_str(&text);
            after_call_line = is_call_line;
        }
        Some(out)
    }
}

/// One turn of a document.
struct Section {
    number: usize,
    text: String,
    /// Start of its user message.
    preview: String,
    stamp: String,
}

/// A session as Markdown: a header, and one section per turn shown.
pub struct Document {
    header: String,
    sections: Vec<Section>,
}

impl Document {
    /// Fails with the number of turns in the session when `--turns` covers
    /// none of them.
    pub fn new(
        located: &Located,
        conversation: &Conversation,
        detail: Detail,
        selection: Selection,
    ) -> Result<Self, usize> {
        let turns = split_turns(&conversation.entries);
        let total = turns.len() - 1;
        let (first, last) = selection.within(total);
        if matches!(selection, Selection::Turns(_)) && first > last {
            return Err(total);
        }
        let results = Results::of(&conversation.entries);
        // Everything includes what came before the first user message.
        let (start, shown) = match selection {
            Selection::All => (0, format!("all {total}")),
            Selection::Turns(_) | Selection::Tail(_) => {
                (first, format!("{first}-{last} of {total}"))
            }
        };
        let mut sections = Vec::new();
        for (number, entries) in turns.iter().enumerate().take(last + 1).skip(start) {
            let mut turn = Turn {
                detail,
                results: &results,
                blocks: Vec::new(),
                role: None,
            };
            for (entry, closing) in entries.iter().zip(closing_messages(entries, &results)) {
                let progress = matches!(entry.event, Event::Assistant(_)) && !closing;
                if detail == Detail::Final && progress {
                    turn.hide(1, 0);
                } else {
                    turn.add(&entry.event);
                }
            }
            let stamp = first_stamp(entries);
            let Some(text) = turn.finish(number, &stamp) else {
                continue;
            };
            let preview = entries
                .iter()
                .find_map(|entry| match &entry.event {
                    Event::User(text) => Some(one_line(text, 70)),
                    Event::Assistant(_)
                    | Event::Thinking(_)
                    | Event::Call(_)
                    | Event::Result(_)
                    | Event::Note { .. } => None,
                })
                .unwrap_or_default();
            sections.push(Section {
                number,
                text,
                preview,
                stamp,
            });
        }
        Ok(Self {
            header: header(located, conversation, &shown, detail),
            sections,
        })
    }

    pub fn header(&self) -> &str {
        &self.header
    }

    pub fn text(&self) -> String {
        let mut parts = vec![self.header.as_str()];
        parts.extend(self.sections.iter().map(|section| section.text.as_str()));
        parts.join("\n\n") + "\n"
    }

    /// Where each turn is in `text`, one line per turn. Of a very long
    /// session only both ends are listed unless all entries were requested.
    pub fn index(&self, all: bool) -> String {
        let mut index = Vec::with_capacity(self.sections.len());
        let mut line = self.header.matches('\n').count() + 1;
        for section in &self.sections {
            let start = line + 2; // one blank line between sections
            let end = start + section.text.matches('\n').count();
            index.push(format!(
                "- Turn {} · L{start}-L{end} · {} chars · {} · {}",
                section.number,
                thousands(char_len(&section.text)),
                section.stamp,
                section.preview
            ));
            line = end;
        }
        if !all && index.len() > 2 * INDEX_EDGE {
            let hidden = index.len() - 2 * INDEX_EDGE;
            let note = format!(
                "- … {hidden} turns not listed; every turn starts with a `## Turn N` line in the file"
            );
            index.splice(INDEX_EDGE..index.len() - INDEX_EDGE, [note]);
        }
        index.join("\n")
    }
}

fn header(located: &Located, conversation: &Conversation, shown: &str, detail: Detail) -> String {
    let session: &Session = &located.session;
    let mut lines = vec![
        format!("# {}", session.title()),
        String::new(),
        format!("- tool: {}", session.tool().label()),
    ];
    lines.push(match &session.origin {
        Origin::Claude {
            desktop_id: Some(desktop_id),
        } => format!("- id: {} (desktop: {desktop_id})", session.id),
        Origin::Claude { desktop_id: None } | Origin::Codex { .. } | Origin::Antigravity => {
            format!("- id: {}", session.id)
        }
    });
    if let [_, others @ ..] = session.names.as_slice()
        && !others.is_empty()
    {
        let others: Vec<String> = others.iter().map(|name| one_line(name, 80)).collect();
        lines.push(format!("- also known as: {}", others.join(" / ")));
    }
    lines.extend(session.cwd.iter().map(|cwd| format!("- cwd: {cwd}")));
    lines.extend(
        session
            .updated
            .map(|updated| format!("- updated: {}", time::local(updated))),
    );
    lines.push(format!("- source: {}", located.log.display()));
    lines.extend(conversation.earlier.iter().map(|earlier| match earlier {
        Earlier::Continues { log, before } => {
            format!("- continues: {} (records before {before})", log.display())
        }
        Earlier::Incomplete(what) => format!("- warning: earlier history is incomplete: {what}"),
    }));
    lines.extend(conversation.elsewhere.iter().map(|other| match other {
        Elsewhere::Follows(id) => format!("- follows: {id} (earlier turns, not included here)"),
        Elsewhere::FollowedBy(id) => {
            format!("- followed by: {id} (later turns, not included here)")
        }
    }));
    let gap = if conversation.is_complete() {
        ""
    } else {
        " (earlier history missing)"
    };
    lines.push(format!(
        "- turns: {shown}{gap} · detail: {}",
        detail.as_str()
    ));
    lines.join("\n")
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
        assert!(matches!(within("-"), Err(Error::Turns(spec)) if spec == "-"));
        assert!(within("a-b").is_err());
        for (spec, text) in [("03-005", "3-5"), ("3-", "3-"), ("-5", "-5"), ("7", "7")] {
            assert_eq!(spec.parse::<TurnRange>().unwrap().to_string(), text);
        }
    }

    #[test]
    fn the_selection_is_turns_before_tail() {
        let range = "2-3".parse::<TurnRange>().unwrap();
        assert_eq!(Selection::new(Some(range), 4), Selection::Turns(range));
        assert_eq!(Selection::new(None, 0), Selection::All);
        assert_eq!(Selection::new(None, 4).within(10), (7, 10));
        assert_eq!(Selection::new(None, 40).within(10), (1, 10));
        assert_eq!(Selection::All.within(0), (1, 0));
    }

    #[test]
    fn a_turn_starts_at_a_user_message_that_follows_an_answer() {
        let entry = |event| Entry { at: None, event };
        let user = || entry(Event::User("q".to_string()));
        let answer = || entry(Event::Assistant("a".to_string()));
        let note = || entry(Event::note("n", Detail::Dialogue));
        let sizes = |entries: &[Entry]| -> Vec<usize> {
            split_turns(entries).iter().map(|turn| turn.len()).collect()
        };
        assert_eq!(sizes(&[]), [0]);
        assert_eq!(sizes(&[note(), user(), answer(), user()]), [1, 2, 1]);
        // Two messages in a row are one turn, and a note is not an answer.
        assert_eq!(sizes(&[user(), user(), note(), user(), answer()]), [0, 5]);
    }

    #[test]
    fn fence_outgrows_backticks_in_the_body() {
        assert_eq!(fence("a", ""), "```\na\n```");
        assert_eq!(fence("x ``` y", "  "), "  ````\n  x ``` y\n  ````");
    }
}
