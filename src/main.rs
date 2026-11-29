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

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};

use parse::Detail;
use render::TurnRange;
use store::{Session, Tool};
use util::{
    EXIT_AMBIGUOUS, EXIT_NOT_FOUND, Identity, ReaderError, Result, char_len, identity, norm,
    thousands,
};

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

/// One file per session, view and content. Ids alone are not enough: Codex
/// ids share their leading characters, and a transcript read by path may have
/// no id. The content hash keeps an earlier copy, and the index printed for
/// it, intact when a session that is still growing is read again.
fn default_output_path(
    session: &Session,
    args: &ShowArgs,
    turns: Option<TurnRange>,
    document: &str,
) -> PathBuf {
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
    let suffix = if let Some(turns) = turns {
        format!("-turns{turns}")
    } else if args.tail > 0 {
        format!("-tail{}", args.tail)
    } else {
        String::new()
    };
    let source = util::canonicalize(Path::new(&session.path))
        .map_or_else(|_| session.path.clone(), |path| util::display(&path));
    std::env::temp_dir().join("session-reader").join(format!(
        "{}-{safe_id}-{}-{}{suffix}-{}.md",
        session.tool.as_str(),
        util::fnv1a(&source),
        args.detail.as_str(),
        util::fnv1a(document)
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
    let mut real = util::canonicalize(folder)?;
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

/// Whether a path, or a folder on the way to it, is one of `places`.
fn leads_through(path: &Path, places: &HashSet<Identity>) -> bool {
    let mut path = path.to_path_buf();
    loop {
        if identity(&path).is_some_and(|found| places.contains(&found)) {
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

/// Whether a file is inside a folder one of the tools keeps its data in, by
/// the path it was given as or with the links followed.
fn in_stores(out: &Path, place: &Path) -> bool {
    let places = store::places();
    leads_through(&absolute(out), &places) || leads_through(place, &places)
}

/// Refuse to replace what cannot be made again: a transcript being read, or
/// anything else the tools keep. `place` is the destination of `out`.
fn check_out(out: &Path, place: &Path, sources: &[PathBuf]) -> Result<()> {
    let existing = identity(place);
    if let Some(source) = sources
        .iter()
        .find(|source| existing.is_some() && identity(source) == existing)
    {
        return Err(ReaderError::new(format!(
            "--out points at the transcript being read ({}); choose another path",
            source.display()
        )));
    }
    if place.exists() && !place.is_dir() && in_stores(out, place) {
        return Err(ReaderError::new(format!(
            "--out points at a file of the session stores ({}); choose another path",
            out.display()
        )));
    }
    Ok(())
}

fn cmd_show(args: &ShowArgs) -> Outcome {
    let turns = match args.turns.as_str() {
        "" => None,
        spec => Some(spec.parse::<TurnRange>()?),
    };
    let session = store::resolve_one(&args.reference, args.scope.tool, args.scope.all)?;
    let render::Document {
        header,
        sections,
        sources,
    } = render::build_document(&session, args.detail, turns, args.tail)?;
    let (document, mut index) = render::assemble(&header, &sections);
    let length = char_len(&document);
    if args.out.is_empty() && (args.stdout || length <= args.inline_limit) {
        return Ok((document, 0));
    }

    let out = if args.out.is_empty() {
        default_output_path(&session, args, turns, &document)
    } else {
        PathBuf::from(&args.out)
    };
    let cannot_write = |_| {
        ReaderError::new(format!(
            "cannot write the transcript to {}; pass --out <writable path>",
            out.display()
        ))
    };
    let place = destination(&out).map_err(cannot_write)?;
    if !args.out.is_empty() {
        check_out(&out, &place, &sources)?;
    }
    // The default name carries a content hash: a file already there is this
    // document, perhaps being read, and stays as it is.
    let reusable = args.out.is_empty()
        && fs::read(&place).is_ok_and(|existing| existing == document.as_bytes());
    if !reusable {
        write_private(&place, &document, args.out.is_empty()).map_err(cannot_write)?;
    }
    let location = format!(
        "Full transcript ({} chars, {} lines) written to:\n{}",
        thousands(length),
        document.matches('\n').count(),
        absolute(&out).display()
    );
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
    if sessions.is_empty()
        && let Some(error) = util::unreadable_folder(0)
    {
        return Err(error);
    }
    store::sort_newest_first(&mut sessions);
    let single = sessions.len() == 1;
    let mut missing = false;
    for session in sessions
        .iter_mut()
        .filter(|session| session.tool == Tool::Codex)
    {
        let mark = util::unreadable_count();
        let located = store::codex_locate(&session.id, &session.path);
        if !located.is_empty() {
            session.path = located;
            continue;
        }
        let blocked = util::unreadable_folder(mark);
        if let Some(error) = blocked {
            if single {
                return Err(error);
            }
            continue;
        }
        missing = true;
        session.path.clear();
        if !session.note.is_empty() {
            session.note.push_str(", ");
        }
        session.note.push_str("missing");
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
        if let [only] = sessions.as_slice()
            && !missing
        {
            text.push_str(&format!("path: {}\n", only.path));
        }
        text
    };
    let code = match sessions.len() {
        1 if !missing => 0,
        1 => EXIT_NOT_FOUND,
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
        sessions.retain(|session| session.in_cwd(&wanted));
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

/// The command line, with the command that may be left out.
fn arguments() -> Result<Vec<String>> {
    let mut given = std::env::args_os();
    // The name this was run by is not the user's to spell.
    let program = given.next().unwrap_or_default();
    let mut argv = vec![program.to_string_lossy().into_owned()];
    for argument in given {
        let argument = argument.into_string();
        argv.push(argument.map_err(|_| ReaderError::new("arguments must be valid UTF-8"))?);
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
        std::process::exit(finish(stop.print(), 0))
    });
    match cli.command {
        Command::Show(args) => cmd_show(&args),
        Command::Resolve(args) => cmd_resolve(&args),
        Command::List(args) => cmd_list(&args),
    }
}

/// The exit code, once what was written to stdout is known to have arrived.
fn finish(written: std::io::Result<()>, code: i32) -> i32 {
    match written.and_then(|()| std::io::stdout().flush()) {
        // A closed pipe (`| head`) is not an error worth reporting.
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
            util::complain("cannot write to stdout");
            util::EXIT_ERROR
        }
        _ => code,
    }
}

fn main() {
    // Past the limit set by `ulimit -f`, writing then fails like any other.
    // SAFETY: ignoring a signal installs no handler.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
    let code = match run() {
        Ok((text, code)) => finish(std::io::stdout().write_all(text.as_bytes()), code),
        Err(error) => {
            util::complain(&error.message);
            error.code
        }
    };
    std::process::exit(code);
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
