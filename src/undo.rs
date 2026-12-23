//! ctrl+z for what kelp does in a repository. Between a step and its undo the
//! agent, the user or a commit may have changed the same files, so each step
//! keeps what it left behind, and undo compares that with what is there now.
use crate::{git, App};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A file as it was on disk: its bytes and mode, or where a link pointed.
#[derive(PartialEq, Clone)]
pub enum Kept {
    File(Vec<u8>, std::fs::Permissions),
    Link(PathBuf),
}

impl Kept {
    pub fn read(path: &str) -> Option<Kept> {
        let m = std::fs::symlink_metadata(path).ok()?;
        if m.file_type().is_symlink() {
            return std::fs::read_link(path).ok().map(Kept::Link);
        }
        Some(Kept::File(std::fs::read(path).ok()?, m.permissions()))
    }

    /// Puts `kept` back at `path`. A link that is there now is removed first:
    /// writing to it would change the file it points to.
    pub fn put_back(path: &str, kept: Option<Kept>) -> Result<()> {
        let link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
        if link || !matches!(kept, Some(Kept::File(..))) {
            let _ = std::fs::remove_file(path);
        }
        match kept {
            Some(Kept::File(bytes, mode)) => {
                crate::disk::save(Path::new(path), &bytes)?;
                std::fs::set_permissions(path, mode)?;
            }
            Some(Kept::Link(to)) => std::os::unix::fs::symlink(to, path)?,
            None => {}
        }
        Ok(())
    }
}

/// The index, and what must be the same for it to be put back.
pub struct Index {
    /// the file itself: a tree would leave out conflicts, sparse folders and
    /// files marked as new. None when there was none yet.
    bytes: Option<Vec<u8>>,
    time: SystemTime,
    head: String,
    /// what is staged after the step
    after: String,
    what: String,
}

pub enum GitUndo {
    /// the index before a stage or unstage
    Index(Index),
    /// a file before and after a discard; None when it does not exist
    File { path: String, before: Option<Kept>, after: Option<Kept>, what: String },
    /// a deleted note and its replies
    Notes(Vec<crate::notes::Note>),
    /// a dropped stash: its commit and its name in the list
    Stash(String, String),
    /// the checkpoint of the files as they were before a restore
    Checkpoint(String),
}

/// Copies of the index are dropped, oldest first, when they take more than this together.
const MOST_INDEX_BYTES: usize = 200 << 20;

fn index_file() -> Result<PathBuf> {
    Ok(git::git(&["rev-parse", "--path-format=absolute", "--git-path", "index"])?.trim_end_matches('\n').into())
}

/// What is staged, conflicts included.
fn staged() -> Result<String> {
    Ok(crate::disk::hash(git::git(&["ls-files", "-s", "-z"])?.as_bytes()))
}

/// The commit, and the merge if one is in progress.
fn head() -> String {
    git::git(&["rev-parse", "-q", "--verify", "HEAD"]).unwrap_or_default() + &git::git(&["rev-parse", "-q", "--verify", "MERGE_HEAD"]).unwrap_or_default()
}

/// Writes the index as git does: under its lock, and in one step. It gets the
/// time it had, which git compares with the times of the files in it.
fn write_index(bytes: Option<&[u8]>, time: SystemTime) -> Result<()> {
    let path = index_file()?;
    let lock = path.with_file_name("index.lock");
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&lock).context("Another git command is using the index. Try again")?;
    let res = (|| {
        let Some(bytes) = bytes else {
            std::fs::remove_file(&path)?;
            return std::fs::remove_file(&lock);
        };
        std::io::Write::write_all(&mut f, bytes)?;
        f.set_modified(time)?;
        std::fs::rename(&lock, &path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&lock);
    }
    Ok(res?)
}

/// `now` with the change from `after` to `before` in it, when the two do not touch.
fn merge(now: &[u8], after: &[u8], before: &[u8]) -> Option<Vec<u8>> {
    let d = crate::disk::state_dir()?.join(format!("merge-{}", std::process::id()));
    let files = [d.join("now"), d.join("after"), d.join("before")];
    let written = files.iter().zip([now, after, before]).all(|(f, b)| crate::disk::write_private(f, b).is_ok());
    let out = written.then(|| git::cmd().args(["merge-file", "-p", "-q"]).args(&files).output().ok()).flatten();
    let _ = std::fs::remove_dir_all(&d);
    out.filter(|o| o.status.success()).map(|o| o.stdout)
}

impl App {
    /// Runs `step`, which changes what is staged, so that ctrl+z can undo it.
    pub fn change_index(&mut self, what: &str, step: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let path = index_file()?;
        let time = std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(SystemTime::now());
        let bytes = std::fs::read(&path).ok();
        let (before, head) = (staged()?, head());
        let res = step(self);
        let after = staged()?;
        // a step that failed may still have changed a part
        if after != before || res.is_ok() {
            self.push_git_undo(GitUndo::Index(Index { bytes, time, head, after, what: what.into() }));
        }
        res
    }

