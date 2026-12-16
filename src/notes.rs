//! Notes on diff lines, kept in <git dir>/kelp/notes.json so the window and
//! the `kelp note` and `kelp hook` commands share them without a daemon.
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
    /// For a note on the new side: the line before, the line, and the line
    /// after, when the note was added. When the file changes, the note
    /// moves to where these lines are now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchor: Vec<String>,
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
    /// the worktree's top folder, which note paths count from
    root: PathBuf,
}

/// Lines `line - 1` to `line + 1` of `lines` (counting from 1), with ""
/// past either end.
fn around(lines: &[&str], line: u32) -> Vec<String> {
    let at = |i: i64| usize::try_from(i - 1).ok().and_then(|i| lines.get(i)).map_or(String::new(), |l| l.to_string());
    let l = i64::from(line);
    vec![at(l - 1), at(l), at(l + 1)]
}

/// Where the line `anchor` describes is now in `lines`. Each line with the
/// same text scores 2, plus 1 for each neighbour that matches; the note's
/// current line is scored the same way, so a line edited in place keeps
/// its note. The best score wins, then the nearest. Blank lines stay put.
fn find_line(lines: &[&str], line: u32, anchor: &[String]) -> Option<u32> {
    let [before, text, after] = anchor else { return None };
    if text.trim().is_empty() {
        return None;
    }
    // past either end counts as a blank line
    let same = |i: Option<usize>, t: &str| i.and_then(|i| lines.get(i)).map_or("", |l| l.trim()) == t.trim();
    let score = |i: usize| 2 * usize::from(same(Some(i), text)) + usize::from(same(i.checked_sub(1), before)) + usize::from(same(Some(i + 1), after));
    let here = (line as usize).checked_sub(1).filter(|&i| i < lines.len());
    (0..lines.len())
        .filter(|&i| same(Some(i), text) || Some(i) == here)
        .map(|i| (std::cmp::Reverse(score(i)), (i as u32 + 1).abs_diff(line), i as u32 + 1))
        .min()
        .map(|(_, _, n)| n)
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
        let gd = git_dir(dir)?;
        // notes from before the rename to kelp
        if !gd.join("kelp").exists() && gd.join("cuvie").exists() {
            let _ = std::fs::rename(gd.join("cuvie"), gd.join("kelp"));
        }
        let path = gd.join("kelp/notes.json");
        let top = std::process::Command::new("git").arg("-C").arg(dir).args(["rev-parse", "--show-toplevel"]).output()?;
        let root = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
        let mut s = Store { path, notes: vec![], mtime: None, root };
        s.reload()?;
        let _ = s.follow_lines();
        Ok(s)
    }

    /// Outside a git repository there is nowhere to keep notes, so the
    /// store is empty and adding a note fails.
    pub fn open_or_empty(dir: &Path) -> Self {
        Self::open(dir).unwrap_or(Store { path: PathBuf::new(), notes: vec![], mtime: None, root: PathBuf::new() })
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

    /// Moves notes on the new side to where their line is now, after edits
    /// above it, and saves when any changed. Returns whether any did.
    pub fn follow_lines(&mut self) -> Result<bool> {
        let mut files: std::collections::HashMap<String, Option<String>> = Default::default();
        let mut moved = false;
        for n in &mut self.notes {
            if n.side != "new" {
                continue;
            }
            let text = files.entry(n.file.clone()).or_insert_with(|| std::fs::read_to_string(self.root.join(&n.file)).ok());
            let Some(text) = text else { continue };
            let lines: Vec<&str> = text.lines().collect();
            // a note from before notes kept their line's text: start following from here
            if n.anchor.is_empty() {
                n.anchor = around(&lines, n.line);
                moved = true;
                continue;
            }
            if let Some(l) = find_line(&lines, n.line, &n.anchor)
                && l != n.line {
                    n.line = l;
                    n.anchor = around(&lines, l);
                    moved = true;
                }
        }
        if moved {
            self.save()?;
        }
        Ok(moved)
    }

    /// Adds a note; the new id is one more than the highest so far.
    pub fn add(&mut self, mut note: Note) -> Result<String> {
        self.reload()?;
        if note.side == "new" && note.anchor.is_empty()
            && let Ok(text) = std::fs::read_to_string(self.root.join(&note.file)) {
                note.anchor = around(&text.lines().collect::<Vec<_>>(), note.line);
            }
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

#[cfg(test)]
mod tests {
    use super::{around, find_line};

    #[test]
    fn notes_follow_their_line() {
        let before = ["fn a() {", "    x();", "}", "fn b() {", "    y();", "}"];
        let anchor = around(&before, 6); // the "}" closing b
        // two lines added above: the note moves down by two
        let after = ["// new", "// new", "fn a() {", "    x();", "}", "fn b() {", "    y();", "}"];
        assert_eq!(find_line(&after, 6, &anchor), Some(8));
        // the noted line itself changed: the note stays where it is
        let changed = ["fn a() {", "    x();", "}", "fn b() {", "    y();", "} // end"];
        assert_eq!(find_line(&changed, 6, &anchor), Some(6));
        // the noted line moved up past a deleted function
        let moved = ["fn b() {", "    y();", "}"];
        assert_eq!(find_line(&moved, 6, &anchor), Some(3));
        // a blank line is too common to follow
        assert_eq!(find_line(&after, 2, &around(&["a", "", "b"], 2)), None);
    }
}
