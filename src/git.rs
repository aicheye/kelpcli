use anyhow::{bail, Context, Result};
use std::io::Write;
use std::process::{Command, Stdio};

/// Where a file's changes sit. `Commit` is any other diff, e.g. a commit.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Section {
    Conflicts,
    Staged,
    Changes,
    Commit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Ctx,
    Add,
    Del,
}

pub struct Line {
    pub kind: Kind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

pub struct Hunk {
    pub header: String,
    pub lines: Vec<Line>,
    /// the hunk as git printed it, for building a patch
    pub raw: Vec<String>,
}

pub struct File {
    pub path: String,
    /// M, A, D, R, or ? for untracked
    pub status: char,
    pub hunks: Vec<Hunk>,
    pub added: usize,
    pub removed: usize,
    pub binary: bool,
    pub section: Section,
    /// the lines from `diff --git` to the first hunk, for building a patch
    pub head: Vec<String>,
}

impl File {
    /// A patch holding only hunk `h`, for `git apply`.
    pub fn patch(&self, h: usize) -> String {
        let mut p = String::new();
        for l in self.head.iter().chain(&self.hunks[h].raw) {
            p.push_str(l);
            p.push('\n');
        }
        p
    }
}

/// Runs `git apply` with `patch` on stdin.
pub fn apply(patch: &str, args: &[&str]) -> Result<()> {
    let mut child = Command::new("git")
        .arg("apply")
        .args(args)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running git apply")?;
    child.stdin.take().unwrap().write_all(patch.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("git apply: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Runs git for its effect and fails with git's message.
pub fn run(args: &[&str]) -> Result<()> {
    let out = Command::new("git").args(args).output().context("running git")?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Runs git and returns stdout. `git diff --no-index` exits 1 when files
/// differ, so only a failure with empty stdout is an error.
pub fn git(args: &[&str]) -> Result<String> {
    // reading must never take the index lock, or a git command the user
    // runs at the same time fails with "index.lock: File exists"
    let out = Command::new("git").env("GIT_OPTIONAL_LOCKS", "0").args(args).output().context("running git")?;
    if !out.status.success() && out.stdout.is_empty() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

const DIFF: [&str; 4] = ["diff", "--no-color", "--no-ext-diff", "-U3"];

/// With no args: staged changes, then unstaged changes and untracked files.
/// Otherwise the args go to `git diff`, e.g. `main` or `abc123^!`.
pub fn load(args: &[String]) -> Result<Vec<File>> {
    if !args.is_empty() {
        let mut cmd: Vec<&str> = DIFF.to_vec();
        cmd.extend(args.iter().map(String::as_str));
        return Ok(parse(&git(&cmd)?, Section::Commit));
    }
    let mut cmd = DIFF.to_vec();
    cmd.push("--cached");
    let mut files = parse(&git(&cmd)?, Section::Staged);
    for mut f in parse(&git(&DIFF)?, Section::Changes) {
        if f.status == 'U' {
            f.section = Section::Conflicts;
            files.insert(0, f);
        } else {
            files.push(f);
        }
    }
    for path in git(&["ls-files", "--others", "--exclude-standard"])?.lines() {
        let mut cmd = DIFF.to_vec();
        cmd.extend(["--no-index", "--", "/dev/null", path]);
        for mut f in parse(&git(&cmd)?, Section::Changes) {
            f.status = '?';
            f.path = path.to_string();
            files.push(f);
        }
    }
    Ok(files)
}

fn range_start(s: &str) -> (u32, u32) {
    let s = &s[1..];
    let mut it = s.split(',');
    let start = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let count = it.next().and_then(|v| v.parse().ok()).unwrap_or(1);
    (start, count)
}

pub fn parse(text: &str, section: Section) -> Vec<File> {
    let mut files: Vec<File> = Vec::new();
    let (mut old, mut new, mut old_left, mut new_left) = (0u32, 0u32, 0u32, 0u32);
    for raw in text.lines() {
        if raw.starts_with("\\ ") {
            if let Some(h) = files.last_mut().and_then(|f| f.hunks.last_mut()) {
                h.raw.push(raw.to_string());
            }
            continue;
        }
        if old_left > 0 || new_left > 0 {
            let Some(f) = files.last_mut() else { continue };
            let Some(h) = f.hunks.last_mut() else { continue };
            h.raw.push(raw.to_string());
            let (kind, body) = match raw.as_bytes().first() {
                Some(b'+') => (Kind::Add, &raw[1..]),
                Some(b'-') => (Kind::Del, &raw[1..]),
                _ => (Kind::Ctx, raw.get(1..).unwrap_or("")),
            };
            let line = match kind {
                Kind::Add => {
                    new += 1;
                    new_left = new_left.saturating_sub(1);
                    f.added += 1;
                    Line { kind, old: None, new: Some(new - 1), text: body.to_string() }
                }
                Kind::Del => {
                    old += 1;
                    old_left = old_left.saturating_sub(1);
                    f.removed += 1;
                    Line { kind, old: Some(old - 1), new: None, text: body.to_string() }
                }
                Kind::Ctx => {
                    old += 1;
                    new += 1;
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                    Line { kind, old: Some(old - 1), new: Some(new - 1), text: body.to_string() }
                }
            };
            h.lines.push(line);
            continue;
        }
        let (path, status) = if let Some(rest) = raw.strip_prefix("diff --git ") {
            (rest.rsplit_once(" b/").map_or(rest, |(_, b)| b), 'M')
        } else if let Some(rest) = raw.strip_prefix("diff --cc ") {
            // a file with merge conflicts; its combined diff is not shown
            (rest, 'U')
        } else {
            ("", ' ')
        };
        if !path.is_empty() {
            files.push(File {
                path: path.to_string(),
                status,
                hunks: vec![],
                added: 0,
                removed: 0,
                binary: false,
                section,
                head: vec![raw.to_string()],
            });
            continue;
        }
        let Some(f) = files.last_mut() else { continue };
        if f.status == 'U' {
            continue;
        }
        if f.hunks.is_empty() && !raw.starts_with("@@") {
            f.head.push(raw.to_string());
        }
        if raw.starts_with("new file mode") {
            f.status = 'A';
        } else if raw.starts_with("deleted file mode") {
            f.status = 'D';
        } else if raw.starts_with("rename to ") {
            f.status = 'R';
        } else if raw.starts_with("Binary files") {
            f.binary = true;
        } else if raw.starts_with("@@") {
            let parts: Vec<&str> = raw.split(' ').collect();
            if parts.len() >= 3 {
                (old, old_left) = range_start(parts[1]);
                (new, new_left) = range_start(parts[2]);
                f.hunks.push(Hunk { header: raw.to_string(), lines: vec![], raw: vec![raw.to_string()] });
            }
        }
    }
    files
}

/// The diff args that show commit `c`. The first commit has no parent, so
/// it is compared with the empty tree.
pub fn commit_args(c: &str) -> Vec<String> {
    if git(&["rev-parse", "-q", "--verify", &format!("{c}^")]).is_ok_and(|s| !s.is_empty()) {
        vec![format!("{c}^!")]
    } else {
        vec![EMPTY_TREE.into(), c.into()]
    }
}

pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Branch, upstream counts and any merge or rebase in progress.
#[derive(Default)]
pub struct RepoState {
    pub root: String,
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub upstream: bool,
    /// "Merging", "Rebasing", "Cherry-picking" or "Reverting"
    pub op: Option<&'static str>,
    pub conflicts: usize,
    pub staged: usize,
    pub changed: usize,
}

pub fn state() -> RepoState {
    let mut st = RepoState { root: git(&["rev-parse", "--show-toplevel"]).unwrap_or_default().trim().into(), ..Default::default() };
    let out = git(&["--no-optional-locks", "status", "--porcelain=v2", "--branch"]).unwrap_or_default();
    for l in out.lines() {
        if let Some(b) = l.strip_prefix("# branch.head ") {
            st.branch = if b == "(detached)" { git(&["rev-parse", "--short", "HEAD"]).unwrap_or_default().trim().to_string() } else { b.into() };
        } else if l.starts_with("# branch.upstream ") {
            st.upstream = true;
        } else if let Some(ab) = l.strip_prefix("# branch.ab ") {
            let mut it = ab.split(' ');
            st.ahead = it.next().and_then(|a| a.trim_start_matches('+').parse().ok()).unwrap_or(0);
            st.behind = it.next().and_then(|b| b.trim_start_matches('-').parse().ok()).unwrap_or(0);
        } else if l.starts_with("u ") {
            st.conflicts += 1;
        } else if l.starts_with("1 ") || l.starts_with("2 ") {
            let xy = l.as_bytes().get(2..4).unwrap_or(b"..");
            st.staged += usize::from(xy[0] != b'.');
            st.changed += usize::from(xy[1] != b'.');
        } else if l.starts_with("? ") {
            st.changed += 1;
        }
    }
    let gd = git(&["rev-parse", "--absolute-git-dir"]).unwrap_or_default();
    let gd = std::path::Path::new(gd.trim());
    st.op = [
        ("MERGE_HEAD", "Merging"),
        ("rebase-merge", "Rebasing"),
        ("rebase-apply", "Rebasing"),
        ("CHERRY_PICK_HEAD", "Cherry-picking"),
        ("REVERT_HEAD", "Reverting"),
    ]
    .into_iter()
    .find(|(f, _)| gd.join(f).exists())
    .map(|(_, name)| name);
    st
}

/// Changes whenever the working tree or index does: git status plus the
/// size and modification time of every changed file.
pub fn fingerprint() -> String {
    let out = git(&["--no-optional-locks", "status", "--porcelain=v1", "-z", "--untracked-files=all"]).unwrap_or_default();
    let mut fp = out.clone();
    for entry in out.split('\0') {
        if let Some(path) = entry.get(3..) {
            if let Ok(m) = std::fs::metadata(path) {
                fp += &format!("{:?}{}", m.modified().ok(), m.len());
            }
        }
    }
    fp
}
