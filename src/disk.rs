//! Where kelp keeps its files, and writing them so that a crash, a full
//! disk or a second kelp cannot leave half a file.
use std::io::{ErrorKind, Result, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// An environment variable holding a path; unset and empty are the same.
pub fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

pub fn home() -> Option<PathBuf> {
    env_path("HOME")
}

/// A typed path. Only a ~ in front is the home folder: names can hold one.
pub fn from_tilde(text: &str) -> PathBuf {
    match (text.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with('/')), home()) {
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(text),
    }
}

/// $XDG_CONFIG_HOME, or ~/.config
pub fn config_home() -> Option<PathBuf> {
    env_path("XDG_CONFIG_HOME").or_else(|| Some(home()?.join(".config")))
}

/// kelp's own state: $XDG_STATE_HOME/kelp, or ~/.local/state/kelp
pub fn state_dir() -> Option<PathBuf> {
    let base = env_path("XDG_STATE_HOME").or_else(|| Some(home()?.join(".local/state")))?;
    Some(base.join("kelp"))
}

/// Claude Code's folder: $CLAUDE_CONFIG_DIR, or ~/.claude
pub fn claude_dir() -> Option<PathBuf> {
    env_path("CLAUDE_CONFIG_DIR").or_else(|| Some(home()?.join(".claude")))
}

/// The file that `path` leads to through links, one that is not there yet included.
fn target(path: &Path) -> PathBuf {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        if let Ok(real) = std::fs::canonicalize(&p) {
            return real;
        }
        let Ok(to) = std::fs::read_link(&p) else { break };
        p = p.parent().unwrap_or(Path::new("")).join(to);
    }
    p
}

/// Writes `bytes` to a new file beside `path`, for a rename over it. The
/// process id is in its name: two kelps that write at once must not share it.
fn beside(path: &Path, bytes: &[u8], mode: u32, sync: bool) -> Result<PathBuf> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // a file name has at most 255 bytes, and this one is longer than `path`'s
    let name: String = name.chars().take(40).collect();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let res = (|| {
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        // what the umask took from the mode of a file that is there already comes back
        if let Ok(m) = std::fs::metadata(path) {
            f.set_permissions(std::fs::Permissions::from_mode(m.permissions().mode() & 0o777))?;
        }
        f.write_all(bytes)?;
        if sync {
            f.sync_all()?;
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map(|()| tmp)
}

fn rename(tmp: &Path, path: &Path) -> Result<()> {
    std::fs::rename(tmp, path).inspect_err(|_| drop(std::fs::remove_file(tmp)))
}

/// Replaces `path` in one step: readers see the old text or the new one. A
/// link stays a link, and the file keeps its mode; a new one gets `mode`.
fn replace(path: &Path, bytes: &[u8], mode: u32, sync: bool) -> Result<()> {
    let path = target(path);
    std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    rename(&beside(&path, bytes, mode, sync)?, &path)
}

/// Whether a new file in place of `path` would lose something: another name
/// of the same file, its owner, or attributes such as an access list.
fn needs_its_inode(path: &Path, old: &std::fs::Metadata, new: &std::fs::Metadata) -> bool {
    // every file has these two, and a new one gets its own
    let usual: [&[u8]; 2] = [b"security.selinux", b"com.apple.provenance"];
    let mut names = vec![0u8; 64 << 10];
    let others = match rustix::fs::listxattr(path, &mut names[..]) {
        Ok(n) => names[..n].split(|b| *b == 0).any(|a| !a.is_empty() && !usual.contains(&a)),
        Err(rustix::io::Errno::NOTSUP) => false,
        Err(_) => true,
    };
    old.nlink() > 1 || (old.uid(), old.gid()) != (new.uid(), new.gid()) || others
}

/// Saves a file of the user's, so that a crash or a full disk does not cost
/// its text. Mostly by a rename, as above. Where that would lose something,
/// the file is written over, with a copy of the new text kept until it is done.
pub fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let path = target(path);
    std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    let full = |e: &std::io::Error| matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded);
    let old = match std::fs::metadata(&path) {
        Ok(m) => m,
        // new: nothing to lose
        Err(e) if e.kind() == ErrorKind::NotFound => return rename(&beside(&path, bytes, 0o666, true)?, &path),
        Err(e) => return Err(e),
    };
    // a file the user may not write is not replaced, though the folder would allow it
    drop(std::fs::OpenOptions::new().write(true).open(&path)?);
    if old.is_file() {
        match beside(&path, bytes, 0o600, true) {
            Ok(tmp) => {
                // the rename fails for a file that is mounted by itself, as in a container
                if std::fs::metadata(&tmp).is_ok_and(|new| !needs_its_inode(&path, &old, &new)) && rename(&tmp, &path).is_ok() {
                    return Ok(());
                }
                let _ = std::fs::remove_file(&tmp);
            }
            Err(e) if full(&e) => return Err(e),
            // a folder where no file can be made
            Err(_) => {}
        }
    }
    let copy = state_dir().map(|d| d.join("unsaved").join(format!("{}-{}", std::process::id(), path.file_name().unwrap_or_default().to_string_lossy())));
    let copy = match copy.map(|c| replace(&c, bytes, 0o600, true).map(|()| c)) {
        Some(Ok(c)) => Some(c),
        Some(Err(e)) if full(&e) => return Err(e),
        _ => None,
    };
    let res = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).truncate(true).open(&path)?;
        f.write_all(bytes)?;
        f.sync_all().or_else(|e| if old.is_file() { Err(e) } else { Ok(()) })
    })();
    match (res, copy) {
        (Ok(()), Some(c)) => {
            let _ = std::fs::remove_file(c);
            Ok(())
        }
        (Err(e), Some(c)) => Err(std::io::Error::new(e.kind(), format!("{e}. {} may be cut off; your text is in {}", path.display(), c.display()))),
        (res, None) => res,
    }
}