    /// Runs `step`, which changes the file `path`, so that ctrl+z can undo it.
    pub fn change_file(&mut self, path: &str, what: &str, step: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let before = Kept::read(path);
        // a folder, or a file that cannot be read: it could not be put back
        if before.is_none() && std::fs::symlink_metadata(path).is_ok() {
            bail!("{path} cannot be read, so this could not be undone");
        }
        let res = step(self);
        let after = Kept::read(path);
        if after != before {
            self.push_git_undo(GitUndo::File { path: path.into(), before, after, what: what.into() });
        }
        res
    }

    pub fn push_git_undo(&mut self, u: GitUndo) {
        self.git_undos.push((self.state.root.clone(), u));
        self.undo_order.push(true);
        let size = |u: &GitUndo| if let GitUndo::Index(i) = u { i.bytes.as_ref().map_or(0, Vec::len) } else { 0 };
        while self.git_undos.iter().map(|(_, u)| size(u)).sum::<usize>() > MOST_INDEX_BYTES {
            let Some(i) = self.git_undos.iter().position(|(_, u)| size(u) > 0) else { break };
            self.take_git_undo(i);
        }
    }

    pub fn push_undo(&mut self, u: crate::files::Undo) {
        self.undo.push(u);
        self.undo_order.push(false);
    }

    fn take_git_undo(&mut self, i: usize) -> GitUndo {
        if let Some(at) = self.undo_order.iter().enumerate().filter(|(_, git)| **git).nth(i).map(|(at, _)| at) {
            self.undo_order.remove(at);
        }
        self.git_undos.remove(i).1
    }

    /// The newest step that can be undone here: its place in `undo_order`, and
    /// in `git_undos` when it is one of those.
    pub fn next_undo(&self) -> Result<(usize, Option<usize>)> {
        // paths and ids mean something only in the repository of the step
        let here = self.in_git.then_some(&self.state.root);
        let mut i = self.git_undos.len();
        for (at, git) in self.undo_order.iter().enumerate().rev() {
            if !git {
                return Ok((at, None));
            }
            i -= 1;
            if Some(&self.git_undos[i].0) == here {
                return Ok((at, Some(i)));
            }
        }
        match self.git_undos.last() {
            Some((root, _)) => bail!("Nothing to undo here. The last change was in {root}"),
            None => bail!("Nothing to undo"),
        }
    }

    /// Undoes step `i` of `git_undos`. A step that fails stays, so that what
    /// was in the way can be removed and ctrl+z pressed again.
    pub fn git_undo(&mut self, i: usize, confirmed: bool) -> Result<()> {
        if let (false, GitUndo::File { path, before, after, what }) = (confirmed, &self.git_undos[i].1) {
            let now = Kept::read(path);
            if now != *after && !matches!((&now, after, before), (Some(Kept::File(n, _)), Some(Kept::File(a, _)), Some(Kept::File(b, _))) if merge(n, a, b).is_some()) {
                let text = format!("{path} was changed after the {what}. Undo the {what} and lose the newer changes?");
                self.ask(text, crate::actions::Act::Undo);
                return Ok(());
            }
        }
        // this one can never be undone: it goes, and ctrl+z reaches the step before it
        if let GitUndo::Index(old) = &self.git_undos[i].1 {
            let why = if old.head != head() {
                format!("The {} is part of a commit or of another branch by now, so ctrl+z cannot undo it", old.what)
            } else if old.after != staged()? {
                format!("Something else was staged or unstaged after the {}, so ctrl+z cannot undo it", old.what)
            } else {
                String::new()
            };
            if !why.is_empty() {
                self.take_git_undo(i);
                bail!("{why}");
            }
        }
        let what = match &self.git_undos[i].1 {
            GitUndo::Index(old) => {
                write_index(old.bytes.as_deref(), old.time)?;
                old.what.clone()
            }
            GitUndo::File { path, before, after, what } => {
                let now = Kept::read(path);
                let merged = match (&now, after, before) {
                    (Some(Kept::File(n, mode)), Some(Kept::File(a, was)), Some(Kept::File(b, to))) if now != *after => merge(n, a, b).map(|t| Kept::File(t, if mode == was { to.clone() } else { mode.clone() })),
                    _ => None,
                };
                Kept::put_back(path, merged.or(before.clone()))?;
                what.clone()
            }
            GitUndo::Notes(notes) => {
                self.store.restore(notes.clone())?;
                self.diff.set_notes(self.store.notes.clone());
                "deleting the note".into()
            }
            GitUndo::Stash(hash, name) => {
                git::run(&["stash", "store", "-m", name, hash])?;
                "dropping the stash".into()
            }
            GitUndo::Checkpoint(c) => {
                let error = match crate::checkpoints::restore(Path::new("."), c) {
                    Ok(r) => r.error,
                    Err(e) => Some(format!("{e:#}")),
                };
                self.browse.load();
                if let Some(e) = error {
                    bail!("Not all files are back: {e}. ctrl+z tries again");
                }
                "the restore: your files are back".into()
            }
        };
        self.take_git_undo(i);
        self.toast(format!("Undid {what}"), false);
        Ok(())
    }
}
