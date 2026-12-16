//! View settings kept between runs: pane sizes, diff layout, hidden files.
//! Stored in $XDG_STATE_HOME/kelp/view.json, or ~/.local/state.
use crate::diff::Mode;
use crate::App;
use serde_json::{json, Value};
use std::path::PathBuf;

fn path() -> Option<PathBuf> {
    let base = std::env::var("XDG_STATE_HOME").ok().filter(|s| !s.is_empty()).map(PathBuf::from);
    let base = base.or_else(|| std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("kelp/view.json"))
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
        "hidden": app.browse.hidden,
    });
    let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
    let _ = std::fs::write(p, v.to_string());
}
