//! Files and folders: where things are, and whether two paths are one file.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use std::{fs, io, thread};

use crate::time::{self, Time};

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

/// When a file was last written; `None` when that cannot be told.
pub fn modified(path: &Path) -> Option<Time> {
    try_modified(path).ok().flatten()
}

pub fn try_modified(path: &Path) -> std::io::Result<Option<Time>> {
    let modified = fs::metadata(path)?.modified()?;
    Ok(modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since_epoch| {
            time::from_nanos(i64::try_from(since_epoch.as_nanos()).unwrap_or(i64::MAX))
        }))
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

pub fn too_many_open_files(error: &io::Error) -> bool {
    match error.raw_os_error() {
        #[cfg(unix)]
        Some(libc::EMFILE | libc::ENFILE) => true,
        #[cfg(windows)]
        Some(4) => true, // ERROR_TOO_MANY_OPEN_FILES
        _ => false,
    }
}

/// Folders a search could not enter, and files it could not open. They turn "not found" into an error,
/// because the fix is access, not a different reference.
#[derive(Debug, Default)]
pub struct Blocked {
    paths: Vec<PathBuf>,
    open_file_limit: Option<PathBuf>,
    gap: bool,
}

impl Blocked {
    pub fn note(&mut self, place: &Path) {
        self.paths.push(place.to_path_buf());
    }

    fn failed(&mut self, place: &Path, error: &io::Error) {
        if too_many_open_files(error) {
            self.open_file_limit = Some(place.to_path_buf());
            self.note(place);
        } else if error.kind() == io::ErrorKind::PermissionDenied {
            self.note(place);
        }
    }

    /// A place that failed because this process had too many files open,
    /// which a later attempt with fewer of them open can get past.
    pub fn open_file_limit(&self) -> Option<&Path> {
        self.open_file_limit.as_deref()
    }

    /// Whether some folder could not be listed in full, for whatever reason:
    /// what is in it may be found by a later attempt.
    pub fn has_gap(&self) -> bool {
        self.gap
    }

    /// The one to report: the first by name.
    pub fn first(&self) -> Option<&Path> {
        self.paths
            .iter()
            .min_by_key(|folder| folder.to_string_lossy())
            .map(PathBuf::as_path)
    }

    /// Each of them once, in the order of their names.
    pub fn folders(&self) -> Vec<&Path> {
        let mut folders: Vec<&Path> = self.paths.iter().map(PathBuf::as_path).collect();
        folders.sort_by_key(|folder| folder.to_string_lossy());
        folders.dedup();
        folders
    }
}

/// `Path::is_file`, except that a folder that may not be entered is noted.
pub fn is_file(path: &Path, blocked: &mut Blocked) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.is_file(),
        Err(error) => {
            blocked.failed(path.parent().unwrap_or(path), &error);
            false
        }
    }
}

/// What two paths of one file have in common, hard links included.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileId(#[cfg(unix)] (u64, u64), #[cfg(not(unix))] PathBuf);

impl FileId {
    #[cfg(unix)]
    pub fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path).ok()?;
        Some(Self((meta.dev(), meta.ino())))
    }

    #[cfg(not(unix))]
    pub fn of(path: &Path) -> Option<Self> {
        fs::canonicalize(path).ok().map(Self)
    }
}

/// The result of `read` for each item, in their order. Opening a file is
/// mostly waiting, so a few threads share many of them. More files are open
/// at a time than one after another: a caller that must not fail for that
/// reads again what `too_many_open_files` stopped.
pub fn read_each<T: Sync, R: Send>(items: &[T], read: impl Fn(&T) -> R + Sync) -> Vec<R> {
    const MAX_READERS: usize = 8;
    /// Fewer are read sooner than a thread starts.
    const WORTH_A_THREAD: usize = 4;

    let read_part = |part: &[T]| part.iter().map(&read).collect::<Vec<_>>();
    let readers = thread::available_parallelism().map_or(1, |n| n.get().min(MAX_READERS));
    let part = items.len().div_ceil(readers).max(WORTH_A_THREAD);
    let mut parts = items.chunks(part);
    let first = parts.next().unwrap_or_default();
    thread::scope(|scope| {
        let read_part = &read_part;
        let jobs: Vec<_> = parts
            .map(|part| {
                let job = thread::Builder::new().spawn_scoped(scope, move || read_part(part));
                (part, job)
            })
            .collect();
        let mut results = read_part(first);
        for (part, job) in jobs {
            results.extend(job.map_or_else(|_| read_part(part), |job| job.join().unwrap()));
        }
        results
    })
}

/// Paths under `base` whose components match `segments` in turn. A folder
/// that may not be listed is noted, not ignored.
pub fn glob(base: &Path, segments: &[&str], blocked: &mut Blocked) -> Vec<PathBuf> {
    let Some((segment, rest)) = segments.split_first() else {
        return vec![base.to_path_buf()];
    };
    let mut found = Vec::new();
    if !segment.contains('*') {
        let next = base.join(segment);
        if next.symlink_metadata().is_ok() {
            found.extend(glob(&next, rest, blocked));
        }
        return found;
    }
    let entries = match fs::read_dir(base) {
        Ok(entries) => entries,
        Err(error) => {
            blocked.failed(base, &error);
            blocked.gap |= match fs::metadata(base) {
                Ok(meta) => meta.is_dir(),
                // Unlike a link to nowhere, what is not there hides nothing.
                Err(_) => !base
                    .symlink_metadata()
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
            };
            return found;
        }
    };
    // Close this directory before descending, including on a sequential retry.
    let paths: Vec<_> = entries
        .filter_map(|entry| {
            blocked.gap |= entry.is_err();
            entry.ok()
        })
        .filter(|entry| wildcard(segment, &entry.file_name().to_string_lossy()))
        .map(|entry| entry.path())
        .collect();
    if rest.is_empty() {
        return paths;
    }
    for path in paths {
        found.extend(glob(&path, rest, blocked));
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
    fn a_folder_that_is_not_there_leaves_no_gap() {
        let root = std::env::temp_dir().join(format!("session-reader-glob-{}", std::process::id()));
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/x.log"), "").unwrap();
        fs::write(root.join("file"), "").unwrap();
        let mut blocked = Blocked::default();
        assert!(glob(&root.join("none"), &["*"], &mut blocked).is_empty());
        let found = glob(&root, &["*", "*.log"], &mut blocked);
        assert_eq!(found, [root.join("a").join("x.log")]);
        assert!(!blocked.has_gap());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("nowhere", root.join("link")).unwrap();
            assert_eq!(glob(&root, &["*", "*.log"], &mut blocked), found);
            assert!(blocked.has_gap() && blocked.first().is_none());
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn results_keep_the_order_of_the_items() {
        for count in [0, 1, 4, 5, 33, 100] {
            let items: Vec<usize> = (0..count).collect();
            let doubled: Vec<usize> = items.iter().map(|item| item * 2).collect();
            assert_eq!(read_each(&items, |item| item * 2), doubled);
        }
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
