mod actions;
mod browse;
mod checkpoints;
mod setup;
mod changes;
mod cli;
mod diff;
mod edit;
mod files;
mod ide;
mod git;
mod jobs;
mod notes;
mod picker;
mod preview;
mod settings;
mod style;
mod syntax;

use actions::Act;
use anyhow::Result;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use diff::Diff;
use picker::{item, Picked, Picker};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Widget};
use ratatui::{DefaultTerminal, Frame};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The two tabs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Files,
    Changes,
    Edit,
}

/// Which pane of the Changes tab takes the keys.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Git,
    Diff,
}

/// A pane border being dragged with the mouse.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Drag {
    None,
    Sidebar,
    DiffSplit,
    /// the Files tab border with this index: 0 left of the list, 1 right of it
    Files(usize),
}

pub struct App {
    view: View,
    /// the tab to go back to when the editor is left with esc
    edit_from: View,
    editor: Option<edit::Editor>,
    /// started as `kelp <file>`: only the editor shows, and closing the
    /// file quits. Switching to Files or Changes (1, 2) ends it.
    solo: bool,
    find_text: String,
    undo: Vec<files::Undo>,
    git_undos: Vec<actions::GitUndo>,
    /// which list each undo step is in, newest last: true for git
    undo_order: Vec<bool>,
    /// the folder the Changes tab last matched, to follow the Files tab
    synced: Option<(PathBuf, Option<PathBuf>)>,
    /// the server Claude Code connects to, as to VS Code
    ide: Option<ide::Ide>,
    focus: Focus,
    in_git: bool,
    browse: browse::Browse,
    /// what the diff shows, as `git diff` args; empty is the working tree
    args: Vec<String>,
    /// earlier and later diffs, for back and forward
    history: Vec<Vec<String>>,
    hpos: usize,
    diff: Diff,
    hl: syntax::Highlighter,
    store: notes::Store,
    /// the selection last written for the agent hooks, so it is written once per change
    shared: Option<ide::Selection>,
    /// what this window wrote to selection.json, so it removes only its own
    shared_raw: String,
    state: git::RepoState,
    /// recent commits for the git pane: (hash, subject)
    recent: Vec<(String, String)>,
    git_rows: Vec<changes::GitRow>,
    git_sel: usize,
    git_scroll: usize,
    sidebar: bool,
    /// the git pane's width, in thousandths of the window
    sidebar_w: u16,
    /// where the diff's old/new columns meet, in thousandths of its width
    diff_split: u16,
    drag: Drag,
    // areas from the last draw, for the mouse
    files_area: Rect,
    git_list: Rect,
    commit_box: Rect,
    push_button: Rect,
    pull_button: Rect,
    diff_area: Rect,
    /// tab areas for clicks; None is the ✕ that closes the editor
    tabs: Vec<(Rect, Option<View>)>,
    /// whether the last click was on the left column, for notes on the old side
    left: bool,
    last_click: Option<(Instant, u16)>,
    input: Option<Input>,
    picker: Option<Picker>,
    /// the diff to go back to when a previewing list is closed with esc
    picker_from: Option<Vec<String>>,
    /// names for diffs that have no name in git, such as a checkpoint's
    labels: std::collections::HashMap<Vec<String>, String>,
    /// a command to run in the terminal, outside the window
    pending: Option<Vec<String>>,
    /// a running git command and the word for its success message
    job: Option<(jobs::Job, String)>,
    /// a toast in the top-right corner: text, whether it is an error, when shown
    message: Option<(String, bool)>,
    message_at: Instant,
    /// working tree state at the last load, to reload when it changes
    fingerprint: String,
    checked: Instant,
    ticked: Instant,
    /// a drag in the diff that selects lines
    diff_drag: bool,
    cursor_bar: bool,
    quit: bool,
}

