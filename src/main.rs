//! Read local Claude Code, Codex and Antigravity sessions as Markdown.
//!
//! This is the compiled counterpart of
//! `skills/session-reader/scripts/session_reader.py`. The two take the same
//! arguments and print the same bytes; `tests/test_session_reader.py` checks
//! that when `SESSION_READER_BIN` points at this binary.

mod parse;
mod render;
mod store;
mod util;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};

use parse::Detail;
use store::{Session, Tool};
use util::{EXIT_AMBIGUOUS, EXIT_NOT_FOUND, ReaderError, Result, char_len, norm, thousands};

const INLINE_LIMIT: usize = 20000;
/// Index entries printed from each end of a very long session.
const INDEX_EDGE: usize = 40;
const COMMANDS: [&str; 8] = [
    "show",
    "resolve",
    "list",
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
}

#[derive(Args)]
struct Scope {
    /// Limit the search to one tool
    #[arg(long, value_enum)]
    tool: Option<Tool>,
    /// Include Codex subagent threads in name searches and lists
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
    #[arg(long, default_value = "", allow_hyphen_values = true)]
    turns: String,
    /// Only the last N turns
    #[arg(long, default_value_t = 0)]
    tail: usize,
    /// Write the transcript to this file and print an index
    #[arg(long, default_value = "")]
    out: String,
    /// Print everything even when it is long
    #[arg(long)]
    stdout: bool,
    /// Longer transcripts go to a file instead of stdout (characters)
    #[arg(long, default_value_t = INLINE_LIMIT)]
    inline_limit: usize,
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
struct ListArgs {
    #[command(flatten)]
    scope: Scope,
    /// Substring of the session name
    #[arg(long, default_value = "")]
    query: String,
    /// Substring of the working directory
    #[arg(long, default_value = "")]
    cwd: String,
    /// Updated on or after YYYY-MM-DD
    #[arg(long, default_value = "")]
    since: String,
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

type Outcome = Result<(String, i32)>;

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn cmd_show(args: &ShowArgs) -> Outcome {
    let session = store::resolve_one(&args.reference, args.scope.tool, args.scope.all)?;
    let (header, sections) = render::build_document(&session, args.detail, &args.turns, args.tail)?;
    let (document, mut index) = render::assemble(&header, &sections);
    let length = char_len(&document);
    if args.out.is_empty() && (args.stdout || length <= args.inline_limit) {
        return Ok((document, 0));
    }

    let out = if args.out.is_empty() {
        let suffix = if !args.turns.is_empty() {
            format!("-turns{}", args.turns)
        } else if args.tail > 0 {
            format!("-tail{}", args.tail)
        } else {
            String::new()
        };
        let short_id: String = session.id.chars().take(8).collect();
        std::env::temp_dir().join("session-reader").join(format!(
            "{}-{short_id}-{}{suffix}.md",
            session.tool.as_str(),
            args.detail.as_str()
        ))
    } else {
        PathBuf::from(&args.out)
    };
    let target = absolute(&out);
    let written = target
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(&target, &document));
    let location = match written {
        Ok(()) => format!(
            "Full transcript ({} chars, {} lines) written to:\n{}",
            thousands(length),
            document.matches('\n').count(),
            target.display()
        ),
        Err(error) => {
            format!(
                "Could not write the transcript to {} ({error}). Pass --out <writable path>.",
                out.display()
            )
        }
    };
    if index.len() > 2 * INDEX_EDGE {
        let hidden = index.len() - 2 * INDEX_EDGE;
        let note = format!(
            "- … {hidden} turns not listed; every turn starts with a `## Turn N` line in the file"
        );
        index.splice(INDEX_EDGE..index.len() - INDEX_EDGE, [note]);
    }
    let text = format!(
        "{header}\n\n{location}\n\n\
         Read the file by line range using the index below, or re-run with --turns A-B / --tail N\n\
         to print a slice here. --detail tools|full adds tool output.\n\n\
         ## Index\n{}\n",
        index.join("\n")
    );
    Ok((text, 0))
}

fn cmd_resolve(args: &ResolveArgs) -> Outcome {
    let (mut sessions, how) = store::resolve(&args.reference, args.scope.tool, args.scope.all)?;
    store::sort_newest_first(&mut sessions);
    for session in sessions
        .iter_mut()
        .filter(|session| session.tool == Tool::Codex)
    {
        let located = store::codex_locate(&session.id, &session.path);
        if !located.is_empty() {
            session.path = located;
        }
    }
    let text = if args.json {
        let listed: Vec<Value> = sessions.iter().map(Session::to_json).collect();
        util::py_json_pretty(&json!({"matched_by": how, "sessions": listed})) + "\n"
    } else if sessions.is_empty() {
        format!("no session matches \"{}\"\n", args.reference)
    } else {
        let mut text = format!(
            "matched by {how}: {}\n{}\n",
            sessions.len(),
            store::format_table(&sessions)
        );
        if let [only] = sessions.as_slice() {
            text.push_str(&format!("path: {}\n", only.path));
        }
        text
    };
    let code = match sessions.len() {
        1 => 0,
        0 => EXIT_NOT_FOUND,
        _ => EXIT_AMBIGUOUS,
    };
    Ok((text, code))
}

fn cmd_list(args: &ListArgs) -> Outcome {
    let tools: Vec<Tool> = args
        .scope
        .tool
        .map_or_else(|| Tool::ALL.to_vec(), |tool| vec![tool]);
    let mut sessions = store::all_sessions(&tools, "", args.scope.all);
    if !args.query.is_empty() {
        let wanted = norm(&args.query);
        sessions.retain(|session| session.matches(&wanted, false));
    }
    if !args.cwd.is_empty() {
        let wanted = args.cwd.to_lowercase();
        sessions.retain(|session| session.cwd.to_lowercase().contains(&wanted));
    }
    if !args.since.is_empty() {
        let since = util::local_midnight(&args.since)
            .ok_or_else(|| ReaderError::new("--since expects YYYY-MM-DD"))?;
        sessions.retain(|session| session.updated >= since);
    }
    store::sort_newest_first(&mut sessions);
    let total = sessions.len();
    if args.limit > 0 {
        sessions.truncate(args.limit);
    }
    let text = if args.json {
        let listed: Vec<Value> = sessions.iter().map(Session::to_json).collect();
        util::py_json_pretty(&Value::Array(listed)) + "\n"
    } else {
        let mut text = if sessions.is_empty() {
            "no sessions match\n".to_string()
        } else {
            store::format_table(&sessions) + "\n"
        };
        if total > sessions.len() {
            text.push_str(&format!(
                "… {} more (raise --limit, or narrow with --query/--cwd/--since/--tool)\n",
                total - sessions.len()
            ));
        }
        text
    };
    Ok((text, 0))
}

fn main() {
    let mut argv: Vec<String> = std::env::args().collect();
    if argv
        .get(1)
        .is_some_and(|first| !COMMANDS.contains(&first.as_str()))
    {
        argv.insert(1, "show".to_string());
    }
    let outcome = match Cli::parse_from(argv).command {
        Command::Show(args) => cmd_show(&args),
        Command::Resolve(args) => cmd_resolve(&args),
        Command::List(args) => cmd_list(&args),
    };
    let code = match outcome {
        Ok((text, code)) => {
            // A closed pipe (`| head`) is not an error worth reporting.
            let _ = std::io::stdout().write_all(text.as_bytes());
            code
        }
        Err(error) => {
            eprintln!("{}", error.message);
            error.code
        }
    };
    std::process::exit(code);
}
