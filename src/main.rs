//! Read local Claude Code, Codex and Antigravity sessions as Markdown.
//!
//! This is the compiled counterpart of
//! `skills/session-reader/scripts/session_reader.py`. The two take the same
//! arguments and print the same bytes; `tests/test_session_reader.py` checks
//! that when `SESSION_READER_BIN` points at this binary.

mod error;
mod event;
mod files;
mod json;
mod lines;
mod render;
mod session;
mod store;
mod text;
mod time;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};

use error::{Error, Exit, Result};
use event::Detail;
use files::FileId;
use render::{Document, Selection, TurnRange};
use session::{Row, Tool, sort_newest_first, table};
use store::{Kept, Located, Lookup, Matches, Stores};
use text::{char_len, norm, thousands};

const INLINE_LIMIT: usize = 20000;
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

type Outcome = Result<(String, Exit)>;

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// One file per session, view and content. Ids alone are not enough: Codex
/// ids share their leading characters, and a transcript read by path may have
/// no id. The content hash keeps an earlier copy, and the index printed for
/// it, intact when a session that is still growing is read again.
fn default_output_path(
    located: &Located,
    detail: Detail,
    selection: Selection,
    document: &str,
) -> PathBuf {
    let session = &located.session;
    let safe_id: String = session
        .id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    let suffix = match selection {
        Selection::All => String::new(),
        Selection::Turns(turns) => format!("-turns{turns}"),
        Selection::Tail(tail) => format!("-tail{tail}"),
    };
    let source = files::canonicalize(&located.log).unwrap_or_else(|_| located.log.clone());
    std::env::temp_dir().join("session-reader").join(format!(
        "{}-{safe_id}-{}-{}{suffix}-{}.md",
        session.tool().as_str(),
        text::fnv1a(&source.to_string_lossy()),
        detail.as_str(),
        text::fnv1a(document)
    ))
}

/// The path of `out` with every link followed. Writing only there, and
/// checking that very path, leaves no spelling that is checked as one file and
/// replaces another.
fn destination(out: &Path) -> std::io::Result<PathBuf> {
    let mut path = std::env::current_dir()?.join(out);
    // A link can lead to a link.
    for _ in 0..40 {
        // Not `file_name`, which passes over a final `/` or `/.`.
        let text = path.as_os_str().to_string_lossy();
        let last = text.rsplit(std::path::is_separator).next();
        let (Some(folder), Some(name), false) = (
            path.parent(),
            path.file_name(),
            matches!(last, None | Some("" | "." | "..")),
        ) else {
            return Err(std::io::ErrorKind::IsADirectory.into());
        };
        let place = real_folder(folder)?.join(name);
        // A device is opened by the name it was given.
        let special = fs::metadata(&place).is_ok_and(|meta| !meta.is_file());
        if !place.is_symlink() || special {
            return Ok(place);
        }
        path = place.with_file_name("").join(fs::read_link(&place)?);
    }
    Err(std::io::Error::other("too many links"))
}

/// A folder's path with every link followed. Missing folders are to be made
/// later, so nothing may lead back out of one, as for the system.
fn real_folder(mut folder: &Path) -> std::io::Result<PathBuf> {
    let mut missing = Vec::new();
    while fs::symlink_metadata(folder).is_err() {
        let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) else {
            return Err(std::io::ErrorKind::NotFound.into());
        };
        missing.push(name);
        folder = parent;
    }
    if !folder.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    let mut real = files::canonicalize(folder)?;
    real.extend(missing.into_iter().rev());
    Ok(real)
}

