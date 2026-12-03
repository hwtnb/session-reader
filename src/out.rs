//! Where a transcript goes when it is not printed: a file, written so that
//! nothing that cannot be made again is replaced.

// Every variant of this crate's enums is named where one is matched, so
// adding a variant shows each place that has to decide about it.
#![warn(clippy::wildcard_enum_match_arm)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::event::Detail;
use crate::files::{self, FileId};
use crate::render::Selection;
use crate::store::{Kept, Located, Stores};
use crate::text::fnv1a;

/// What becomes of a transcript.
#[derive(Debug, PartialEq, Eq)]
pub enum Output {
    /// Only the header and turn index are printed.
    Index,
    /// Written to the file named with `--out`.
    File(PathBuf),
    /// Printed, however long (`--stdout`).
    Print,
    /// Printed when it has at most so many characters, else written to a
    /// file of its own.
    Auto { inline_limit: usize },
}

/// A file a transcript may be written to. There is one only for a path that
/// has had its links followed and, where the user chose it, has been checked
/// against what the tools keep; so what is written is what was checked.
#[derive(Debug)]
pub struct Destination {
    /// As it was asked for.
    given: PathBuf,
    /// With every link followed.
    place: PathBuf,
    kind: Kind,
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Chosen,
    /// Under the temporary folder, which other users may share.
    Own,
}

impl Destination {
    /// The file named with `--out`. It is refused when it is a transcript
    /// the conversation was read from (`sources`) or anything else the tools
    /// keep.
    pub fn chosen(out: PathBuf, sources: &[PathBuf], stores: &Stores) -> Result<Self> {
        let place = destination(&out).map_err(|_| Error::CannotWrite(out.clone()))?;
        check_out(&out, &place, sources, stores)?;
        Ok(Self {
            given: out,
            place,
            kind: Kind::Chosen,
        })
    }

    /// A file of this document's own, named after the session, the view and
    /// the content.
    pub fn own(
        located: &Located,
        detail: Detail,
        selection: Selection,
        document: &str,
    ) -> Result<Self> {
        let out = own_path(located, detail, selection, document);
        let place = destination(&out).map_err(|_| Error::CannotWrite(out.clone()))?;
        Ok(Self {
            given: out,
            place,
            kind: Kind::Own,
        })
    }

    pub fn write(&self, text: &str) -> Result<()> {
        // A file of its own is named by a hash of the content: one already
        // there is this document, perhaps being read, and stays as it is.
        let already_there = self.kind == Kind::Own
            && fs::read(&self.place).is_ok_and(|existing| existing == text.as_bytes());
        if already_there {
            return Ok(());
        }
        write_private(&self.place, text, self.kind == Kind::Own)
            .map_err(|_| Error::CannotWrite(self.given.clone()))
    }

    /// The path to tell the reader, as it was asked for but absolute.
    pub fn path(&self) -> PathBuf {
        absolute(&self.given)
    }
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// One file per session, view and content. Ids alone are not enough: Codex
/// ids share their leading characters, and a transcript read by path may have
/// no id. The content hash keeps an earlier copy, and the index printed for
/// it, intact when a session that is still growing is read again.
fn own_path(located: &Located, detail: Detail, selection: Selection, document: &str) -> PathBuf {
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
        fnv1a(&source.to_string_lossy()),
        detail.as_str(),
        fnv1a(document)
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
