//! Keys, mouse and actions of browse mode (the Files tab).
use crate::actions::Act;
use crate::browse::{self, Preview};
use crate::picker::{item, Item, Picker};
use crate::{App, Drag, InputKind, View};
use anyhow::{bail, Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Browse-mode lines for the command palette.
pub fn palette_items() -> Vec<Item> {
    vec![
        item("Open", "enter", Act::Open),
        item("Up a folder", "esc", Act::Up),
        item("Filter this folder", "/", Act::Find),
        item("Select or unselect", "v", Act::Mark),
        item("Select all", "ctrl+a", Act::SelectAll),
        item("Copy", "y", Act::Copy),
        item("Cut", "x", Act::Cut),
        item("Paste", "p", Act::Paste),
        item("Move to trash", "d", Act::Trash),
        item("Undo last file change", "ctrl+z", Act::Undo),
        item("Stage or unstage", "s", Act::StageFile),
        item("Edit", "e", Act::Edit),
        item("New file or folder (end with /)", "a", Act::Create),
        item("Rename", "r", Act::Rename),
        item("Open in default app", "o", Act::OpenSystem),
        item("Show or hide hidden files", ".", Act::ToggleHidden),
        item("Copy path", "Y", Act::CopyPath),
        item("Go to folder", "ctrl+l", Act::GoTo),
        item("Home folder", "~", Act::GoHome),
        item("Show changes to this file", "", Act::ShowChanges),
    ]
}

fn menu(app: &App) -> Vec<Item> {
    let mut v = vec![item("Open", "enter", Act::Open), item("Open in default app", "o", Act::OpenSystem)];
    v.extend([
        item("Rename", "r", Act::Rename),
        item("Copy", "y", Act::Copy),
        item("Cut", "x", Act::Cut),
    ]);
    if app.browse.clip.is_some() {
        v.push(item("Paste here", "p", Act::Paste));
    }
    v.extend([item("Move to trash", "d", Act::Trash), item("Copy path", "Y", Act::CopyPath)]);
    if app.in_git {
        v.push(item("Stage or unstage", "s", Act::StageFile));
        v.push(item("Show changes", "", Act::ShowChanges));
        v.push(item("History", "", Act::FileLog));
    }
    v.push(item("All keys", "?", Act::Palette));
    v
}

/// Writes `text` to the system clipboard through the terminal (OSC 52).
pub fn copy_to_clipboard(text: &str) {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in text.as_bytes().chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            out.push(if i <= chunk.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    use std::io::Write;
    let _ = write!(std::io::stdout(), "\x1b]52;c;{out}\x07");
    let _ = std::io::stdout().flush();
}

impl App {
    pub fn files_hints(&self) -> (&'static str, Vec<(&'static str, &'static str)>) {
        if !self.browse.filter.is_empty() {
            return ("FILTER", vec![("enter", "open"), ("esc", "clear filter")]);
        }
        if !self.browse.marked.is_empty() {
            return ("SELECT", vec![("y", "copy"), ("x", "cut"), ("d", "trash"), ("esc", "clear")]);
        }
        let mut h = vec![("enter", "open"), ("e", "edit"), ("a", "new"), ("/", "filter")];
        if self.browse.clip.is_some() {
            h.insert(0, ("p", "paste"));
        }
        ("FILES", h)
    }

    pub fn files_key(&mut self, k: KeyEvent) -> Result<()> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let page = self.browse.list_area.height.max(2) as isize - 1;
        let act = match k.code {
            KeyCode::Left if alt => Act::Back,
            KeyCode::Right if alt => Act::Forward,
            KeyCode::Char('c') if ctrl => Act::Copy,
            KeyCode::Char('x') if ctrl => Act::Cut,
            KeyCode::Char('v') if ctrl => Act::Paste,
            KeyCode::Char('a') if ctrl => Act::SelectAll,
            KeyCode::Char('f') if ctrl => Act::Find,
            KeyCode::Char('l') if ctrl => Act::GoTo,
            KeyCode::Char('z') if ctrl => Act::Undo,
            // ctrl+s from habit must not unstage the file; some terminals send ctrl+h for backspace
            KeyCode::Char(c) if ctrl && c != 'h' => return Ok(()),
            KeyCode::Right | KeyCode::Enter | KeyCode::Char('l') => Act::Open,
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => Act::Up,
            KeyCode::Char('o') => Act::OpenSystem,
            KeyCode::Char('v') => Act::Mark,
            KeyCode::Char('u') => Act::Undo,
            KeyCode::Char('a') => Act::Create,
            KeyCode::Char('r') | KeyCode::F(2) => Act::Rename,
            KeyCode::Delete | KeyCode::Char('d') => Act::Trash,
            KeyCode::Char('y') => Act::Copy,
            KeyCode::Char('x') => Act::Cut,
            KeyCode::Char('p') => Act::Paste,
            KeyCode::Char('/') => Act::Find,
            KeyCode::Char('.') => Act::ToggleHidden,
            KeyCode::Char('Y') => Act::CopyPath,
            KeyCode::Char('~') => Act::GoHome,
            KeyCode::Char('s') => Act::StageFile,
            KeyCode::Char('e') => Act::Edit,
            // esc backs out one level: the filter, then the selection, then up a folder
            KeyCode::Esc if !self.browse.filter.is_empty() || !self.browse.marked.is_empty() => Act::ClearSelection,
            KeyCode::Esc => Act::Up,
            KeyCode::Down | KeyCode::Char('j') => return self.browse_move(1),
            KeyCode::Up | KeyCode::Char('k') => return self.browse_move(-1),
            KeyCode::PageDown => return self.browse_move(page),
            KeyCode::PageUp => return self.browse_move(-page),
            KeyCode::Home | KeyCode::Char('g') => return self.browse_move(isize::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => return self.browse_move(isize::MAX / 2),
            _ => return Ok(()),
        };
        self.act(act)
    }

    fn browse_move(&mut self, d: isize) -> Result<()> {
        self.browse.move_sel(d);
        Ok(())
    }

    pub fn files_mouse(&mut self, m: MouseEvent) -> Result<()> {
        let b = &self.browse;
        let inside = |r: ratatui::layout::Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        let (list, parent, preview) = (b.list_area, b.parent_area, b.preview_area);
        // the bar left of the list is there with three columns, the bar right of it whenever there is a preview
        let bars = [(parent.width > 0).then_some(parent.x + parent.width), (preview.width > 0).then(|| preview.x.saturating_sub(1))];
        let border = bars.iter().position(|&x| x == Some(m.column)).filter(|_| m.row >= list.y && m.row < list.y + list.height);
        // the scrollbars: a press or a drag puts that part in the middle
        let on_bar = preview.width > 2 && m.column == preview.x + preview.width - 1 && inside(preview);
        let on_list_bar = list.width > 1 && m.column == list.x + list.width - 1 && inside(list);
        let press = matches!(m.kind, MouseEventKind::Down(_)) && matches!(self.drag, Drag::None);
        match m.kind {
            MouseEventKind::Moved => self.browse.hot_border = border,
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left)
                if self.browse.preview_len().is_some() && (matches!(self.drag, Drag::Preview) || (on_bar && press)) =>
            {
                self.drag = Drag::Preview;
                let n = self.browse.preview_len().unwrap_or(0);
                self.browse.preview_scroll = crate::style::scrollbar_top(m.row.saturating_sub(preview.y) as usize, preview.height as usize, n);
            }
            // the list keeps its selection in view, so its scrollbar moves the selection
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) if matches!(self.drag, Drag::FilesList) || (on_list_bar && press) => {
                self.drag = Drag::FilesList;
                let (h, n) = (list.height.max(1) as usize, self.browse.entries.len());
                let y = (m.row.saturating_sub(list.y) as usize).min(h - 1);
                self.browse.sel = (y * n.max(h) / h).min(n.saturating_sub(1));
            }
            MouseEventKind::Down(MouseButton::Left) if border.is_some() => {
                self.drag = Drag::Files(border.unwrap_or(0));
                self.browse.hot_border = border;
            }
            MouseEventKind::Drag(MouseButton::Left) if matches!(self.drag, Drag::Files(_)) => {
                let Drag::Files(i) = self.drag else { return Ok(()) };
                // rounded up, so the bar is on the mouse's column
                let total = (preview.x + preview.width).saturating_sub(parent.x).max(1) as u32;
                let at = (m.column.saturating_sub(parent.x) as u32 * 1000).div_ceil(total) as u16;
                let b = &mut self.browse.borders;
                // each column keeps at least a twentieth of the width
                let least = if parent.width > 0 { b[0] + 50 } else { 150 };
                b[i] = if i == 0 { at.clamp(0, b[1] - 50) } else { at.clamp(least, 950) };
            }
            MouseEventKind::Up(_) => {
                self.drag = Drag::None;
                self.browse.hot_border = border;
            }
            MouseEventKind::ScrollDown if inside(preview) => self.browse.preview_scroll += 3,
            MouseEventKind::ScrollUp if inside(preview) => self.browse.preview_scroll = self.browse.preview_scroll.saturating_sub(3),
            MouseEventKind::ScrollDown => self.browse.move_sel(3),
            MouseEventKind::ScrollUp => self.browse.move_sel(-3),
            MouseEventKind::Down(MouseButton::Left) if inside(list) => {
                let Some(i) = self.browse.row_at(m.row) else { return Ok(()) };
                let double = self.last_click.is_some_and(|(t, row)| row == m.row && t.elapsed() < Duration::from_millis(400));
                self.browse.sel = i;
                self.last_click = Some((Instant::now(), m.row));
                if double {
                    self.last_click = None;
                    self.act(Act::Open)?;
                }
            }
            MouseEventKind::Down(MouseButton::Left) if inside(parent) => {
                if let Some(e) = self.browse.parent_entry_at(m.row) {
                    self.browse.up();
                    self.browse.select_name(&e.name);
                }
            }
            MouseEventKind::Down(MouseButton::Left) if inside(preview) => {
                if let (Some(e), Some(dir)) = (self.browse.preview_entry_at(m.row), self.browse.selected().filter(|e| e.dir).cloned()) {
                    self.browse.cd(dir.path);
                    self.browse.select_name(&e.name);
                }
            }
            MouseEventKind::Down(MouseButton::Right) if inside(list) => {
                if let Some(i) = self.browse.row_at(m.row) {
                    self.browse.sel = i;
                }
                self.picker = Some(Picker::menu(menu(self), m.column, m.row + 1));
            }
            _ => {}
        }
        Ok(())
    }

    /// Runs a browse-mode action.
    pub fn files_act(&mut self, a: Act, confirmed: bool) -> Result<()> {
        let sel = self.browse.selected().cloned();
        match a {
            Act::Open => {
                let Some(e) = sel else { return Ok(()) };
                if e.dir {
                    self.browse.cd(e.path);
                } else if matches!(self.browse.preview, Preview::Text(_) | Preview::File { .. }) || e.size == 0 {
                    return self.run_act(Act::EditFile(e.path, 1), false);
                } else {
                    self.open_system(&e.path)?;
                }
            }
            Act::OpenSystem => {
                let Some(e) = sel else { return Ok(()) };
                self.open_system(&e.path)?;
            }
            Act::Up => self.browse.up(),
            Act::Create => self.start_input(InputKind::Create, String::new()),
            Act::Rename => {
                let Some(e) = sel else { return Ok(()) };
                self.start_input(InputKind::Rename, e.name.clone());
                // put the cursor before the extension, so typing changes the name
                if let (Some(inp), Some(dot)) = (self.input.as_mut(), e.name.rfind('.').filter(|&d| d > 0 && !e.dir)) {
                    inp.pos = e.name[..dot].chars().count();
                }
            }
            Act::Trash => {
                let paths = self.browse.targets();
                if paths.is_empty() {
                    return Ok(());
                }
                if !confirmed {
                    let what = if paths.len() == 1 { paths[0].file_name().unwrap_or_default().to_string_lossy().into_owned() } else { format!("{} items", paths.len()) };
                    self.ask(format!("Move {what} to the trash?"), a);
                    return Ok(());
                }
                trash::delete_all(&paths)?;
                self.browse.marked.clear();
                if TRASH_UNDO {
                    self.push_undo(Undo::Trashed(paths.clone()));
                }
                self.toast(format!("Moved {} to the trash{}", plural(paths.len()), if TRASH_UNDO { "; ctrl+z undoes it" } else { "" }), false);
                self.browse.load();
            }
            Act::Copy | Act::Cut => {
                let paths = self.browse.targets();
                let cut = matches!(a, Act::Cut);
                self.toast(format!("{} {}; paste with p", if cut { "Cut" } else { "Copied" }, plural(paths.len())), false);
                self.browse.clip = Some((paths, cut));
                self.browse.marked.clear();
            }
            Act::Paste => {
                let Some(clip) = self.browse.clip.clone() else { bail!("Nothing to paste: copy with y or cut with x first") };
                let names = browse::paste(&clip, &self.browse.cwd)?;
                let to: Vec<PathBuf> = names.iter().map(|n| self.browse.cwd.join(n)).collect();
                if clip.1 {
                    self.browse.clip = None;
                    self.push_undo(Undo::Moved(clip.0.iter().cloned().zip(to).collect()));
                } else {
                    self.push_undo(Undo::Created(to));
                }
                self.toast(format!("Pasted {}", plural(names.len())), false);
                self.browse.load();
                if let Some(first) = names.first() {
                    self.browse.select_name(first);
                }
            }
            Act::Mark => {
                self.browse.toggle_mark();
                self.browse.move_sel(1);
            }
            Act::SelectAll => {
                self.browse.marked = self.browse.entries.iter().map(|e| e.path.clone()).collect();
            }
            Act::ClearSelection => {
                if !self.browse.filter.is_empty() {
                    self.browse.clear_filter();
                } else {
                    self.browse.marked.clear();
                }
            }
            Act::Find => {
                let current = self.browse.filter.clone();
                self.start_input(InputKind::Filter, current);
            }
            Act::ToggleHidden => {
                self.browse.hidden = !self.browse.hidden;
                self.browse.apply_filter();
            }
            Act::CopyPath => {
                let Some(e) = sel else { return Ok(()) };
                copy_to_clipboard(&e.path.to_string_lossy());
                self.toast(format!("Copied {}", e.path.display()), false);
            }
            Act::GoTo => {
                let here = format!("{}/", self.browse.cwd.display());
                self.start_input(InputKind::GoTo, here);
            }
            Act::GoHome => {
                if let Some(h) = crate::disk::home() {
                    self.browse.cd(h);
                }
            }
            Act::StageFile => {
                let Some(e) = sel else { return Ok(()) };
                let p = e.path.to_string_lossy();
                if !crate::git::is_staged(&p)? {
                    self.change_index("stage", |_| crate::git::run(&["add", "-A", "--", &p]))?;
                    self.toast(format!("Staged {}", e.name), false);
                } else {
                    self.change_index("unstage", |_| crate::git::unstage(&p))?;
                    self.toast(format!("Unstaged {}", e.name), false);
                }
                self.browse.load();
            }
            Act::ShowChanges => {
                let Some(e) = sel else { return Ok(()) };
                self.view = View::Changes;
                self.reload()?;
                let rel = e.path.strip_prefix(&self.state.root).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                match self.diff.files.iter().position(|f| f.path == rel) {
                    Some(i) => self.diff.goto_file(i),
                    None => self.toast(format!("{} has no changes", e.name), false),
                }
            }
            Act::Undo => {
                // the newest step, whether a file change or a stage; one in
                // another repository waits until that is open again
                let at = match self.next_undo()? {
                    (_, Some(i)) => return self.git_undo(i, confirmed),
                    (at, None) => at,
                };
                // a new file that has text in it by now is not thrown away without asking
                if let (false, Some(Undo::Made(_, p))) = (confirmed, self.undo.last()) {
                    let typed = self.editor.as_ref().is_some_and(|e| e.path == *p && e.dirty());
                    let folder = p.is_dir();
                    let filled = if folder { std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_some()) } else { std::fs::metadata(p).is_ok_and(|m| m.len() > 0) };
                    if typed || filled {
                        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        self.ask(format!("Move {name} to the trash? It has {} in it now", if folder { "files" } else { "text" }), Act::Undo);
                        return Ok(());
                    }
                }
                self.undo_order.remove(at);
                let Some(u) = self.undo.pop() else { bail!("Nothing to undo") };
                let made = matches!(u, Undo::Made(..));
                let what = u.revert()?;
                // the file open in the editor went to the trash with it
                if made && self.editor.as_ref().is_some_and(|e| !e.path.exists()) {
                    self.editor = None;
                }
                self.toast(what, false);
                self.browse.load();
            }
            Act::Back => self.browse.back(),
            Act::Forward => self.browse.forward(),
            _ => {}
        }
        Ok(())
    }

    /// Where a new file goes: beside the file being edited, else in the
    /// folder open in Files.
    pub fn create_dir(&self) -> PathBuf {
        match (&self.view, &self.editor) {
            (View::Edit, Some(e)) => e.path.parent().map_or(self.browse.cwd.clone(), PathBuf::from),
            _ => self.browse.cwd.clone(),
        }
    }

    pub fn open_system(&mut self, path: &std::path::Path) -> Result<()> {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let mut child = std::process::Command::new(opener)
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .with_context(|| format!("running {opener}"))?;
        // without a wait, the finished opener stays in the process list until kelp quits
        std::thread::spawn(move || child.wait());
        self.toast(format!("Opened {} in its default app", path.file_name().unwrap_or_default().to_string_lossy()), false);
        Ok(())
    }

    /// Browse-mode text inputs, run on enter. Filter runs on every key.
    pub fn files_submit(&mut self, kind: &InputKind, text: &str) -> Result<()> {
        match kind {
            InputKind::Filter => {}
            InputKind::Create => {
                let (p, top) = browse::create(&self.create_dir(), text)?;
                self.push_undo(Undo::Made(top, p.clone()));
                self.browse.load();
                let first = p.strip_prefix(&self.browse.cwd).ok().and_then(|r| r.components().next()).map(|c| c.as_os_str().to_string_lossy().into_owned());
                if let Some(name) = first {
                    self.browse.select_name(&name);
                }
                // a new file opens in the editor
                if p.is_file() {
                    self.run_act(Act::EditFile(p, 1), false)?;
                }
            }
            InputKind::Rename => {
                let Some(e) = self.browse.selected().cloned() else { return Ok(()) };
                if text != e.name {
                    browse::rename(&e.path, text)?;
                    self.push_undo(Undo::Moved(vec![(e.path.clone(), e.path.with_file_name(text))]));
                    self.browse.load();
                    self.browse.select_name(text);
                    // a name that starts with a dot leaves the list unless hidden files show
                    if self.browse.selected().is_none_or(|s| s.name != text) && text.starts_with('.') {
                        self.toast(format!("Renamed to {text}, a hidden file: . shows those"), false);
                    }
                }
            }
            InputKind::GoTo => {
                // only a ~ in front is the home folder: names can hold one
                let p = match (text.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with('/')), crate::disk::home()) {
                    (Some(rest), Some(home)) => home.join(rest.trim_start_matches('/')),
                    _ => std::path::PathBuf::from(text),
                };
                if p.is_dir() {
                    self.browse.cd(p);
                } else if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
                    if !dir.is_dir() {
                        bail!("No such folder: {}", dir.display());
                    }
                    self.browse.cd(dir.to_path_buf());
                    self.browse.select_name(&name.to_string_lossy());
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Whether kelp can take files back out of the trash. macOS has no way to ask
/// where a file in the trash came from.
const TRASH_UNDO: bool = cfg!(not(target_os = "macos"));

#[cfg(target_os = "macos")]
fn untrash(_: &[PathBuf]) -> Result<usize> {
    bail!("kelp cannot take files out of the macOS trash: use Put Back in Finder")
}

/// Puts the newest trash entry of each path back. Returns how many there were.
#[cfg(not(target_os = "macos"))]
fn untrash(paths: &[PathBuf]) -> Result<usize> {
    let mut items = trash::os_limited::list()?;
    items.sort_by_key(|i| std::cmp::Reverse(i.time_deleted));
    let mut back = vec![];
    for p in paths {
        if let Some(i) = items.iter().position(|i| &i.original_path() == p) {
            back.push(items.remove(i));
        }
    }
    let n = back.len();
    trash::os_limited::restore_all(back).map_err(|e| anyhow::anyhow!("Could not restore: {e}"))?;
    Ok(n)
}

/// A file change that ctrl+z can take back.
pub enum Undo {
    Trashed(Vec<PathBuf>),
    /// new paths from a paste; undo moves them to the trash
    Created(Vec<PathBuf>),
    /// a new file or folder: the topmost path made for it, and the path itself
    Made(PathBuf, PathBuf),
    /// (from, to) of a rename or cut and paste
    Moved(Vec<(PathBuf, PathBuf)>),
}

impl Undo {
    fn revert(self) -> Result<String> {
        Ok(match self {
            Undo::Trashed(paths) => {
                format!("Restored {} from the trash", plural(untrash(&paths)?))
            }
            Undo::Created(paths) => {
                trash::delete_all(&paths)?;
                format!("Undid: moved {} to the trash", plural(paths.len()))
            }
            Undo::Made(top, path) => {
                // the folders made for it go too, up to the first that holds something else by now
                let mut target = path.clone();
                while target != top
                    && let Some(parent) = target.parent()
                    && std::fs::read_dir(parent).is_ok_and(|d| d.count() == 1)
                {
                    target = parent.to_path_buf();
                }
                trash::delete_all([&target])?;
                format!("Undid creating {}: it is in the trash", path.file_name().unwrap_or_default().to_string_lossy())
            }
            Undo::Moved(pairs) => {
                for (from, to) in &pairs {
                    if from.exists() {
                        bail!("Could not undo: {} exists again", from.display());
                    }
                    std::fs::rename(to, from)?;
                }
                format!("Undid: moved {} back", plural(pairs.len()))
            }
        })
    }
}

fn plural(n: usize) -> String {
    if n == 1 { "1 item".into() } else { format!("{n} items") }
}

impl App {
    /// Every file under the repository, or under the open folder outside
    /// git, for quick open in the palette.
    pub fn file_items(&self) -> Vec<Item> {
        let (base, list) = if self.in_git {
            let out = crate::git::git(&["ls-files", "-z", "--cached", "--others", "--exclude-standard"]).unwrap_or_default();
            (PathBuf::from(&self.state.root), out.split('\0').filter(|l| !l.is_empty()).map(String::from).collect::<Vec<_>>())
        } else {
            let mut v = vec![];
            walk(&self.browse.cwd, &self.browse.cwd, &mut v, 0);
            (self.browse.cwd.clone(), v)
        };
        let mut seen = std::collections::HashSet::new();
        list.into_iter()
            .filter(|l| seen.insert(l.clone()))
            .take(50_000)
            .map(|rel| {
                let path = base.join(&rel);
                item(rel, "", Act::OpenPath(path)).search_only()
            })
            .collect()
    }
}

/// Files under `dir`, without hidden ones, at most 20000 and 8 folders deep.
fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>, depth: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if out.len() >= 20_000 {
            return;
        }
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() && depth < 8 => walk(base, &p, out, depth + 1),
            Ok(t) if t.is_file() => out.push(p.strip_prefix(base).unwrap_or(&p).to_string_lossy().into_owned()),
            _ => {}
        }
    }
}
