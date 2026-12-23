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
    /// untracked and too large to read here
    pub large: bool,
    pub section: Section,
    /// the lines from `diff --git` to the first hunk, for building a patch
    pub head: Vec<String>,
}

impl File {
    /// The name a renamed file had before.
    pub fn renamed_from(&self) -> Option<String> {
        let old = self.head.iter().find_map(|l| l.strip_prefix("rename from "))?;
        Some(if old.starts_with('"') { unquote(old) } else { old.to_string() })
    }

    /// Another repository in this one: the change is the commit it is on.
    pub fn submodule(&self) -> bool {
        self.head.iter().any(|l| (l.starts_with("index ") || l.contains(" mode ")) && l.ends_with(" 160000"))
    }

    /// A conflict over a file that one side deleted.
    pub fn half_deleted(&self) -> bool {
        self.head.first().is_some_and(|l| l.starts_with("* Unmerged path "))
    }

    /// The object git keeps the old side's text in. None for a new file.
    pub fn old_blob(&self) -> Option<&str> {
        let ids = self.head.iter().find_map(|l| l.strip_prefix("index "))?;
        ids.split("..").next().filter(|id| id.chars().any(|c| c != '0'))
    }

    /// A patch holding only hunk `h`, for `git apply`, or `git apply -R`
    /// with `reverse`.
    pub fn patch(&self, h: usize, reverse: bool) -> String {
        let hunk = &self.hunks[h];
        let parts: Vec<&str> = hunk.header.split(' ').collect();
        let place = hunk_header(&hunk.header, range_start(parts[1]).1, range_start(parts[2]).1, reverse, &mut 0);
        let mut p = String::new();
        let part = self.hunks.len() > 1;
        for l in self.head_for(reverse).iter().filter(|l| !(part && is_mode(l))).chain([&place]).chain(&hunk.raw[1..]) {
            p.push_str(l);
            p.push('\n');
        }
        p
    }

    /// The patch head. For `git apply -R` on a renamed file it names only the
    /// new path: with the rename lines, undoing one hunk undoes the rename too.
    fn head_for(&self, reverse: bool) -> Vec<String> {
        let plus = self.head.iter().find(|l| l.starts_with("+++ "));
        let (true, Some(plus)) = (reverse && self.renamed_from().is_some(), plus) else { return self.head.clone() };
        let b = &plus[4..];
        // git quotes a path with special characters: "b/na\303\257ve.txt"
        let a = match b.strip_prefix("\"b/") {
            Some(rest) => format!("\"a/{rest}"),
            None => format!("a/{}", b.strip_prefix("b/").unwrap_or(b)),
        };
        vec![format!("diff --git {a} {b}"), format!("--- {a}"), plus.clone()]
    }
}

/// A line that changes the file's mode, which is no part of a single hunk.
fn is_mode(l: &str) -> bool {
    l.starts_with("old mode ") || l.starts_with("new mode ")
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
        let mut shift = 0;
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
                match line.as_bytes().first() {
                    Some(b'+') => news += 1,
                    Some(b'-') => olds += 1,
                    _ => (olds, news) = (olds + 1, news + 1),
                }
                body.push(line);
            }
            // "\ No newline at end of file" is valid only after the last line of its side.
            // Where picked lines follow it, the line before it is written with its line break.
            let mut k = 1;
            while k < body.len() {
                let sign = |l: &String| l.as_bytes().first().copied().unwrap_or(b' ');
                let after = |signs: &[u8]| body[k + 1..].iter().any(|l| signs.contains(&sign(l)));
                let fix = match (body[k].starts_with('\\'), sign(&body[k - 1])) {
                    (true, b' ') if after(b"+") => 1,
                    (true, b'-') if after(b" -") => 2,
                    (true, b'+') if after(b" +") => 2,
                    _ => 0,
                };
                if fix == 1 {
                    let text = body[k - 1][1..].to_string();
                    body[k - 1] = format!("-{text}");
                    body.insert(k + 1, format!("+{text}"));
                } else if fix == 2 {
                    body.remove(k);
                    continue;
                }
                k += 1;
            }
            if !body.iter().any(|l| l.starts_with('+') || l.starts_with('-')) {
                continue;
            }
            p += &hunk_header(&hunk.header, olds, news, reverse, &mut shift);
            p.push('\n');
            for l in body {
                p += &l;
                p.push('\n');
            }
        }
        partial |= sel.len() < self.hunks.len();
        // unstaging part of a new file, or staging part of a deletion,
        // leaves the file in place: the patch is an ordinary change to it
        let (new, gone) = (partial && reverse, partial && !reverse);
        let head = self.head_for(reverse);
        let head = head.iter().filter_map(|l| match l.as_str() {
            l if partial && is_mode(l) => None,
            l if new && l.starts_with("new file mode") => None,
            l if gone && l.starts_with("deleted file mode") => None,
            "--- /dev/null" if new => Some(format!("--- {}", quote("a", &self.path))),
            "+++ /dev/null" if gone => Some(format!("+++ {}", quote("b", &self.path))),
            l => Some(l.to_string()),
        });
        head.map(|l| l + "\n").collect::<String>() + &p
    }
}

/// Search results: path from the searched folder, line number, the line.
pub type Hits = Vec<(String, usize, String)>;

/// Lines under `dir` that hold `text`, and whether there are more than
/// `limit`. A capital in `text` makes the case count.
pub fn search(dir: &std::path::Path, text: &str, repo: bool, limit: usize) -> Result<(Hits, bool)> {
    use std::io::{BufRead, Read};
    // git grep also reads untracked files and leaves out ignored ones
    let mut cmd = if repo { cmd() } else { Command::new("grep") };
    if repo {
        cmd.args(["-c", "grep.column=false", "-c", "grep.fullName=false", "grep", "-n", "-I", "--untracked", "--no-color", "-z", "-F"]);
    } else {
        cmd.args(["-rnIsF", "--null", "--exclude-dir=.git"]);
    }
    if !text.chars().any(char::is_uppercase) {
        cmd.arg("-i");
    }
    cmd.args(["-e", text]);
    if !repo {
        cmd.arg(".");
    }
    let mut child = cmd.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("running the search")?;
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    let (mut hits, mut more, mut line) = (vec![], false, vec![]);
    while out.read_until(b'\n', &mut line)? > 0 {
        if hits.len() == limit {
            more = true;
            break;
        }
        // git prints path NUL number NUL text; grep prints path NUL number ':' text
        let (path, rest) = line.split_at(line.iter().position(|b| *b == 0).unwrap_or(0));
        let rest = rest.get(1..).unwrap_or_default();
        let cut = rest.iter().position(|b| *b == 0 || *b == b':').unwrap_or(rest.len());
        if let Ok(n) = String::from_utf8_lossy(&rest[..cut]).parse::<usize>() {
            let shown = String::from_utf8_lossy(rest.get(cut + 1..).unwrap_or_default());
            let path = String::from_utf8_lossy(path);
            hits.push((path.trim_start_matches("./").to_string(), n, shown.trim().chars().take(300).collect()));
        }
        line.clear();
    }
    // enough is read: the rest of the output is not waited for
    let _ = child.kill();
    let mut err = String::new();
    let _ = child.stderr.take().unwrap().read_to_string(&mut err);
    let status = child.wait()?;
    // 1 means no match; anything above is an error such as a bad folder
    if hits.is_empty() && status.code().is_some_and(|c| c > 1) {
        bail!("{}", message(err.as_bytes(), &["grep"]));
    }
    Ok((hits, more))
}

