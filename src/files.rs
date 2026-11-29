//! Files and folders: where things are, and whether two paths are one file.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use crate::error::Error;

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// A folder named by the environment; an empty value counts as unset.
pub fn env_or(name: &str, default: impl FnOnce() -> PathBuf) -> PathBuf {
    match std::env::var_os(name) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => default(),
    }
}

pub fn expand_user(text: &str) -> PathBuf {
    if text == "~" {
        home()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(text)
    }
}

pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    fs::canonicalize(path).map(without_verbatim_prefix)
}

/// Windows resolves a path to its `\\?\` form, which spells it differently
/// from what was typed and takes a device such as `NUL` for an ordinary
/// file name.
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(rest) if rest.get(1..2) == Some(":") => PathBuf::from(rest),
        _ => path,
    }
}

pub fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn mtime(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
        })
}

/// Whether a name matches a pattern whose only wildcard is `*`. As in a
/// shell, a leading dot must be matched by a literal dot in the pattern.
pub fn wildcard(pattern: &str, name: &str) -> bool {
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else {
        return rest.is_empty();
    };
    for part in parts {
        match rest.find(part) {
            Some(found) => rest = &rest[found + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// Folders a search could not enter; they turn "not found" into an error.
static UNREADABLE: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn note_unreadable(folder: &Path) {
    UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(display(folder));
}

/// `Path::is_file`, except that a folder that may not be entered is remembered.
pub fn is_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.is_file(),
        Err(error) => {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                note_unreadable(path.parent().unwrap_or(path));
            }
            false
        }
    }
}

/// What two paths of one file have in common, hard links included.
#[cfg(unix)]
pub type FileId = (u64, u64);

#[cfg(not(unix))]
pub type FileId = PathBuf;

#[cfg(unix)]
pub fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
pub fn file_id(path: &Path) -> Option<FileId> {
    fs::canonicalize(path).ok()
}

/// How many unreadable folders have been met so far.
pub fn unreadable_count() -> usize {
    UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len()
}

/// Nothing matched, but part of the store could not be searched: say so,
/// because the fix is access, not a different reference. `since` is the
/// count from before the search in question.
pub fn unreadable_folder(since: usize) -> Option<Error> {
    let folders = UNREADABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    folders[since..]
        .iter()
        .min()
        .map(|folder| Error::Unreadable(PathBuf::from(folder)))
}

/// Paths under `base` whose components match `segments` in turn. A folder
/// that may not be listed is remembered, not ignored.
pub fn glob(base: &Path, segments: &[&str]) -> Vec<PathBuf> {
    let Some((segment, rest)) = segments.split_first() else {
        return vec![base.to_path_buf()];
    };
    let mut found = Vec::new();
    if !segment.contains('*') {
        let next = base.join(segment);
        if next.symlink_metadata().is_ok() {
            found.extend(glob(&next, rest));
        }
        return found;
    }
    let entries = match fs::read_dir(base) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                note_unreadable(base);
            }
            return found;
        }
    };
    for entry in entries.flatten() {
        if wildcard(segment, &entry.file_name().to_string_lossy()) {
            found.extend(glob(&entry.path(), rest));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_follows_glob_rules() {
        assert!(wildcard(
            "rollout-*-abc*.jsonl*",
            "rollout-2026-01-02T03-04-05-abcdef.jsonl.zst"
        ));
        assert!(wildcard("*.jsonl", "x.jsonl"));
        assert!(!wildcard("*.jsonl", "x.json"));
        assert!(!wildcard("*", ".DS_Store"));
        assert!(wildcard("local_*.json", "local_1.json"));
        assert!(!wildcard("state_*.sqlite", "state_5.sqlite-wal"));
    }

    #[test]
    fn a_drive_loses_the_windows_verbatim_prefix() {
        for (given, expected) in [
            (r"\\?\C:\日本語\a b", r"C:\日本語\a b"),
            (r"\\?\UNC\server\a", r"\\?\UNC\server\a"),
            (r"C:\a", r"C:\a"),
            ("/a/b", "/a/b"),
        ] {
            assert_eq!(
                without_verbatim_prefix(PathBuf::from(given)),
                PathBuf::from(expected)
            );
        }
    }
}
