//! Notes on diff lines, kept in <git dir>/cuvie/notes.json so the window and
//! the `cuvie note` and `cuvie hook` commands share them without a daemon.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub file: String,
    /// "new" or "old": which side of the diff `line` counts on
    pub side: String,
    pub line: u32,
    pub body: String,
    /// "user", or the agent's name
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

impl Note {
    pub fn is_user(&self) -> bool {
        self.author == "user"
    }
    pub fn place(&self) -> String {
        let old = if self.side == "old" { " (old side)" } else { "" };
        format!("{}:{}{old}", self.file, self.line)
    }
}

pub struct Store {
    pub path: PathBuf,
    pub notes: Vec<Note>,
    mtime: Option<SystemTime>,
}

/// The git dir of the repo at `dir`, e.g. /repo/.git
pub fn git_dir(dir: &Path) -> Result<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!("{} is not in a git repository", dir.display());
    }
    Ok(PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        let path = git_dir(dir)?.join("cuvie/notes.json");
        let mut s = Store { path, notes: vec![], mtime: None };
        s.reload()?;
        Ok(s)
    }

    /// Outside a git repository there is nowhere to keep notes, so the
    /// store is empty and adding a note fails.
    pub fn open_or_empty(dir: &Path) -> Self {
        Self::open(dir).unwrap_or(Store { path: PathBuf::new(), notes: vec![], mtime: None })
    }

    pub fn reload(&mut self) -> Result<()> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        self.mtime = mtime(&self.path);
        self.notes = match std::fs::read_to_string(&self.path) {
            Ok(t) => serde_json::from_str(&t).with_context(|| format!("reading {}", self.path.display()))?,
            Err(_) => vec![],
        };
        Ok(())
    }

    /// Reloads when another process wrote the file. Returns whether it did.
    pub fn refresh(&mut self) -> Result<bool> {
        if mtime(&self.path) == self.mtime {
            return Ok(false);
        }
        self.reload()?;
        Ok(true)
    }

    fn save(&mut self) -> Result<()> {
        if self.path.as_os_str().is_empty() {
            bail!("Notes need a git repository");
        }
        std::fs::create_dir_all(self.path.parent().unwrap())?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&self.notes)?)?;
        std::fs::rename(&tmp, &self.path)?;
        self.mtime = mtime(&self.path);
        Ok(())
    }

    /// Adds a note; the new id is one more than the highest so far.
    pub fn add(&mut self, mut note: Note) -> Result<String> {
        self.reload()?;
        let next = self.notes.iter().filter_map(|n| n.id.trim_start_matches('n').parse::<u32>().ok()).max().unwrap_or(0) + 1;
        note.id = format!("n{next}");
        let id = note.id.clone();
        self.notes.push(note);
        self.save()?;
        Ok(id)
    }

    pub fn reply(&mut self, parent: &str, author: &str, body: &str) -> Result<String> {
        self.reload()?;
        let Some(p) = self.notes.iter().find(|n| n.id == parent).cloned() else { bail!("no note {parent}") };
        // replies hang off the first note of the thread
        let root = p.parent.clone().unwrap_or(p.id.clone());
        self.add(Note { id: String::new(), parent: Some(root), author: author.into(), body: body.into(), ..p })
    }

    /// Removes a note and, for the first note of a thread, its replies.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.reload()?;
        self.notes.retain(|n| n.id != id && n.parent.as_deref() != Some(id));
        self.save()
    }

    /// User notes that no agent has answered after them in the thread.
    pub fn open_notes(&self) -> Vec<&Note> {
        let pos = |id: &str| self.notes.iter().position(|n| n.id == id).unwrap_or(0);
        self.notes
            .iter()
            .filter(|n| n.is_user())
            .filter(|n| {
                let root = n.parent.as_deref().unwrap_or(&n.id);
                !self.notes.iter().any(|r| {
                    !r.is_user() && r.parent.as_deref() == Some(root) && pos(&r.id) > pos(&n.id)
                })
            })
            .collect()
    }

    /// The text of the note that `n` answers, if `n` is a reply.
    pub fn thread_start(&self, n: &Note) -> Option<&Note> {
        let p = n.parent.as_deref()?;
        self.notes.iter().find(|x| x.id == p)
    }
}
