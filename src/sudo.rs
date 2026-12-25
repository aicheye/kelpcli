//! The real file behind the copy that sudoedit opens in kelp.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static FILES: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Reads what sudoedit was started with. Its paths count from the folder
/// kelp starts in, so this runs before kelp changes folder. Linux only.
pub fn init() {
    let _ = FILES.set(arguments().unwrap_or_default());
}

fn arguments() -> Option<Vec<PathBuf>> {
    let line = std::fs::read(format!("/proc/{}/cmdline", std::os::unix::process::parent_id())).ok()?;
    let line = String::from_utf8(line).ok()?;
    let mut args = line.split('\0').filter(|a| !a.is_empty());
    let program = Path::new(args.next()?).file_name()?.to_str()?;
    let here = std::env::current_dir().ok()?;
    program.starts_with("sudo").then(|| args.map(|a| here.join(a)).collect())
}

/// The file that `path` is sudoedit's copy of.
pub fn original(path: &Path) -> Option<PathBuf> {
    find(path, FILES.get()?)
}

/// sudo-rs keeps the name: /tmp/sudoers-Ab12Cd/0/x.conf. The older sudo adds
/// eight letters before the extension: /var/tmp/xAb12Cd34.conf.
fn find(copy: &Path, files: &[PathBuf]) -> Option<PathBuf> {
    if !["/tmp", "/var/tmp", "/usr/tmp"].iter().any(|d| copy.starts_with(d)) {
        return None;
    }
    let name = copy.file_name()?.to_str()?;
    let in_folder = copy.ancestors().skip(1).filter_map(|d| d.file_name()).any(|n| n.to_string_lossy().starts_with("sudoers-"));
    let mut found = files.iter().filter(|f| {
        let Some(real) = f.file_name().and_then(|n| n.to_str()) else { return false };
        if in_folder {
            return real == name;
        }
        let (stem, ext) = real.split_at(real.rfind('.').unwrap_or(real.len()));
        let added = name.strip_prefix(stem).and_then(|r| r.strip_suffix(ext));
        added.is_some_and(|a| a.len() == 8 && a.bytes().all(|b| b.is_ascii_alphanumeric()))
    });
    // two files with one name: which of them this is, is not known
    match (found.next(), found.next()) {
        (Some(f), None) => Some(f.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_file_behind_a_copy() {
        let files: Vec<PathBuf> = ["/srv/.env", "/etc/hosts", "/etc/a/x.conf", "/etc/b/x.conf"].map(PathBuf::from).to_vec();
        let real = |p: &str| find(Path::new(p), &files).map(|f| f.display().to_string());
        assert_eq!(real("/var/tmp/Ab12Cd34.env").as_deref(), Some("/srv/.env"));
        assert_eq!(real("/var/tmp/hostsAb12Cd34").as_deref(), Some("/etc/hosts"));
        assert_eq!(real("/tmp/sudoers-Ab12Cd/0/.env").as_deref(), Some("/srv/.env"));
        // not copies
        assert_eq!(real("/tmp/.env"), None);
        assert_eq!(real("/var/tmp/other.env"), None);
        assert_eq!(real("/srv/Ab12Cd34.env"), None);
        // either of two files
        assert_eq!(real("/tmp/sudoers-Ab12Cd/2/x.conf"), None);
    }
}