/// Transcripts carry whatever passed through the session, so keep the copy
/// readable by its owner only.
///
/// The text goes to a new file that then takes the name, so nobody reading
/// the old file sees it half-written, and another name of the old file (a
/// hard link) keeps its content. Missing folders are made, and removed again
/// if the writing fails.
fn write_private(path: &Path, text: &str, shared_folder: bool) -> std::io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    let mut made = Vec::new();
    make_folders(folder, &mut made)
        .and_then(|()| write_file(path, folder, text, shared_folder))
        .inspect_err(|_| {
            for folder in made.iter().rev() {
                // Refused when something else has been put there.
                if fs::remove_dir(folder).is_err() {
                    break;
                }
            }
        })
}

/// Make a folder and those above it that are missing, for their owner only,
/// and add each one made to `made`.
fn make_folders<'a>(folder: &'a Path, made: &mut Vec<&'a Path>) -> std::io::Result<()> {
    let missing: Vec<&Path> = folder
        .ancestors()
        .take_while(|folder| fs::symlink_metadata(folder).is_err())
        .collect();
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    for folder in missing.into_iter().rev() {
        match builder.create(folder) {
            Ok(()) => made.push(folder),
            // Made by another process meanwhile.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn write_file(path: &Path, folder: &Path, text: &str, shared_folder: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if shared_folder && fs::metadata(folder)?.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
        }
    }
    #[cfg(not(unix))]
    let _ = shared_folder;
    if fs::metadata(path).is_ok_and(|meta| !meta.is_file()) {
        // A device or a pipe.
        return fs::OpenOptions::new()
            .write(true)
            .open(path)?
            .write_all(text.as_bytes());
    }
    let (mut file, draft) = create_draft(folder)?;
    let written = file.write_all(text.as_bytes());
    drop(file);
    written
        .and_then(|()| fs::rename(&draft, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&draft);
        })
}

