//! What `--out` must not replace.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::files::FileId;

/// The places the tools keep their data in: their folders, and wherever
/// their files are when a link or an index leads elsewhere. A link that
/// leads to none of their files protects nothing: a conversation's own files
/// can link to any folder.
#[derive(Default)]
pub struct Kept {
    places: HashSet<FileId>,
    /// Folders already looked at.
    seen: HashSet<PathBuf>,
}

impl Kept {
    pub fn holds(&self, path: &Path) -> bool {
        FileId::of(path).is_some_and(|id| self.places.contains(&id))
    }

    /// A folder a tool keeps its data in.
    pub(super) fn root(&mut self, root: &Path) {
        self.places.extend(FileId::of(root));
    }

    /// A file a tool reads, which is under `root` unless an index names one
    /// elsewhere.
    pub(super) fn file(&mut self, root: &Path, path: &Path) {
        if !path.is_file() {
            return;
        }
        if path.starts_with(root) {
            self.way_to(root, path);
        } else {
            self.places.extend(FileId::of(path));
        }
    }

    /// The links on the way from `root` down to a path, which need not exist.
    pub(super) fn way_to(&mut self, root: &Path, path: &Path) {
        for part in path.ancestors().take_while(|part| *part != root) {
            if !self.seen.insert(part.to_path_buf()) {
                break;
            }
            if part.is_symlink() {
                self.places.extend(FileId::of(part));
            }
        }
    }

    /// The files SQLite keeps beside a database.
    pub(super) fn database(&mut self, database: &Path) {
        let Ok(real) = fs::canonicalize(database) else {
            return;
        };
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut companion = real.clone().into_os_string();
            companion.push(suffix);
            self.places.extend(FileId::of(Path::new(&companion)));
        }
    }
}
