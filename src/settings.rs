//! View settings kept between runs: pane sizes, diff layout, hidden files.
//! Stored in $XDG_STATE_HOME/kelp/view.json, or ~/.local/state. The folders
//! kelp was opened in are next to it in `folders`, newest first.
use crate::diff::Mode;
use crate::App;
use serde_json::{json, Value};
use std::path::PathBuf;

fn path() -> Option<PathBuf> {
    state("view.json")
}

fn state(name: &str) -> Option<PathBuf> {
    let base = std::env::var("XDG_STATE_HOME").ok().filter(|s| !s.is_empty()).map(PathBuf::from);
    let base = base.or_else(|| std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("kelp").join(name))
}

/// Most folders remembered.
const FOLDERS: usize = 50;

/// `list` with `dir` first and once.
fn put_first(list: Vec<String>, dir: &str) -> Vec<String> {
    let mut v = vec![dir.to_string()];
    v.extend(list.into_iter().filter(|d| d != dir));
    v.truncate(FOLDERS);
    v
}

/// The folders kelp was opened in that still exist, newest first.
pub fn recent_folders() -> Vec<String> {
    let text = state("folders").and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    text.lines().filter(|l| std::path::Path::new(l).is_dir()).map(String::from).collect()
}

/// Puts `dir` first in the list of folders kelp was opened in.
pub fn remember_folder(dir: &str) {
    // tests open scratch repositories, which are not the user's folders
    if cfg!(test) || dir.is_empty() {
        return;
    }
    let Some(p) = state("folders") else { return };
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    let list = put_first(text.lines().map(String::from).collect(), dir);
    let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
    let _ = std::fs::write(p, list.join("\n") + "\n");
}

/// Repositories in the same folders as `recent` that are not in it: a
/// folder counts when it has a `.git`. By name, for the list under the recent ones.
pub fn neighbours(recent: &[String]) -> Vec<String> {
    let mut parents: Vec<&std::path::Path> = vec![];
    for r in recent {
        if let Some(p) = std::path::Path::new(r).parent().filter(|p| !parents.contains(p)) {
            parents.push(p);
        }
    }
    let mut out: Vec<String> = vec![];
    // the newest few parents: a list of every folder ever used would be slow to read
    for p in parents.into_iter().take(8) {
        let Ok(rd) = std::fs::read_dir(p) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            let s = path.to_string_lossy().into_owned();
            if path.join(".git").exists() && !recent.contains(&s) && !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out.sort_by(|a, b| natord::compare_ignore_case(a, b));
    out
}

pub fn load(app: &mut App) {
    let Some(v) = path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return };
    let num = |k: &str, lo: u64, hi: u64| v[k].as_u64().map(|n| n.clamp(lo, hi) as u16);
    if let Some(b) = v["sidebar"].as_bool() {
        app.sidebar = b;
    }
    if let Some(n) = num("sidebar_share", 100, 700) {
        app.sidebar_w = n;
    }
    if let Some(n) = num("diff_split", 150, 850) {
        app.diff_split = n;
    }
    if let (Some(a), Some(b)) = (num("files_left", 0, 900), num("files_right", 50, 950))
        && a + 50 <= b {
            app.browse.borders = [a, b];
        }
    if v["unified"].as_bool() == Some(app.diff.mode == Mode::Split) {
        app.diff.toggle_mode();
    }
    app.diff.set_wrap(v["wrap"].as_bool() == Some(true));
    if let Some(h) = v["hidden"].as_bool() {
        app.browse.hidden = h;
        app.browse.apply_filter();
    }
}

pub fn save(app: &App) {
    let Some(p) = path() else { return };
    let v = json!({
        "sidebar": app.sidebar,
        "sidebar_share": app.sidebar_w,
        "diff_split": app.diff_split,
        "files_left": app.browse.borders[0],
        "files_right": app.browse.borders[1],
        "unified": app.diff.mode == Mode::Unified,
        "wrap": app.diff.wrap,
        "hidden": app.browse.hidden,
    });
    let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
    let _ = std::fs::write(p, v.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_opened_again_moves_to_the_top() {
        let list = put_first(vec!["/a".into(), "/b".into(), "/c".into()], "/b");
        assert_eq!(list, ["/b", "/a", "/c"]);
        let many: Vec<String> = (0..80).map(|i| format!("/r{i}")).collect();
        let list = put_first(many, "/new");
        assert_eq!((list.len(), list[0].as_str(), list[1].as_str()), (FOLDERS, "/new", "/r0"));
    }

    #[test]
    fn repositories_next_to_a_recent_folder_are_listed() {
        let d = std::env::temp_dir().join(format!("kelp-folders-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for sub in ["app/.git", "lib/.git", "notes", "Zed/.git"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        let at = |n: &str| d.join(n).to_string_lossy().into_owned();
        // app is recent, notes is not a repository
        assert_eq!(neighbours(&[at("app")]), [at("lib"), at("Zed")]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
