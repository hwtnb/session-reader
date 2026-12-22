//! Read local Claude Code, Codex and Antigravity sessions as Markdown.
//!
//! This is the reference implementation. The script the skill falls back on,
//! `skills/session-reader/scripts/session_reader.py`, takes the same
//! arguments and follows what this prints; `tests/test_session_reader.py`
//! compares the two when `SESSION_READER_BIN` points at this binary.

mod error;
mod event;
mod files;
mod json;
mod lines;
mod out;
mod render;
mod search;
mod session;
mod store;
mod text;
mod time;

use std::io::Write;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, CommandFactory, Parser, Subcommand};
use serde_json::{Value, json};

use error::{Error, Exit, Result};
use event::{Conversation, Detail};
use out::{Destination, Output};
use render::{Document, Selection};
use session::{Placed, Row, Tool, sort_newest_first, table};
use store::{Discovery, Lookup, Matches, Older, Stores, Window};
use text::{char_len, norm, thousands};

const INLINE_LIMIT: usize = 20000;
/// What the first argument is when it is not a reference to show.
const COMMANDS: [&str; 9] = [
    "show",
    "resolve",
    "list",
    "search",
    "help",
    "-h",
    "--help",
    "-V",
    "--version",
];

#[derive(Parser)]
#[command(
    name = "session-reader",
    version,
    about = "Read local Claude Code, Codex and Antigravity sessions as Markdown. \
             A bare reference with no subcommand is treated as `show`."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print a session transcript
    Show(ShowArgs),
    /// Show which session(s) a reference matches, without the transcript
    Resolve(ResolveArgs),
    /// List recent sessions
    List(ListArgs),
    /// Find a phrase in user and assistant messages across sessions
    Search(search::SearchArgs),
}

#[derive(Args)]
struct Scope {
    /// Limit the search to one tool
    #[arg(long, value_enum)]
    tool: Option<Tool>,
    /// Include Codex subagent threads in searches and lists
    #[arg(long)]
    all: bool,
}

#[derive(Args)]
struct ShowArgs {
    /// Session id, local_<id>, deep link, transcript path, or session name
    #[arg(value_name = "REF")]
    reference: String,
    #[command(flatten)]
    scope: Scope,
    #[arg(long, value_enum, default_value = "dialogue")]
    detail: Detail,
    /// Only turns N, A-B, A- or -B
    #[arg(long, allow_hyphen_values = true)]
    turns: Option<String>,
    /// Only the last N turns
    #[arg(long, default_value_t = 0)]
    tail: usize,
    /// Write the transcript to this file and print an index
    #[arg(long)]
    out: Option<String>,
    /// Print the header and complete turn index without writing a transcript
    #[arg(long)]
    index: bool,
    /// Print everything even when it is long
    #[arg(long)]
    stdout: bool,
    /// Longer transcripts go to a file instead of stdout (characters)
    #[arg(long, default_value_t = INLINE_LIMIT)]
    inline_limit: usize,
}

impl ShowArgs {
    fn selection(&self) -> Result<Selection> {
        let turns = given(&self.turns).map(str::parse).transpose()?;
        Ok(Selection::new(turns, self.tail))
    }

    fn output(&self) -> Output {
        match given(&self.out) {
            Some(out) => Output::File(PathBuf::from(out)),
            None if self.index => Output::Index,
            None if self.stdout => Output::Print,
            None => Output::Auto {
                inline_limit: self.inline_limit,
            },
        }
    }
}

#[derive(Args)]
struct ResolveArgs {
    #[arg(value_name = "REF")]
    reference: String,
    #[command(flatten)]
    scope: Scope,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ListFilters {
    /// Substring of the working directory
    #[arg(long)]
    cwd: Option<String>,
    /// Updated on or after YYYY-MM-DD
    #[arg(long)]
    since: Option<String>,
}

impl ListFilters {
    fn since(&self) -> Option<time::Time> {
        given(&self.since).and_then(time::local_midnight)
    }

