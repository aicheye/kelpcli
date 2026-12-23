//! Which version of each changed file the user has read, kept in
//! <git dir>/kelp/read.json. A file is read when it is folded in Changes. When
//! an agent changes it again, the version read is what "new since you read it"
//! compares with.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// A file's mode and the object git keeps its text in, as `git update-index`
/// takes them: "100644 1222ed7…". `GONE` for a removed file.
type Version = String;

const GONE: &str = "0 0000000000000000000000000000000000000000";

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    read: Version,
    /// the version read before that one, for when the file is unfolded again
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<Version>,
}

#[derive(Default)]
pub struct Read {
    /// empty outside a repository: nothing is kept then
    file: PathBuf,
    /// the top folder, which paths count from
    root: PathBuf,
    all: BTreeMap<String, Entry>,
}

fn run(root: &Path, index: Option<&Path>, args: &[&str], stdin: &[u8]) -> Result<String> {
    let mut c = crate::git::cmd();
    c.current_dir(root).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    let mut child = c.spawn().context("running git")?;
    // on a thread: git answers while it reads, and both pipes can fill up
    let (mut pipe, input) = (child.stdin.take().unwrap(), stdin.to_vec());
    let writer = std::thread::spawn(move || drop(pipe.write_all(&input)));
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        bail!("{}", crate::git::message(&out.stderr, args));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

impl Read {
    /// `notes` is the notes file, which read.json is next to.
    pub fn open(notes: &Path, root: &Path) -> Self {
        if notes.as_os_str().is_empty() {
            return Self::default();
        }
        let mut r = Read { file: notes.with_file_name("read.json"), root: root.to_path_buf(), all: BTreeMap::new() };
        r.refresh();
        r
    }

    /// Takes what is on disk, which another window may have written.
    fn refresh(&mut self) {
        if let Some(all) = std::fs::read_to_string(&self.file).ok().and_then(|t| serde_json::from_str(&t).ok()) {
            self.all = all;
        }
    }

    fn save(&self) -> Result<()> {
        Ok(crate::disk::write(&self.file, serde_json::to_string(&self.all)?)?)
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn has(&self, path: &str) -> bool {
        self.all.contains_key(path)
    }

    /// The version each file has on disk now. `write` stores the texts in git, so they can be compared
    /// later. A folder, such as a repository inside this one, has no version.
    fn versions<'a>(&self, paths: impl Iterator<Item = &'a str>, write: bool) -> Result<HashMap<String, Version>> {
        use std::os::unix::fs::PermissionsExt;
        let store: &[&str] = if write { &["-w"] } else { &[] };
        let (mut out, mut files) = (HashMap::new(), vec![]);
        for p in paths {
            let at = self.root.join(p);
            match std::fs::symlink_metadata(&at) {
                Err(_) => drop(out.insert(p.to_string(), GONE.to_string())),
                // git keeps where a link points as its text
                Ok(m) if m.is_symlink() => {
                    let to = std::fs::read_link(&at)?;
                    let id = run(&self.root, None, &[&["hash-object", "--stdin"], store].concat(), to.as_os_str().as_encoded_bytes())?;
                    out.insert(p.to_string(), format!("120000 {id}"));
                }
                // the list for git has one path on each line
                Ok(m) if m.is_file() && !p.contains('\n') => files.push((p, if m.permissions().mode() & 0o111 != 0 { "100755" } else { "100644" })),
                Ok(_) => {}
            }
        }
        if !files.is_empty() {
            let list: String = files.iter().map(|(p, _)| format!("{p}\n")).collect();
            let ids = run(&self.root, None, &[&["hash-object", "--stdin-paths"], store].concat(), list.as_bytes())?;
            out.extend(files.iter().zip(ids.lines()).map(|((p, mode), id)| (p.to_string(), format!("{mode} {id}"))));
        }
        Ok(out)
    }

    /// Keeps the files as they are now as read.
    pub fn mark(&mut self, paths: &[String]) -> Result<()> {
        if self.file.as_os_str().is_empty() || paths.is_empty() {
            return Ok(());
        }
        let now = self.versions(paths.iter().map(String::as_str), true)?;
        self.refresh();
        for (path, read) in now {
            let had = self.all.get(&path).cloned();
            let before = had.and_then(|h| if h.read == read { h.before } else { Some(h.read) });
            self.all.insert(path, Entry { read, before });
        }
        self.save()
    }

    /// The files are not read after all: the version read before counts again, if there is one.
    pub fn unmark(&mut self, paths: &[String]) -> Result<()> {
        if self.file.as_os_str().is_empty() || paths.is_empty() {
            return Ok(());
        }
        self.refresh();
        for p in paths {
            if let Some(e) = self.all.remove(p)
                && let Some(read) = e.before {
                    self.all.insert(p.clone(), Entry { read, before: None });
                }
        }
        self.save()
    }

    /// Those of `paths` that are on disk as they were read.
    pub fn same<'a>(&self, paths: impl Iterator<Item = &'a str>) -> HashSet<String> {
        let mut now = self.versions(paths.filter(|p| self.has(p)), false).unwrap_or_default();
        now.retain(|p, v| self.all.get(p).is_some_and(|e| e.read == *v));
        now.into_keys().collect()
    }

    /// Forgets the files that are not in `changed` and are as they were read: those were committed.
    /// One that differs stays, for changes that were stashed or committed unread.
    pub fn forget_committed(&mut self, changed: &HashSet<&str>) {
        let done = self.same(self.all.keys().map(String::as_str).filter(|p| !changed.contains(p)));
        if !done.is_empty() {
            self.refresh();
            self.all.retain(|p, _| !done.contains(p));
            let _ = self.save();
        }
    }

    /// Two trees: the last commit with each file read in the version read, and the files as they are now.
    /// What differs between them is not read yet.
    pub fn trees(&self) -> Result<[String; 2]> {
        let now = crate::checkpoints::snapshot_tree(&self.root)?;
        let index = self.file.with_file_name("read-index");
        let git = |args: &[&str], stdin: &[u8]| run(&self.root, Some(&index), args, stdin);
        if git(&["rev-parse", "-q", "--verify", "HEAD"], b"").is_ok() {
            git(&["read-tree", "HEAD"], b"")?;
        } else {
            git(&["read-tree", "--empty"], b"")?;
        }
        // git removes objects nothing points to after some weeks: those files count as not read
        let ids: String = self.all.values().filter_map(|e| Some(format!("{}\n", e.read.split_once(' ')?.1))).collect();
        let known = git(&["cat-file", "--batch-check=%(objectname)"], ids.as_bytes())?;
        let known: HashSet<&str> = known.lines().filter(|l| !l.ends_with(" missing")).collect();
        // in a repository with SHA-256 ids, git wants the zeros of a removed file at that length
        let gone = format!("0 {}", "0".repeat(now.len()));
        let list: String = self
            .all
            .iter()
            .filter(|(_, e)| e.read == GONE || e.read.split_once(' ').is_some_and(|(_, id)| known.contains(id)))
            .map(|(p, e)| format!("{}\t{p}\0", if e.read == GONE { &gone } else { &e.read }))
            .collect();
        git(&["update-index", "--add", "--replace", "-z", "--index-info"], list.as_bytes())?;
        Ok([git(&["write-tree"], b"")?, now])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_changed_after_reading_is_new() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("kelp-read-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let sh = |args: &[&str]| run(&d, None, args, b"").unwrap();
        let put = |name: &str, text: &str| std::fs::write(d.join(name), text).unwrap();
        sh(&["init", "-q"]);
        for f in ["a", "b", "c"] {
            put(f, "one\n");
        }
        sh(&["add", "-A"]);
        sh(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--no-gpg-sign", "-m", "i"]);
        let notes = d.join(".git/kelp/notes.json");
        let mut r = Read::open(&notes, &d);
        let new = |r: &Read| {
            let [a, b] = r.trees().unwrap();
            sh(&["diff", "--name-status", &a, &b])
        };
        // the user reads a, a new file and the removal of c, and not b
        put("a", "one\ntwo\n");
        put("b", "changed\n");
        put("new", "x\n");
        std::fs::remove_file(d.join("c")).unwrap();
        r.mark(&["a", "new", "c"].map(String::from)).unwrap();
        assert_eq!(new(&r), "M\tb");
        // the agent adds a line to a: only that line is new, also after a restart
        put("a", "one\ntwo\nthree\n");
        let mut r = Read::open(&notes, &d);
        assert_eq!(new(&r), "M\ta\nM\tb");
        let [x, y] = r.trees().unwrap();
        assert!(sh(&["diff", "--numstat", &x, &y]).starts_with("1\t0\ta"));
        assert_eq!(r.same(["a", "new", "b"].into_iter()), HashSet::from(["new".to_string()]));
        // read and unread again: the version read first counts
        r.mark(&["a".to_string()]).unwrap();
        assert_eq!(new(&r), "M\tb");
        r.unmark(&["a".to_string()]).unwrap();
        assert_eq!(new(&r), "M\ta\nM\tb");
        // committed as it was read: forgotten. a differs from what was read and stays
        r.forget_committed(&HashSet::new());
        assert!(r.has("a") && !r.has("new"));
        // the user's own index was not touched
        assert_eq!(sh(&["diff", "--cached", "--name-only"]), "");
        let _ = std::fs::remove_dir_all(&d);
    }
}
