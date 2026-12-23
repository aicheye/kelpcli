//! Replies from an agent in a sandbox. Codex lets the commands it runs write
//! to the worktree and to the temporary folder, but not to the git dir, where
//! the notes are. Such a reply waits in the temporary folder until a kelp
//! outside the sandbox, a hook or a window, moves it to the notes.
use crate::notes::Note;
use serde::{Deserialize, Serialize};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct Waiting {
    /// the notes file it is for
    notes: PathBuf,
    note: Note,
}

/// The folders it may be in. /tmp comes first: `$TMPDIR` can differ between two terminals.
fn dirs() -> Vec<PathBuf> {
    let name = format!("kelp-{}", rustix::process::getuid().as_raw());
    let mut dirs = [PathBuf::from("/tmp"), std::env::temp_dir()].map(|d| d.canonicalize().unwrap_or(d).join(&name)).to_vec();
    dirs.dedup();
    dirs
}

/// Everyone can write to /tmp, so a folder there counts only when it is the
/// user's own and closed to others.
fn is_private(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == rustix::process::getuid().as_raw() && m.mode() & 0o077 == 0)
}

/// Whether `e` says that the notes may not be written here, as in a sandbox.
pub fn is_denied(e: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    e.downcast_ref::<std::io::Error>().is_some_and(|e| matches!(e.kind(), PermissionDenied | ReadOnlyFilesystem))
}

/// Leaves `note` for the notes file `notes`. Returns whether it could.
pub fn leave(notes: &Path, note: &Note) -> bool {
    let Ok(text) = serde_json::to_string(&Waiting { notes: notes.into(), note: note.clone() }) else { return false };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    dirs().iter().any(|d| {
        let _ = std::fs::DirBuilder::new().mode(0o700).create(d);
        // the time comes first in the name: replies are read in the order they were written
        is_private(d) && crate::disk::write_private(&d.join(format!("{now:030}-{}.json", std::process::id())), &text).is_ok()
    })
}

/// What waits for the notes file `notes`, oldest first, with the file each is in.
pub fn waiting(notes: &Path) -> Vec<(PathBuf, Note)> {
    let mut out = vec![];
    for d in dirs().iter().filter(|d| is_private(d)) {
        for f in std::fs::read_dir(d).into_iter().flatten().flatten().map(|f| f.path()) {
            if f.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let Some(w) = std::fs::read_to_string(&f).ok().and_then(|t| serde_json::from_str::<Waiting>(&t).ok()) else { continue };
            // an agent acts on a note by the user, so none comes in this way
            if w.notes == notes && !w.note.is_user() {
                out.push((f, w.note));
            }
        }
    }
    out.sort_by(|a, b| a.0.file_name().cmp(&b.0.file_name()));
    out
}
