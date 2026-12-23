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
    /// the line no longer reads as it did when the note was added: it was
    /// edited or removed. Worked out on load, not saved.
    #[serde(skip)]
    pub stale: bool,
    /// for a note that `kelp pr` made: the address of the review thread it copies
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// how many replies by agents came before its text last changed on GitHub:
    /// they do not answer what is new
    #[serde(default, skip_serializing_if = "is_zero")]
    pub heard: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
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
    let out = crate::git::cmd()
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

/// A file's text as the editor and the diff show it: Latin-1 when it is not UTF-8.
pub fn read(path: &Path) -> Option<String> {
    Some(crate::edit::decode(&std::fs::read(path).ok()?).0)
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        let gd = git_dir(dir)?;
        // notes from before the rename to kelp
        if !gd.join("kelp").exists() && gd.join("cuvie").exists() {
            let _ = std::fs::rename(gd.join("cuvie"), gd.join("kelp"));
        }
        let path = gd.join("kelp/notes.json");
        let top = crate::git::cmd().arg("-C").arg(dir).args(["rev-parse", "--show-toplevel"]).output()?;
        let root = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
        let mut s = Store { path, notes: vec![], mtime: None, root };
        s.reload()?;
        s.collect();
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
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            // taking these for no notes would write over them
            Err(e) => return Err(e).with_context(|| format!("reading {}", self.path.display())),
        };
        self.mark_stale();
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Sets `stale` on notes whose line has other text now. Blank lines
    /// and the old side are not followed, so they are never stale.
    fn mark_stale(&mut self) {
        let mut files: std::collections::HashMap<String, Option<String>> = Default::default();
        for n in &mut self.notes {
            n.stale = false;
            let [_, text, _] = n.anchor.as_slice() else { continue };
            if n.side != "new" || text.trim().is_empty() {
                continue;
            }
            let file = files.entry(n.file.clone()).or_insert_with(|| read(&self.root.join(&n.file)));
            let now = file.as_deref().and_then(|t| t.lines().nth((n.line as usize).saturating_sub(1)));
            n.stale = now.is_none_or(|l| l.trim() != text.trim());
        }
    }

    /// Reloads when another process wrote the file. Returns whether it did.
    pub fn refresh(&mut self) -> Result<bool> {
        let changed = mtime(&self.path) != self.mtime;
        if changed {
            self.reload()?;
        }
        Ok(changed)
    }

    /// Moves replies that wait outside the git dir into the notes; see
    /// outbox.rs. Returns whether there were any.
    pub fn collect(&mut self) -> bool {
        if self.path.as_os_str().is_empty() || crate::outbox::waiting(&self.path).is_empty() {
            return false;
        }
        let _lock = self.lock();
        if self.reload().is_err() {
            return false;
        }
        // read again: another kelp may have moved them while this one waited for the lock
        let waiting = crate::outbox::waiting(&self.path);
        for (_, n) in &waiting {
            // the note it answers may be gone by now
            if n.parent.as_ref().is_none_or(|p| self.notes.iter().any(|x| x.id == *p)) {
                let id = self.next_id();
                self.notes.push(Note { id, ..n.clone() });
            }
        }
        self.mark_stale();
        // in the sandbox they show too, but stay where they are
        if !waiting.is_empty() && self.save().is_ok() {
            for (f, _) in &waiting {
                let _ = std::fs::remove_file(f);
            }
        }
        !waiting.is_empty()
    }

    /// Held while the notes are read, changed and written: an agent's reply that
    /// comes in between from another process would be lost.
    fn lock(&self) -> Option<std::fs::File> {
        if self.path.as_os_str().is_empty() { None } else { crate::disk::lock(&self.path.with_extension("lock")) }
    }

    fn save(&mut self) -> Result<()> {
        if self.path.as_os_str().is_empty() {
            bail!("Notes need a git repository");
        }
        crate::disk::write(&self.path, serde_json::to_string_pretty(&self.notes)?)?;
        self.mtime = mtime(&self.path);
        Ok(())
    }

    /// Moves notes on the new side to where their line is now, after edits
    /// above it, and saves when any changed. Returns whether any did.
    pub fn follow_lines(&mut self) -> Result<bool> {
        // what this window has may be older than the file, and it is written below
        self.refresh()?;
        if self.notes.is_empty() {
            return Ok(false);
        }
        let _lock = self.lock();
        self.refresh()?;
        let mut files: std::collections::HashMap<String, Option<String>> = Default::default();
        let mut moved = false;
        for n in &mut self.notes {
            if n.side != "new" {
                continue;
            }
            let text = files.entry(n.file.clone()).or_insert_with(|| read(&self.root.join(&n.file)));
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
        self.mark_stale();
        if moved {
            self.save()?;
        }
        Ok(moved)
    }

    /// Adds a note; the new id is one more than the highest so far.
    pub fn add(&mut self, mut note: Note) -> Result<String> {
        let _lock = self.lock();
        self.reload()?;
        note.stale = false;
        if note.side == "new" && note.anchor.is_empty()
            && let Some(text) = read(&self.root.join(&note.file)) {
                note.anchor = around(&text.lines().collect::<Vec<_>>(), note.line);
            }
        note.id = self.next_id();
        let id = note.id.clone();
        self.notes.push(note.clone());
        match self.save() {
            Err(e) if !note.is_user() && crate::outbox::is_denied(&e) && crate::outbox::leave(&self.path, &note) => {}
            res => res?,
        }
        Ok(id)
    }

    pub fn reply(&mut self, parent: &str, author: &str, body: &str) -> Result<String> {
        self.reload()?;
        let Some(p) = self.notes.iter().find(|n| n.id == parent).cloned() else { bail!("no note {parent}") };
        // replies hang off the first note of the thread
        let root = p.parent.clone().unwrap_or(p.id.clone());
        self.add(Note { id: String::new(), parent: Some(root), author: author.into(), body: body.into(), stale: false, source: None, heard: 0, ..p })
    }

    /// Adds each of `notes` whose `source` no note has yet; a note that has it
    /// gets the new text. Returns how many were added and how many changed.
    pub fn import(&mut self, notes: Vec<Note>) -> Result<(usize, usize)> {
        let _lock = self.lock();
        self.reload()?;
        let (mut added, mut changed) = (0, 0);
        for mut n in notes {
            if let Some(i) = self.notes.iter().position(|o| o.parent.is_none() && o.source.is_some() && o.source == n.source) {
                if self.notes[i].body != n.body {
                    let heard = self.notes.iter().filter(|r| !r.is_user() && r.parent.as_deref() == Some(&self.notes[i].id)).count();
                    self.notes[i].heard = heard;
                    self.notes[i].body = n.body;
                    changed += 1;
                }
                continue;
            }
            if n.side == "new"
                && let Some(text) = read(&self.root.join(&n.file)) {
                    n.anchor = around(&text.lines().collect::<Vec<_>>(), n.line);
                }
            n.id = self.next_id();
            self.notes.push(n);
            added += 1;
        }
        if added + changed > 0 {
            self.save()?;
        }
        Ok((added, changed))
    }

    /// Removes a note and, for the first note of a thread, its replies.
    /// Returns what it removed, for undo.
    pub fn remove(&mut self, id: &str) -> Result<Vec<Note>> {
        let _lock = self.lock();
        self.reload()?;
        let (gone, kept) = std::mem::take(&mut self.notes).into_iter().partition(|n| n.id == id || n.parent.as_deref() == Some(id));
        self.notes = kept;
        self.save()?;
        Ok(gone)
    }

    fn next_id(&self) -> String {
        let last = self.notes.iter().filter_map(|n| n.id.trim_start_matches('n').parse::<u32>().ok()).max().unwrap_or(0);
        format!("n{}", last + 1)
    }

    /// Puts removed notes back, with the ids they had.
    pub fn restore(&mut self, notes: Vec<Note>) -> Result<()> {
        let _lock = self.lock();
        self.reload()?;
        // an id given to another note since the delete: the note returns under a new id, with its replies
        let mut renamed: Vec<(String, String)> = vec![];
        for mut n in notes {
            if let Some((_, new)) = renamed.iter().find(|(old, _)| n.parent.as_deref() == Some(old)) {
                n.parent = Some(new.clone());
            }
            if self.notes.iter().any(|x| x.id == n.id) {
                let id = self.next_id();
                renamed.push((std::mem::replace(&mut n.id, id.clone()), id));
            }
            self.notes.push(n);
        }
        self.mark_stale();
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
                let answers = self.notes.iter().filter(|r| !r.is_user() && r.parent.as_deref() == Some(root) && pos(&r.id) > pos(&n.id));
                answers.count() <= n.heard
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

    #[test]
    fn a_restored_note_keeps_its_replies_when_its_id_was_given_away() {
        let dir = std::env::temp_dir().join(format!("kelp-notes-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let note = |body: &str, parent: Option<&str>| super::Note {
            id: String::new(),
            file: "a.txt".into(),
            side: "old".into(),
            line: 1,
            body: body.into(),
            author: "user".into(),
            parent: parent.map(String::from),
            anchor: vec![],
            stale: false,
            source: None, heard: 0,
        };
        let mut s = super::Store { path: dir.join("notes.json"), notes: vec![], mtime: None, root: dir.clone() };
        let first = s.add(note("first", None)).unwrap();
        s.add(note("its reply", Some(&first))).unwrap();
        let gone = s.remove(&first).unwrap();
        assert_eq!(gone.len(), 2);
        // the next note takes the id the deleted one had
        assert_eq!(s.add(note("another", None)).unwrap(), first);
        s.restore(gone).unwrap();
        let back = s.notes.iter().find(|n| n.body == "first").unwrap();
        assert_ne!(back.id, first);
        assert_eq!(s.notes.iter().find(|n| n.body == "its reply").unwrap().parent.as_deref(), Some(back.id.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
