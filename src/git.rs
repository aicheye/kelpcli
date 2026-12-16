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

/// Changed lines picked in one file: (hunk, line indexes in the hunk).
pub type LinePick = Vec<(usize, std::collections::HashSet<usize>)>;

impl File {
    /// A patch holding only the lines `keep` of each hunk listed, as
    /// (hunk, line indexes). Other changed lines are left out: an added
    /// line is dropped and a removed one becomes context. With `reverse`
    /// the patch is for `git apply -R`, so the two swap roles.
    pub fn patch_lines(&self, sel: &[(usize, std::collections::HashSet<usize>)], reverse: bool) -> String {
        let (drop, ctx) = if reverse { (b'-', b'+') } else { (b'+', b'-') };
        let mut p = String::new();
        let mut partial = false;
        for (h, keep) in sel {
            let hunk = &self.hunks[*h];
            let mut body = Vec::new();
            let (mut olds, mut news) = (0, 0);
            let mut i = 0;
            let mut last_kept = true;
            for raw in &hunk.raw[1..] {
                if raw.starts_with('\\') {
                    // "\ No newline at end of file" belongs to the line before it
                    if last_kept {
                        body.push(raw.clone());
                    }
                    continue;
                }
                let first = raw.as_bytes().first().copied().unwrap_or(b' ');
                let picked = keep.contains(&i);
                i += 1;
                partial |= !picked && first != b' ';
                let line = match first {
                    b'+' | b'-' if picked => raw.clone(),
                    c if c == drop => {
                        last_kept = false;
                        continue;
                    }
                    c if c == ctx => format!(" {}", &raw[1..]),
                    _ => raw.clone(),
                };
                last_kept = true;
                match line.as_bytes()[0] {
                    b'+' => news += 1,
                    b'-' => olds += 1,
                    _ => (olds, news) = (olds + 1, news + 1),
                }
                body.push(line);
            }
            if !body.iter().any(|l| l.starts_with('+') || l.starts_with('-')) {
                continue;
            }
            let parts: Vec<&str> = hunk.header.split(' ').collect();
            let (o, _) = range_start(parts[1]);
            let (n, _) = range_start(parts[2]);
            // git apply finds the place by context, so the new start can stay as it was
            p += &format!("@@ -{o},{olds} +{n},{news} @@\n");
            for l in body {
                p += &l;
                p.push('\n');
            }
        }
        partial |= sel.len() < self.hunks.len();
        // unstaging part of a new file, or staging part of a deletion,
        // leaves the file in place: the patch is an ordinary change to it
        let (new, gone) = (partial && reverse, partial && !reverse);
        let head = self.head.iter().filter_map(|l| match l.as_str() {
            l if new && l.starts_with("new file mode") => None,
            l if gone && l.starts_with("deleted file mode") => None,
            "--- /dev/null" if new => Some(format!("--- a/{}", self.path)),
            "+++ /dev/null" if gone => Some(format!("+++ b/{}", self.path)),
            l => Some(l.to_string()),
        });
        head.map(|l| l + "\n").collect::<String>() + &p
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

/// Git prints names with accents as octal escapes in quotes unless told not to.
const QUOTE: [&str; 2] = ["-c", "core.quotePath=false"];

/// Undoes git's C-style quoting of a path: "a\tb" or "caf\303\251".
fn unquote(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else { return s.to_string() };
    let (mut out, b) = (Vec::new(), inner.as_bytes());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let c = b[i + 1];
        i += 2;
        out.push(match c {
            b'n' => b'\n',
            b't' => b'\t',
            // three octal digits, the first already read
            b'0'..=b'7' if i + 2 <= b.len() => {
                let v = u8::from_str_radix(std::str::from_utf8(&b[i - 1..i + 2]).unwrap_or("?"), 8).unwrap_or(b'?');
                i += 2;
                v
            }
            other => other,
        });
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Runs git for its effect and fails with git's message.
pub fn run(args: &[&str]) -> Result<()> {
    let out = Command::new("git").args(QUOTE).args(args).output().context("running git")?;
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
    let out = Command::new("git").env("GIT_OPTIONAL_LOCKS", "0").args(QUOTE).args(args).output().context("running git")?;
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
    // -z prints names unquoted, so names with spaces or accents come through
    for path in git(&["ls-files", "-z", "--others", "--exclude-standard"])?.split('\0').filter(|p| !p.is_empty()) {
        files.push(untracked(path));
    }
    Ok(files)
}

/// An untracked file as a diff that adds every line. Built here rather
/// than with `git diff --no-index`, which costs a process per file.
fn untracked(path: &str) -> File {
    untracked_from(path, std::fs::read(path).unwrap_or_default())
}

fn untracked_from(path: &str, bytes: Vec<u8>) -> File {
    let mut f = File {
        path: path.to_string(),
        status: '?',
        hunks: vec![],
        added: 0,
        removed: 0,
        // git's test: a NUL in the first 8000 bytes
        binary: bytes[..bytes.len().min(8000)].contains(&0),
        section: Section::Changes,
        head: vec![
            format!("diff --git a/{path} b/{path}"),
            "new file mode 100644".into(),
            "--- /dev/null".into(),
            format!("+++ b/{path}"),
        ],
    };
    if f.binary || bytes.is_empty() {
        return f;
    }
    let text = String::from_utf8_lossy(&bytes);
    let body = text.strip_suffix('\n').unwrap_or(&text);
    let lines: Vec<Line> = body
        .split('\n')
        .enumerate()
        .map(|(i, l)| Line { kind: Kind::Add, old: None, new: Some(i as u32 + 1), text: l.to_string() })
        .collect();
    let header = format!("@@ -0,0 +1,{} @@", lines.len());
    let mut raw = vec![header.clone()];
    raw.extend(lines.iter().map(|l| format!("+{}", l.text)));
    f.added = lines.len();
    f.hunks.push(Hunk { header, lines, raw });
    f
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
            // names with quotes, tabs or newlines stay quoted: "a/x\ty" "b/x\ty"
            let b = match rest.rsplit_once(" \"b/") {
                Some((_, b)) if rest.ends_with('"') => unquote(&format!("\"{b}")),
                _ => rest.rsplit_once(" b/").map_or(rest, |(_, b)| b).to_string(),
            };
            (b, 'M')
        } else if let Some(rest) = raw.strip_prefix("diff --cc ") {
            // a file with merge conflicts; its combined diff is not shown
            (unquote(rest), 'U')
        } else {
            (String::new(), ' ')
        };
        if !path.is_empty() {
            files.push(File {
                path,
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
        if let Some(path) = entry.get(3..)
            && let Ok(m) = std::fs::metadata(path) {
                fp += &format!("{:?}{}", m.modified().ok(), m.len());
            }
    }
    fp
}

#[cfg(test)]
mod tests {
    use super::Section;
    use std::collections::HashSet;
    use std::path::Path;

    fn git_in(dir: &Path, args: &[&str], stdin: Option<&str>) -> String {
        use std::io::Write;
        let mut c = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(stdin.unwrap_or("").as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into()
    }

    /// The indexes of the lines in hunk 0 whose text is in `texts`.
    fn pick(f: &super::File, texts: &[&str]) -> Vec<(usize, HashSet<usize>)> {
        let l = &f.hunks[0].lines;
        vec![(0, (0..l.len()).filter(|&i| texts.contains(&l[i].text.as_str())).collect())]
    }

    #[test]
    fn stage_and_unstage_lines() {
        let d = std::env::temp_dir().join(format!("kelp-lines-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        git_in(&d, &["init", "-q"], None);
        std::fs::write(d.join("a.txt"), "1\n2\n3\n4\n").unwrap();
        git_in(&d, &["add", "a.txt"], None);
        git_in(&d, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--no-gpg-sign", "-m", "i"], None);
        std::fs::write(d.join("a.txt"), "1\nTWO\n3\nFOUR\n5\n").unwrap();
        // stage only "2" -> "TWO"
        let f = &super::parse(&git_in(&d, &["diff"], None), Section::Changes)[0];
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(f, &["2", "TWO"]), false)));
        assert_eq!(git_in(&d, &["show", ":a.txt"], None), "1\nTWO\n3\n4\n");
        // stage "5" too, then unstage "TWO" again
        let f = &super::parse(&git_in(&d, &["diff"], None), Section::Changes)[0];
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(f, &["5"]), false)));
        assert_eq!(git_in(&d, &["show", ":a.txt"], None), "1\nTWO\n3\n4\n5\n");
        let f = &super::parse(&git_in(&d, &["diff", "--cached"], None), Section::Staged)[0];
        git_in(&d, &["apply", "--cached", "-R"], Some(&f.patch_lines(&pick(f, &["2", "TWO"]), true)));
        assert_eq!(git_in(&d, &["show", ":a.txt"], None), "1\n2\n3\n4\n5\n");
        // a new file: stage two of its three lines
        std::fs::write(d.join("n.txt"), "x\ny\nz\n").unwrap();
        let f = super::untracked_from("n.txt", b"x\ny\nz\n".to_vec());
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(&f, &["x", "z"]), false)));
        assert_eq!(git_in(&d, &["show", ":n.txt"], None), "x\nz\n");
        // unstage one line of the file that is new in the index
        let f = super::parse(&git_in(&d, &["diff", "--cached", "--", "n.txt"], None), Section::Staged).remove(0);
        git_in(&d, &["apply", "--cached", "-R"], Some(&f.patch_lines(&pick(&f, &["z"]), true)));
        assert_eq!(git_in(&d, &["show", ":n.txt"], None), "x\n");
        // an untracked file: discard one of its lines in the working tree
        std::fs::write(d.join("u.txt"), "p\nq\nr\n").unwrap();
        let f = super::untracked_from("u.txt", b"p\nq\nr\n".to_vec());
        git_in(&d, &["apply", "-R"], Some(&f.patch_lines(&pick(&f, &["q"]), true)));
        assert_eq!(std::fs::read_to_string(d.join("u.txt")).unwrap(), "p\nr\n");
        // a deleted file: stage the removal of one line
        git_in(&d, &["add", "a.txt"], None);
        git_in(&d, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--no-gpg-sign", "-m", "2"], None);
        std::fs::remove_file(d.join("a.txt")).unwrap();
        let f = super::parse(&git_in(&d, &["diff", "--", "a.txt"], None), Section::Changes).remove(0);
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(&f, &["1"]), false)));
        assert_eq!(git_in(&d, &["show", ":a.txt"], None), "TWO\n3\nFOUR\n5\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn quoted_paths() {
        assert_eq!(super::unquote(r#""caf\303\251.txt""#), "café.txt");
        assert_eq!(super::unquote(r#""a\tb\"c""#), "a\tb\"c");
        assert_eq!(super::unquote("plain name"), "plain name");
        let diff = "diff --git \"a/x\\ty\" \"b/x\\ty\"\n--- a\n+++ b\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(super::parse(diff, super::Section::Changes)[0].path, "x\ty");
    }
}
