//! Checkpoints: the whole working tree, untracked files included, saved
//! when a Claude Code prompt starts. Each is a commit on the ref below,
//! with the one before as its parent, so `git log` of the ref lists them.
//! The ref is per worktree, and nothing else in git changes: not the
//! index, the branch or the stash.
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const REF: &str = "refs/worktree/kelp/checkpoints";

fn git(dir: &Path, index: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(["-c", "core.quotePath=false"]).args(args);
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    let out = c.output().context("running git")?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Untracked files larger than this are left out of checkpoints, so a
/// dataset or build output that is not gitignored does not fill `.git`.
const MAX_UNTRACKED: u64 = 50 << 20;

/// The working tree of `dir` as a tree object, built in a separate index
/// so the real one is not touched. That index is kept between calls: its
/// file stat cache lets `add -A` read only files that changed.
pub fn snapshot_tree(dir: &Path) -> Result<String> {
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
    let mut args: Vec<String> = ["add", "-A", "--", ":/"].map(String::from).to_vec();
    for f in untracked.split('\0').filter(|f| !f.is_empty()) {
        if std::fs::metadata(top.join(f)).is_ok_and(|m| m.len() > MAX_UNTRACKED) {
            args.push(format!(":(top,literal,exclude){f}"));
        }
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    git(dir, Some(&tmp), &args)?;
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
    let tree = snapshot_tree(dir)?;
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
    if git(dir, None, &["rev-list", "--count", REF])?.parse::<usize>().unwrap_or(0) > MAX {
        return trim(dir);
    }
    Ok(c)
}

/// Checkpoints kept, and the count at which older ones are dropped.
#[cfg(not(test))]
const KEEP: usize = 200;
#[cfg(not(test))]
const MAX: usize = 300;
// smaller in tests, which create MAX checkpoints
#[cfg(test)]
const KEEP: usize = 20;
#[cfg(test)]
const MAX: usize = 30;

/// Rebuilds the newest `KEEP` checkpoints as a new chain with the same
/// trees, messages and dates; git gc then removes the older ones.
/// Returns the newest checkpoint.
fn trim(dir: &Path) -> Result<String> {
    let log = git(dir, None, &["log", "--reverse", &format!("-{KEEP}"), "--format=%T%x09%cI%x09%s", REF])?;
    let mut parent: Option<String> = None;
    for l in log.lines() {
        let mut p = l.splitn(3, '\t');
        let (Some(tree), Some(date), msg) = (p.next(), p.next(), p.next().unwrap_or("")) else { continue };
        let mut c = Command::new("git");
        c.arg("-C").arg(dir).args(["commit-tree", "--no-gpg-sign", tree, "-m", msg]);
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
    git(dir, None, &["log", "-200", "--format=%H\t%s\t%cr", REF])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, '\t');
            Some((p.next()?.into(), p.next()?.into(), p.next().unwrap_or("").into()))
        })
        .collect()
}

/// Makes the files in `dir` match checkpoint `c`, after saving the files
/// as they are now as another checkpoint, so the restore can be undone.
/// The index and the branch stay as they are. Returns that checkpoint.
pub fn restore(dir: &Path, c: &str) -> Result<String> {
    let saved = create(dir, "Your files before the last restore")?;
    let want: std::collections::HashSet<String> = git(dir, None, &["ls-tree", "-r", "-z", "--name-only", c])?.split('\0').map(String::from).collect();
    // files here now that the checkpoint did not have, untracked ones included
    let tmp = PathBuf::from(git(dir, None, &["rev-parse", "--absolute-git-dir"])?).join("kelp/checkpoint-index");
    let now = git(dir, Some(&tmp), &["ls-files", "-z"])?;
    for f in now.split('\0').filter(|f| !f.is_empty() && !want.contains(*f)) {
        let _ = std::fs::remove_file(dir.join(f));
    }
    // write the checkpoint's files through the copied index, not the real one
    git(dir, Some(&tmp), &["read-tree", c])?;
    git(dir, Some(&tmp), &["checkout-index", "-a", "-f"])?;
    Ok(saved)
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
        std::fs::write(d.join("big.bin"), vec![0u8; (super::MAX_UNTRACKED + 1) as usize]).unwrap();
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
        // past MAX checkpoints, only the newest KEEP stay, in order
        for i in 0..super::MAX {
            std::fs::write(d.join("a.txt"), format!("{i}\n")).unwrap();
            super::create(&d, &format!("p{i}")).unwrap();
        }
        let l = super::list(&d);
        let last = super::MAX - 1;
        assert!((super::KEEP..=super::MAX).contains(&l.len()), "{} kept", l.len());
        for (i, c) in l.iter().enumerate() {
            assert_eq!(c.1, format!("p{}", last - i));
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