/// Runs `git apply` with `patch` on stdin.
pub fn apply(patch: &str, args: &[&str]) -> Result<()> {
    let mut child = cmd()
        // the user's settings may refuse a patch over its spaces, or change them
        .args(["-c", "apply.whitespace=nowarn", "-c", "apply.ignoreWhitespace=no", "apply"])
        .args(args)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running git apply")?;
    child.stdin.take().unwrap().write_all(&bytes(patch))?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("{}", message(&out.stderr, &["apply"]));
    }
    Ok(())
}

const HELD: std::ops::RangeInclusive<char> = '\u{f780}'..='\u{f7ff}';

fn held(b: u8) -> char {
    char::from_u32(0xF700 + b as u32).unwrap_or('?')
}

/// Bytes as text that `bytes` turns back into the same bytes, so a patch for a file
/// that is not UTF-8 stays exact. Such a byte becomes one character of U+F780 to U+F7FF.
pub fn text(b: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(b)
        && !s.contains(|c| HELD.contains(&c)) {
            return s.to_string();
        }
    let mut out = String::with_capacity(b.len());
    for chunk in b.utf8_chunks() {
        for c in chunk.valid().chars() {
            if HELD.contains(&c) {
                // a real character of that range is kept as its three bytes
                out.extend(c.encode_utf8(&mut [0; 4]).bytes().map(held));
            } else {
                out.push(c);
            }
        }
        out.extend(chunk.invalid().iter().copied().map(held));
    }
    out
}

/// The bytes that `text` read.
pub fn bytes(t: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(t.len());
    for c in t.chars() {
        if HELD.contains(&c) {
            out.push((c as u32 - 0xF700) as u8);
        } else {
            out.extend(c.encode_utf8(&mut [0; 4]).bytes());
        }
    }
    out
}

/// A line from `text` for the screen: a byte that is not UTF-8 shows as its Latin-1 character.
fn latin(t: &str) -> String {
    t.chars().map(|c| if HELD.contains(&c) { (c as u32 - 0xF700) as u8 as char } else { c }).collect()
}

/// Every git process kelp starts. Its messages are read here, so they must be
/// in English whatever the user's language is: `LANGUAGE` picks that and,
/// unlike `LC_ALL`, leaves the character set alone.
pub fn cmd() -> Command {
    let mut c = Command::new("git");
    c.env("LANGUAGE", "en");
    c
}

/// Git prints names with accents as octal escapes in quotes unless told not to.
const QUOTE: [&str; 2] = ["-c", "core.quotePath=false"];

/// Git reads the path `[id].tsx` as a pattern that also names `i.tsx`. Paths from
/// kelp are names of files, so with a `--` in `args` this turns patterns off.
fn literal(args: &[&str]) -> &'static [&'static str] {
    if args.contains(&"--") { &["--literal-pathspecs"] } else { &[] }
}

/// Settings of the user that change output kelp reads.
const READ: [&str; 6] = ["-c", "color.ui=false", "-c", "column.ui=never", "-c", "log.showSignature=false"];

/// The arguments given to `kelp diff`. Its paths may be patterns.
pub static TYPED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// `side`/`path` as a patch names it: quoted when a character in it needs that.
fn quote(side: &str, path: &str) -> String {
    if !path.contains(|c: char| c.is_ascii_control() || c == '"' || c == '\\') {
        return format!("{side}/{path}");
    }
    let body: String = path.chars().map(|c| if c.is_ascii_control() { format!("\\{:03o}", c as u32) } else if c == '"' || c == '\\' { format!("\\{c}") } else { c.to_string() }).collect();
    format!("\"{side}/{body}\"")
}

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
            b'r' => b'\r',
            b'a' => 7,
            b'b' => 8,
            b'v' => 11,
            b'f' => 12,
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

