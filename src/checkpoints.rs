//! Checkpoints: the whole working tree, untracked files included, saved
//! when an agent's prompt starts. Each is a commit on the ref below,
//! with the one before as its parent, so `git log` of the ref lists them.
//! The ref is per worktree, and nothing else in git changes: not the
//! index, the branch or the stash.
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

pub const REF: &str = "refs/worktree/kelp/checkpoints";

/// Git in `dir`. The commits need a name and an address, which a container or
/// a new machine may not have set; they stay here, so kelp's own will do.
fn command(dir: &Path) -> std::process::Command {
    let mut c = crate::git::cmd();
    c.arg("-C").arg(dir).args(["-c", "core.quotePath=false", "-c", "log.showSignature=false", "-c", "core.safecrlf=false"]);
    for who in ["AUTHOR", "COMMITTER"] {
        c.env(format!("GIT_{who}_NAME"), "kelp").env(format!("GIT_{who}_EMAIL"), "kelp@localhost");
    }
    c
}

fn git(dir: &Path, index: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut c = command(dir);
    c.args(args);
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    let out = c.output().context("running git")?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    // only the line break: a file name in a list may start or end with a space
    Ok(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string())
}

/// The working tree of `dir` as a tree object, built in a separate index
/// so the real one is not touched. That index is kept between calls: its
/// file stat cache lets `add -A` read only files that changed.
pub fn snapshot_tree(dir: &Path) -> Result<String> {
    let lock = hold(dir)?;
    tree_of_files(dir, &lock)
}

/// One kelp at a time: two agents that get a prompt together use the same
/// index. None on a disk without locks. A large repository takes a while to
/// read the first time, and an agent waits 30 s for its hook.
fn hold(dir: &Path) -> Result<Option<std::fs::File>> {
    let gd = PathBuf::from(git(dir, None, &["rev-parse", "--absolute-git-dir"])?);
    crate::disk::lock_for(&gd.join("kelp/checkpoint.lock"), 15).context("saving a checkpoint")
}

fn tree_of_files(dir: &Path, lock: &Option<std::fs::File>) -> Result<String> {
    let first = build_tree(dir);
    if first.is_ok() {
        return first;
    }
    // a hook that was killed leaves git's lock on the index or half an index, and
    // every checkpoint after it would fail: start over from the real index
    let index = PathBuf::from(git(dir, None, &["rev-parse", "--absolute-git-dir"])?).join("kelp/checkpoint-index");
    let git_lock = index.with_extension("lock");
    // without a lock of its own, kelp cannot tell a killed hook from a slow one until it is old
    let old = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() > 600));
    if lock.is_none() && git_lock.exists() && !old(&git_lock) {
        return first;
    }
    let _ = std::fs::remove_file(git_lock);
    let _ = std::fs::remove_file(&index);
    build_tree(dir)
}