/// A new file in `folder` that only its owner can read.
fn create_draft(folder: &Path) -> std::io::Result<(fs::File, PathBuf)> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut attempt = 0;
    loop {
        let draft = folder.join(format!(".session-reader-{}-{attempt}", std::process::id()));
        match options.open(&draft) {
            Ok(file) => return Ok((file, draft)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 1000 => {
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Whether a path, or a folder on the way to it, is kept by a tool.
fn leads_through(path: &Path, kept: &Kept) -> bool {
    let mut path = path.to_path_buf();
    loop {
        if kept.holds(&path) {
            return true;
        }
        if path.ends_with("..") {
            // Back out of the folders before it.
            let Ok(real) = fs::canonicalize(&path) else {
                return false;
            };
            path = real;
        } else if !path.pop() {
            return false;
        }
    }
}

/// Refuse to replace what cannot be made again: a transcript being read, or
/// anything else the tools keep. `place` is the destination of `out`, which
/// is checked by the path it was given as and with the links followed.
fn check_out(out: &Path, place: &Path, sources: &[PathBuf], stores: &Stores) -> Result<()> {
    let existing = FileId::of(place);
    if let Some(source) = sources
        .iter()
        .find(|source| existing.is_some() && FileId::of(source) == existing)
    {
        return Err(Error::OutIsSource(source.clone()));
    }
    if place.exists() && !place.is_dir() {
        let kept = stores.kept();
        if leads_through(&absolute(out), &kept) || leads_through(place, &kept) {
            return Err(Error::OutInStores(out.to_path_buf()));
        }
    }
    Ok(())
}

fn cmd_show(args: &ShowArgs, stores: &Stores) -> Outcome {
    let turns = match args.turns.as_str() {
        "" => None,
        spec => Some(spec.parse::<TurnRange>()?),
    };
    let selection = Selection::new(turns, args.tail);
    let located = stores.resolve_one(&args.reference, args.scope.tool, args.scope.all)?;
    let conversation = stores.read(&located, args.detail)?;
    let document = Document::new(&located, &conversation, args.detail, selection);
    let text = document.text();
    let length = char_len(&text);
    if args.out.is_empty() && (args.stdout || length <= args.inline_limit) {
        return Ok((text, Exit::Done));
    }

    let out = if args.out.is_empty() {
        default_output_path(&located, args.detail, selection, &text)
    } else {
        PathBuf::from(&args.out)
    };
    let cannot_write = |_| Error::CannotWrite(out.clone());
    let place = destination(&out).map_err(cannot_write)?;
    if !args.out.is_empty() {
        check_out(&out, &place, &conversation.sources, stores)?;
    }
    // The default name carries a content hash: a file already there is this
    // document, perhaps being read, and stays as it is.
    let reusable =
        args.out.is_empty() && fs::read(&place).is_ok_and(|existing| existing == text.as_bytes());
    if !reusable {
        write_private(&place, &text, args.out.is_empty()).map_err(cannot_write)?;
    }
    let report = format!(
        "{}\n\nFull transcript ({} chars, {} lines) written to:\n{}\n\n\
         Read the file by line range using the index below, or re-run with --turns A-B / --tail N\n\
         to print a slice here. --detail tools|full adds tool output.\n\n\
         ## Index\n{}\n",
        document.header(),
        thousands(length),
        text.matches('\n').count(),
        absolute(&out).display(),
        document.index()
    );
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
    // the store describes it.
    if let [Lookup::Blocked(folder)] = logs.as_mut_slice() {
        return Err(Error::Unreadable(std::mem::take(folder)));
    }
    let rows: Vec<Row> = sessions
        .iter()
        .zip(&logs)
        .map(|(session, log)| match log {
            Lookup::Found(log) => Row::found(session, log),
            Lookup::Blocked(_) => Row::listed(session),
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
        _ => Exit::Ambiguous,
    };
    Ok((text, exit))
}

fn cmd_list(args: &ListArgs, stores: &Stores) -> Outcome {
    let mut sessions = stores.list(args.scope.tool, args.scope.all);
    if !args.query.is_empty() {
        let wanted = norm(&args.query);
        sessions.retain(|session| session.matches(&wanted, false));
    }
    if !args.cwd.is_empty() {
        let wanted = args.cwd.to_lowercase();
        sessions.retain(|session| session.in_cwd(&wanted));
    }
    if !args.since.is_empty() {
        let since = time::local_midnight(&args.since).ok_or(Error::Since)?;
        sessions.retain(|session| session.updated_or_epoch() >= since);
    }
    sort_newest_first(&mut sessions);
    let total = sessions.len();
    if args.limit > 0 {
        sessions.truncate(args.limit);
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

fn run() -> Outcome {
    let cli = Cli::try_parse_from(arguments()?).unwrap_or_else(|stop| {
        if stop.use_stderr() {
            stop.exit(); // a usage error
        }
        // --help or --version
        std::process::exit(finish(stop.print(), Exit::Done) as i32)
    });
    let stores = Stores::from_env();
    match cli.command {
        Command::Show(args) => cmd_show(&args, &stores),
        Command::Resolve(args) => cmd_resolve(&args, &stores),
        Command::List(args) => cmd_list(&args, &stores),
    }
}

/// The exit code, once what was written to stdout is known to have arrived.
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

fn main() -> ExitCode {
    // Past the limit set by `ulimit -f`, writing then fails like any other.
    // SAFETY: ignoring a signal installs no handler.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
    let exit = match run() {
        Ok((text, exit)) => finish(std::io::stdout().write_all(text.as_bytes()), exit),
        Err(error) => {
            error::complain(&error);
            error.exit()
        }
    };
    exit.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writing_over_a_hard_link_leaves_the_other_name_alone() {
        let folder =
            std::env::temp_dir().join(format!("session-reader-unit-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (original, alias) = (folder.join("original"), folder.join("alias"));
        fs::write(&original, "transcript").unwrap();
        fs::hard_link(&original, &alias).unwrap();
        write_private(&alias, "copy", false).unwrap();
        let contents = [&original, &alias].map(|path| fs::read_to_string(path).unwrap());
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(contents, ["transcript", "copy"]);
    }
}