pub enum InputKind {
    Note { anchor: Option<(String, &'static str, u32)>, reply_to: Option<String> },
    /// `from`: the commit or branch it starts at; None is HEAD
    NewBranch { from: Option<String> },
    RenameBranch(String),
    /// a new branch in a new worktree
    NewWorktree,
    /// `all`: nothing is staged, so the commit takes every change
    Commit { all: bool },
    Amend,
    Filter,
    Create,
    Rename,
    GoTo,
    Find,
    GoLine,
}

/// A text box drawn where its action happens: under the line or file it
/// is about, or over the commit box.
struct Input {
    kind: InputKind,
    text: String,
    /// cursor position in chars
    pos: usize,
    at: Rect,
}

impl App {
    fn reload(&mut self) -> Result<()> {
        if !self.in_git {
            return Ok(());
        }
        let (mode, cursor, scroll) = (self.diff.mode, self.diff.cursor, self.diff.scroll);
        let folded = std::mem::take(&mut self.diff.folded);
        self.state = git::state();
        self.fingerprint = git::fingerprint();
        self.recent = git::git(&["log", "-30", "--format=%H\t%s"])
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t').map(|(h, s)| (h.to_string(), s.to_string())))
            .collect();
        let mut d = Diff::new(git::load(&self.args)?, style::Tints::detect_cached());
        if d.mode != mode {
            d.toggle_mode();
        }
        // files changed: notes move with the lines they are on
        let _ = self.store.follow_lines();
        d.notes = self.store.notes.clone();
        d.keep_folds(folded);
        d.cursor = cursor;
        d.scroll = scroll;
        // a reload keeps the selection and the mouse position
        d.anchor = self.diff.anchor;
        d.visual = self.diff.visual;
        d.hover = self.diff.hover;
        d.height = self.diff.height;
        d.move_cursor(0);
        self.diff = d;
        Ok(())
    }

    /// Opens another diff and records it for back and forward.
    fn navigate(&mut self, args: Vec<String>) -> Result<()> {
        self.view = View::Changes;
        if self.history.get(self.hpos) == Some(&args) {
            return self.show(args);
        }
        self.history.truncate(self.hpos + 1);
        self.history.push(args);
        self.hpos = self.history.len() - 1;
        self.show(self.history[self.hpos].clone())
    }

    fn go(&mut self, dir: isize) -> Result<()> {
        let to = self.hpos as isize + dir;
        if to < 0 || to as usize >= self.history.len() {
            return Ok(());
        }
        self.hpos = to as usize;
        self.show(self.history[self.hpos].clone())
    }

    /// Shows a diff without recording it, e.g. while a list previews.
    fn show(&mut self, args: Vec<String>) -> Result<()> {
        if args != self.args {
            self.args = args;
            self.diff.cursor = 0;
            self.diff.scroll = 0;
            self.diff.folded.clear();
            self.diff.anchor = None;
            self.diff.visual = false;
        }
        self.reload()
    }

    /// Points the Changes tab at the repository of the folder open in Files,
    /// and at the selected file there. `force` moves the cursor even when
    /// the folder is the same as last time.
    fn sync_repo(&mut self, force: bool) -> Result<()> {
        let cwd = self.browse.cwd.clone();
        let sel = self.browse.selected().filter(|e| !e.dir).map(|e| e.path.clone());
        let key = (cwd.clone(), sel.clone());
        if !force && self.synced.as_ref() == Some(&key) {
            return Ok(());
        }
        let moved = self.synced.as_ref() != Some(&key);
        self.synced = Some(key);
        let root = std::process::Command::new("git")
            .args(["-C", &cwd.to_string_lossy(), "rev-parse", "--show-toplevel"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        let Some(root) = root else {
            self.in_git = false;
            self.diff = Diff::new(vec![], style::Tints::detect_cached());
            self.state = git::RepoState::default();
            return Ok(());
        };
        if !self.in_git || root != self.state.root {
            std::env::set_current_dir(&root)?;
            if let Some(ide) = &self.ide {
                ide.write_lock(&root);
            }
            self.in_git = true;
            self.store = notes::Store::open_or_empty(std::path::Path::new("."));
            self.args.clear();
            self.history = vec![vec![]];
            self.hpos = 0;
            self.diff.folded.clear();
            self.diff.cursor = 0;
            self.diff.scroll = 0;
        }
        self.reload()?;
        if !moved || !self.args.is_empty() {
            return Ok(());
        }
        // the selected file, or else the first change inside the folder
        let rel = |p: &std::path::Path| p.strip_prefix(&root).ok().map(|r| r.to_string_lossy().into_owned());
        let file = sel.as_deref().and_then(rel);
        let dir = rel(&cwd).unwrap_or_default();
        let at = file
            .and_then(|f| self.diff.files.iter().position(|x| x.path == f))
            .or_else(|| self.diff.files.iter().position(|x| dir.is_empty() || x.path.starts_with(&format!("{dir}/"))));
        if let Some(i) = at {
            self.diff.goto_file(i);
        }
        Ok(())
    }

    /// What Claude Code sees as selected: the editor's selection or cursor,
    /// the diff line under the cursor, or the file selected in Files.
    fn ide_selection(&self) -> Option<ide::Selection> {
        match self.view {
            View::Edit => {
                let e = self.editor.as_ref()?;
                let c = e.ta.cursor();
                let (start, end) = e.ta.selection_range().unwrap_or(((c.0, c.1), (c.0, c.1)));
                let lines = e.ta.lines();
                let byte = |r: usize, ch: usize| lines[r].char_indices().nth(ch).map_or(lines[r].len(), |(i, _)| i);
                let mut text = String::new();
                for (r, l) in lines.iter().enumerate().take(end.0 + 1).skip(start.0) {
                    let a = if r == start.0 { byte(r, start.1) } else { 0 };
                    let b = if r == end.0 { byte(r, end.1) } else { l.len() };
                    text.push_str(&l[a..b.max(a)]);
                    if r != end.0 {
                        text.push('\n');
                    }
                }
                let path = e.path.to_string_lossy().into_owned();
                Some(ide::Selection { path, text, start: (start.0, byte(start.0, start.1)), end: (end.0, byte(end.0, end.1)) })
            }
            View::Changes if self.in_git => {
                let root = std::path::Path::new(&self.state.root);
                // the line under the cursor counts as selected, so "this line" means it
                if let Some((file, first, last, text)) = self.diff.selected_lines(self.left) {
                    let path = root.join(file).to_string_lossy().into_owned();
                    let end = text.lines().last().map_or(0, str::len);
                    return Some(ide::Selection { path, start: (first as usize - 1, 0), end: (last as usize - 1, end), text });
                }
                let (f, _) = self.diff.cursor_target()?;
                let path = root.join(&self.diff.files.get(f)?.path).to_string_lossy().into_owned();
                Some(ide::Selection { path, ..Default::default() })
            }
            View::Files => {
                let e = self.browse.selected().filter(|e| !e.dir)?;
                Some(ide::Selection { path: e.path.to_string_lossy().into_owned(), ..Default::default() })
            }
            _ => None,
        }
    }

    /// Lines picked on purpose: a selection in the editor, or lines
    /// selected with v in a diff. The cursor alone does not count.
    fn real_selection(&self) -> Option<ide::Selection> {
        let picked = match self.view {
            View::Edit => self.editor.as_ref().is_some_and(|e| e.ta.selection_range().is_some()),
            View::Changes => self.diff.anchor.is_some(),
            _ => false,
        };
        self.ide_selection().filter(|s| picked && !s.text.is_empty())
    }

    /// Writes the selection to <git dir>/kelp/selection.json, where `kelp
    /// hook prompt` reads it for any agent; with none, removes the file.
    fn share_selection(&mut self, sel: Option<ide::Selection>) {
        if sel == self.shared || self.store.path.as_os_str().is_empty() {
            return;
        }
        let file = self.store.path.with_file_name("selection.json");
        match &sel {
            Some(s) => {
                // the time makes picking the same lines again a new selection
                let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
                let v = serde_json::json!({ "path": s.path, "start": s.start.0 + 1, "end": s.end.0 + 1, "text": s.text, "at": at });
                self.shared_raw = v.to_string();
                let _ = std::fs::create_dir_all(file.parent().unwrap());
                let _ = std::fs::write(&file, &self.shared_raw);
            }
            // another kelp window on this repo may have written a newer selection since
            None if std::fs::read_to_string(&file).is_ok_and(|t| t == self.shared_raw) => {
                let _ = std::fs::remove_file(&file);
            }
            None => {}
        }
        self.shared = sel;
    }

    /// Sends the selection to Claude Code and runs what it asked for.
    fn ide_sync(&mut self) {
        self.share_selection(self.real_selection());
        let sel = self.ide_selection();
        let open = self.editor.as_ref().map(|e| (e.path.to_string_lossy().into_owned(), e.dirty()));
        let Some(ide) = self.ide.as_mut() else { return };
        ide.update(sel, open);
        let cmds: Vec<ide::Command> = ide.commands.try_iter().collect();
        for c in cmds {
            match c {
                ide::Command::Open(p, line) => {
                    if let Err(e) = self.act(Act::EditFile(p, line)) {
                        self.toast(format!("{e:#}"), true);
                    }
                }
            }
        }
    }

    /// Finds text in the editor or the diff, whichever tab is open. `step`
    /// moves past the current match; typing searches from where you are.
    fn find_next(&mut self, t: &str, back: bool, step: bool) -> bool {
        match self.view {
            View::Changes => {
                if !step && self.diff.cursor > 0 {
                    self.diff.cursor -= 1;
                }
                self.diff.search(t, back)
            }
            _ => self.editor.as_mut().is_some_and(|e| e.find(t, back)),
        }
    }

    /// Asks whether to save the open file before `next`.
    fn ask_save(&mut self, next: Act) {
        let name = self.editor.as_ref().map(|e| e.name()).unwrap_or_default();
        let items = vec![
            item("Save", "enter", Act::SaveThen(Box::new(next.clone()))),
            item("Don't save", "", Act::DiscardThen(Box::new(next))),
            item("Cancel", "esc", Act::Nothing),
        ];
        let a = self.editor.as_ref().map_or(Rect::default(), |e| e.area);
        self.picker = Some(Picker::menu(items, a.x + a.width / 2 - 15, a.y + 2).titled(format!(" Save changes to {name}? ")));
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.message = Some((text.into(), error));
        self.message_at = Instant::now();
    }

    /// Runs twice a second when idle: agent notes, finished jobs, and a
    /// reload when files changed.
    fn tick(&mut self) -> Result<()> {
        if self.store.refresh()? {
            self.diff.set_notes(self.store.notes.clone());
        }
        if let Some((job, done)) = &self.job
            && let Some(res) = job.done() {
                let done = done.clone();
                self.job = None;
                match res {
                    Ok(s) => self.toast(format!("{done}: {s}").trim_end_matches(": ").to_string(), false),
                    Err(e) => self.toast(e, true),
                }
                self.reload()?;
                self.browse.load();
            }
        if self.editor.as_mut().is_some_and(|e| e.reload_if_changed()) {
            let name = self.editor.as_ref().unwrap().name();
            self.toast(format!("{name} changed on disk; loaded it again"), false);
        }
        if let Some((_, err)) = &self.message {
            let keep = if *err { 8 } else { 4 };
            if self.message_at.elapsed() > Duration::from_secs(keep) {
                self.message = None;
            }
        }
        if self.checked.elapsed() >= Duration::from_secs(1) && self.job.is_none() {
            self.checked = Instant::now();
            match self.view {
                View::Files | View::Edit => self.browse.refresh(),
                View::Changes => {
                    if self.args.is_empty() && git::fingerprint() != self.fingerprint {
                        self.reload()?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Where a box about the current item goes: just under it.
    fn anchor(&self) -> Rect {
        let (x, y, w) = match self.view {
            View::Files => {
                let a = self.browse.list_area;
                (a.x, a.y + (self.browse.sel.saturating_sub(self.browse.scroll)) as u16 + 1, a.width)
            }
            View::Changes if self.focus == Focus::Git => {
                let a = self.git_list;
                (a.x, a.y + self.git_sel.saturating_sub(self.git_scroll) as u16 + 1, a.width.max(40))
            }
            View::Changes => {
                let a = self.diff_area;
                (a.x + 2, a.y + self.diff.cursor.saturating_sub(self.diff.scroll) as u16 + 1, a.width.saturating_sub(4))
            }
            View::Edit => {
                let a = self.editor.as_ref().map_or(Rect::default(), |e| e.area);
                (a.x + a.width.saturating_sub(44), a.y, 44)
            }
        };
        Rect { x, y, width: w.clamp(30, 80), height: 3 }
    }

    fn start_input(&mut self, kind: InputKind, text: String) {
        let pos = text.chars().count();
        let at = match kind {
            // the commit message goes in the commit box
            InputKind::Commit { .. } | InputKind::Amend => Rect { width: self.commit_box.width.max(50), ..self.commit_box },
            // at the bottom of the list, so the matches above stay in view
            InputKind::Filter => {
                let l = self.browse.list_area;
                Rect { y: (l.y + l.height).saturating_sub(3), x: l.x, width: l.width.clamp(30, 60), height: 3 }
            }
            // a note is typed where it will show: under its line, on its side
            InputKind::Note { ref anchor, ref reply_to } if self.view == View::Changes => {
                let side = anchor.as_ref().map_or("new", |a| a.1);
                let (x, w) = self.diff.box_for(side, reply_to.is_some());
                let below = self.diff.cursor.saturating_sub(self.diff.scroll) as u16 + 1;
                // a reply goes under the whole thread, so step past its rows
                let below = if reply_to.is_some() { below + self.diff.note_rows_below() } else { below };
                Rect { x: self.diff_area.x + x, y: self.diff_area.y + below, width: w, height: 3 }
            }
            _ => self.anchor(),
        };
        self.input = Some(Input { kind, text, pos, at });
    }

    /// Asks a yes/no question in a small box at the item it is about.
    pub fn ask(&mut self, question: String, a: Act) {
        let yes = question.split(['?', ' ']).next().unwrap_or("Yes").to_string();
        let yes = if yes == "Move" { "Move to trash".to_string() } else { yes };
        let at = self.anchor();
        let items = vec![item(yes, "enter", Act::Confirmed(Box::new(a))), item("Cancel", "esc", Act::Nothing)];
        self.picker = Some(Picker::menu(items, at.x, at.y).titled(format!(" {question} ")));
    }

    fn start_note(&mut self) {
        if let Some(n) = self.diff.cursor_note() {
            let reply_to = Some(n.id.clone());
            self.start_input(InputKind::Note { anchor: None, reply_to }, String::new());
        } else if let Some(a) = self.diff.cursor_anchor(self.left) {
            self.start_input(InputKind::Note { anchor: Some(a), reply_to: None }, String::new());
        } else {
            self.toast("Put the cursor on a line to add a note", true);
        }
    }

    fn submit(&mut self, inp: Input) -> Result<()> {
        let text = inp.text.trim();
        if let InputKind::GoLine = inp.kind {
            // vim's commands: a line number, w, q, wq, x, q!
            let text = text.trim_start_matches(':');
            if let (Some(e), Ok(n)) = (self.editor.as_mut(), text.parse::<usize>()) {
                e.goto_line(n);
                return Ok(());
            }
            return match text {
                "w" => self.act(Act::Save),
                "q" => self.act(Act::CloseEditor),
                "wq" | "x" => self.act(Act::SaveThen(Box::new(Act::CloseEditor))),
                "q!" => self.act(Act::DiscardThen(Box::new(Act::Nothing))),
                "qa" | "qa!" | "wqa" => self.act(Act::Quit),
                "" => Ok(()),
                // :e <path> opens or creates a file beside the one open
                e if e.starts_with("e ") => {
                    let name = e[2..].trim();
                    let p = self.create_dir().join(name);
                    if p.exists() { self.act(Act::EditFile(p, 1)) } else { self.files_submit(&InputKind::Create, name) }
                }
                other => anyhow::bail!("Unknown command :{other}. Try :w, :q, :wq, :q!, :e <file> or a line number"),
            };
        }
        if matches!(inp.kind, InputKind::Filter | InputKind::Create | InputKind::Rename | InputKind::GoTo) {
            return if text.is_empty() { Ok(()) } else { self.files_submit(&inp.kind, text) };
        }
        if text.is_empty() {
            return Ok(());
        }
        match inp.kind {
            InputKind::Note { reply_to: Some(id), .. } => {
                self.store.reply(&id, "user", text)?;
            }
            InputKind::Note { anchor: Some((file, side, line)), .. } => {
                let author = "user".into();
                let n = notes::Note { id: String::new(), file, side: side.into(), line, body: text.into(), author, parent: None, anchor: vec![] };
                self.store.add(n)?;
            }
            InputKind::NewBranch { from } => {
                let mut args = vec!["switch", "-c", text];
                args.extend(from.as_deref());
                git::run(&args)?;
                self.toast(format!("Created and switched to {text}"), false);
                return self.reload();
            }
            InputKind::RenameBranch(old) => {
                git::run(&["branch", "-m", &old, text])?;
                self.toast(format!("Renamed {old} to {text}"), false);
                return self.reload();
            }
            InputKind::NewWorktree => {
                let path = actions::worktree_path(text)?;
                git::run(&["worktree", "add", "-b", text, &path])?;
                return self.act(Act::OpenWorktree(path));
            }
            InputKind::Commit { all } => {
                if all {
                    git::run(&["add", "-A"])?;
                }
                let text = text.to_string();
                self.job = Some((jobs::Job::git("Committing", &["commit", "-m", &text]), "Committed".into()));
            }
            InputKind::Amend => {
                let text = text.to_string();
                self.job = Some((jobs::Job::git("Amending", &["commit", "--amend", "-m", &text]), "Amended".into()));
            }
            _ => {}
        }
        self.diff.set_notes(self.store.notes.clone());
        Ok(())
    }

    fn input_key(&mut self, k: KeyEvent) -> Result<()> {
        let Some(inp) = self.input.as_mut() else { return Ok(()) };
        let byte = |t: &str, p: usize| t.char_indices().nth(p).map_or(t.len(), |(i, _)| i);
        match k.code {
            KeyCode::Esc => {
                if matches!(inp.kind, InputKind::Find)
                    && let Some(e) = self.editor.as_mut() {
                        e.find("", false);
                    }
                if matches!(inp.kind, InputKind::Filter) {
                    self.browse.filter.clear();
                    self.browse.apply_filter();
                }
                self.input = None;
                return Ok(());
            }
            KeyCode::Enter if matches!(inp.kind, InputKind::Find) => {
                // enter finds the next match and keeps the box, as in desktop editors
                let back = k.modifiers.contains(KeyModifiers::SHIFT);
                let t = inp.text.clone();
                if !self.find_next(&t, back, true) {
                    self.toast(format!("No match for \"{t}\""), true);
                }
                return Ok(());
            }
            KeyCode::Down | KeyCode::Up if matches!(inp.kind, InputKind::Find) => {
                let t = inp.text.clone();
                self.find_next(&t, k.code == KeyCode::Up, true);
                return Ok(());
            }
            KeyCode::Enter => {
                let inp = self.input.take().unwrap();
                return self.submit(inp);
            }
            KeyCode::Left => inp.pos = inp.pos.saturating_sub(1),
            KeyCode::Right => inp.pos = (inp.pos + 1).min(inp.text.chars().count()),
            KeyCode::Home => inp.pos = 0,
            KeyCode::End => inp.pos = inp.text.chars().count(),
            KeyCode::Backspace if k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                return self.input_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
            }
            KeyCode::Backspace if inp.pos > 0 => {
                inp.pos -= 1;
                let b = byte(&inp.text, inp.pos);
                inp.text.remove(b);
            }
            KeyCode::Delete if inp.pos < inp.text.chars().count() => {
                let b = byte(&inp.text, inp.pos);
                inp.text.remove(b);
            }
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                inp.text.clear();
                inp.pos = 0;
            }
            // delete the word before the cursor; Ghostty sends ctrl+backspace as ctrl+w
            KeyCode::Char('w' | 'h') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                let chars: Vec<char> = inp.text.chars().collect();
                let mut a = inp.pos;
                while a > 0 && chars[a - 1] == ' ' {
                    a -= 1;
                }
                while a > 0 && chars[a - 1] != ' ' {
                    a -= 1;
                }
                inp.text = chars[..a].iter().chain(&chars[inp.pos..]).collect();
                inp.pos = a;
            }
            KeyCode::Char(c) => {
                let b = byte(&inp.text, inp.pos);
                inp.text.insert(b, c);
                inp.pos += 1;
            }
            _ => {}
        }
        // the filter narrows the list as you type, and find jumps as you type
        if matches!(inp.kind, InputKind::Filter) {
            self.browse.filter = inp.text.clone();
            self.browse.apply_filter();
        }
        if matches!(inp.kind, InputKind::Find) {
            self.find_text = inp.text.clone();
            let t = inp.text.clone();
            self.find_next(&t, false, false);
        }
        Ok(())
    }

    fn input_title(&self, inp: &Input) -> String {
        match &inp.kind {
            InputKind::Note { reply_to: Some(id), .. } => format!("Reply to {id}"),
            InputKind::Note { anchor: Some((file, side, line)), .. } => {
                let old = if *side == "old" { " (old side)" } else { "" };
                format!("Note on {file}:{line}{old}")
            }
            InputKind::Note { .. } => String::new(),
            InputKind::NewBranch { from: None } => format!("New branch from {}", self.state.branch),
            InputKind::NewBranch { from: Some(f) } => format!("New branch from {}", f.chars().take(12).collect::<String>()),
            InputKind::RenameBranch(old) => format!("Rename {old}"),
            InputKind::NewWorktree => "New branch in a new worktree".into(),
            InputKind::Commit { all: false } => format!("Commit {}", plural(self.state.staged, "staged file")),
            InputKind::Commit { all: true } => format!("Nothing staged: commit all {}", plural(self.state.changed, "change")),
            InputKind::Amend => "Amend last commit".into(),
            InputKind::Filter => "Filter".into(),
            InputKind::Create => {
                let home = std::env::var("HOME").unwrap_or_default();
                let dir = self.create_dir().display().to_string();
                let dir = match dir.strip_prefix(&home) { Some(r) if !home.is_empty() => format!("~{r}"), _ => dir };
                format!("New file in {dir}/ (end with / for a folder)")
            }
            InputKind::Rename => "Rename".into(),
            InputKind::GoTo => "Go to folder".into(),
            InputKind::Find => "Find".into(),
            InputKind::GoLine => "Command: line number, w, q, wq, q!, e <file>".into(),
        }
    }

    fn draw_input(&self, screen: Rect, f: &mut Frame) {
        let Some(inp) = &self.input else { return };
        let title = self.input_title(inp);
        let w = inp.at.width.max(title.chars().count() as u16 + 4).min(screen.width);
        // the text wraps at spaces and the box grows, up to 8 lines
        let room = w.saturating_sub(4).max(1) as usize;
        let chars: Vec<char> = inp.text.chars().collect();
        let ranges = wrap_ranges(&chars, room);
        let cur = ranges.iter().position(|&(a, b)| inp.pos >= a && (inp.pos < b || b == chars.len())).unwrap_or(0);
        let lines = ranges.len().min(8);
        let first = (cur + 1).saturating_sub(lines);
        let h = lines as u16 + 2;
        let x = inp.at.x.min(screen.width.saturating_sub(w));
        let y = inp.at.y.min(screen.height.saturating_sub(h));
        let r = Rect { x, y, width: w, height: h };
        let buf = f.buffer_mut();
        Clear.render(r, buf);
        let block = Block::bordered()
            .border_style(style::chrome())
            .title(Span::styled(format!(" {title} "), style::focus()))
            .title_bottom(
                Line::styled(
                    match inp.kind {
                        InputKind::Filter => " enter: keep | esc: clear ",
                        InputKind::Find => " next: enter | back: shift+enter ",
                        InputKind::GoLine => " enter: run | esc: cancel ",
                        _ => " enter: save | esc: cancel ",
                    },
                    style::chrome(),
                )
                .right_aligned(),
            );
        let inner = block.inner(r);
        block.render(r, buf);
        let inner = Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner };
        for (i, &(a, b)) in ranges.iter().skip(first).take(lines).enumerate() {
            let line: String = chars[a..b].iter().collect();
            Line::raw(line).render(Rect { y: inner.y + i as u16, height: 1, ..inner }, buf);
        }
        let (cy, cx) = (cur - first, inp.pos - ranges[cur].0);
        f.set_cursor_position((inner.x + cx as u16, inner.y + cy as u16));
    }

    /// The top line: the two tabs, then where you are.
    fn draw_top(&mut self, r: Rect, buf: &mut ratatui::buffer::Buffer) {
        let mut x = r.x;
        self.tabs.clear();
        let mut tabs = vec![(Some(View::Files), " 1 Files ".to_string()), (Some(View::Changes), " 2 Changes ".to_string())];
        if self.solo {
            tabs.clear();
            if let Some(e) = &self.editor {
                tabs.push((Some(View::Edit), format!(" {}{} ", e.name(), if e.dirty() { " ●" } else { "" })));
            }
        } else if let Some(e) = &self.editor {
            // a dot marks unsaved changes, as in desktop editors
            tabs.push((Some(View::Edit), format!(" 3 {}{}", e.name(), if e.dirty() { " ●" } else { "" })));
            // a ✕ at the end of the tab closes the file, as browser tabs do
            tabs.push((None, " ✕ ".to_string()));
        }
        for (v, name) in tabs {
            let st = if v == Some(self.view) || (v.is_none() && self.view == View::Edit) { style::selected() } else { style::chrome() };
            let w = name.chars().count() as u16;
            let tr = Rect { x, width: w, height: 1, ..r };
            Line::styled(name, st).render(tr, buf);
            self.tabs.push((tr, v));
            x += w;
        }
        let rest = Rect { x: x + 2, width: r.width.saturating_sub(x + 2 - r.x), ..r };
        let st = &self.state;
        let home = std::env::var("HOME").unwrap_or_default();
        let tilde = |p: String| match p.strip_prefix(&home) {
            Some(rest) if !home.is_empty() => format!("~{rest}"),
            _ => p,
        };
        let path = match self.view {
            View::Files => tilde(self.browse.cwd.display().to_string()),
            View::Changes if !self.in_git => tilde(self.browse.cwd.display().to_string()),
            View::Changes => tilde(st.root.clone()),
            View::Edit => tilde(self.editor.as_ref().map(|e| e.path.display().to_string()).unwrap_or_default()),
        };
        let mut spans = vec![Span::styled(path, Style::new().fg(style::MOD))];
        if self.in_git {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(st.branch.clone(), style::focus()));
            let mut ab = String::new();
            if st.ahead > 0 {
                ab += &format!(" ↑{}", st.ahead);
            }
            if st.behind > 0 {
                ab += &format!(" ↓{}", st.behind);
            }
            spans.push(Span::styled(ab, style::chrome()));
            if let Some(op) = st.op {
                let c = if st.conflicts > 0 { format!("{op}, {}", plural(st.conflicts, "conflict")) } else { format!("{op}, ready to continue") };
                spans.push(Span::raw("  "));
                spans.push(Span::styled(c, Style::new().fg(style::DEL).add_modifier(ratatui::style::Modifier::BOLD)));
            }
        }
        let right = match self.view {
            View::Edit => self.editor.as_ref().map(|e| e.position()).unwrap_or_default(),
            View::Files => self.browse.status_line(),
            View::Changes if !self.in_git => String::new(),
            View::Changes => {
                let mut s = self.view_name();
                if self.hpos > 0 || self.hpos + 1 < self.history.len() {
                    s = format!("{s}  {}/{}", self.hpos + 1, self.history.len());
                }
                s
            }
        };
        // a connected Claude Code session sees what is selected here
        // the left part gets what the right part leaves, and loses its start
        let rw = right.chars().count() as u16 + 3;
        let room = rest.width.saturating_sub(rw) as usize;
        let total: usize = spans.iter().map(|s| s.content.chars().count()).sum();
        if total > room && !spans.is_empty() {
            let cut = (total - room + 1).min(spans[0].content.chars().count());
            let p: String = spans[0].content.chars().skip(cut).collect();
            spans[0] = Span::styled(format!("…{p}"), spans[0].style);
        }
        Line::from(spans).render(Rect { width: room as u16, ..rest }, buf);
        Line::styled(format!("{right} "), style::chrome()).right_aligned().render(rest, buf);
    }

    /// The bottom line: a mode word, the few keys that matter here, and the
    /// repository's counts on the right. Every other key is under ?.
    fn draw_status(&self, r: Rect, buf: &mut ratatui::buffer::Buffer) {
        let e = self.editor.as_ref();
        let (mode, mut keys) = match self.view {
            View::Files => self.files_hints(),
            View::Changes if !self.in_git => ("CHANGES", vec![("1", "files")]),
            View::Changes => self.changes_hints(),
            View::Edit if e.is_some_and(|e| e.insert) => ("INSERT", vec![("esc", "stop typing"), ("ctrl+s", "save")]),
            View::Edit if e.is_some_and(|e| e.visual) => ("VISUAL", vec![("y", "copy"), ("d", "cut"), ("esc", "stop")]),
            View::Edit => ("NORMAL", vec![("i", "type"), (":w", "save"), (":q", if self.solo { "quit" } else { "close" }), ("/", "find")]),
        };
        keys.push(("?", "all keys"));
        let bold = Style::new().add_modifier(ratatui::style::Modifier::BOLD);
        let mut spans = vec![Span::styled(format!(" {mode} "), style::selected().add_modifier(ratatui::style::Modifier::BOLD)), Span::raw(" ")];
        // the right side: what git would commit, and whether Claude is connected
        let mut right = vec![];
        if self.in_git {
            let st = &self.state;
            if st.staged + st.changed == 0 {
                right.push(Span::styled("clean", style::chrome()));
            } else {
                right.push(Span::styled(format!("+{} staged", st.staged), Style::new().fg(style::ADD)));
                right.push(Span::styled(format!("  ~{} changed", st.changed), Style::new().fg(style::MOD)));
            }
        }
        if self.ide.as_ref().is_some_and(|i| i.clients() > 0) {
            right.push(Span::styled("  ⧉ Claude", style::chrome()));
        }
        right.push(Span::raw(" "));
        let rw: usize = right.iter().map(|s| s.content.chars().count()).sum();
        let mut used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
        let room = (r.width as usize).saturating_sub(rw + 1);
        // keys that do not fit are dropped from the end, but ? always shows
        let last = keys.len() - 1;
        for (i, (k, label)) in keys.into_iter().enumerate() {
            let w = k.chars().count() + label.chars().count() + 3;
            if used + w > room && i != last {
                continue;
            }
            spans.push(Span::styled(k, bold));
            spans.push(Span::styled(format!(" {label}   "), style::chrome()));
            used += w;
        }
        Line::from(spans).render(r, buf);
        Line::from(right).right_aligned().render(r, buf);
    }

    /// A short note in the top-right corner, for results and errors.
    fn draw_toast(&self, screen: Rect, buf: &mut ratatui::buffer::Buffer) {
        let (text, err) = match (&self.job, &self.message) {
            (Some((job, _)), _) => (format!("{}…", job.label), false),
            (None, Some((m, e))) => (m.clone(), *e),
            _ => return,
        };
        let text = format!(" {text} ");
        let w = (text.chars().count() as u16 + 2).min(screen.width.saturating_sub(2)).max(10);
        let r = Rect { x: screen.width.saturating_sub(w + 1), y: 1, width: w, height: 3 };
        Clear.render(r, buf);
        let border = if err { Style::new().fg(style::DEL) } else { style::chrome() };
        let block = Block::bordered().border_style(border);
        let inner = block.inner(r);
        block.render(r, buf);
        let st = if err { Style::new().fg(style::DEL) } else { Style::new() };
        Line::styled(text, st).render(inner, buf);
    }

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let top = Rect { height: 1, ..area };
        let body = Rect { y: area.y + 1, height: area.height.saturating_sub(2), ..area };
        let status = Rect { y: area.y + area.height.saturating_sub(1), height: 1, ..area };
        let mut cursor = None;
        let buf = f.buffer_mut();
        self.draw_top(top, buf);
        match self.view {
            View::Files => {
                self.browse.update_preview(&self.hl);
                self.browse.render(body, buf);
            }
            View::Changes if !self.in_git => {
                let msg = vec![
                    Line::styled(" Not in a git repository", style::focus()),
                    Line::styled(" Changes follow the folder open in Files. Open a folder inside a repository: 1", style::chrome()),
                ];
                ratatui::widgets::Paragraph::new(msg).render(Rect { y: body.y + 1, ..body }, buf);
            }
            View::Changes => self.draw_changes(body, buf),
            View::Edit => {
                let focused = self.input.is_none() && self.picker.is_none();
                if let Some(e) = self.editor.as_mut() {
                    cursor = e.render(body, buf, &self.hl, focused);
                }
            }
        }
        self.draw_status(status, buf);
        if let Some(p) = self.picker.as_mut() {
            p.render(area, buf);
        }
        self.draw_toast(area, buf);
        if let Some(c) = cursor {
            f.set_cursor_position(c);
        }
        self.draw_input(area, f);
    }

    fn picked(&mut self, p: Picked) -> Result<()> {
        match p {
            Picked::Nothing => {}
            Picked::Close => {
                self.picker = None;
                // closing a previewing list returns to where it was opened
                if let Some(args) = self.picker_from.take() {
                    self.show(args)?;
                }
            }
            Picked::Run(a) => {
                self.picker = None;
                if let Some(from) = self.picker_from.take() {
                    // the list previewed other diffs; history starts from where it opened
                    self.args = from;
                }
                self.act(a)?;
            }
        }
        Ok(())
    }

    fn key(&mut self, k: KeyEvent) -> Result<()> {
        if self.input.is_some() {
            return self.input_key(k);
        }
        if let Some(p) = self.picker.as_mut() {
            let res = p.key(k);
            return self.picked(res);
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        if self.view == View::Edit {
            return self.edit_key(k);
        }
        let act = match k.code {
            KeyCode::Char('1') if alt => Act::Mode(View::Files),
            KeyCode::Char('2') if alt => Act::Mode(View::Changes),
            KeyCode::Char('3') if alt => Act::Mode(View::Edit),
            KeyCode::Char('q') if ctrl => Act::Quit,
            KeyCode::Char('p') if ctrl => Act::Palette,
            KeyCode::Char('r') if ctrl => Act::Reload,
            KeyCode::F(5) => Act::Reload,
            KeyCode::Char('?') => Act::Palette,
            KeyCode::Char('q') => Act::Quit,
            KeyCode::Char(c @ ('C' | 'A' | 'P' | 'U' | 'F' | 'B' | 'L' | 'S' | 'K' | 'W')) if self.in_git => repo_act(c),
            KeyCode::Char('1') => Act::Mode(View::Files),
            KeyCode::Char('2') => Act::Mode(View::Changes),
            KeyCode::Char('3') => Act::Mode(View::Edit),
            _ => {
                return match self.view {
                    View::Files => self.files_key(k),
                    View::Changes if self.in_git => self.changes_key(k),
                    _ => Ok(()),
                }
            }
        };
        self.act(act)
    }

    /// Keys in the editor: the window's own keys first, then editing.
    fn edit_key(&mut self, k: KeyEvent) -> Result<()> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let act = match k.code {
            KeyCode::Char('s') if ctrl => Act::Save,
            KeyCode::Char('f') if ctrl => Act::Find,
            KeyCode::F(3) => {
                let t = self.find_text.clone();
                if let Some(e) = self.editor.as_mut() {
                    e.find(&t, k.modifiers.contains(KeyModifiers::SHIFT));
                }
                return Ok(());
            }
            KeyCode::Char('g') if ctrl => Act::GoToLine,
            KeyCode::Char('q') if ctrl => Act::Quit,
            KeyCode::Char('p') if ctrl => Act::Palette,
            KeyCode::Char('1') if alt => Act::Mode(View::Files),
            KeyCode::Char('2') if alt => Act::Mode(View::Changes),
            KeyCode::Left if alt => Act::Mode(self.edit_from),
            KeyCode::Char('c' | 'x') if ctrl => {
                let cut = k.code == KeyCode::Char('x');
                if let Some(t) = self.editor.as_mut().and_then(|e| e.copy(cut)) {
                    files::copy_to_clipboard(&t);
                }
                return Ok(());
            }
            KeyCode::Char('r') if ctrl && !self.editor.as_ref().is_some_and(|e| e.insert) => {
                self.editor.as_mut().unwrap().redo();
                return Ok(());
            }
            _ => {
                let e = self.editor.as_mut().unwrap();
                if e.insert {
                    // esc stops typing; the keys become commands again
                    if k.code == KeyCode::Esc {
                        e.insert = false;
                        e.ta.cancel_selection();
                    } else {
                        e.key(k);
                    }
                    return Ok(());
                }
                return self.normal_key(k);
            }
        };
        self.act(act)
    }

    /// Keys in the editor when not typing, a small part of vim: i to type,
    /// hjkl to move, dd, yy, p, u, v, / and n, plus kelp's q and 1 2 3.
    fn normal_key(&mut self, k: KeyEvent) -> Result<()> {
        use ratatui_textarea::CursorMove as M;
        let e = self.editor.as_mut().unwrap();
        let KeyCode::Char(c) = k.code else {
            match k.code {
                KeyCode::Esc => {
                    let had = e.visual || e.ta.selection_range().is_some_and(|(a, b)| a != b) || e.pending.is_some();
                    e.visual = false;
                    e.pending = None;
                    e.ta.cancel_selection();
                    if !had && !self.solo {
                        // a second esc goes back; the file stays open in tab 3
                        return self.act(Act::Mode(self.edit_from));
                    }
                }
                KeyCode::Enter => e.go(M::Down, e.visual),
                KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown if e.visual => {
                    let k = KeyEvent::new(k.code, k.modifiers | KeyModifiers::SHIFT);
                    e.key(k);
                }
                // arrows, page keys and shift selection work as when typing
                _ => {
                    let edits = matches!(k.code, KeyCode::Backspace | KeyCode::Delete | KeyCode::Tab | KeyCode::BackTab);
                    if !edits {
                        e.key(k);
                    }
                }
            }
            return Ok(());
        };
        let pending = e.pending.take();
        let v = e.visual;
        match (pending, c) {
            (Some('d'), 'd') => {
                if let Some(t) = e.copy(true) {
                    files::copy_to_clipboard(&t);
                }
            }
            (Some('y'), 'y') => {
                if let Some(t) = e.copy(false) {
                    files::copy_to_clipboard(&t);
                }
            }
            (Some('g'), 'g') => e.go(M::Top, v),
            (_, 'd' | 'y') if v => {
                if let Some(t) = e.copy(c == 'd') {
                    files::copy_to_clipboard(&t);
                }
                e.visual = false;
            }
            (_, 'd' | 'y' | 'g') => e.pending = Some(c),
            (_, 'i') => e.insert = true,
            (_, 'a') => {
                e.go(M::Forward, false);
                e.insert = true;
            }
            (_, 'A') => {
                e.go(M::End, false);
                e.insert = true;
            }
            (_, 'I') => {
                e.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
                e.insert = true;
            }
            (_, 'o' | 'O') => {
                if c == 'O' {
                    e.go(M::Up, false);
                }
                e.go(M::End, false);
                e.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                e.insert = true;
            }
            (_, 'h') => e.go(M::Back, v),
            (_, 'j') => e.go(M::Down, v),
            (_, 'k') => e.go(M::Up, v),
            (_, 'l') => e.go(M::Forward, v),
            (_, 'w') => e.go(M::WordForward, v),
            (_, 'b') => e.go(M::WordBack, v),
            (_, 'e') => e.go(M::WordEnd, v),
            (_, '0') => e.go(M::Head, v),
            (_, '$') => e.go(M::End, v),
            (_, '^') => {
                e.key(KeyEvent::new(KeyCode::Home, if v { KeyModifiers::SHIFT } else { KeyModifiers::NONE }));
            }
            (_, 'G') => e.go(M::Bottom, v),
            (_, 'x') => {
                e.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
            }
            (_, 'u') => e.undo(),
            (_, 'p') => {
                // whole lines go below the cursor line, other text after the cursor
                let y = e.ta.yank_text();
                if y.ends_with('\n') {
                    e.go(M::End, false);
                    e.paste_text(&format!("\n{}", y.trim_end_matches('\n')));
                } else {
                    e.go(M::Forward, false);
                    e.paste_text(&y);
                }
            }
            (_, 'v') => {
                e.visual = !v;
                if e.visual {
                    e.ta.start_selection();
                } else {
                    e.ta.cancel_selection();
                }
            }
            (_, 'V') => {
                e.ta.cancel_selection();
                e.go(M::Head, false);
                e.ta.start_selection();
                e.go(M::End, false);
                e.visual = true;
            }
            (_, 'n') => {
                let t = self.find_text.clone();
                e.find(&t, false);
            }
            (_, 'N') => {
                let t = self.find_text.clone();
                e.find(&t, true);
            }
            (_, '/') => return self.act(Act::Find),
            (_, ':') => return self.act(Act::GoToLine),
            (_, 'q') => return self.act(Act::Quit),
            // capitals act on the whole repository, as on the other tabs; A stays vim's append
            (_, c @ ('C' | 'P' | 'U' | 'F' | 'B' | 'L' | 'S' | 'K' | 'W')) if self.in_git => return self.act(repo_act(c)),
            (_, 's') => {
                let p = e.path.clone();
                let rel = p.strip_prefix(&self.state.root).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
                let staged = !git::git(&["diff", "--cached", "--name-only", "--", &rel])?.trim().is_empty();
                self.save_index("stage");
                if staged { git::run(&["restore", "--staged", "--", &rel])? } else { git::run(&["add", "--", &rel])? }
                self.toast(format!("{} {rel}", if staged { "Unstaged" } else { "Staged" }), false);
            }
            (_, '1') => return self.act(Act::Mode(View::Files)),
            (_, '2') => return self.act(Act::Mode(View::Changes)),
            (_, '?') => return self.act(Act::Palette),
            _ => self.toast("Press i to type", false),
        }
        Ok(())
    }

    fn paste(&mut self, text: String) {
        if let Some(inp) = self.input.as_mut() {
            let line = text.lines().next().unwrap_or("");
            let b = inp.text.char_indices().nth(inp.pos).map_or(inp.text.len(), |(i, _)| i);
            inp.text.insert_str(b, line);
            inp.pos += line.chars().count();
        } else if self.view == View::Edit {
            if let Some(e) = self.editor.as_mut() {
                e.paste_text(&text);
            }
        } else if self.view == View::Files && self.browse.clip.is_some() {
            // Ghostty turns ctrl+v into a paste of clipboard text, so a paste
            // in Files pastes the copied files
            if let Err(e) = self.act(Act::Paste) {
                self.toast(format!("{e:#}"), true);
            }
        }
    }

    fn mouse(&mut self, m: MouseEvent) -> Result<()> {
        if self.input.is_some() {
            // a click elsewhere cancels the box
            if matches!(m.kind, MouseEventKind::Down(_)) {
                self.input = None;
            }
            return Ok(());
        }
        if let Some(p) = self.picker.as_mut() {
            let res = p.mouse(m);
            return self.picked(res);
        }
        if let MouseEventKind::Down(MouseButton::Left) = m.kind
            && let Some(&(_, v)) = self.tabs.iter().find(|(r, _)| m.row == r.y && m.column >= r.x && m.column < r.x + r.width) {
                return self.act(v.map_or(Act::CloseEditor, Act::Mode));
            }
        match self.view {
            View::Files => self.files_mouse(m),
            View::Changes if self.in_git => self.changes_mouse(m),
            View::Edit => {
                if let Some(e) = self.editor.as_mut() {
                    e.mouse(m);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Splits text into lines of at most `w` chars, breaking after a space
/// when it can, as (start, end) char ranges that cover every char.
fn wrap_ranges(chars: &[char], w: usize) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut a = 0;
    while chars.len() - a > w {
        let b = (a + 1..=a + w).rev().find(|&i| chars[i - 1] == ' ').unwrap_or(a + w);
        out.push((a, b));
        a = b;
    }
    out.push((a, chars.len()));
    out
}

/// Capital letters: actions on the whole repository, the same on every tab.
fn repo_act(c: char) -> Act {
    match c {
        'C' => Act::Commit,
        'A' => Act::StageAll,
        'P' => Act::Push,
        'U' => Act::Pull,
        'F' => Act::Fetch,
        'B' => Act::Branches,
        'L' => Act::Log,
        'K' => Act::Checkpoints,
        'W' => Act::Worktrees,
        _ => Act::Stash,
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// Leaves the window to run `cmd` in the terminal, so editors and prompts
/// work. On failure it waits for enter so the output can be read.
fn run_outside(term: &mut DefaultTerminal, cmd: &[String]) -> Result<()> {
    crossterm::execute!(std::io::stdout(), DisableMouseCapture)?;
    ratatui::restore();
    let ok = std::process::Command::new(&cmd[0]).args(&cmd[1..]).status().is_ok_and(|s| s.success());
    if !ok {
        println!("\n{} failed. Press enter to go back to kelp.", cmd.join(" "));
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    *term = ratatui::init();
    crossterm::execute!(std::io::stdout(), EnableMouseCapture)?;
    Ok(())
}

fn run(term: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    while !app.quit {
        // in editor-only mode, closing the file quits
        if app.solo && app.editor.is_none() {
            break;
        }
        if let Some(cmd) = app.pending.take() {
            run_outside(term, &cmd)?;
            app.browse.load();
            if let Err(e) = app.reload() {
                app.toast(format!("{e:#}"), true);
            }
        }
        term.draw(|f| app.draw(f))?;
        // a bar cursor while typing, a block otherwise, as in vim. Both are
        // steady: each frame moves the cursor, which restarts a blink timer
        let bar = app.input.is_some() || (app.view == View::Edit && app.editor.as_ref().is_some_and(|e| e.insert));
        if bar != app.cursor_bar {
            app.cursor_bar = bar;
            let shape = if bar { crossterm::cursor::SetCursorStyle::SteadyBar } else { crossterm::cursor::SetCursorStyle::SteadyBlock };
            crossterm::execute!(std::io::stdout(), shape)?;
        }
        // a job, a previewing list or a loading image wants a quick wake-up
        let busy = app.job.is_some() || app.browse.is_loading() || app.picker.as_ref().is_some_and(|p| p.is_preview());
        let wait = if busy { 50 } else { 500 };
        let res = if event::poll(Duration::from_millis(wait))? {
            // handle every queued event before drawing again, so a burst of
            // wheel events from a trackpad scrolls at once instead of lagging
            let mut res = Ok(());
            let mut n = 0;
            loop {
                let r = match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => app.key(k),
                    Event::Mouse(m) => app.mouse(m),
                    Event::Paste(t) => {
                        app.paste(t);
                        Ok(())
                    }
                    _ => Ok(()),
                };
                res = res.and(r);
                n += 1;
                if n >= 256 || app.quit || app.pending.is_some() || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
            res
        } else {
            app.browse.poll_image();
            // load a preview only once the selection rests
            match app.picker.as_mut().and_then(|p| p.take_preview()) {
                Some(Act::ShowCommit(c)) => app.show(git::commit_args(&c)),
                Some(Act::ShowStash(s)) => app.show(vec![format!("{s}^"), s]),
                Some(Act::ShowCheckpoint(c)) => app.checkpoint_args(&c).and_then(|a| app.show(a)),
                _ => Ok(()),
            }
        };
        // timed work runs even while mouse moves keep events coming
        let res = res.and_then(|_| if app.ticked.elapsed() >= Duration::from_millis(500) { app.ticked = Instant::now(); app.tick() } else { Ok(()) });
        if let Err(e) = res {
            app.toast(format!("{e:#}"), true);
        }
        app.ide_sync();
    }
    Ok(())
}

const HELP: &str = "\
kelp: browse files, review changes and edit, in one window

Usage:
  kelp                  open here; shows Changes when there are any
  kelp <folder>         browse a folder
  kelp <file>           edit only this file; 1 or 2 shows Files and Changes too.
                        a new name opens an empty file, made on save
  kelp <revision>       show changes since a commit or branch, e.g. main or HEAD~3
  kelp diff [args]      show changes; args go to git diff (a commit, a range, --cached)
  kelp note list [--open] [--json]
  kelp note add <file>:<line> [--old] <text>
  kelp note reply <id> <text>
  kelp note rm <id>
  kelp setup [agent...]  install the hooks below into Claude Code, Codex and opencode
                        (t3code uses the Claude Code and Codex ones)
  kelp hook prompt|stop  agent hooks: a checkpoint per prompt, and new notes
  kelp --help | --version

Keys (press ? in kelp for all of them):
  lowercase letters act on what is under the cursor:
    / find  v select  y copy  x cut  p paste  d delete  u undo  e edit
    in Changes: s stages the hunk under the cursor, a the whole file;
      with lines selected (v), s and d act on only those lines
    in a commit or checkpoint: d reverts the hunk (or selected lines) in your files
  capitals act on the whole repository, on every tab:
    C commit  A stage all  P push  U pull  F fetch  B branches  L log  S stash
    K checkpoints (saved at each agent prompt)  W worktrees
  esc backs out one level; 1 2 3 switch tabs; q quits
  in the editor, i starts typing and esc stops; :w saves, :q closes

Agents: after kelp setup, lines you select (v, or in the editor) go with your next prompt,
once per selection. In Claude Code, /ide and picking kelp also works.
";

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h" | "--help" | "help") => {
            print!("{HELP}");
            return Ok(());
        }
        Some("-V" | "--version") => {
            println!("kelp {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some(a) if a.starts_with('-') && !args.iter().any(|x| x == "diff") => {
            anyhow::bail!("Unknown option {a}. See kelp --help");
        }
        Some("note") => return cli::note(&args[1..]),
        Some("hook") => return cli::hook(args.get(1).map_or("", String::as_str)),
        Some("setup") => return setup::setup(&args[1..]),
        _ => {}
    }
    // `kelp <folder>` browses it; `kelp diff ...` or a ref shows changes
    let mut start = std::env::current_dir()?;
    let mut view = None;
    let mut new_file = None;
    if args.first().is_some_and(|a| a == "diff") {
        args.remove(0);
        view = Some(View::Changes);
    } else if let Some(p) = args.first().map(PathBuf::from).filter(|p| p.exists()) {
        start = std::fs::canonicalize(p)?;
        args.clear();
        view = Some(View::Files);
    } else if let [a] = args.as_slice() {
        // one word that is neither a path nor a git revision is a new file
        let rev = git::git(&["rev-parse", "-q", "--revs-only", a]).is_ok_and(|o| !o.trim().is_empty());
        if !rev {
            new_file = Some(start.join(a));
            args.clear();
        }
    }
    let start_dir = if start.is_dir() { start.clone() } else { start.parent().map(PathBuf::from).unwrap_or(start.clone()) };
    std::env::set_current_dir(&start_dir)?;
    // git prints paths from the repository root, so work from there
    let root = git::git(&["rev-parse", "--show-toplevel"]).ok().map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    let in_git = root.is_some();
    if let Some(r) = &root {
        std::env::set_current_dir(r)?;
    }
    let store = notes::Store::open_or_empty(std::path::Path::new("."));
    let hl = syntax::Highlighter::new();
    let tints = style::Tints::detect_cached();

    let mut term = ratatui::init();
    // ask the terminal how to draw images: Ghostty's protocol, or blocks
    let images = ratatui_image::picker::Picker::from_query_stdio().ok().or_else(|| Some(ratatui_image::picker::Picker::halfblocks()));
    crossterm::execute!(std::io::stdout(), EnableMouseCapture, crossterm::event::EnableBracketedPaste, crossterm::cursor::SetCursorStyle::SteadyBar)?;

    let mut b = browse::Browse::new(start_dir.clone(), images, tints.dark);
    if start.is_file() {
        b.select_name(&start.file_name().unwrap_or_default().to_string_lossy());
    }
    let mut app = App {
        view: View::Files,
        edit_from: View::Files,
        editor: None,
        solo: false,
        find_text: String::new(),
        undo: vec![],
        git_undos: vec![],
        undo_order: vec![],
        synced: None,
        ide: ide::Ide::start(&std::env::current_dir()?.to_string_lossy()),
        focus: Focus::Diff,
        in_git,
        browse: b,
        history: vec![args.clone()],
        hpos: 0,
        args,
        diff: Diff::new(vec![], tints),
        hl,
        store,
        state: git::RepoState::default(),
        recent: vec![],
        git_rows: vec![],
        git_sel: 0,
        git_scroll: 0,
        sidebar: true,
        sidebar_w: 260,
        diff_split: 500,
        drag: Drag::None,
        files_area: Rect::default(),
        git_list: Rect::default(),
        commit_box: Rect::default(),
        push_button: Rect::default(),
        pull_button: Rect::default(),
        diff_area: Rect::default(),
        tabs: vec![],
        left: false,
        last_click: None,
        input: None,
        picker: None,
        picker_from: None,
        labels: Default::default(),
        pending: None,
        job: None,
        message: None,
        message_at: Instant::now(),
        fingerprint: String::new(),
        checked: Instant::now(),
        ticked: Instant::now(),
        diff_drag: false,
        cursor_bar: true,
        quit: false,
        shared: None,
        shared_raw: String::new(),
    };
    settings::load(&mut app);
    let loaded = app.reload();
    // with no folder given, open on the changes when there are any
    app.view = view.unwrap_or(if in_git && !app.diff.files.is_empty() { View::Changes } else { View::Files });
    // `kelp <file>` opens the file in the editor
    app.solo = new_file.is_some() || start.is_file();
    if let Some(p) = new_file.filter(|_| !start.is_file()) {
        if let Err(e) = app.run_act(Act::EditFile(p, 1), false) {
            app.toast(format!("{e:#}"), true);
        }
        if let Some(e) = app.editor.as_mut() {
            e.insert = true;
        }
    } else if start.is_file()
        && let Err(e) = app.run_act(Act::EditFile(start.clone(), 1), false) {
            app.toast(format!("{e:#}"), true);
        }
    let res = loaded.and_then(|_| run(&mut term, &mut app));
    settings::save(&app);
    // a closed window has nothing selected
    app.share_selection(None);
    crossterm::execute!(std::io::stdout(), DisableMouseCapture, crossterm::event::DisableBracketedPaste, crossterm::cursor::SetCursorStyle::DefaultUserShape)?;
    ratatui::restore();
    res
}

/// Tests that start processes hold this, so a forked child cannot keep a
/// port open while the IDE test binds it again.
#[cfg(test)]
pub static SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