/// Line `line` of git's output as a toast sentence: no `fatal:` in front, single
/// spaces, a capital first, and the file names listed under a line ending in a colon.
pub fn sentence(text: &str, line: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let Some(l) = lines.get(line) else { return String::new() };
    let l = ["fatal: ", "error: ", "hint: "].iter().fold(l.trim(), |l, p| l.trim_start_matches(p));
    let mut out = l.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.ends_with(':') {
        let names: Vec<&str> = lines[line + 1..].iter().take_while(|n| n.starts_with([' ', '\t'])).map(|n| n.trim()).collect();
        let more = if names.len() > 3 { format!(" and {} more", names.len() - 3) } else { String::new() };
        out = format!("{out} {}{more}", names[..names.len().min(3)].join(", "));
    }
    let mut c = out.trim_end().chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// The line of git's output that says what went wrong.
pub fn error_line(text: &str) -> Option<usize> {
    text.lines().position(|l| ["error:", "fatal:", "CONFLICT"].iter().any(|p| l.trim_start().starts_with(p)))
}

/// Git's error output as one sentence: the first `fatal:` or `error:`
/// line, else the first line that is not a hint.
pub fn message(stderr: &[u8], args: &[&str]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let first = || text.lines().position(|l| !l.trim().is_empty() && !l.trim_start().starts_with("hint:"));
    match error_line(&text).or_else(first) {
        Some(i) => sentence(&text, i),
        None => format!("git {} failed", args.first().unwrap_or(&"")),
    }
}

/// Runs git for its effect and fails with git's message.
pub fn run(args: &[&str]) -> Result<()> {
    let out = cmd().args(literal(args)).args(QUOTE).args(args).output().context("running git")?;
    if !out.status.success() {
        bail!("{}", message(&out.stderr, args));
    }
    Ok(())
}

/// Whether `path` has staged changes, so that s unstages it. One with a
/// conflict is listed as changed too, but s marks it resolved.
pub fn is_staged(path: &str) -> Result<bool> {
    if !git(&["ls-files", "-u", "--", path])?.is_empty() {
        return Ok(false);
    }
    Ok(!git(&["diff", "--cached", "--name-only", "--", path])?.trim().is_empty())
}

/// Unstages the file or folder `path`. A renamed file has two names in the
/// index: with only the new one put back, the next commit would delete it.
pub fn unstage(path: &str) -> Result<()> {
    let top = std::env::current_dir()?;
    let p = std::path::Path::new(path);
    let p = p.strip_prefix(&top).unwrap_or(p);
    let renames = git(&["diff", "--cached", "--name-status", "--no-relative", "--diff-filter=R", "-M", "-z"])?;
    let mut parts = renames.split('\0');
    let mut args = vec!["reset", "-q", "--", path];
    while let (Some(_), Some(old), Some(new)) = (parts.next(), parts.next(), parts.next()) {
        if std::path::Path::new(new).starts_with(p) {
            args.push(old);
        }
    }
    // reset and not restore, which needs a first commit
    run(&args)
}

/// Runs git and returns stdout. `git diff --no-index` exits 1 when files
/// differ, so only a failure with empty stdout is an error.
pub fn git(args: &[&str]) -> Result<String> {
    // reading must never take the index lock, or a git command the user
    // runs at the same time fails with "index.lock: File exists"
    let out = cmd().env("GIT_OPTIONAL_LOCKS", "0").args(literal(args)).args(QUOTE).args(READ).args(args).output().context("running git")?;
    if !out.status.success() && out.stdout.is_empty() {
        bail!("{}", message(&out.stderr, args));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `git` for a diff: bytes that are not UTF-8 are kept (see `text`).
fn diff(args: &[&str]) -> Result<String> {
    let typed = TYPED.get().is_some_and(|t| args.iter().skip(args.len().saturating_sub(t.len())).eq(t.iter()));
    let plain = if typed { &[] } else { literal(args) };
    let out = cmd().env("GIT_OPTIONAL_LOCKS", "0").args(plain).args(QUOTE).args(READ).args(args).output().context("running git")?;
    if !out.status.success() && out.stdout.is_empty() {
        bail!("{}", message(&out.stderr, args));
    }
    Ok(text(&out.stdout))
}

/// The lines of the object `id`, as a diff shows them.
pub fn blob(id: &str) -> Result<Vec<String>> {
    let out = cmd().args(["cat-file", "blob", id]).output().context("running git")?;
    if !out.status.success() {
        bail!("{}", message(&out.stderr, &["cat-file"]));
    }
    Ok(text(&out.stdout).split_terminator('\n').map(|l| latin(l.strip_suffix('\r').unwrap_or(l))).collect())
}

/// The user's `diff.*` settings can change each of these, and patches are built
/// from the output: with a textconv it is not even the text of the file.
const DIFF: [&str; 11] =
    ["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--no-relative", "--src-prefix=a/", "--dst-prefix=b/", "--submodule=short", "--inter-hunk-context=0", "-M", "-U3"];

/// Whether diffs leave out changes that are only spaces or tabs (`git diff -w`).
pub static HIDE_SPACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The files of `git diff <args>`. With whitespace hidden, git leaves out a file whose
/// changes are all whitespace: it is listed here without hunks, so it stays in view.
fn read(args: &[&str], section: Section) -> Result<Vec<File>> {
    let mut cmd = DIFF.to_vec();
    cmd.extend(args);
    let all = parse(&diff(&cmd)?, section);
    if !HIDE_SPACE.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(all);
    }
    cmd.insert(DIFF.len(), "-w");
    let mut shown: std::collections::HashMap<String, File> = parse(&diff(&cmd)?, section).into_iter().map(|f| (f.path.clone(), f)).collect();
    let blank = |mut f: File| {
        f.hunks.clear();
        f
    };
    Ok(all.into_iter().map(|f| shown.remove(&f.path).unwrap_or_else(|| blank(f))).collect())
}

/// With no args: staged changes, then unstaged changes and untracked files.
/// Otherwise the args go to `git diff`, e.g. `main` or `abc123^!`.
pub fn load(args: &[String]) -> Result<Vec<File>> {
    if !args.is_empty() {
        // a merge commit shows what it brought into its branch: the diff from its
        // first parent. `X^!` alone gives git's combined diff, which is not shown.
        let merge = match args {
            [one] => one.strip_suffix("^!").filter(|c| run(&["rev-parse", "--verify", "-q", &format!("{c}^2")]).is_ok()),
            _ => None,
        };
        let pair = merge.map(|c| [format!("{c}^1"), c.to_string()]);
        let range: Vec<&str> = match &pair {
            Some(p) => p.iter().map(String::as_str).collect(),
            None => args.iter().map(String::as_str).collect(),
        };
        let mut files = read(&range, Section::Commit)?;
        // a stash keeps untracked files in a third parent, which the diff above leaves out
        if let [_, stash] = args
            && stash.starts_with("stash@")
            && run(&["rev-parse", "--verify", "-q", &format!("{stash}^3")]).is_ok()
        {
            let (empty, third) = (empty_tree(), format!("{stash}^3"));
            files.extend(read(&[empty.as_str(), third.as_str()], Section::Commit)?);
        }
        return Ok(files);
    }
    let (staged, changes, new) = std::thread::scope(|s| {
        let staged = s.spawn(|| read(&["--cached"], Section::Staged));
        // -z prints names unquoted, so names with spaces or accents come through
        let new = s.spawn(|| git(&["ls-files", "-z", "--others", "--exclude-standard"]));
        let changes = read(&[], Section::Changes);
        (staged.join().unwrap(), changes, new.join().unwrap())
    });
    let mut files = staged?;
    for mut f in changes? {
        if f.status == 'U' {
            f.section = Section::Conflicts;
            files.insert(0, f);
        } else {
            files.push(f);
        }
    }
    for path in new?.split('\0').filter(|p| !p.is_empty()) {
        files.push(untracked(path));
    }
    Ok(files)
}

/// An untracked file as a diff that adds every line. Built here rather
/// than with `git diff --no-index`, which costs a process per file.
fn untracked(path: &str) -> File {
    use std::os::unix::fs::PermissionsExt;
    let Ok(m) = std::fs::symlink_metadata(path) else { return untracked_from(path, "100644", vec![]) };
    if m.is_symlink() {
        // git keeps where a link points as its text; what is there may be a device or another folder
        let to = std::fs::read_link(path).unwrap_or_default();
        return untracked_from(path, "120000", to.into_os_string().into_encoded_bytes());
    }
    let mode = if m.permissions().mode() & 0o111 != 0 { "100755" } else { "100644" };
    if m.is_file() && m.len() > MAX_SHOWN {
        return File { large: true, ..untracked_from(path, mode, vec![]) };
    }
    let bytes = if m.is_file() { std::fs::read(path).unwrap_or_default() } else { vec![] };
    untracked_from(path, mode, bytes)
}

/// An untracked file over this many bytes is listed without its text: a log or
/// a dataset would be read whole on every reload.
const MAX_SHOWN: u64 = 20 << 20;

fn untracked_from(path: &str, mode: &str, bytes: Vec<u8>) -> File {
    let mut f = File {
        path: path.to_string(),
        status: '?',
        hunks: vec![],
        added: 0,
        removed: 0,
        // git's test: a NUL in the first 8000 bytes
        binary: bytes[..bytes.len().min(8000)].contains(&0),
        large: false,
        section: Section::Changes,
        head: vec![
            format!("diff --git {} {}", quote("a", path), quote("b", path)),
            format!("new file mode {mode}"),
            "--- /dev/null".into(),
            format!("+++ {}", quote("b", path)),
        ],
    };
    if f.binary || bytes.is_empty() {
        return f;
    }
    let text = text(&bytes);
    let body = text.strip_suffix('\n').unwrap_or(&text);
    // the text shown has no carriage return; the patch lines keep it
    let lines: Vec<Line> = body
        .split('\n')
        .enumerate()
        .map(|(i, l)| Line { kind: Kind::Add, old: None, new: Some(i as u32 + 1), text: latin(l.strip_suffix('\r').unwrap_or(l)) })
        .collect();
    let header = format!("@@ -0,0 +1,{} @@", lines.len());
    let mut raw = vec![header.clone()];
    raw.extend(body.split('\n').map(|l| format!("+{l}")));
    if !text.ends_with('\n') {
        raw.push("\\ No newline at end of file".into());
    }
    f.added = lines.len();
    f.hunks.push(Hunk { header, lines, raw });
    f
}

/// The header of a hunk in a patch that may leave out hunks or lines before it.
/// `git apply` looks for a hunk first at its start on the side it writes, so
/// in a file that repeats itself a wrong start there changes another copy.
/// `shift` is how many lines the hunks before it in the patch add on that side.
fn hunk_header(header: &str, olds: u32, news: u32, reverse: bool, shift: &mut i64) -> String {
    let parts: Vec<&str> = header.split(' ').collect();
    // the side the patch is applied to keeps its start; an empty range names the line before it
    let (from, had, made) = if reverse { (parts[2], news, olds) } else { (parts[1], olds, news) };
    let from = range_start(from).0;
    let before = from as i64 - (had > 0) as i64;
    let to = before + *shift + (made > 0) as i64;
    *shift += made as i64 - had as i64;
    let (o, n) = if reverse { (to, from as i64) } else { (from as i64, to) };
    format!("@@ -{o},{olds} +{n},{news} @@")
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
    // split at \n only: `lines` would drop the \r of a CRLF file, and a
    // patch built from such lines does not apply
    for raw in text.split_terminator('\n') {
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
            let shown = raw.strip_suffix('\r').unwrap_or(raw);
            let (kind, body) = match shown.as_bytes().first() {
                Some(b'+') => (Kind::Add, &shown[1..]),
                Some(b'-') => (Kind::Del, &shown[1..]),
                _ => (Kind::Ctx, shown.get(1..).unwrap_or("")),
            };
            let line = match kind {
                Kind::Add => {
                    new += 1;
                    new_left = new_left.saturating_sub(1);
                    f.added += 1;
                    Line { kind, old: None, new: Some(new - 1), text: latin(body) }
                }
                Kind::Del => {
                    old += 1;
                    old_left = old_left.saturating_sub(1);
                    f.removed += 1;
                    Line { kind, old: Some(old - 1), new: None, text: latin(body) }
                }
                Kind::Ctx => {
                    old += 1;
                    new += 1;
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                    Line { kind, old: Some(old - 1), new: Some(new - 1), text: latin(body) }
                }
            };
            h.lines.push(line);
            continue;
        }
        let (path, status) = if let Some(rest) = raw.strip_prefix("diff --git ") {
            // names with quotes, tabs or newlines stay quoted: "a/x\ty" "b/x\ty"
            let b = match rest.rsplit_once(" \"b/") {
                Some((_, b)) if rest.ends_with('"') => unquote(&format!("\"{b}")),
                // "a/x b/x": both names are the same, or the lines after this one name the file
                _ => {
                    let half = rest.len() / 2;
                    let same = rest.is_char_boundary(half) && rest.is_char_boundary(half + 1) && rest.get(2..half) == rest.get(half + 3..) && rest.get(half..half + 3) == Some(" b/");
                    if same { rest[half + 3..].to_string() } else { rest.rsplit_once(" b/").map_or(rest, |(_, b)| b).to_string() }
                }
            };
            (b, 'M')
        } else if let Some(rest) = raw.strip_prefix("diff --cc ") {
            // a file with merge conflicts; its combined diff is not shown
            (unquote(rest), 'U')
        } else if let (Section::Changes, Some(rest)) = (section, raw.strip_prefix("* Unmerged path ")) {
            // one side deleted it and the other changed it, so there is no diff
            (rest.to_string(), 'U')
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
                large: false,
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
            // git ends a name that has a space with a tab here
            let name = raw.strip_prefix("+++ ").or(raw.strip_prefix("--- ")).map(|n| unquote(n.trim_end_matches('\t')));
            if let Some(n) = name.as_deref().and_then(|n| n.strip_prefix("a/").or(n.strip_prefix("b/"))) {
                f.path = n.to_string();
            }
        }
        if raw.starts_with("new file mode") {
            f.status = 'A';
        } else if raw.starts_with("deleted file mode") {
            f.status = 'D';
        } else if let Some(to) = raw.strip_prefix("rename to ") {
            f.status = 'R';
            f.path = unquote(to);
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
        vec![empty_tree(), c.into()]
    }
}

/// The id of the tree without files, in a repository with SHA-1 and with SHA-256 ids.
const EMPTY_TREES: [&str; 2] = ["4b825dc642cb6eb9a060e54bf8d69288fbee4904", "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"];

pub fn empty_tree() -> String {
    git(&["hash-object", "-t", "tree", "/dev/null"]).map_or(EMPTY_TREES[0].into(), |s| s.trim().to_string())
}

pub fn is_empty_tree(id: &str) -> bool {
    EMPTY_TREES.contains(&id)
}

/// The remote to publish a branch to: `remote.pushDefault`, else origin,
/// else the first there is.
pub fn publish_remote() -> String {
    let set = git(&["config", "remote.pushDefault"]).unwrap_or_default();
    if !set.trim().is_empty() {
        return set.trim().to_string();
    }
    let all = git(&["remote"]).unwrap_or_default();
    all.lines().find(|r| *r == "origin").or(all.lines().next()).unwrap_or("origin").to_string()
}

/// Branch, upstream counts and any merge or rebase in progress.
#[derive(Default)]
pub struct RepoState {
    pub root: String,
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub upstream: bool,
    /// whether there is a remote to push to and pull from
    pub remote: bool,
    /// "Merging", "Rebasing", "Cherry-picking" or "Reverting"
    pub op: Option<&'static str>,
    pub conflicts: usize,
    pub staged: usize,
    pub changed: usize,
}

pub fn state() -> RepoState {
    // one line each: the top folder and the git folder
    let dirs = git(&["rev-parse", "--show-toplevel", "--absolute-git-dir"]).unwrap_or_default();
    let mut dirs = dirs.lines();
    let mut st = RepoState { root: dirs.next().unwrap_or_default().into(), ..Default::default() };
    let gd = std::path::PathBuf::from(dirs.next().unwrap_or_default());
    let out = git(&["--no-optional-locks", "status", "--porcelain=v2", "--branch", "--untracked-files=normal"]).unwrap_or_default();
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
    st.remote = st.upstream || git(&["remote"]).is_ok_and(|r| !r.trim().is_empty());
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

/// A commit in the git pane's list.
#[derive(Clone, Default)]
pub struct Commit {
    pub hash: String,
    pub subject: String,
    /// when it was committed, in seconds since 1970
    pub time: u64,
    /// on no branch of a remote yet
    pub unpushed: bool,
    /// on the upstream branch and not pulled yet
    pub incoming: bool,
    /// in the history of a file: the path the file had in this commit
    pub path: String,
    /// and the path it had before, when this commit renamed it
    pub old: Option<String>,
    /// and the lines this commit added to it and removed from it
    pub added: usize,
    pub removed: usize,
}

/// The newest `max` commits that no branch of a remote has. Empty without a remote.
fn unpushed(remote: bool, max: usize) -> std::collections::HashSet<String> {
    if !remote {
        return Default::default();
    }
    git(&["rev-list", &format!("--max-count={max}"), "HEAD", "--not", "--remotes"]).unwrap_or_default().lines().map(String::from).collect()
}

/// The newest `max` commits. With `remote`, the ones no remote branch has
/// are marked. With `behind`, the commits of the upstream branch that are
/// not here yet come first, marked as incoming.
pub fn recent(remote: bool, behind: bool, max: usize) -> Vec<Commit> {
    let local = unpushed(remote, max);
    let count = format!("-{max}");
    let log = |range: &[&str], incoming: bool| -> Vec<Commit> {
        git(&[&["log", &count, "--format=%H\t%ct\t%s"], range].concat())
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut p = l.splitn(3, '\t');
                let (hash, time, subject) = (p.next()?.to_string(), p.next()?.parse().unwrap_or(0), p.next()?.to_string());
                Some(Commit { unpushed: !incoming && local.contains(&hash), incoming, hash, subject, time, ..Default::default() })
            })
            .collect()
    };
    let mut all = if behind { log(&["HEAD..@{upstream}"], true) } else { vec![] };
    all.extend(log(&[], false));
    all
}

/// The `n` commits after the newest `skip`: the next page of the list, read when its end is scrolled to.
pub fn older(remote: bool, skip: usize, n: usize) -> Vec<Commit> {
    let local = unpushed(remote, skip + n);
    git(&["log", &format!("--skip={skip}"), &format!("-{n}"), "--format=%H\t%ct\t%s"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, '\t');
            let (hash, time, subject) = (p.next()?.to_string(), p.next()?.parse().unwrap_or(0), p.next()?.to_string());
            Some(Commit { unpushed: local.contains(&hash), hash, subject, time, ..Default::default() })
        })
        .collect()
}