    fn retain_since(
        &self,
        sessions: &mut Vec<session::Session>,
        since: Option<time::Time>,
    ) -> Result<()> {
        if given(&self.since).is_some() && since.is_none() {
            return Err(Error::Since);
        }
        if let Some(since) = since {
            sessions.retain(|session| session.updated_or_epoch() >= since);
        }
        Ok(())
    }
}

#[derive(Args)]
struct ListArgs {
    #[command(flatten)]
    scope: Scope,
    /// Substring of the session name
    #[arg(long)]
    query: Option<String>,
    #[command(flatten)]
    filters: ListFilters,
    /// List at most so many; 0 for all
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

/// The value of an option; an empty one counts as not given.
fn given(option: &Option<String>) -> Option<&str> {
    option.as_deref().filter(|value| !value.is_empty())
}

/// What a command prints, and how it ends.
type Outcome = Result<(String, Exit)>;

fn cmd_show(args: &ShowArgs, stores: &Stores) -> Outcome {
    // Before anything is read, so that a slip costs nothing.
    let selection = args.selection()?;
    let located = stores.resolve_one(&args.reference, args.scope.tool, args.scope.all)?;
    let tool = located.session.tool();
    let mut conversation = stores.read(tool, &located.log, args.detail)?;
    stores.link_followers(tool, &located.log, &mut conversation);
    let document =
        Document::new(&located, &conversation, args.detail, selection).map_err(|total| {
            Error::NoTurn {
                turns: args.turns.clone().unwrap_or_default(),
                total,
            }
        })?;
    // The events are no longer needed, and can be as large as the text.
    let Conversation {
        sources, entries, ..
    } = conversation;
    drop(entries);
    let text = document.text();
    let length = char_len(&text);
    let output = args.output();
    let spilled = matches!(output, Output::Auto { .. });
    let destination = match output {
        Output::Index => {
            let report = format!(
                "{}\n\nIndex only ({} chars, {} lines); no transcript was printed or written.\n\
             Re-run without --index to read it: add --turns A-B / --tail N for a slice, or --out <path> for a file.\n\n\
             ## Index\n{}\n",
                document.header(),
                thousands(length),
                text.matches('\n').count(),
                document.index(true),
            );
            return Ok((report, Exit::Done));
        }
        Output::Print => return Ok((text, Exit::Done)),
        Output::Auto { inline_limit } if length <= inline_limit => return Ok((text, Exit::Done)),
        Output::Auto { .. } => Destination::own(&located, args.detail, selection, &text)?,
        Output::File(out) => Destination::chosen(out, &sources, stores)?,
    };
    destination.write(&text)?;
    let report = format!(
        "{}\n\nFull transcript ({} chars, {} lines) written to:\n{}\n\n\
         Read the file by line range using the index below, or re-run with --turns A-B / --tail N\n\
         to print a slice here. --detail tools|full adds tool output.\n\n\
         ## Index\n{}\n",
        document.header(),
        thousands(length),
        text.matches('\n').count(),
        destination.path().display(),
        document.index(false)
    );
    if spilled {
        // Whatever reads this through a pipe would otherwise find nothing
        // and not know why.
        error::complain(
            "note: the transcript went to a file; standard output has only the index. \
             Add --stdout to pipe the transcript.",
        );
    }
    Ok((report, Exit::Done))
}

fn cmd_resolve(args: &ResolveArgs, stores: &Stores) -> Outcome {
    let Matches { mut sessions, by } =
        stores.resolve(&args.reference, args.scope.tool, args.scope.all)?;
    sort_newest_first(&mut sessions);
    let mut logs: Vec<Lookup<PathBuf>> = sessions
        .iter()
        .map(|session| stores.locate(session))
        .collect();
    // Of several candidates, one that could not be looked for is listed as
    // its store describes it.
    if let [Lookup::Blocked(folder) | Lookup::OpenFileLimit(folder)] = logs.as_mut_slice() {
        return Err(Error::Unreadable(std::mem::take(folder)));
    }
    let rows: Vec<Row> = sessions
        .iter()
        .zip(&logs)
        .map(|(session, log)| match log {
            Lookup::Found(log) => Row::found(session, log),
            Lookup::Blocked(_) | Lookup::OpenFileLimit(_) => Row::listed(session),
            Lookup::Missing => Row::missing(session),
        })
        .collect();
    let missing = logs.iter().any(|log| matches!(log, Lookup::Missing));
    let text = if args.json {
        let listed: Vec<Value> = rows.iter().map(|row| row.to_json()).collect();
        json::pretty(&json!({"matched_by": by.to_string(), "sessions": listed})) + "\n"
    } else if rows.is_empty() {
        format!("no session matches \"{}\"\n", args.reference)
    } else {
        let mut text = format!(
            "matched by {by}: {}\n{}\n",
            rows.len(),
            table(rows.iter().copied())
        );
        if let [only] = rows.as_slice()
            && let Some(log) = only.log()
        {
            text.push_str(&format!("path: {}\n", log.display()));
        }
        text
    };
    let exit = match rows.len() {
        1 if !missing => Exit::Done,
        0 | 1 => Exit::NotFound,
        _ => Exit::Usage,
    };
    Ok((text, exit))
}

fn cmd_list(args: &ListArgs, stores: &Stores) -> Outcome {
    let since = args.filters.since();
    let window = Window {
        since,
        older: Older::Check,
    };
    let Discovery {
        mut sessions,
        blocked,
        failures,
    } = stores.discover(args.scope.tool, args.scope.all, window);
    for failure in failures {
        error::warn(failure);
    }
    for folder in blocked.folders() {
        error::warn(format_args!(
            "cannot read {}; the list may be incomplete",
            folder.display()
        ));
    }
    args.filters.retain_since(&mut sessions, since)?;
    if let Some(cwd) = given(&args.filters.cwd) {
        let cwd = cwd.to_lowercase();
        sessions.retain(|session| session.in_cwd(&cwd) == Placed::Inside);
    }
    if let Some(query) = given(&args.query) {
        let wanted = norm(query);
        sessions.retain(|session| session.matches(&wanted, false));
    }
    sort_newest_first(&mut sessions);
    let total = sessions.len();
    if let Some(limit) = NonZeroUsize::new(args.limit) {
        sessions.truncate(limit.get());
    }
    let rows = sessions.iter().map(Row::listed);
    let text = if args.json {
        json::pretty(&Value::Array(rows.map(Row::to_json).collect())) + "\n"
    } else {
        let mut text = if sessions.is_empty() {
            "no sessions match\n".to_string()
        } else {
            table(rows) + "\n"
        };
        if total > sessions.len() {
            text.push_str(&format!(
                "… {} more (raise --limit, or narrow with --query/--cwd/--since/--tool)\n",
                total - sessions.len()
            ));
        }
        text
    };
    Ok((text, Exit::Done))
}

/// The command line, with the command that may be left out.
fn arguments() -> Result<Vec<String>> {
    let mut given = std::env::args_os();
    // The name this was run by is not the user's to spell.
    let program = given.next().unwrap_or_default();
    let mut argv = vec![program.to_string_lossy().into_owned()];
    for argument in given {
        let argument = argument.into_string();
        argv.push(argument.map_err(|_| Error::ArgumentsNotUtf8)?);
    }
    if argv
        .get(1)
        .is_some_and(|first| !COMMANDS.contains(&first.as_str()))
    {
        argv.insert(1, "show".to_string());
    }
    Ok(argv)
}

fn run(cli: &Cli) -> Outcome {
    let stores = Stores::from_env();
    match &cli.command {
        Command::Show(args) => cmd_show(args, &stores),
        Command::Resolve(args) => cmd_resolve(args, &stores),
        Command::Search(args) => search::run(args, &stores),
        Command::List(args) => cmd_list(args, &stores),
    }
}

/// How the command ends, once what was written to stdout is known to have
/// arrived.
fn finish(written: std::io::Result<()>, exit: Exit) -> Exit {
    match written.and_then(|()| std::io::stdout().flush()) {
        // A closed pipe (`| head`) is not an error worth reporting.
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
            error::complain("cannot write to stdout");
            Exit::Failed
        }
        _ => exit,
    }
}

/// Past the limit set by `ulimit -f`, let a write fail like any other
/// instead of ending the process.
fn ignore_file_size_signal() {
    // SAFETY: ignoring a signal installs no handler.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
}

fn fail(error: &Error) -> Exit {
    error::complain(error);
    error.exit()
}

fn main() -> ExitCode {
    ignore_file_size_signal();
    let exit = match arguments().map(Cli::try_parse_from) {
        Err(error) => fail(&error),
        // A usage error: clap's message and exit code.
        Ok(Err(stop)) if stop.use_stderr() => stop.exit(),
        // --help or --version, in colour on a terminal.
        Ok(Err(stop)) => finish(stop.print(), Exit::Done),
        Ok(Ok(Cli {
            command: Command::Show(args),
        })) if args.index && (args.stdout || given(&args.out).is_some()) => Cli::command()
            .error(
                clap::error::ErrorKind::ArgumentConflict,
                "--index cannot be combined with --stdout or --out <path>",
            )
            .exit(),
        Ok(Ok(cli)) => match run(&cli) {
            Ok((text, exit)) => finish(std::io::stdout().write_all(text.as_bytes()), exit),
            Err(error) => fail(&error),
        },
    };
    exit.into()
}