fn build_tree(dir: &Path) -> Result<String> {
    let gd = PathBuf::from(git(dir, None, &["rev-parse", "--absolute-git-dir"])?);
    let tmp = gd.join("kelp/checkpoint-index");
    if !tmp.exists() {
        std::fs::create_dir_all(tmp.parent().unwrap())?;
        // first run: start from the real index for its stat cache
        let real = PathBuf::from(git(dir, None, &["rev-parse", "--path-format=absolute", "--git-path", "index"])?);
        if real.exists() {
            std::fs::copy(&real, &tmp)?;
        }
    }
    let top = PathBuf::from(git(dir, None, &["rev-parse", "--show-toplevel"])?);
    let untracked = git(&top, None, &["ls-files", "-o", "--exclude-standard", "-z"])?;
    let mut args: Vec<String> = ["add", "-A"].map(String::from).to_vec();
    // git add refuses a new file outside the folders of a sparse checkout; older gits do not know this option
    if git(dir, None, &["config", "--type=bool", "core.sparseCheckout"]).is_ok_and(|v| v == "true") {
        args.push("--sparse".into());
    }
    args.extend(["--", ":/"].map(String::from));
    let max = crate::config::get().checkpoints.max_file_mb.saturating_mul(1 << 20);
    let mut left_out = vec!["rm".to_string(), "--cached".into(), "-r".into(), "-f".into(), "-q".into(), "--ignore-unmatch".into(), "--".into()];
    for f in untracked.split('\0').filter(|f| !f.is_empty()) {
        // a name that ends in / is a folder with its own repository: git add fails on one without commits
        if f.ends_with('/') || std::fs::symlink_metadata(top.join(f)).is_ok_and(|m| m.len() > max) {
            args.push(format!(":(top,literal,exclude){f}"));
            left_out.push(format!(":(top,literal){}", f.trim_end_matches('/')));
        }
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    git(dir, Some(&tmp), &args)?;
    // one that an earlier checkpoint has, when it was smaller or not a
    // repository yet: its old text is not what is here now
    if left_out.iter().any(|a| a.starts_with(':')) {
        git(&top, Some(&tmp), &left_out.iter().map(String::as_str).collect::<Vec<_>>())?;
    }
    git(dir, Some(&tmp), &["write-tree"])
}

/// A commit of the working tree that no ref points to, to compare a
/// checkpoint with the files as they are now, new files included.
pub fn snapshot(dir: &Path) -> Result<String> {
    let tree = snapshot_tree(dir)?;
    git(dir, None, &["commit-tree", "--no-gpg-sign", &tree, "-m", "now"])
}

/// How many files differ now from checkpoint `c`, new and removed ones included.
pub fn changed_since(dir: &Path, c: &str) -> Result<usize> {
    let now = snapshot_tree(dir)?;
    Ok(git(dir, None, &["diff", "--name-only", "-z", c, &now])?.split('\0').filter(|f| !f.is_empty()).count())
}

/// Saves a checkpoint named after `message`, the prompt's first line.
pub fn create(dir: &Path, message: &str) -> Result<String> {
    // held to the end: another agent's checkpoint in between would drop out of the chain
    let lock = hold(dir)?;
    create_with(dir, message, &lock)
}

fn create_with(dir: &Path, message: &str, lock: &Option<std::fs::File>) -> Result<String> {
    let tree = tree_of_files(dir, lock)?;
    let first: String = message.lines().find(|l| !l.trim().is_empty()).unwrap_or("checkpoint").chars().take(200).collect();
    // unsigned: signing can prompt for a key or fail, and these commits stay local
    let mut args = vec!["commit-tree", "--no-gpg-sign", tree.as_str(), "-m", first.as_str()];
    let mut prev = git(dir, None, &["rev-parse", "-q", "--verify", REF]).ok();
    // the last prompt changed no files: this checkpoint takes its place
    if prev.is_some() && git(dir, None, &["rev-parse", &format!("{REF}^{{tree}}")]).ok().as_deref() == Some(tree.as_str()) {
        prev = git(dir, None, &["rev-parse", "-q", "--verify", &format!("{REF}^")]).ok();
    }
    if let Some(p) = prev.as_deref() {
        args.extend(["-p", p]);
    }
    let c = git(dir, None, &args)?;
    git(dir, None, &["update-ref", REF, &c])?;
    // half as many again before the older ones are dropped, so this is not done on every prompt
    let keep = crate::config::get().checkpoints.keep;
    if git(dir, None, &["rev-list", "--count", REF])?.parse::<usize>().unwrap_or(0) > keep + keep / 2 {
        return trim(dir, keep);
    }
    Ok(c)
}

/// Rebuilds the newest `keep` checkpoints as a new chain with the same
/// trees, messages and dates; git gc then removes the older ones.
/// Returns the newest checkpoint.
fn trim(dir: &Path, keep: usize) -> Result<String> {
    let log = git(dir, None, &["log", "--reverse", &format!("-{keep}"), "--format=%T%x09%cI%x09%s", REF])?;
    let mut parent: Option<String> = None;
    for l in log.lines() {
        let mut p = l.splitn(3, '\t');
        let (Some(tree), Some(date), msg) = (p.next(), p.next(), p.next().unwrap_or("")) else { continue };
        let mut c = command(dir);
        c.args(["commit-tree", "--no-gpg-sign", tree, "-m", msg]);
        if let Some(p) = &parent {
            c.args(["-p", p]);
        }
        let out = c.env("GIT_COMMITTER_DATE", date).env("GIT_AUTHOR_DATE", date).output()?;
        if !out.status.success() {
            bail!("git commit-tree: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        parent = Some(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let newest = parent.context("no checkpoints to keep")?;
    git(dir, None, &["update-ref", REF, &newest])?;
    Ok(newest)
}

/// Checkpoints, newest first: (commit, prompt, how long ago).
pub fn list(dir: &Path) -> Vec<(String, String, String)> {
    let keep = format!("-{}", crate::config::get().checkpoints.keep);
    git(dir, None, &["log", &keep, "--format=%H\t%s\t%cr", REF])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, '\t');
            Some((p.next()?.into(), p.next()?.into(), p.next().unwrap_or("").into()))
        })
        .collect()
}

/// What a restore did.
pub struct Restored {
    /// the checkpoint of the files as they were before it
    pub saved: String,
    /// how many files that the checkpoint has were left alone
    pub left: usize,
    /// what went wrong, when only a part was restored
    pub error: Option<String>,
}

/// Makes the files in `dir` match checkpoint `c`, after saving the files
/// as they are now as another checkpoint, so the restore can be undone.
/// The index and the branch stay as they are. A file that this other
/// checkpoint leaves out could not come back, so it is not touched. An
/// error means that no file has changed.
pub fn restore(dir: &Path, c: &str) -> Result<Restored> {
    let lock = hold(dir)?;
    let top = &PathBuf::from(git(dir, None, &["rev-parse", "--show-toplevel"])?);
    let saved = create_with(top, "Your files before the last restore", &lock)?;
    // names stay bytes here: one that is not UTF-8 must reach git as it is
    let in_saved = with_names(top, None, &["ls-tree", "-r", "-z", &saved], &[])?;
    let (in_saved, _) = tree_names(&in_saved);
    let want = with_names(top, None, &["ls-tree", "-r", "-z", c], &[])?;
    let (want, want_modules) = tree_names(&want);
    // before any file changes: a failure here leaves them all as they are
    let kelp = PathBuf::from(git(top, None, &["rev-parse", "--absolute-git-dir"])?).join("kelp");
    let tmp = kelp.join("checkpoint-index");
    git(top, Some(&tmp), &["read-tree", "-m", c])?;
    let changed = with_names(top, None, &["diff-tree", "-r", "-z", "--no-renames", "--name-only", &saved, c], &[])?;
    let changed: Vec<&[u8]> = changed.split(|b| *b == 0).filter(|f| !f.is_empty()).collect();
    let originals = kelp.join("originals");
    drop_old_originals(&originals);
    let mut error: Option<String> = None;
    let mut left = 0;
    // the ignore rules first: without them a file they ignore looks like a
    // new one, which would be removed, for example after a restore to before
    // the .gitignore and its undo
    let (rules, rest): (Vec<&[u8]>, Vec<&[u8]>) = changed.into_iter().partition(|f| f.rsplit(|b| *b == b'/').next() == Some(b".gitignore"));
    for files in [rules, rest] {
        let wanted = |f: &[u8]| want.contains(f) || want_modules.contains(f);
        let (write, remove): (Vec<&[u8]>, Vec<&[u8]>) = files.into_iter().partition(|f| wanted(f));
        let ignored = match ignored(top, &remove) {
            Ok(i) => i,
            Err(e) => {
                error.get_or_insert(e.to_string());
                break;
            }
        };
        for f in remove.iter().filter(|f| !ignored.contains(**f)) {
            let path = at(top, f);
            keep_original(&originals.join(&saved), top, f);
            if let Err(e) = std::fs::remove_file(&path)
                && path.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                    error.get_or_insert(format!("{}: {e}", String::from_utf8_lossy(f)));
                }
        }
        // a submodule that is there keeps its files: a checkpoint has only its commit
        let write: Vec<&[u8]> = write.into_iter().filter(|f| !(want_modules.contains(f) && at(top, f).is_dir())).collect();
        let (write, keep): (Vec<&[u8]>, Vec<&[u8]>) = write.into_iter().partition(|f| may_write(top, f, &in_saved));
        left += keep.len();
        if write.is_empty() {
            continue;
        }
        let modes: Vec<Option<u32>> = write.iter().map(|f| keep_original(&originals.join(&saved), top, f)).collect();
        // through the copied index, not the real one
        if let Err(e) = with_names(top, Some(&tmp), &["checkout-index", "-f", "-z", "--stdin"], &write) {
            error.get_or_insert(e.to_string());
        }
        for (f, mode) in write.iter().zip(modes) {
            if let Err(e) = put_original(&originals.join(c), top, f, mode) {
                error.get_or_insert(format!("{}: {e}", String::from_utf8_lossy(f)));
            }
        }
    }
    Ok(Restored { saved, left, error })
}