/// What a commit list has no room for: who made the commit and when, and
/// its whole message, the subject first.
#[derive(Clone, Default)]
pub struct Details {
    pub hash: String,
    pub who: String,
    pub subject: String,
    pub body: Vec<String>,
}

pub fn details(hash: &str) -> Details {
    let out = git(&["log", "-1", "--date=format:%Y-%m-%d %H:%M", "--format=%an, %ad%n%B", hash]).unwrap_or_default();
    let mut lines = out.lines().map(str::trim_end);
    let (who, subject) = (lines.next().unwrap_or("").to_string(), lines.next().unwrap_or("").to_string());
    // the body, without the empty lines around it
    let body: Vec<String> = lines.skip_while(|l| l.is_empty()).map(String::from).collect();
    let end = body.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
    Details { hash: hash.to_string(), who, subject, body: body[..end].to_vec() }
}

/// How many commits a list reads at a time once its end is scrolled to.
pub const PAGE: usize = 100;

/// `n` commits that changed the file `rel`, also under the names it had
/// before, or that changed anything in the folder `rel`: the ones after the
/// newest `skip`.
pub fn file_log(rel: &str, dir: bool, remote: bool, skip: usize, n: usize) -> Vec<Commit> {
    let local = unpushed(remote, 2000);
    let (max, skip) = (format!("-{n}"), format!("--skip={skip}"));
    // --raw gives the path in each commit and --numstat the lines changed;
    // --follow goes on past a rename, and git takes it for one file only
    let mut args = vec!["log", &max, &skip, "--raw", "--numstat", "--format=%x01%H%x09%ct%x09%s"];
    if !dir {
        args.push("--follow");
    }
    args.extend(["--", rel]);
    git(&args)
        .unwrap_or_default()
        .split('\x01')
        .filter_map(|c| {
            let mut lines = c.lines();
            let mut p = lines.next()?.splitn(3, '\t');
            let (hash, time, subject) = (p.next()?.to_string(), p.next()?.parse().unwrap_or(0), p.next()?.to_string());
            let mut c = Commit { unpushed: local.contains(&hash), hash, subject, time, path: rel.to_string(), ..Default::default() };
            for l in lines {
                let f: Vec<&str> = l.split('\t').collect();
                match f[..] {
                    // ":100644 100644 c8b13a5 1222ed7 R100<tab>old path<tab>path" in the commit that renamed the file
                    [raw, old, path] if raw.starts_with(':') && !dir => (c.old, c.path) = (Some(old.to_string()), path.to_string()),
                    [raw, path] if raw.starts_with(':') && !dir => c.path = path.to_string(),
                    // "12<tab>3<tab>path": lines added and removed; "-" for a binary file
                    [added, removed, _] if !added.starts_with(':') => {
                        c.added += added.parse().unwrap_or(0);
                        c.removed += removed.parse().unwrap_or(0);
                    }
                    _ => {}
                }
            }
            Some(c)
        })
        .collect()
}

