//! Where kelp keeps its files, and writing them so that a crash, a full
//! disk or a second kelp cannot leave half a file.
use std::io::{Result, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// An environment variable holding a path; unset and empty are the same.
pub fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

pub fn home() -> Option<PathBuf> {
    env_path("HOME")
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

/// Replaces `path` in one step: readers see the old text or the new one. A
/// link stays a link, and the file keeps its mode; a new one gets `mode`.
fn replace(path: &Path, bytes: &[u8], mode: u32, sync: bool) -> Result<()> {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mode = std::fs::metadata(&path).map_or(mode, |m| m.permissions().mode() & 0o777);
    // the process id: two kelps that write at once must not share this file
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let res = (|| {
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        f.write_all(bytes)?;
        if sync {
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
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
    std::fs::create_dir_all(path.parent()?).ok()?;
    let f = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
    for _ in 0..200 {
        match f.try_lock() {
            Ok(()) => return Some(f),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Err(_) => return None,
        }
    }
    None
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
    fn shell_words_are_quoted_when_they_need_it() {
        assert_eq!(shell_word("/usr/bin/kelp"), "/usr/bin/kelp");
        assert_eq!(shell_word("/my code/it's"), r"'/my code/it'\''s'");
        assert_eq!(shell_word("a$(b)"), "'a$(b)'");
    }
}