pub fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    replace(path, bytes.as_ref(), 0o644, true)
}

/// The same without waiting for the disk, for what is written while the mouse moves.
pub fn write_quick(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    replace(path, bytes.as_ref(), 0o644, false)
}

/// For a file that holds a token: only the user can read it.
pub fn write_private(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    replace(path, bytes.as_ref(), 0o600, true)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

/// Waits until no other kelp holds the lock file `path`, and holds it until
/// the result is dropped. After 2 seconds, or on a disk without locks, goes on without.
pub fn lock(path: &Path) -> Option<std::fs::File> {
    lock_for(path, 2).ok().flatten()
}

/// The same for `secs` seconds, and an error when another kelp still holds it then.
pub fn lock_for(path: &Path, secs: u64) -> Result<Option<std::fs::File>> {
    let open = || {
        std::fs::create_dir_all(path.parent()?).ok()?;
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok()
    };
    let Some(f) = open() else { return Ok(None) };
    let start = std::time::Instant::now();
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(Some(f)),
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed().as_secs() >= secs => return Err(std::io::Error::new(ErrorKind::TimedOut, "another kelp is still busy with it")),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Err(_) => return Ok(None),
        }
    }
}

/// A short name for `bytes` that is the same in every version of kelp (FNV-1a).
pub fn hash(bytes: &[u8]) -> String {
    let h = bytes.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3));
    format!("{h:016x}")
}

/// `s` as one word of a shell command.
pub fn shell_word(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:@%+=,".contains(&b)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_file_keeps_its_link_and_mode() {
        let d = std::env::temp_dir().join(format!("kelp-disk-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (real, link) = (d.join("real"), d.join("link"));
        std::fs::write(&real, "old").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("real", &link).unwrap();
        write(&link, "new").unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("real"));
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        write_private(&real, "token").unwrap();
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
        // nothing else is left in the folder
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_saved_file_keeps_its_mode_links_and_other_names() {
        let d = std::env::temp_dir().join(format!("kelp-save-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let at = |n: &str| d.join(n);
        let read = |n: &str| std::fs::read_to_string(at(n)).unwrap();
        let mode = |n: &str, m: u32| std::fs::set_permissions(at(n), std::fs::Permissions::from_mode(m)).unwrap();
        std::fs::write(at("a"), "old").unwrap();
        // a mode that the usual umask would cut
        mode("a", 0o775);
        std::os::unix::fs::symlink("a", at("link")).unwrap();
        save(&at("link"), b"new").unwrap();
        assert_eq!((read("a").as_str(), std::fs::metadata(at("a")).unwrap().permissions().mode() & 0o777), ("new", 0o775));
        assert!(at("link").is_symlink());
        // a second name of the same file sees the new text
        std::fs::hard_link(at("a"), at("b")).unwrap();
        save(&at("a"), b"newer").unwrap();
        assert_eq!(read("b"), "newer");
        // a link to a file that is not there yet makes that file
        std::os::unix::fs::symlink("later", at("to-later")).unwrap();
        save(&at("to-later"), b"x").unwrap();
        assert!(at("to-later").is_symlink() && read("later") == "x");
        // a new file, in a new folder, with the longest name there is
        let long = format!("sub/{}", "x".repeat(255));
        save(&at(&long), b"n").unwrap();
        save(&at(&long), b"m").unwrap();
        assert_eq!(read(&long), "m");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 6);
        assert_eq!(std::fs::read_dir(d.join("sub")).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn shell_words_are_quoted_when_they_need_it() {
        assert_eq!(shell_word("/usr/bin/kelp"), "/usr/bin/kelp");
        assert_eq!(shell_word("/my code/it's"), r"'/my code/it'\''s'");
        assert_eq!(shell_word("a$(b)"), "'a$(b)'");
    }
}