/// A row for what is not committed yet in `rel`, to head its history. None when nothing is.
pub fn uncommitted(rel: &str) -> Option<Commit> {
    let stat = git(&["diff", "HEAD", "--numstat", "--", rel]).unwrap_or_default();
    let count = |col: usize| stat.lines().filter_map(|l| l.split('\t').nth(col)?.parse::<usize>().ok()).sum();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    (!stat.trim().is_empty()).then(|| Commit { subject: "Uncommitted changes".into(), time: now, path: rel.to_string(), added: count(0), removed: count(1), ..Default::default() })
}

/// A stash in the git pane's list.
#[derive(Clone, Default)]
pub struct Stash {
    /// its name for git: "stash@{0}"
    pub id: String,
    pub hash: String,
    /// the message it was saved with, or "WIP on main" when it has none
    pub name: String,
    pub time: u64,
}

pub fn stashes() -> Vec<Stash> {
    git(&["stash", "list", "--format=%gd\t%H\t%ct\t%gs"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(4, '\t');
            let (id, hash, time, subject) = (p.next()?.to_string(), p.next()?.to_string(), p.next()?.parse().unwrap_or(0), p.next()?);
            Some(Stash { id, hash, name: stash_name(subject), time })
        })
        .collect()
}

/// "On main: try the other layout" is "try the other layout";
/// "WIP on main: 0e2468a Add a line" is "WIP on main".
fn stash_name(subject: &str) -> String {
    match subject.split_once(": ") {
        Some((head, _)) if head.starts_with("WIP on ") => head.to_string(),
        Some((head, rest)) if head.starts_with("On ") => rest.to_string(),
        _ => subject.to_string(),
    }
}