/// The names in the output of `git ls-tree -r -z`: files, and submodules.
fn tree_names(out: &[u8]) -> (Names<'_>, Names<'_>) {
    let named = |module: bool| {
        out.split(|b| *b == 0)
            .filter(|l| l.starts_with(b"160000 ") == module)
            .filter_map(|l| l.iter().position(|b| *b == b'\t').map(|i| &l[i + 1..]))
            .collect()
    };
    (named(false), named(true))
}

/// Those of `names` that the ignore rules leave out.
fn ignored(top: &Path, names: &[&[u8]]) -> Result<std::collections::HashSet<Vec<u8>>> {
    if names.is_empty() {
        return Ok(Default::default());
    }
    // git takes a name that starts with a colon for a pattern, but not after ./
    let dotted: Vec<Vec<u8>> = names.iter().map(|n| [b"./", *n].concat()).collect();
    let dotted: Vec<&[u8]> = dotted.iter().map(Vec::as_slice).collect();
    let out = with_names(top, None, &["check-ignore", "-z", "--stdin"], &dotted)?;
    Ok(out.split(|b| *b == 0).filter_map(|n| n.strip_prefix(b"./")).map(<[u8]>::to_vec).collect())
}

/// Keeps file `f` itself in `dir` before a restore replaces it, and returns
/// its mode. The checkpoint has it as git stores it, which can be without what
/// a filter takes out, with other line endings, and without most of its mode.
fn keep_original(dir: &Path, top: &Path, f: &[u8]) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    let from = at(top, f);
    let m = std::fs::symlink_metadata(&from).ok().filter(|m| m.is_file())?;
    let to = at(dir, f);
    if std::fs::create_dir_all(to.parent()?).is_ok() {
        // a copy and not a second link: when git cannot replace the file, a later
        // edit would change both. One that is there is of a try before this one, and stays.
        let tmp = to.with_file_name(format!(".kelp-{}.tmp", std::process::id()));
        if to.symlink_metadata().is_err() && std::fs::copy(&from, &tmp).and_then(|_| std::fs::rename(&tmp, &to)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    Some(m.permissions().mode() & 0o777)
}

/// Puts the file that `keep_original` kept back over the one git wrote. When
/// there is none, the file git wrote gets back who could read it, from `mode`.
fn put_original(dir: &Path, top: &Path, f: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let (from, to) = (at(dir, f), at(top, f));
    let Ok(now) = std::fs::symlink_metadata(&to) else { return Ok(()) };
    if !now.is_file() {
        return Ok(());
    }
    if from.symlink_metadata().is_ok_and(|m| m.is_file()) {
        // beside it first: a full disk then leaves the file git wrote
        let tmp = to.with_file_name(format!(".kelp-{}.tmp", std::process::id()));
        return std::fs::copy(&from, &tmp).and_then(|_| std::fs::rename(&tmp, &to)).inspect_err(|_| drop(std::fs::remove_file(&tmp)));
    }
    let Some(mode) = mode else { return Ok(()) };
    let runs = now.permissions().mode() & 0o100 != 0;
    let mode = if runs { mode | (mode & 0o444) >> 2 } else { mode & !0o111 };
    std::fs::set_permissions(&to, std::fs::Permissions::from_mode(mode))
}

/// Keeps the originals of the newest restores only.
fn drop_old_originals(dir: &Path) {
    let mut all: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
    all.sort();
    for (_, p) in all.iter().rev().skip(9) {
        let _ = std::fs::remove_dir_all(p);
    }
}

type Names<'a> = std::collections::HashSet<&'a [u8]>;

fn at(top: &Path, name: &[u8]) -> PathBuf {
    top.join(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(name))
}

/// Runs git with `names` on its input, each ending in a NUL, and returns its output.
fn with_names(dir: &Path, index: Option<&Path>, args: &[&str], names: &[&[u8]]) -> Result<Vec<u8>> {
    use std::process::Stdio;
    let mut c = command(dir);
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    let mut child = c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("running git")?;
    let mut stdin = child.stdin.take().context("running git")?;
    let input: Vec<u8> = names.iter().flat_map(|n| [*n, &b"\0"[..]]).flatten().copied().collect();
    // from a thread: git may fill its output before it has read every name
    let feed = std::thread::spawn(move || std::io::Write::write_all(&mut stdin, &input));
    let out = child.wait_with_output()?;
    let _ = feed.join();
    // check-ignore ends with 1 when it ignores none of them
    if !out.status.success() && !(args[0] == "check-ignore" && out.status.code() == Some(1)) {
        bail!("git {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// Whether file `f` can be written without losing one that is not in the
/// checkpoint of the files as they are now, whose names are `saved`.
fn may_write(top: &Path, f: &[u8], saved: &Names) -> bool {
    for (i, _) in f.iter().enumerate().filter(|(_, b)| **b == b'/') {
        let above = &f[..i];
        match std::fs::symlink_metadata(at(top, above)) {
            // another repository: its files are not saved
            Ok(m) if m.is_dir() => {
                if at(top, above).join(".git").symlink_metadata().is_ok() {
                    return false;
                }
            }
            // a file where the folder goes
            Ok(_) => return saved.contains(above),
            Err(_) => return true,
        }
    }
    match std::fs::symlink_metadata(at(top, f)) {
        // git would remove a folder in the way with all that is in it, so only an empty one goes
        Ok(m) if m.is_dir() => remove_empty(&at(top, f)),
        Ok(_) => saved.contains(f),
        Err(_) => true,
    }
}

/// Removes folder `d` when there are only empty folders in it.
fn remove_empty(d: &Path) -> bool {
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        if !e.file_type().is_ok_and(|t| t.is_dir()) || !remove_empty(&e.path()) {
            return false;
        }
    }
    std::fs::remove_dir(d).is_ok()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    fn sh(dir: &Path, args: &[&str]) {
        let o = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    #[test]
    fn create_and_restore() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("kelp-cp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        sh(&d, &["init", "-q"]);
        sh(&d, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--no-gpg-sign", "--allow-empty", "-m", "i"]);
        std::fs::write(d.join("a.txt"), "one\n").unwrap();
        let c1 = super::create(&d, "first prompt\nmore").unwrap();
        std::fs::write(d.join("a.txt"), "two\n").unwrap();
        std::fs::write(d.join("new.txt"), "new\n").unwrap();
        super::create(&d, "second").unwrap();
        let l = super::list(&d);
        assert_eq!((l.len(), l[1].1.as_str()), (2, "first prompt"));
        // no files changed since: the new checkpoint replaces the last one
        super::create(&d, "third").unwrap();
        let l = super::list(&d);
        assert_eq!((l.len(), l[0].1.as_str(), l[1].1.as_str()), (2, "third", "first prompt"));
        super::restore(&d, &c1).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "one\n");
        assert!(!d.join("new.txt").exists());
        // large untracked files are left out, and a restore does not delete them
        std::fs::write(d.join("big.bin"), vec![0u8; ((50u64 << 20) + 1) as usize]).unwrap();
        let c3 = super::create(&d, "big").unwrap();
        let names = std::process::Command::new("git").arg("-C").arg(&d).args(["ls-tree", "--name-only", &c3]).output().unwrap();
        assert!(!String::from_utf8_lossy(&names.stdout).contains("big.bin"));
        super::restore(&d, &c1).unwrap();
        assert!(d.join("big.bin").exists());
        // the real index was not touched: a.txt is still untracked
        let st = std::process::Command::new("git").arg("-C").arg(&d).args(["status", "--porcelain"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&st.stdout), "?? a.txt\n?? big.bin\n");
        // the restore saved the state before it
        assert_eq!(super::list(&d)[0].1, "Your files before the last restore");
        // past half as many again, only the newest `keep` stay, in order
        let keep = crate::config::get().checkpoints.keep;
        let max = keep + keep / 2;
        for i in 0..max {
            std::fs::write(d.join("a.txt"), format!("{i}\n")).unwrap();
            super::create(&d, &format!("p{i}")).unwrap();
        }
        let l = super::list(&d);
        let last = max - 1;
        assert!((keep..=max).contains(&l.len()), "{} kept", l.len());
        for (i, c) in l.iter().enumerate() {
            assert_eq!(c.1, format!("p{}", last - i));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_checkpoint_is_saved_after_a_killed_hook_and_beside_a_nested_repository() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("kelp-cp-odd-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("inner")).unwrap();
        sh(&d, &["init", "-q"]);
        // a repository without commits, which git add refuses, and a name that starts with a space
        sh(&d.join("inner"), &["init", "-q"]);
        std::fs::write(d.join(" a.txt"), "one\n").unwrap();
        let c1 = super::create(&d, "first").unwrap();
        // killed halfway: git's lock is left, and the index is cut off
        let index = d.join(".git/kelp/checkpoint-index");
        std::fs::write(index.with_extension("lock"), "").unwrap();
        std::fs::write(&index, "DIRC").unwrap();
        std::fs::write(d.join(" b.txt"), "two\n").unwrap();
        super::create(&d, "second").unwrap();
        assert_eq!(super::list(&d).len(), 2);
        super::restore(&d, &c1).unwrap();
        assert!(d.join(" a.txt").exists() && !d.join(" b.txt").exists() && d.join("inner/.git").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
    /// What a checkpoint leaves out could not come back, so a restore must not touch it.
    #[test]
    fn a_restore_leaves_alone_what_it_cannot_bring_back() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("kelp-cp-keep-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("inner")).unwrap();
        sh(&d, &["init", "-q"]);
        let write = |f: &str, t: &str| std::fs::write(d.join(f), t).unwrap();
        let read = |f: &str| std::fs::read_to_string(d.join(f)).unwrap_or_default();
        write("a.txt", "one");
        let empty = super::create(&d, "without the others").unwrap();
        write("inner/x", "draft");
        write("big.log", "small");
        write("env", "old secret");
        write("thing", "a file");
        let early = super::create(&d, "with them").unwrap();
        // each becomes something that checkpoints leave out
        sh(&d.join("inner"), &["init", "-q"]);
        write("inner/x", "much work");
        let big = "x".repeat((50 << 20) + 1);
        write("big.log", &big);
        std::fs::remove_file(d.join("thing")).unwrap();
        std::fs::create_dir(d.join("thing")).unwrap();
        write("thing/kept", "in a folder now");
        write(".gitignore", "kept\nenv\n");
        write("a.txt", "two");
        let kept = |what: &str| {
            assert_eq!(read("inner/x"), "much work", "{what}");
            assert!(read("big.log") == big, "{what}");
            assert_eq!(read("thing/kept"), "in a folder now", "{what}");
        };
        // the env file is known from before, so it is saved though it is ignored now
        write("env", "new secret");
        let (saved, left) = super::restore(&d, &early).map(|r| (r.saved, r.left)).unwrap();
        kept("restore");
        assert_eq!((read("a.txt").as_str(), read("env").as_str(), left), ("one", "old secret", 3));
        super::restore(&d, &saved).unwrap();
        kept("undo");
        assert_eq!((read("a.txt"), read("env")), ("two".into(), "new secret".into()));
        let saved = super::restore(&d, &empty).unwrap().saved;
        kept("restore to before they were there");
        assert!(!d.join("env").exists());
        super::restore(&d, &saved).unwrap();
        kept("second undo");
        assert_eq!(read("env"), "new secret");
        // a name that is not UTF-8, which macOS does not allow
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let odd = d.join(std::ffi::OsStr::from_bytes(b"\xff.txt"));
            std::fs::write(&odd, "1").unwrap();
            let c = super::create(&d, "odd name").unwrap();
            std::fs::write(&odd, "2").unwrap();
            let saved = super::restore(&d, &c).unwrap().saved;
            assert_eq!(std::fs::read(&odd).unwrap(), b"1");
            super::restore(&d, &empty).unwrap();
            assert!(!odd.exists());
            super::restore(&d, &saved).unwrap();
            assert_eq!(std::fs::read(&odd).unwrap(), b"2");
        }
        // files that are the same in both are not written again
        let time = std::fs::metadata(d.join("env")).unwrap().modified().unwrap();
        write("a.txt", "three");
        super::restore(&d, &saved).unwrap();
        assert_eq!(std::fs::metadata(d.join("env")).unwrap().modified().unwrap(), time);
        let _ = std::fs::remove_dir_all(&d);
    }
    /// Undo brings back the files themselves, not what git makes of them.
    #[test]
    fn the_undo_of_a_restore_is_exact() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("kelp-cp-exact-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let d = base.join("repo");
        std::fs::create_dir_all(&d).unwrap();
        sh(&d, &["init", "-q"]);
        for (k, v) in [("core.autocrlf", "input"), ("core.safecrlf", "true"), ("filter.strip.clean", "grep -v output"), ("user.name", "t"), ("user.email", "t@t")] {
            sh(&d, &["config", k, v]);
        }
        let write = |f: &str, t: &str| std::fs::write(d.join(f), t).unwrap();
        let read = |f: &str| std::fs::read_to_string(d.join(f)).unwrap_or_default();
        let mode = |f: &str| std::fs::metadata(d.join(f)).unwrap().permissions().mode() & 0o777;
        write(".gitattributes", "*.nb filter=strip\n");
        write("a.nb", "one\n");
        write("crlf", "one\r\n");
        write("env", "one\n");
        write("sub", "a file\n");
        let c = super::create(&d, "first").unwrap();
        write("a.nb", "two\noutput PRECIOUS\n");
        write("crlf", "two\r\n");
        write("env", "two\n");
        std::fs::set_permissions(d.join("env"), std::fs::Permissions::from_mode(0o600)).unwrap();
        write("new", "x\n");
        std::fs::set_permissions(d.join("new"), std::fs::Permissions::from_mode(0o640)).unwrap();
        // a name that git could take for a pattern
        write(":!y", "odd\n");
        // a submodule with work in it where a file was
        std::fs::remove_file(d.join("sub")).unwrap();
        std::fs::create_dir(base.join("lib")).unwrap();
        sh(&base.join("lib"), &["init", "-q"]);
        sh(&base.join("lib"), &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--no-gpg-sign", "--allow-empty", "-m", "i"]);
        sh(&d, &["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", "../lib", "sub"]);
        write("sub/uncommitted", "work\n");
        let r = super::restore(&d, &c).unwrap();
        assert_eq!((r.left, r.error), (1, None));
        assert_eq!((read("a.nb").as_str(), read("env").as_str(), mode("env"), read("sub/uncommitted").as_str()), ("one\n", "one\n", 0o600, "work\n"));
        assert!(!d.join("new").exists() && !d.join(":!y").exists());
        let r = super::restore(&d, &r.saved).unwrap();
        assert_eq!((r.left, r.error), (0, None));
        assert_eq!((read("a.nb").as_str(), read("crlf").as_str(), read("env").as_str(), read(":!y").as_str()), ("two\noutput PRECIOUS\n", "two\r\n", "two\n", "odd\n"));
        assert_eq!((mode("env"), mode("new"), read("sub/uncommitted").as_str()), (0o600, 0o640, "work\n"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_kept_original_is_its_own_file_and_is_kept_once() {
        let d = std::env::temp_dir().join(format!("kelp-cp-original-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("top/sub")).unwrap();
        let (top, kept) = (d.join("top"), d.join("kept"));
        std::fs::write(top.join("sub/f"), "PRECIOUS").unwrap();
        // git could not replace the file, and the undo is tried again
        super::keep_original(&kept, &top, b"sub/f");
        super::keep_original(&kept, &top, b"sub/f");
        assert_eq!(std::fs::read_to_string(top.join("sub/f")).unwrap(), "PRECIOUS");
        std::fs::write(top.join("sub/f"), "newer").unwrap();
        assert_eq!(std::fs::read_to_string(kept.join("sub/f")).unwrap(), "PRECIOUS");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_sparse_checkout_gets_checkpoints() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("kelp-cp-sparse-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for f in ["in", "out"] {
            std::fs::create_dir_all(d.join(f)).unwrap();
            std::fs::write(d.join(f).join("a"), "one\n").unwrap();
        }
        sh(&d, &["init", "-q"]);
        sh(&d, &["add", "-A"]);
        sh(&d, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--no-gpg-sign", "-m", "i"]);
        sh(&d, &["sparse-checkout", "set", "in"]);
        assert!(!d.join("out/a").exists());
        std::fs::create_dir_all(d.join("out")).unwrap();
        std::fs::write(d.join("out/new"), "new\n").unwrap();
        let c = super::create(&d, "first").unwrap();
        let names = super::git(&d, None, &["ls-tree", "-r", "--name-only", &c]).unwrap();
        assert_eq!(names, "in/a\nout/a\nout/new");
        let _ = std::fs::remove_dir_all(&d);
    }
}