/// How long ago `time` was, in one short word: now, 5m, 3h, 2d, 6w, 4mo, 2y.
pub fn age(time: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    age_of(now.saturating_sub(time))
}

fn age_of(secs: u64) -> String {
    const DAY: u64 = 86400;
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..DAY => format!("{}h", secs / 3600),
        s if s < 14 * DAY => format!("{}d", s / DAY),
        s if s < 60 * DAY => format!("{}w", s / (7 * DAY)),
        s if s < 365 * DAY => format!("{}mo", s / (30 * DAY)),
        s => format!("{}y", s / (365 * DAY)),
    }
}

/// Changes whenever the working tree, the index, the stash list or a branch does: git
/// status, the size and modification time of every changed file, the stashes, and where
/// HEAD and the local and remote branches point, which a push from a shell moves.
pub fn fingerprint() -> String {
    let (out, stash, refs) = std::thread::scope(|s| {
        let stash = s.spawn(|| git(&["stash", "list", "--format=%H"]).unwrap_or_default());
        let refs = s.spawn(|| {
            let head = git(&["rev-parse", "HEAD"]).unwrap_or_default();
            head + &git(&["for-each-ref", "--format=%(objectname) %(refname)", "refs/heads", "refs/remotes"]).unwrap_or_default()
        });
        let out = git(&["--no-optional-locks", "status", "--porcelain=v1", "-z", "--untracked-files=all"]).unwrap_or_default();
        (out, stash.join().unwrap_or_default(), refs.join().unwrap_or_default())
    });
    let mut fp = out.clone() + &stash + &refs;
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

    #[test]
    fn stash_names_and_ages_are_short() {
        assert_eq!(super::stash_name("On main: try the other layout"), "try the other layout");
        assert_eq!(super::stash_name("WIP on main: 0e2468a Add a line"), "WIP on main");
        assert_eq!(super::stash_name("On main: kelp: carried to another branch"), "kelp: carried to another branch");
        let ages: Vec<String> = [5, 300, 7200, 3 * 86400, 21 * 86400, 100 * 86400, 800 * 86400].into_iter().map(super::age_of).collect();
        assert_eq!(ages, ["now", "5m", "2h", "3d", "3w", "3mo", "2y"]);
    }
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
        c.stdin.take().unwrap().write_all(&super::bytes(stdin.unwrap_or(""))).unwrap();
        let o = c.wait_with_output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        super::text(&o.stdout)
    }

    /// The indexes of the lines in hunk 0 whose text is in `texts`.
    fn pick(f: &super::File, texts: &[&str]) -> Vec<(usize, HashSet<usize>)> {
        let l = &f.hunks[0].lines;
        vec![(0, (0..l.len()).filter(|&i| texts.contains(&l[i].text.as_str())).collect())]
    }

    #[test]
    fn stage_and_unstage_lines() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        let f = super::untracked_from("n.txt", "100644", b"x\ny\nz\n".to_vec());
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(&f, &["x", "z"]), false)));
        assert_eq!(git_in(&d, &["show", ":n.txt"], None), "x\nz\n");
        // unstage one line of the file that is new in the index
        let f = super::parse(&git_in(&d, &["diff", "--cached", "--", "n.txt"], None), Section::Staged).remove(0);
        git_in(&d, &["apply", "--cached", "-R"], Some(&f.patch_lines(&pick(&f, &["z"]), true)));
        assert_eq!(git_in(&d, &["show", ":n.txt"], None), "x\n");
        // an untracked file: discard one of its lines in the working tree
        std::fs::write(d.join("u.txt"), "p\nq\nr\n").unwrap();
        let f = super::untracked_from("u.txt", "100644", b"p\nq\nr\n".to_vec());
        git_in(&d, &["apply", "-R"], Some(&f.patch_lines(&pick(&f, &["q"]), true)));
        assert_eq!(std::fs::read_to_string(d.join("u.txt")).unwrap(), "p\nr\n");
        // a file with CRLF line endings: stage one changed line and one line of a new file
        std::fs::write(d.join("w.txt"), "one\r\ntwo\r\nthree\r\n").unwrap();
        git_in(&d, &["add", "w.txt"], None);
        std::fs::write(d.join("w.txt"), "one\r\nTWO\r\nthree\r\nfour\r\n").unwrap();
        let f = super::parse(&git_in(&d, &["diff", "--", "w.txt"], None), Section::Changes).remove(0);
        assert_eq!(f.hunks[0].lines[1].text, "two");
        git_in(&d, &["apply", "--cached"], Some(&f.patch(0, false)));
        assert_eq!(git_in(&d, &["show", ":w.txt"], None), "one\r\nTWO\r\nthree\r\nfour\r\n");
        git_in(&d, &["apply", "--cached", "-R"], Some(&f.patch(0, true)));
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(&f, &["two", "TWO"]), false)));
        assert_eq!(git_in(&d, &["show", ":w.txt"], None), "one\r\nTWO\r\nthree\r\n");
        let f = super::untracked_from("v.txt", "100644", b"x\r\ny\r\n".to_vec());
        std::fs::write(d.join("v.txt"), "x\r\ny\r\n").unwrap();
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(&f, &["y"]), false)));
        assert_eq!(git_in(&d, &["show", ":v.txt"], None), "y\r\n");
        // a file with no final line break: stage only the line added after its last line
        let commit = ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--no-gpg-sign", "-m", "e"];
        std::fs::write(d.join("e.txt"), "first\nlast").unwrap();
        git_in(&d, &["add", "e.txt"], None);
        git_in(&d, &commit, None);
        std::fs::write(d.join("e.txt"), "first\nlast, edited\nsecond").unwrap();
        let f = super::parse(&git_in(&d, &["diff", "--", "e.txt"], None), Section::Changes).remove(0);
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(&f, &["second"]), false)));
        assert_eq!(git_in(&d, &["show", ":e.txt"], None), "first\nlast\nsecond");
        // then all of it, and unstage only the removal of the old last line
        git_in(&d, &["add", "e.txt"], None);
        let f = super::parse(&git_in(&d, &["diff", "--cached", "--", "e.txt"], None), Section::Staged).remove(0);
        git_in(&d, &["apply", "--cached", "-R"], Some(&f.patch_lines(&pick(&f, &["last"]), true)));
        assert_eq!(git_in(&d, &["show", ":e.txt"], None), "first\nlast\nlast, edited\nsecond");
        // a line appended with a line break after a last line that had none
        git_in(&d, &["reset", "-q", "--", "e.txt"], None);
        std::fs::write(d.join("e.txt"), "first\nlast\nmore\n").unwrap();
        let f = super::parse(&git_in(&d, &["diff", "--", "e.txt"], None), Section::Changes).remove(0);
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(&f, &["more"]), false)));
        assert_eq!(git_in(&d, &["show", ":e.txt"], None), "first\nlast\nmore\n");
        // a staged rename with two edits: unstaging one line or one hunk keeps the rename
        let body: String = (1..=30).map(|i| format!("row {i}\n")).collect();
        std::fs::write(d.join("was.txt"), &body).unwrap();
        git_in(&d, &["add", "was.txt"], None);
        git_in(&d, &commit, None);
        std::fs::rename(d.join("was.txt"), d.join("n\u{ef}w name.txt")).unwrap();
        std::fs::write(d.join("n\u{ef}w name.txt"), body.replace("row 3\n", "row 3!\n").replace("row 25\n", "row 25!\n")).unwrap();
        git_in(&d, &["add", "was.txt", "n\u{ef}w name.txt"], None);
        let f = super::parse(&git_in(&d, &["diff", "--cached", "-M"], None), Section::Staged).into_iter().find(|f| f.renamed_from().is_some()).unwrap();
        assert_eq!((f.path.as_str(), f.hunks.len()), ("n\u{ef}w name.txt", 2));
        git_in(&d, &["apply", "--cached", "-R"], Some(&f.patch_lines(&pick(&f, &["row 3", "row 3!"]), true)));
        git_in(&d, &["apply", "--cached", "-R"], Some(&f.patch(1, true)));
        assert_eq!(git_in(&d, &["show", ":n\u{ef}w name.txt"], None), body);
        assert!(git_in(&d, &["ls-files", "was.txt"], None).is_empty());
        // a deleted file: stage the removal of one line
        git_in(&d, &["add", "a.txt"], None);
        git_in(&d, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--no-gpg-sign", "-m", "2"], None);
        std::fs::remove_file(d.join("a.txt")).unwrap();
        let f = super::parse(&git_in(&d, &["diff", "--", "a.txt"], None), Section::Changes).remove(0);
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(&f, &["1"]), false)));
        assert_eq!(git_in(&d, &["show", ":a.txt"], None), "TWO\n3\nFOUR\n5\n");
        // a file that is not UTF-8 (Latin-1, where é is the byte E9): staged lines keep their bytes
        std::fs::write(d.join("l.txt"), b"caf\xe9\n").unwrap();
        git_in(&d, &["add", "l.txt"], None);
        std::fs::write(d.join("l.txt"), b"caf\xe9\nna\xefve\nlast\n").unwrap();
        let f = super::parse(&git_in(&d, &["diff", "--", "l.txt"], None), Section::Changes).remove(0);
        assert_eq!(f.hunks[0].lines[1].text, "naïve");
        git_in(&d, &["apply", "--cached"], Some(&f.patch_lines(&pick(&f, &["naïve"]), false)));
        assert_eq!(super::bytes(&git_in(&d, &["show", ":l.txt"], None)), b"caf\xe9\nna\xefve\n");
        let f = super::untracked_from("u2.txt", "100644", b"new caf\xe9\n".to_vec());
        git_in(&d, &["apply", "--cached"], Some(&f.patch(0, false)));
        assert_eq!(super::bytes(&git_in(&d, &["show", ":u2.txt"], None)), b"new caf\xe9\n");
        // search: tracked and untracked files, any case unless the text has a capital
        std::fs::write(d.join("new.txt"), "fresh needle\n").unwrap();
        std::fs::write(d.join("a.txt"), "1\n  Needle here\n").unwrap();
        let (hits, more) = super::search(&d, "needle", true, 10).unwrap();
        assert_eq!(hits, [("a.txt".to_string(), 2, "Needle here".to_string()), ("new.txt".to_string(), 1, "fresh needle".to_string())]);
        assert!(!more);
        assert_eq!(super::search(&d, "Needle", true, 10).unwrap().0.len(), 1);
        assert!(super::search(&d, "needle", true, 1).unwrap().1);
        assert!(super::search(&d, "no such text", true, 10).unwrap().0.is_empty());
        // outside a repository grep does the same
        assert_eq!(super::search(&d, "fresh", false, 10).unwrap().0, [("new.txt".to_string(), 1, "fresh needle".to_string())]);
        // a cut-off sequence and a real character of the range that stands for such bytes
        let odd = b"\xe2\x82 ok \xef\x9e\x80 \xff\n".to_vec();
        assert_eq!(super::bytes(&super::text(&odd)), odd);
        assert_eq!(super::text("naïve 文".as_bytes()), "naïve 文");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn error_text_is_one_sentence() {
        let err = b"fatal: 'a b' is not a valid branch name\nhint: See `man git check-ref-format`\n";
        assert_eq!(super::message(err, &["switch"]), "'a b' is not a valid branch name");
        assert_eq!(super::message(b"error: pathspec 'x' did not match\n", &["add"]), "Pathspec 'x' did not match");
        assert_eq!(super::message(b"", &["push"]), "git push failed");
        // the files a message is about are on the indented lines under it
        let clash = b"error: Your local changes to the following files would be overwritten by merge:\n\ta.txt\n\tb.txt\nPlease commit your changes or stash them before you merge.\nAborting\n";
        assert_eq!(super::message(clash, &["pull"]), "Your local changes to the following files would be overwritten by merge: a.txt, b.txt");
        assert_eq!(super::sentence(" * [new branch]      HEAD -> topic", 0), "* [new branch] HEAD -> topic");
    }

    #[test]
    fn quoted_paths() {
        assert_eq!(super::unquote(r#""caf\303\251.txt""#), "café.txt");
        assert_eq!(super::unquote(r#""a\tb\"c""#), "a\tb\"c");
        assert_eq!(super::unquote("plain name"), "plain name");
        let diff = "diff --git \"a/x\\ty\" \"b/x\\ty\"\n--- a\n+++ b\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(super::parse(diff, super::Section::Changes)[0].path, "x\ty");
    }

    /// Ten equal lines added at the top, one line changed further down in a
    /// file that repeats itself: the change must not land in another copy.
    #[test]
    fn a_hunk_staged_alone_goes_to_its_own_place() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = temp_repo("repeats");
        let block = "{\n  a\n  b\n  c\n}\n";
        let old = block.repeat(8);
        let changed = [&block.repeat(4), "{\n  a\n  B\n  c\n}\n", &block.repeat(3)].concat();
        let new = "top\n".repeat(10) + &changed;
        std::fs::write(d.join("f"), &old).unwrap();
        git_in(&d, &["add", "f"], None);
        std::fs::write(d.join("f"), &new).unwrap();
        let f = super::parse(&git_in(&d, &["diff", "-U3"], None), Section::Changes).remove(0);
        assert_eq!(f.hunks.len(), 2);
        let all = vec![(1, (0..f.hunks[1].lines.len()).collect())];
        for patch in [f.patch(1, false), f.patch_lines(&all, false)] {
            git_in(&d, &["apply", "--cached"], Some(&patch));
            assert_eq!(git_in(&d, &["show", ":f"], None), changed);
            git_in(&d, &["apply", "--cached", "-R"], Some(&patch));
        }
        git_in(&d, &["add", "f"], None);
        for patch in [f.patch(1, true), f.patch_lines(&all, true)] {
            git_in(&d, &["apply", "--cached", "-R"], Some(&patch));
            assert_eq!(git_in(&d, &["show", ":f"], None), "top\n".repeat(10) + &old);
            git_in(&d, &["add", "f"], None);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Every ASCII character a name can have, as git itself quotes it.
    #[test]
    fn names_with_any_ascii_character_are_read_back() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = temp_repo("names");
        let id = git_in(&d, &["hash-object", "-w", "--stdin"], Some("x\n"));
        let names: Vec<String> = (1..128u8).filter(|&b| b != b'/').map(|b| format!("a{}b.txt", b as char)).collect();
        let entries: String = names.iter().map(|n| format!("100644 {}\t{n}\0", id.trim())).collect();
        git_in(&d, &["update-index", "-z", "--index-info"], Some(&entries));
        let diff = git_in(&d, &["-c", "core.quotePath=false", "diff", "--cached"], None);
        let read: Vec<String> = super::parse(&diff, Section::Staged).into_iter().map(|f| f.path).collect();
        assert_eq!(read, names);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn temp_repo(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("kelp-{name}-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        git_in(&d, &["init", "-q"], None);
        d
    }

    use proptest::prelude::*;

    type Bytes = Vec<u8>;

    /// A file and an edited copy. The file repeats a few lines, so the text
    /// around a hunk often occurs in several places.
    fn edited_file() -> impl Strategy<Value = (Bytes, Bytes)> {
        let line = || prop::sample::select(vec![&b"a"[..], b"b", b"", b"-- c", b"d\r", b"caf\xe9"]);
        // for each old line: 0 deletes it, 1 puts a line before it, 2 replaces it, others keep it
        let edits = prop::collection::vec((0..24u8, line()), 0..60);
        let lines = (prop::collection::vec(line(), 1..8), edits)
            .prop_map(|(part, edits)| part.into_iter().cycle().zip(edits).map(|(l, (edit, other))| (l, edit, other)).collect::<Vec<_>>());
        (lines, prop::collection::vec(line(), 0..3), any::<bool>(), any::<bool>()).prop_map(|(lines, end, old_nl, new_nl)| {
            let old: Vec<&[u8]> = lines.iter().map(|l| l.0).collect();
            let mut new: Vec<&[u8]> = vec![];
            for (l, edit, other) in lines {
                match edit {
                    0 => {}
                    1 => new.extend([other, l]),
                    2 => new.push(other),
                    _ => new.push(l),
                }
            }
            new.extend(end);
            let join = |l: Vec<&[u8]>, nl: bool| {
                let mut b = l.join(&b'\n');
                if nl && !l.is_empty() {
                    b.push(b'\n');
                }
                b
            };
            (join(old, old_nl), join(new, new_nl))
        })
    }

    /// What the file must be after the picked lines are staged (from `old`), or
    /// unstaged with `reverse` (from `new`). Worked out from the files and the
    /// line numbers, not from the patch.
    fn expected(old: &[u8], new: &[u8], f: &super::File, picked: &[(usize, HashSet<usize>)], reverse: bool) -> Bytes {
        let split = |b: &[u8]| -> Vec<Bytes> { b.split_inclusive(|&c| c == b'\n').map(|l| l.to_vec()).collect() };
        let (old, new) = (split(old), split(new));
        let base = if reverse { &new } else { &old };
        let (mut out, mut at) = (vec![], 0);
        for (h, hunk) in f.hunks.iter().enumerate() {
            for (i, l) in hunk.lines.iter().enumerate() {
                let pick = picked.iter().any(|(ph, set)| *ph == h && set.contains(&i));
                let (here, there) = if reverse { (l.new, l.old) } else { (l.old, l.new) };
                if let Some(n) = here {
                    let n = n as usize - 1;
                    out.extend_from_slice(&base[at..n]);
                    if there.is_some() || !pick {
                        out.push(base[n].clone());
                    }
                    at = n + 1;
                } else if pick {
                    out.push(if reverse { &old } else { &new }[there.unwrap() as usize - 1].clone());
                }
            }
        }
        out.extend_from_slice(&base[at..]);
        // only the last line of a file can go without a line break
        let last = out.len().saturating_sub(1);
        for l in out.iter_mut().take(last).filter(|l| !l.ends_with(b"\n")) {
            l.push(b'\n');
        }
        out.concat()
    }

    /// Stages and unstages parts of random edits with git, and compares the
    /// index with the file those lines must give.
    #[test]
    fn any_lines_or_hunk_can_be_staged_and_unstaged() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = temp_repo("random-lines");
        let index = |b: &[u8]| {
            let id = git_in(&d, &["hash-object", "-w", "--stdin", "--no-filters"], Some(&super::text(b)));
            git_in(&d, &["update-index", "--add", "--cacheinfo", &format!("100644,{},f", id.trim())], None);
        };
        let shown = || super::bytes(&git_in(&d, &["show", ":f"], None));
        let config = ProptestConfig { cases: 200, failure_persistence: None, ..Default::default() };
        proptest!(config, |((old, new) in edited_file(), picks in prop::collection::vec(any::<bool>(), 1..40), one in any::<prop::sample::Index>(), whole in any::<bool>())| {
            prop_assume!(old != new);
            index(&old);
            std::fs::write(d.join("f"), &new).unwrap();
            let f = super::parse(&git_in(&d, &["diff", "-U3", "--", "f"], None), Section::Changes).remove(0);
            // one whole hunk, or any changed lines
            let hunk = one.index(f.hunks.len());
            let mut pick = picks.iter().cycle();
            let picked: Vec<(usize, HashSet<usize>)> = f.hunks.iter().enumerate().map(|(h, x)| {
                let changed = x.lines.iter().enumerate().filter(|(_, l)| l.old.is_none() || l.new.is_none());
                (h, changed.filter(|_| if whole { h == hunk } else { *pick.next().unwrap() }).map(|(i, _)| i).collect())
            }).filter(|(_, set): &(usize, HashSet<usize>)| !set.is_empty()).collect();
            prop_assume!(!picked.is_empty());
            for (reverse, args) in [(false, &["apply", "--cached"][..]), (true, &["apply", "--cached", "-R"])] {
                index(if reverse { &new } else { &old });
                let patch = if whole { f.patch(hunk, reverse) } else { f.patch_lines(&picked, reverse) };
                git_in(&d, args, Some(&patch));
                let (got, want) = (shown(), expected(&old, &new, &f, &picked, reverse));
                prop_assert_eq!(super::text(&got), super::text(&want), "reverse {}, patch:\n{}", reverse, patch);
            }
        });
        let _ = std::fs::remove_dir_all(&d);
    }

    proptest! {
        #[test]
        fn text_keeps_every_byte(b in prop::collection::vec(prop_oneof![any::<u8>(), prop::sample::select(vec![0xefu8, 0x9e, 0x9f, 0x80, 0xbf])], 0..40)) {
            prop_assert_eq!(super::bytes(&super::text(&b)), b);
        }
    }
}
