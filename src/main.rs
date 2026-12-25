mod actions;
mod agents;
mod browse;
mod checkpoints;
mod setup;
mod changes;
mod cli;
mod config;
mod diff;
mod disk;
mod edit;
mod files;
mod ide;
mod git;
mod jobs;
mod notes;
mod outbox;
mod picker;
mod pr;
mod preview;
mod read;
mod settings;
mod style;
mod sudo;
mod syntax;
mod undo;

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

/// The commits that changed one file or folder, and where to go back to.
pub struct FileLog {
    /// older commits are not read yet: they are when the end of the list is scrolled to
    pub more: bool,
    /// the path in the repository
    pub rel: String,
    /// it is a folder
    pub dir: bool,
    /// newest first; a first one with no hash stands for what is not committed
    pub commits: Vec<git::Commit>,
    /// the tab the history was opened from
    pub from: View,
    /// its place in the list of views that back and forward walk
    pub base: usize,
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
    /// the scrollbar of the Files preview
    Preview,
    /// the scrollbar of the Files list: it moves the selection
    FilesList,
    /// the scrollbars of the diff and of the git pane
    DiffBar,
    PaneBar,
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
    /// the last search in all files, and the row of the result opened last
    search_text: String,
    search_row: usize,
    undo: Vec<files::Undo>,
    /// each with the top folder of its repository
    git_undos: Vec<(String, undo::GitUndo)>,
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
    /// the selection file and what this window wrote to it, so it removes
    /// only its own; shared with the thread that cleans up after a kill
    shared_file: std::sync::Arc<std::sync::Mutex<Option<(PathBuf, String)>>>,
    state: git::RepoState,
    /// the newest commits and all stashes, for the git pane
    recent: Vec<git::Commit>,
    /// which agent sessions work in this repository, from the hooks
    agents: agents::Watch,
    stashes: Vec<git::Stash>,
    /// the git pane row under the mouse: its stage button shows
    git_hover: Option<usize>,
    /// where the stage buttons are drawn, for the click
    stage_buttons: Vec<Rect>,
    /// the history of one file, listed in the git pane in place of the newest commits
    file_log: Option<FileLog>,
    /// the pane selection moved to another commit of that history: the diff
    /// shows it once the keys rest
    pane_preview: bool,
    /// the message of the commit selected in the git pane, shown under the list
    details: git::Details,
    git_rows: Vec<changes::GitRow>,
    git_sel: usize,
    git_scroll: usize,
    sidebar: bool,
    /// the git pane's width, in thousandths of the window
    sidebar_w: u16,
    /// where the diff's old/new columns meet, in thousandths of its width
    diff_split: u16,
    drag: Drag,
    /// the bar under the mouse in Changes: it is drawn bold
    bar_hot: Drag,
    /// where the mouse is, until a key is pressed: what a click there would
    /// act on is drawn lighter
    mouse: Option<(u16, u16)>,
    // areas from the last draw, for the mouse
    files_area: Rect,
    /// the columns of the two scrollbars in Changes
    diff_bar: Rect,
    pane_bar: Rect,
    /// how many of the newest commits the git pane has read; more are read when its end is scrolled to
    commit_limit: usize,
    /// the Files folder whose repository the status bar and the branch belong to
    followed: Option<std::path::PathBuf>,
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
    /// counts the loads: a check that began before the newest one is out of date
    loads: u64,
    /// a check for outside changes that runs on a thread, and the load it began after
    checking: Option<(u64, std::sync::mpsc::Receiver<Check>)>,
    /// what the diff shows, for the top bar: git is asked once, not on every draw
    title: Option<(Vec<String>, String)>,
    /// which files the user has read, and in which version
    read: read::Read,
    /// the diff that shows what is new since then, while it was the last one made
    review: Option<Vec<String>>,
    /// that diff was made just now: the next reload keeps it
    review_fresh: bool,
    /// when the files on screen were read from disk
    loaded_at: std::time::SystemTime,
    /// the next reload of the working tree folds the files that are read
    refold: bool,
    /// set by `show`: the next reload loads a diff other than the one on screen
    other_diff: bool,
    checked: Instant,
    /// Time between checks for changes made outside kelp.
    check_every: Duration,
    ticked: Instant,
    /// a drag in the diff that selects lines
    diff_drag: bool,
    cursor_bar: bool,
    quit: bool,
    /// the commit message of a commit that failed or was cancelled
    draft: Option<String>,
    /// the git pane's selected row and what it was, to follow it when rows change
    git_key: Option<(usize, changes::GitKey)>,
}

/// What a check for changes made outside kelp found.
struct Check {
    fingerprint: String,
    /// for Files and the editor: the counts in the status bar and the letters beside the files
    files: Option<(git::RepoState, browse::Letters)>,
    took: Duration,
}

#[derive(Clone)]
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
    /// the name of an untitled file, and what to do once it is saved
    SaveAs { next: Option<Box<Act>> },
    /// text to look for in all files
    Search,
    /// in the editor: the text to replace, in `rows` when lines were selected
    Replace { rows: Option<(usize, usize)> },
    /// what to put in place of `find`, which is there `count` times
    ReplaceWith { find: String, rows: Option<(usize, usize)>, count: usize },
}

/// A text box drawn where its action happens: under the line or file it
/// is about, or over the commit box.
#[derive(Clone)]
struct Input {
    kind: InputKind,
    text: String,
    /// cursor position in chars
    pos: usize,
    at: Rect,
    /// in a commit message: the part not being typed, and the cursor in it.
    /// That is the description, or the subject while `body` is set
    other: (String, usize),
    body: bool,
    /// the text is the last search, put in by kelp: typing replaces it
    fresh: bool,
    /// the search text has no match
    missed: bool,
}

impl Input {
    fn is_message(&self) -> bool {
        matches!(self.kind, InputKind::Commit { .. } | InputKind::Amend)
    }

    /// The whole commit message: the subject, an empty line and the description.
    fn message(&self) -> String {
        let (subject, body) = if self.body { (&self.other.0, &self.text) } else { (&self.text, &self.other.0) };
        join_message(subject, body)
    }

    /// Goes between the subject and the description.
    fn swap(&mut self) {
        std::mem::swap(&mut self.text, &mut self.other.0);
        std::mem::swap(&mut self.pos, &mut self.other.1);
        self.body = !self.body;
    }

    /// Puts `t` in at the cursor.
    fn insert(&mut self, t: &str) {
        let b = self.text.char_indices().nth(self.pos).map_or(self.text.len(), |(i, _)| i);
        self.text.insert_str(b, t);
        self.pos += t.chars().count();
    }

    /// The first and last cursor position on the cursor's line.
    fn line(&self) -> (usize, usize) {
        let c: Vec<char> = self.text.chars().collect();
        let a = c[..self.pos].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
        (a, c[self.pos..].iter().position(|c| *c == '\n').map_or(c.len(), |i| self.pos + i))
    }
}

fn join_message(subject: &str, body: &str) -> String {
    match body.trim() {
        "" => subject.trim().to_string(),
        _ => format!("{}\n\n{}", subject.trim(), body.trim_start_matches('\n').trim_end()),
    }
}

/// A commit message as its subject and its description.
fn split_message(text: &str) -> (&str, &str) {
    text.split_once('\n').map_or((text, ""), |(s, b)| (s, b.trim_start_matches('\n')))
}

impl App {
    fn reload(&mut self) -> Result<()> {
        if !self.in_git {
            return Ok(());
        }
        // what is new since the files were read depends on the files now
        let at = if self.is_review() && !std::mem::take(&mut self.review_fresh) {
            let args = self.read_args()?;
            if self.history.get(self.hpos) == Some(&self.args) {
                self.history[self.hpos] = args.clone();
            }
            (self.review, self.args) = (Some(args.clone()), args);
            self.loaded_at
        } else if self.is_review() {
            self.loaded_at
        } else {
            std::time::SystemTime::now()
        };
        // git runs in parallel: one process after another took most of a reload. What the check
        // for outside changes compares is read before the diff, so no change falls between them
        let (state, fingerprint, stashes) = std::thread::scope(|s| {
            let (fp, st) = (s.spawn(git::fingerprint), s.spawn(git::stashes));
            (git::state(), fp.join().unwrap_or_default(), st.join().unwrap_or_default())
        });
        (self.state, self.fingerprint, self.stashes) = (state, fingerprint, stashes);
        self.loads += 1;
        self.title = None;
        let files = std::thread::scope(|s| {
            let recent = s.spawn(|| git::recent(self.state.remote, self.state.behind > 0, self.commit_limit));
            let files = git::load(&self.args);
            (files, recent.join().unwrap_or_default())
        });
        self.recent = files.1;
        let files = files.0?;
        // the cursor and the selection stay on their lines, not their row numbers;
        // another diff (a commit, a stash) opens at its top instead
        let keep = !std::mem::take(&mut self.other_diff);
        let cursor = self.diff.mark(self.diff.cursor).filter(|_| keep);
        let anchor = self.diff.anchor.and_then(|a| self.diff.mark(a)).filter(|_| keep);
        // a file's history starts with what is not committed, which a save or a restore changes
        if let Some(log) = self.file_log.as_mut() {
            let had = log.commits.first().is_some_and(|c| c.hash.is_empty());
            log.commits.splice(0..usize::from(had), git::uncommitted(&log.rel));
        }
        // files changed: notes move with the lines they are on
        let _ = self.store.follow_lines();
        let visual = self.diff.visual;
        let old = std::mem::replace(&mut self.diff, Diff::new(vec![], style::Tints::detect_cached()));
        // a folded file that changed since it was folded is open again: say which
        let (mut d, mut opened) = Diff::replacing(old, files, self.store.notes.clone());
        self.loaded_at = at;
        let review = self.is_review();
        if self.args.is_empty() || review {
            // a file with a part staged has another diff, and is still as it was read
            let same = self.read.same(opened.iter().map(String::as_str));
            opened.retain(|p| !same.contains(p));
            d.fold_paths(&same);
        }
        if self.args.is_empty() && std::mem::take(&mut self.refold) {
            let changed: std::collections::HashSet<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
            self.read.forget_committed(&changed);
            d.fold_paths(&self.read.same(changed.into_iter()));
        }
        if self.args.is_empty() && !opened.is_empty() {
            let names: Vec<&str> = opened.iter().take(3).map(|p| p.rsplit('/').next().unwrap_or(p)).collect();
            let more = if opened.len() > 3 { format!(" and {} more", opened.len() - 3) } else { String::new() };
            self.toast(format!("Changed since you read it: {}{more}. R shows only what is new", names.join(", ")), false);
        }
        // a conflicted file that was fixed reads differently: its markers are gone
        for f in d.files.iter().filter(|f| f.status == 'U') {
            let text = std::fs::read(PathBuf::from(&self.state.root).join(&f.path)).unwrap_or_default();
            if !text.split(|b| *b == b'\n').any(|l| l.starts_with(b"<<<<<<< ") || l.starts_with(b">>>>>>> ")) {
                d.unmarked.insert(f.path.clone());
            }
        }
        d.set_split(self.diff_split);
        // a reload keeps the selection
        d.anchor = anchor.map(|a| d.find(&a));
        d.visual = visual && d.anchor.is_some();
        if let Some(c) = cursor {
            d.restore(&c);
        }
        self.diff = d;
        self.name_changed();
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
        // a file's history ends when the diff shows anything but that file
        let in_log = |l: &FileLog| args.iter().any(|a| a == "--") && l.commits.iter().any(|c| Some(&c.path) == args.last());
        if !self.file_log.as_ref().is_some_and(in_log) {
            self.file_log = None;
        }
        if args != self.args {
            self.args = args;
            self.other_diff = true;
            self.refold = true;
            self.diff.cursor = 0;
            self.diff.scroll = 0;
            self.diff.left = 0;
            self.diff.folded.clear();
            self.diff.anchor = None;
            self.diff.visual = false;
        }
        self.reload()
    }

    /// In Files, the branch and the counts in the status bar belong to the
    /// folder shown: when it leaves this repository, the one it is in takes
    /// over, or none. Asks git once for each folder.
    fn follow_files(&mut self) {
        if self.followed.as_ref() == Some(&self.browse.cwd) {
            return;
        }
        self.followed = Some(self.browse.cwd.clone());
        let root = crate::git::cmd()
            .args(["-C", &self.browse.cwd.to_string_lossy(), "rev-parse", "--show-toplevel"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        let same = match &root {
            Some(r) => self.in_git && *r == self.state.root,
            None => !self.in_git,
        };
        if !same && let Err(e) = self.sync_repo(true) {
            self.toast(e.to_string(), true);
        }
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
        let root = crate::git::cmd()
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
            settings::remember_folder(&root);
            self.commit_limit = 50;
            self.store = notes::Store::open_or_empty(std::path::Path::new("."));
            self.agents = agents::Watch::new(&self.store.path);
            self.read = read::Read::open(&self.store.path, std::path::Path::new(&root));
            self.refold = true;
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
                // an untitled file has no path to name
                let e = self.editor.as_ref().filter(|e| !e.untitled)?;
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
                let raw = v.to_string();
                let _ = disk::write_quick(&file, &raw);
                *self.shared_file.lock().unwrap() = Some((file, raw));
            }
            None => remove_own(&self.shared_file),
        }
        self.shared = sel;
    }

    /// Sends the selection to Claude Code and runs what it asked for.
    fn ide_sync(&mut self) {
        self.share_selection(self.real_selection());
        let sel = self.ide_selection();
        let open = self.editor.as_ref().filter(|e| !e.untitled).map(|e| (e.path.to_string_lossy().into_owned(), e.dirty()));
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
            _ => self.editor.as_mut().is_some_and(|e| if step { e.find_step(t, back) } else { e.find(t, back) }),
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
        self.picker = Some(Picker::menu(items, a.x + (a.width / 2).saturating_sub(15), a.y + 2).titled(format!(" Save changes to {name}? ")));
    }

    /// Asks which text to keep when the file changed on disk under
    /// unsaved edits. `save` runs when the edits here win.
    fn ask_overwrite(&mut self, save: Act) {
        let name = self.editor.as_ref().map(|e| e.name()).unwrap_or_default();
        let items = vec![
            item("Cancel, save nothing", "esc", Act::Nothing),
            item("Save my edits over the file on disk", "", Act::Confirmed(Box::new(save))),
            item("Load the file from disk, lose my edits", "", Act::ReloadFile),
        ];
        let a = self.editor.as_ref().map_or(Rect::default(), |e| e.area);
        self.picker = Some(Picker::menu(items, a.x + (a.width / 2).saturating_sub(22), a.y + 2).titled(format!(" {name} changed on disk ")));
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.message = Some((text.into(), error));
        self.message_at = Instant::now();
    }

    /// Runs twice a second when idle: agent notes, finished jobs, and a
    /// reload when files changed.
    fn tick(&mut self) -> Result<()> {
        if self.store.refresh()? | self.store.collect() {
            self.diff.set_notes(self.store.notes.clone());
        }
        if let Some((job, done)) = &self.job
            && let Some(res) = job.done() {
                let done = done.clone();
                self.job = None;
                match res {
                    Ok(s) if s.contains("resulted in conflicts") => {
                        self.toast("Pulled, but your changes clash with what came in. Fix the conflicts (e), then mark them resolved (s). The stash keeps a copy of your changes", true);
                    }
                    Ok(s) => {
                        if done == "Committed" {
                            self.refold = true;
                            self.draft = None;
                        }
                        self.toast(format!("{done}: {s}").trim_end_matches(": ").trim_start_matches(": ").to_string(), false)
                    }
                    Err(e) if done == "Committed" => self.toast(format!("{e} (your message is kept: press C)"), true),
                    // git refuses to pull over uncommitted changes to the same files
                    Err(e) if done == "Pulled" && e.contains("Your local changes") => {
                        let files = e.split_once(": ").map_or("your files", |(_, f)| f);
                        self.ask(format!("Stash your changes, pull, and put them back? The pull changes {files} too"), Act::PullCarry);
                    }
                    Err(e) => self.toast(e, true),
                }
                self.reload()?;
                self.browse.load();
            }
        if let Some(e) = self.editor.as_mut() {
            let name = e.name();
            match e.disk_change() {
                edit::Disk::Same => {}
                edit::Disk::Loaded => self.toast(format!("{name} changed on disk; loaded it again"), false),
                edit::Disk::Conflict => self.toast(format!("{name} changed on disk and has unsaved edits here; saving asks which to keep"), true),
                edit::Disk::Gone => self.toast(format!("{name} was removed on disk; saving writes it again"), true),
            }
        }
        if let Some((_, err)) = &self.message {
            let keep = if *err { 8 } else { 4 };
            if self.message_at.elapsed() > Duration::from_secs(keep) {
                self.message = None;
            }
        }
        if self.checked.elapsed() >= self.check_every && self.job.is_none() {
            for said in self.agents.poll() {
                self.toast(said, false);
            }
            if self.view != View::Changes {
                self.browse.refresh();
            }
            self.start_check();
            self.checked = Instant::now();
        }
        Ok(())
    }

    /// Asks git on a thread whether something changed, so keys do not wait for it.
    fn start_check(&mut self) {
        // another commit or a stash on screen does not change
        if !self.in_git || self.checking.is_some() || (self.view == View::Changes && !self.args.is_empty() && !self.is_review()) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = (self.view != View::Changes).then(|| self.browse.cwd.clone());
        std::thread::spawn(move || {
            let began = Instant::now();
            let fingerprint = git::fingerprint();
            let files = dir.map(|d| (git::state(), browse::git_letters(&d)));
            let _ = tx.send(Check { fingerprint, files, took: began.elapsed() });
        });
        self.checking = Some((self.loads, rx));
    }

    /// Uses the answer of that check, once it is there.
    fn finish_check(&mut self) -> Result<()> {
        use std::sync::mpsc::TryRecvError;
        let Some((load, rx)) = &self.checking else { return Ok(()) };
        let (load, res) = (*load, rx.try_recv());
        if matches!(res, Err(TryRecvError::Empty)) {
            return Ok(());
        }
        self.checking = None;
        let Ok(c) = res else { return Ok(()) };
        // in a large repository the checks take at most a tenth of the time
        self.check_every = (c.took * 10).max(Duration::from_secs(1));
        // kelp loaded the diff again meanwhile, perhaps of another repository
        if load != self.loads {
            return Ok(());
        }
        match (self.view, c.files) {
            (View::Changes, _) if (self.args.is_empty() || self.is_review()) && self.job.is_none() && c.fingerprint != self.fingerprint => self.reload()?,
            (View::Files | View::Edit, Some((state, letters))) => {
                self.state = state;
                self.browse.set_letters(letters);
            }
            _ => {}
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
                let below = (self.diff.cursor + self.diff.wraps(self.diff.cursor)).saturating_sub(self.diff.scroll) as u16 + 1;
                // a reply goes under the whole thread, so step past its rows
                let below = if reply_to.is_some() { below + self.diff.note_rows_below() } else { below };
                Rect { x: self.diff_area.x + x, y: self.diff_area.y + below, width: w, height: 3 }
            }
            // where the list of results opens
            InputKind::Search => {
                let w = crossterm::terminal::size().map_or(80, |s| s.0);
                let width = 64.min(w.saturating_sub(4));
                Rect { x: (w - width) / 2, y: 2, width, height: 3 }
            }
            _ => self.anchor(),
        };
        let fresh = matches!(kind, InputKind::Find | InputKind::Search | InputKind::Replace { .. }) && !text.is_empty();
        let mut inp = Input { kind, text, pos, at, other: Default::default(), body: false, fresh, missed: false };
        if inp.is_message() {
            let (subject, body) = split_message(&inp.text);
            inp.other = (body.to_string(), body.chars().count());
            inp.text = subject.to_string();
            inp.pos = inp.text.chars().count();
        }
        self.input = Some(inp);
    }

    /// Lists the lines that hold `text`, in the repository or, outside one, under the folder open in Files.
    fn search(&mut self, text: &str) -> Result<()> {
        const LIMIT: usize = 2000;
        let dir = if self.in_git { PathBuf::from(&self.state.root) } else { self.browse.cwd.clone() };
        let (hits, more) = git::search(&dir, text, self.in_git, LIMIT)?;
        let again = self.search_text == text;
        self.search_text = text.to_string();
        if hits.is_empty() {
            anyhow::bail!("No file has \"{text}\"");
        }
        let files = hits.iter().map(|h| &h.0).collect::<std::collections::HashSet<_>>().len();
        let count = if more { format!("the first {LIMIT} lines") } else { format!("{} in {}", plural(hits.len(), "line"), plural(files, "file")) };
        let items = hits.iter().enumerate().map(|(i, (path, line, shown))| item(format!("{path}:{line}  {shown}"), "", Act::OpenMatch(dir.join(path), *line, i))).collect();
        let row = if again { self.search_row } else { 0 };
        self.picker = Some(Picker::new(format!(" \"{text}\": {count} "), items).placeholder("type to narrow these").footer("Open: enter").at_row(row));
        Ok(())
    }

    /// Asks a yes/no question in a small box at the item it is about.
    pub fn ask(&mut self, question: String, a: Act) {
        // the yes row says what yes does: the first word of the sentence that asks
        let asked = question.split('?').next().unwrap_or_default().rsplit(". ").next().unwrap_or_default();
        let yes = match asked.split(' ').next().unwrap_or_default() {
            "Move" => "Move to trash",
            "Force" => "Force delete",
            "Carry" => "Carry them over",
            "Stash" => "Stash and pull",
            "" => "Yes",
            verb => verb,
        };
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
        // these two take the text as typed: a space at either end counts
        match inp.kind {
            InputKind::Replace { rows } => {
                let count = self.editor.as_ref().map_or(0, |e| e.count(&inp.text, rows));
                if count == 0 {
                    let place = if rows.is_some() { "the selected lines" } else { "this file" };
                    anyhow::bail!("No \"{}\" in {place}", inp.text);
                }
                self.start_input(InputKind::ReplaceWith { find: inp.text, rows, count }, String::new());
                return Ok(());
            }
            InputKind::ReplaceWith { find, rows, .. } => {
                let Some(e) = self.editor.as_mut() else { return Ok(()) };
                let n = e.replace_all(&find, &inp.text, rows);
                e.find("", false);
                self.toast(format!("Replaced \"{find}\" with \"{}\" in {}; ctrl+z undoes it", inp.text, plural(n, "place")), false);
                return Ok(());
            }
            _ => {}
        }
        let message = if inp.is_message() { inp.message() } else { String::new() };
        let text = if inp.is_message() { message.as_str() } else { inp.text.trim() };
        if let InputKind::GoLine = inp.kind {
            if text.is_empty() {
                return Ok(());
            }
            let n: usize = text.parse().map_err(|_| anyhow::anyhow!("Type a line number"))?;
            if let Some(e) = self.editor.as_mut() {
                e.goto_line(n);
            }
            return Ok(());
        }
        if matches!(inp.kind, InputKind::Filter | InputKind::Create | InputKind::Rename | InputKind::GoTo) {
            return if text.is_empty() { Ok(()) } else { self.files_submit(&inp.kind, text) };
        }
        if text.is_empty() {
            return Ok(());
        }
        if let InputKind::Search = inp.kind {
            return self.search(text);
        }
        if let InputKind::SaveAs { next } = inp.kind {
            let path = self.create_dir().join(disk::from_tilde(text));
            if text.ends_with('/') || path.is_dir() {
                anyhow::bail!("{text} is a folder: type a file name");
            }
            // without .. or links in it, the path is the one git and Files use
            let path = match (path.parent().and_then(|d| d.canonicalize().ok()), path.file_name()) {
                (Some(dir), Some(name)) => dir.join(name),
                _ => path,
            };
            return self.act(Act::SaveAs(path, next));
        }
        match inp.kind {
            InputKind::Note { reply_to: Some(id), .. } => {
                self.store.reply(&id, "user", text)?;
            }
            InputKind::Note { anchor: Some((file, side, line)), .. } => {
                let author = "user".into();
                let n = notes::Note { id: String::new(), file, side: side.into(), line, body: text.into(), author, parent: None, anchor: vec![], stale: false, source: None, heard: 0 };
                self.store.add(n)?;
            }
            InputKind::NewBranch { from } => {
                let mut args = vec!["switch", "-c", text];
                // a branch made from origin/main is a new one: with origin/main as its
                // upstream, a push would fail, or go to main
                let remote = from.as_deref().filter(|f| git::run(&["show-ref", "--verify", "-q", &format!("refs/remotes/{f}")]).is_ok());
                if remote.is_some_and(|f| f.split_once('/').is_none_or(|(_, name)| name != text)) {
                    args.push("--no-track");
                }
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
                self.draft = Some(text.clone());
                self.job = Some((jobs::Job::git("Committing", &["commit", "-m", &text]), "Committed".into()));
            }
            InputKind::Amend => {
                let same = git::git(&["log", "-1", "--format=%B"]).is_ok_and(|s| {
                    let (subject, body) = split_message(s.trim());
                    join_message(subject, body) == text
                });
                let text = text.to_string();
                let args: &[&str] = if same { &["commit", "--amend", "--no-edit"] } else { &["commit", "--amend", "-m", &text] };
                self.job = Some((jobs::Job::git("Amending", args), "Amended".into()));
            }
            _ => {}
        }
        self.diff.set_notes(self.store.notes.clone());
        Ok(())
    }

    fn input_key(&mut self, k: KeyEvent) -> Result<()> {
        let Some(inp) = self.input.as_mut() else { return Ok(()) };
        let byte = |t: &str, p: usize| t.char_indices().nth(p).map_or(t.len(), |(i, _)| i);
        // a character or a delete replaces the last search; any other key keeps it to change
        let typed = matches!(k.code, KeyCode::Char(_)) && !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if std::mem::take(&mut inp.fresh) && (typed || matches!(k.code, KeyCode::Backspace | KeyCode::Delete)) {
            inp.text.clear();
            inp.pos = 0;
        }
        match k.code {
            KeyCode::Esc => {
                if matches!(inp.kind, InputKind::Find | InputKind::Replace { .. } | InputKind::ReplaceWith { .. })
                    && let Some(e) = self.editor.as_mut() {
                        e.find("", false);
                    }
                if matches!(inp.kind, InputKind::Filter) {
                    self.browse.clear_filter();
                }
                if matches!(inp.kind, InputKind::Commit { .. }) {
                    self.draft = Some(inp.message()).filter(|t| !t.trim().is_empty());
                }
                self.input = None;
                return Ok(());
            }
            KeyCode::Tab | KeyCode::BackTab if inp.is_message() => {
                inp.swap();
                return Ok(());
            }
            KeyCode::Char('s') if inp.is_message() && k.modifiers.contains(KeyModifiers::CONTROL) => {
                if inp.body {
                    inp.swap();
                }
                return self.input_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            }
            KeyCode::Enter if inp.body => inp.insert("\n"),
            // up and down go from line to line, and past the first one to the subject
            KeyCode::Down if inp.is_message() && !inp.body => inp.swap(),
            KeyCode::Up if inp.body => {
                let (a, _) = inp.line();
                if a == 0 {
                    inp.swap();
                } else {
                    let col = inp.pos - a;
                    inp.pos = a - 1;
                    let (a, b) = inp.line();
                    inp.pos = (a + col).min(b);
                }
            }
            KeyCode::Down if inp.body => {
                let (a, b) = inp.line();
                if b < inp.text.chars().count() {
                    let col = inp.pos - a;
                    inp.pos = b + 1;
                    let (a, b) = inp.line();
                    inp.pos = (a + col).min(b);
                }
            }
            KeyCode::Enter if matches!(inp.kind, InputKind::Find) => {
                // enter finds the next match and keeps the box, as in desktop editors
                let back = k.modifiers.contains(KeyModifiers::SHIFT);
                let t = inp.text.clone();
                // the box says "no match" itself: a toast would be drawn under it
                let found = self.find_next(&t, back, true);
                self.input.as_mut().unwrap().missed = !found;
                return Ok(());
            }
            KeyCode::Down | KeyCode::Up if matches!(inp.kind, InputKind::Find) => {
                let t = inp.text.clone();
                let found = self.find_next(&t, k.code == KeyCode::Up, true);
                self.input.as_mut().unwrap().missed = !found;
                return Ok(());
            }
            KeyCode::Enter => {
                // an empty box stays open, so the keys typed next are not run as commands
                let needs = match inp.kind {
                    InputKind::Commit { .. } | InputKind::Amend => Some("a commit message"),
                    InputKind::NewBranch { .. } | InputKind::RenameBranch(_) | InputKind::NewWorktree => Some("a branch name"),
                    InputKind::Rename | InputKind::Create | InputKind::SaveAs { .. } => Some("a name"),
                    InputKind::Replace { .. } => Some("the text to replace"),
                    _ => None,
                };
                if let (Some(what), true) = (needs, inp.text.trim().is_empty()) {
                    self.toast(format!("Type {what}, or press esc to cancel"), true);
                    return Ok(());
                }
                let inp = self.input.take().unwrap();
                // a name that is refused stays in the box, to be changed and tried again
                let named = matches!(inp.kind, InputKind::Rename | InputKind::Create | InputKind::NewBranch { .. } | InputKind::RenameBranch(_) | InputKind::NewWorktree | InputKind::GoTo | InputKind::Search | InputKind::SaveAs { .. } | InputKind::Replace { .. });
                let back = named.then(|| inp.clone());
                return match (self.submit(inp), back) {
                    (Err(e), Some(back)) if self.input.is_none() && self.picker.is_none() => {
                        self.input = Some(back);
                        self.toast(format!("{e:#}"), true);
                        Ok(())
                    }
                    (res, _) => res,
                };
            }
            KeyCode::Left => inp.pos = inp.pos.saturating_sub(1),
            KeyCode::Right => inp.pos = (inp.pos + 1).min(inp.text.chars().count()),
            KeyCode::Home => inp.pos = inp.line().0,
            KeyCode::End => inp.pos = inp.line().1,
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
                while a > 0 && !chars[a - 1].is_whitespace() {
                    a -= 1;
                }
                // at the start of a line it joins the line before
                a -= usize::from(a == inp.pos && a > 0);
                inp.text = chars[..a].iter().chain(&chars[inp.pos..]).collect();
                inp.pos = a;
            }
            // a letter with ctrl or alt held is a command, not text
            KeyCode::Char(c) if k.modifiers.contains(KeyModifiers::CONTROL) == k.modifiers.contains(KeyModifiers::ALT) => {
                inp.insert(&c.to_string());
            }
            _ => {}
        }
        // the filter narrows the list as you type, and find jumps as you type
        if matches!(inp.kind, InputKind::Filter) {
            self.browse.filter = inp.text.clone();
            self.browse.apply_filter();
        }
        if matches!(inp.kind, InputKind::Find | InputKind::Replace { .. }) {
            self.find_text = inp.text.clone();
            let t = inp.text.clone();
            let found = self.find_next(&t, false, false);
            self.input.as_mut().unwrap().missed = !found && !t.is_empty();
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
            InputKind::Commit { all: true } => format!("Nothing staged: commit all {}", plural(self.state.changed, "changed file")),
            InputKind::Amend => "Amend last commit: enter keeps this message".into(),
            InputKind::Filter => "Filter".into(),
            InputKind::Create => {
                format!("New file in {}/ (end with / for a folder)", actions::tilde(&self.create_dir().display().to_string()))
            }
            InputKind::SaveAs { .. } => format!("Save as, in {}/", actions::tilde(&self.create_dir().display().to_string()).trim_end_matches('/')),
            InputKind::Rename => "Rename".into(),
            InputKind::GoTo => "Go to folder".into(),
            InputKind::Find => "Find".into(),
            InputKind::GoLine => "Go to line".into(),
            InputKind::Search => "Search in all files".into(),
            InputKind::Replace { rows: None } => "Replace in this file".into(),
            InputKind::Replace { rows: Some((a, b)) } => format!("Replace in {}", plural(b + 1 - a, "selected line")),
            InputKind::ReplaceWith { find, count, .. } => format!("Replace \"{find}\" in {} with", plural(*count, "place")),
        }
    }

    fn draw_input(&self, screen: Rect, f: &mut Frame) {
        let Some(inp) = &self.input else { return };
        let title = self.input_title(inp);
        let w = inp.at.width.max(title.chars().count() as u16 + 4).min(screen.width);
        // the text wraps at spaces and the box grows, up to 8 lines
        let room = w.saturating_sub(4).max(1) as usize;
        // the rows of the box, and the cursor's place in them
        let part = |text: &str, pos: usize| {
            let chars: Vec<char> = text.chars().collect();
            let ranges = wrap_ranges(&chars, room);
            let cur = ranges.iter().rposition(|&(a, _)| a <= pos).unwrap_or(0);
            let rows: Vec<String> = ranges.iter().map(|&(a, b)| chars[a..b].iter().collect()).collect();
            (rows, cur, pos.saturating_sub(ranges[cur].0))
        };
        let (mut rows, mut cur, cx) = part(&inp.text, inp.pos);
        // a commit's description goes under a line below its subject
        let mut rule = None;
        if inp.is_message() && (inp.body || !inp.other.0.is_empty()) {
            let (other, ..) = part(&inp.other.0, 0);
            let (top, below) = if inp.body { (other, rows) } else { (rows, other) };
            rule = Some(top.len());
            cur += if inp.body { top.len() + 1 } else { 0 };
            rows = top;
            rows.push("─".repeat(room));
            rows.extend(below);
        }
        let lines = rows.len().min(if rule.is_some() { 14 } else { 8 }).min(screen.height.saturating_sub(2).max(1) as usize);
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
                        InputKind::Find if inp.missed => " no match | esc: close ",
                        InputKind::Find => " next: enter | back: shift+enter ",
                        InputKind::GoLine => " enter: go | esc: cancel ",
                        InputKind::Search => " enter: search | esc: cancel ",
                        InputKind::Replace { .. } if inp.missed => " no match | esc: cancel ",
                        InputKind::Replace { .. } => " enter: next step | esc: cancel ",
                        InputKind::ReplaceWith { .. } => " enter: replace all | esc: cancel ",
                        InputKind::Commit { .. } | InputKind::Amend if inp.body => " enter: new line | ctrl+s: commit | tab: subject ",
                        InputKind::Commit { .. } | InputKind::Amend => " enter: commit | tab: description | esc: cancel ",
                        InputKind::NewBranch { .. } | InputKind::NewWorktree | InputKind::Create => " enter: create | esc: cancel ",
                        InputKind::Rename | InputKind::RenameBranch(_) => " enter: rename | esc: cancel ",
                        InputKind::GoTo => " enter: go | esc: cancel ",
                        InputKind::Note { .. } | InputKind::SaveAs { .. } => " enter: save | esc: cancel ",
                    },
                    if inp.missed { Style::new().fg(style::del()) } else { style::chrome() },
                )
                .right_aligned(),
            );
        let inner = block.inner(r);
        block.render(r, buf);
        let inner = Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner };
        for (i, line) in rows.iter().enumerate().skip(first).take(lines) {
            // the last search shows as selected until a key keeps or replaces it
            let st = if inp.fresh { Style::new().bg(style::sel()) } else if rule == Some(i) { style::chrome() } else { Style::new() };
            Line::styled(line.as_str(), st).render(Rect { y: inner.y + (i - first) as u16, height: 1, ..inner }, buf);
        }
        let cy = cur - first;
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
        if let Some(&(tr, _)) = self.tabs.iter().find(|(tr, _)| self.over(*tr)) {
            style::hover(buf, tr);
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
            View::Edit => self.editor.as_ref().map(|e| if e.untitled { "untitled: ctrl+s names it".into() } else { tilde(e.shown().display().to_string()) }).unwrap_or_default(),
        };
        let mut spans = vec![Span::styled(path, Style::new().fg(style::changed()))];
        if self.in_git {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(st.branch.clone(), style::focus()));
            // the colours of the Push and Pull buttons in the git pane
            if st.ahead > 0 {
                spans.push(Span::styled(format!("  {}", to_push(st.ahead as usize)), Style::new().fg(style::changed())));
            }
            if st.behind > 0 {
                spans.push(Span::styled(format!("  {}", to_pull(st.behind as usize)), Style::new().fg(style::remote())));
            }
            if let Some(op) = st.op {
                let c = if st.conflicts > 0 { format!("{op}, {}", plural(st.conflicts, "conflict")) } else { format!("{op}, ready to continue") };
                spans.push(Span::raw("  "));
                spans.push(Span::styled(c, Style::new().fg(style::del()).add_modifier(ratatui::style::Modifier::BOLD)));
            }
        }
        let right = match self.view {
            View::Edit => self.editor.as_ref().map(|e| e.position()).unwrap_or_default(),
            View::Files => self.browse.status_line(),
            View::Changes if !self.in_git => String::new(),
            View::Changes if git::HIDE_SPACE.load(std::sync::atomic::Ordering::Relaxed) => format!("{}, whitespace hidden", self.view_name()),
            View::Changes => self.view_name(),
        };
        // how far the review is, once a file is marked read
        let right = match self.view {
            View::Changes if self.in_git && !self.diff.folded.is_empty() => {
                let (read, n) = self.diff.files_read();
                format!("{right}  {} of {} read", read.len(), plural(n, "file"))
            }
            _ => right,
        };
        // a long name on the right is cut, so the branch on the left stays whole
        let most = (rest.width as usize * 6 / 10).max(20);
        let right = if right.chars().count() > most { format!("{}…", right.chars().take(most - 1).collect::<String>()) } else { right };
        // the left part gets what the right part leaves, and loses its start
        let rw = right.chars().count() as u16 + 3;
        let room = rest.width.saturating_sub(rw) as usize;
        let total: usize = spans.iter().map(|s| s.content.chars().count()).sum();
        if total > room && !spans.is_empty() {
            let cut = (total - room + 1).min(spans[0].content.chars().count());
            let p: String = spans[0].content.chars().skip(cut).collect();
            spans[0] = Span::styled(format!("…{p}"), spans[0].style);
        }
        // what still does not fit ends in …
        Line::from(style::fit(spans, room)).render(Rect { width: room as u16, ..rest }, buf);
        // the style is on the span: a styled line would give its grey to the whole row
        Line::from(Span::styled(format!("{right} "), style::chrome())).right_aligned().render(rest, buf);
    }

    /// The bottom line: a mode word, the few keys that matter here, and the
    /// repository's counts on the right. Every other key is under ?.
    fn draw_status(&self, r: Rect, buf: &mut ratatui::buffer::Buffer) {
        let e = self.editor.as_ref();
        let (mode, mut keys) = match self.view {
            View::Files => self.files_hints(),
            View::Changes if !self.in_git => ("CHANGES", vec![("1", "files")]),
            View::Changes => self.changes_hints(),
            View::Edit if e.is_some_and(|e| e.cursors() > 1) => ("EDIT", vec![("esc", "one cursor"), ("ctrl+s", "save")]),
            View::Edit if e.is_some_and(|e| e.typing) => ("EDIT", vec![("ctrl+s", "save"), ("esc", "stop typing"), ("ctrl+f", "find")]),
            View::Edit if e.is_some_and(|e| e.blame.is_some()) => ("BLAME", vec![("b", "hide blame"), ("H", "this line's commit"), ("enter", "type"), ("esc", "back")]),
            View::Edit => ("READ", vec![("enter", "type"), ("x", "close file"), ("b", "blame"), ("/", "find"), ("esc", "back")]),
        };
        // while typing, ? is a letter
        keys.push((if self.view == View::Edit && e.is_some_and(|e| e.typing) { "ctrl+p" } else { "?" }, "all keys"));
        let bold = Style::new().add_modifier(ratatui::style::Modifier::BOLD);
        let mut spans = vec![Span::styled(format!(" {mode} "), style::selected().add_modifier(ratatui::style::Modifier::BOLD)), Span::raw(" ")];
        // the right side: what git would commit, and whether Claude is connected.
        // Each part has a rank: on a narrow bar the highest ranks go first
        let mut right: Vec<(u8, Vec<Span>)> = vec![];
        // in a file: the lines it adds and removes, which the bars beside the text mark
        let lines = e.filter(|_| self.view == View::Edit).and_then(|e| e.delta);
        if let Some(counts) = lines {
            // the words and colours of the bars: an edited line is changed, not added and removed
            let parts: Vec<(usize, &str, ratatui::style::Color)> =
                counts.into_iter().zip([("added", style::add()), ("changed", style::changed()), ("removed", style::del())]).filter(|(n, _)| *n > 0).map(|(n, (w, c))| (n, w, c)).collect();
            if parts.is_empty() {
                right.push((5, vec![Span::styled("no changes in this file", style::chrome())]));
            } else {
                let count = |i: usize, n: usize| if i == 0 { plural(n, "line") } else { format!("  {n}") };
                right.push((2, parts.into_iter().enumerate().map(|(i, (n, word, c))| Span::styled(format!("{} {word}", count(i, n)), Style::new().fg(c))).collect()));
            }
        } else if self.in_git {
            let st = &self.state;
            // counts of files, in the words and colours of the git pane's headings
            if st.conflicts + st.staged + st.changed == 0 {
                right.push((5, vec![Span::styled("no changes", style::chrome())]));
            }
            if st.conflicts > 0 {
                right.push((0, vec![Span::styled(plural(st.conflicts, "conflict"), Style::new().fg(style::del()))]));
            }
            if st.staged > 0 {
                right.push((2, vec![Span::styled(format!("✓ {} staged", plural(st.staged, "file")), bold)]));
            }
            if st.changed > 0 {
                right.push((2, vec![Span::styled(format!("{} changed", plural(st.changed, "file")), Style::new().fg(style::changed()))]));
            }
        }
        if !self.stashes.is_empty() {
            let n = self.stashes.len();
            let stashes = if n == 1 { "≡ 1 stash".to_string() } else { format!("≡ {n} stashes") };
            right.push((4, vec![Span::styled(stashes, Style::new().fg(style::stash()))]));
        }
        // shown only while one works: its stop is a toast
        if let Some(s) = self.agents.status() {
            right.push((1, vec![Span::styled(s, bold)]));
        }
        if self.ide.as_ref().is_some_and(|i| i.clients() > 0) {
            right.push((6, vec![Span::styled("⧉ Claude", style::chrome())]));
        }
        use unicode_width::UnicodeWidthStr;
        let wide = |spans: &[Span]| spans.iter().map(|s| s.content.width()).sum::<usize>();
        // the mode and the last key, "all keys", always show
        let last = keys.len() - 1;
        let mut room = (r.width as usize).saturating_sub(wide(&spans) + keys[last].0.width() + 1 + keys[last].1.width() + 1);
        // then what the repository and the agent are doing, most important first; a part
        // that does not fit is left out. Each is two spaces from what is left of it
        let mut by_rank: Vec<usize> = (0..right.len()).collect();
        by_rank.sort_by_key(|&i| right[i].0);
        let mut kept = vec![false; right.len()];
        let mut fit = |ranks: std::ops::Range<u8>, room: &mut usize| {
            for &i in by_rank.iter().filter(|&&i| ranks.contains(&right[i].0)) {
                let w = wide(&right[i].1) + 2;
                if w <= *room {
                    (kept[i], *room) = (true, *room - w);
                }
            }
        };
        fit(0..3, &mut room);
        // then the keys that still fit
        for (i, (k, label)) in keys.into_iter().enumerate() {
            let w = k.width() + label.width() + 4;
            if i != last && w > room {
                continue;
            }
            spans.push(Span::styled(k, bold));
            spans.push(Span::styled(format!(" {label}   "), style::chrome()));
            if i != last {
                room -= w;
            }
        }
        // and last what is good to know: stashes, "no changes", Claude
        fit(3..u8::MAX, &mut room);
        let mut shown = vec![];
        for (_, part) in right.into_iter().zip(kept).filter(|(_, k)| *k).map(|(p, _)| p) {
            shown.push(Span::raw("  "));
            shown.extend(part);
        }
        shown.push(Span::raw(" "));
        Line::from(spans).render(r, buf);
        Line::from(shown).right_aligned().render(r, buf);
    }

    /// A short note in the top-right corner, for results and errors.
    fn draw_toast(&self, screen: Rect, buf: &mut ratatui::buffer::Buffer) {
        let (text, err) = match (&self.job, &self.message) {
            (Some((job, _)), _) => (format!("{}…", job.label), false),
            (None, Some((m, e))) => (m.clone(), *e),
            _ => return,
        };
        // a long message wraps, up to 5 lines, in at most 70 columns
        let room = (screen.width.saturating_sub(6) as usize).clamp(6, 70);
        let lines = textwrap::wrap(&text, room);
        let lines = &lines[..lines.len().min(5)];
        let w = lines.iter().map(|l| unicode_width::UnicodeWidthStr::width(l.as_ref())).max().unwrap_or(0) as u16 + 4;
        let r = Rect { x: screen.width.saturating_sub(w + 1), y: 1, width: w.min(screen.width), height: (lines.len() as u16 + 2).min(screen.height.saturating_sub(1)) };
        Clear.render(r, buf);
        let border = if err { Style::new().fg(style::del()) } else { style::chrome() };
        let block = Block::bordered().border_style(border);
        let inner = block.inner(r);
        block.render(r, buf);
        let st = if err { Style::new().fg(style::del()) } else { Style::new() };
        for (i, l) in lines.iter().enumerate().take(inner.height as usize) {
            Line::styled(format!(" {l}"), st).render(Rect { y: inner.y + i as u16, height: 1, ..inner }, buf);
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        // nothing fits in less, and what is open stays as it is until there is room again
        if area.width < 20 || area.height < 4 {
            return f.render_widget("Window too small", area);
        }
        let top = Rect { height: 1, ..area };
        let body = Rect { y: area.y + 1, height: area.height.saturating_sub(2), ..area };
        let status = Rect { y: area.y + area.height.saturating_sub(1), height: 1, ..area };
        let mut cursor = None;
        let buf = f.buffer_mut();
        self.draw_top(top, buf);
        match self.view {
            View::Files => {
                self.follow_files();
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
                // the scrollbar takes clicks and drags
                let hot = self.over(Rect { x: body.x + body.width.saturating_sub(1), width: 1, ..body });
                if let Some(e) = self.editor.as_mut() {
                    e.hot = hot;
                    cursor = e.render(body, buf, &self.hl, focused);
                }
            }
        }
        self.draw_status(status, buf);
        // a menu is drawn over a toast, since the menu is what takes the keys
        self.draw_toast(area, buf);
        if let Some(p) = self.picker.as_mut() {
            p.render(area, buf);
        }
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
                // a menu about the previewed item keeps the preview behind it
                let menu = matches!(a, Act::CheckpointMenu(_) | Act::CommitMenu(_) | Act::StashMenu(_) | Act::ResetMenu(_));
                let from = if menu { None } else { self.picker_from.take() };
                let previewed = from.as_ref().is_some_and(|f| *f != self.args);
                if let Some(from) = &from {
                    // the list previewed other diffs; history starts from where it opened
                    self.args = from.clone();
                }
                self.act(a)?;
                // the action opened no other diff, so the pane leaves the preview too
                if previewed && Some(&self.args) == from.as_ref() {
                    self.reload()?;
                }
            }
        }
        Ok(())
    }

    /// Whether the mouse is on `r`.
    fn over(&self, r: Rect) -> bool {
        self.mouse.is_some_and(|(x, y)| r.contains((x, y).into()))
    }

    fn key(&mut self, k: KeyEvent) -> Result<()> {
        // the keys of config.toml stand for kelp's own
        let typing = self.input.is_some() || self.picker.is_some() || (self.view == View::Edit && self.editor.as_ref().is_some_and(|e| e.typing));
        let k = config::remap(&config::get().keys, k, typing);
        // the keys take over: nothing stays lit under a mouse that is not in use
        (self.mouse, self.browse.mouse, self.git_hover) = (None, None, None);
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
            KeyCode::Char(c @ ('C' | 'A' | 'P' | 'U' | 'F' | 'B' | 'L' | 'S' | 'K' | 'W' | 'H' | 'R')) if self.in_git => repo_act(c),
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
            KeyCode::Char('r') if ctrl => Act::Replace,
            KeyCode::F(3) => {
                let t = self.find_text.clone();
                if let Some(e) = self.editor.as_mut() {
                    e.find_step(&t, k.modifiers.contains(KeyModifiers::SHIFT));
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
            _ => {
                let e = self.editor.as_mut().unwrap();
                if !e.typing {
                    return self.command_key(k);
                }
                // esc stops typing: the keys become commands, as on the other tabs.
                // With several cursors it first goes back to one
                if k.code == KeyCode::Esc {
                    if !e.one_cursor() {
                        e.typing = false;
                        e.ta.cancel_selection();
                        e.find("", false);
                    }
                } else {
                    e.key(k);
                }
                return Ok(());
            }
        };
        self.act(act)
    }

    /// Keys in the editor after esc: the keys of the other tabs, enter to
    /// type again, x to close the file.
    fn command_key(&mut self, k: KeyEvent) -> Result<()> {
        use ratatui_textarea::CursorMove as M;
        let e = self.editor.as_mut().unwrap();
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let c = match k.code {
            KeyCode::Esc => {
                if e.one_cursor() {
                    return Ok(());
                }
                // a selection or the marks of a find go first
                let had = e.ta.selection_range().is_some_and(|(a, b)| a != b) || e.finding();
                e.ta.cancel_selection();
                e.find("", false);
                if !had && !self.solo {
                    // a second esc goes back; the file stays open in tab 3
                    return self.act(Act::Mode(self.edit_from));
                }
                return Ok(());
            }
            KeyCode::Enter => {
                e.typing = true;
                return Ok(());
            }
            // undo, redo and select all work as when typing
            KeyCode::Char('z' | 'Z' | 'y' | 'a') if ctrl => {
                e.key(k);
                return Ok(());
            }
            KeyCode::Char(c) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => c,
            // so do arrows, page keys and shift selection; keys that change the text wait for enter
            _ => {
                if !matches!(k.code, KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete | KeyCode::Tab | KeyCode::BackTab) {
                    e.key(k);
                }
                return Ok(());
            }
        };
        match c {
            'i' | 'e' => e.typing = true,
            'j' => e.go(M::Down, false),
            'k' => e.go(M::Up, false),
            'g' => e.go(M::Top, false),
            'G' => e.go(M::Bottom, false),
            'u' => e.undo(),
            'n' | 'N' => {
                let t = self.find_text.clone();
                e.find_step(&t, c == 'N');
            }
            '/' => return self.act(Act::Find),
            // q quits kelp, as on the other tabs; x closes the file, like the ✕ on its tab
            'q' => return self.act(Act::Quit),
            'x' => return self.act(Act::CloseEditor),
            // who last changed each line; H then opens the history on the cursor line's commit
            'b' => return self.act(Act::Blame),
            // capitals act on the whole repository, as on the other tabs
            'C' | 'A' | 'P' | 'U' | 'F' | 'B' | 'L' | 'S' | 'K' | 'W' | 'H' | 'R' if self.in_git => return self.act(repo_act(c)),
            's' if e.untitled => self.toast("Save the file first: ctrl+s", false),
            's' => {
                let p = e.path.clone();
                let rel = p.strip_prefix(&self.state.root).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
                let staged = git::is_staged(&rel)?;
                self.change_index("stage", |_| if staged { git::unstage(&rel) } else { git::run(&["add", "-A", "--", &rel]) })?;
                self.toast(format!("{} {rel}", if staged { "Unstaged" } else { "Staged" }), false);
            }
            '1' => return self.act(Act::Mode(View::Files)),
            '2' => return self.act(Act::Mode(View::Changes)),
            '?' => return self.act(Act::Palette),
            _ => self.toast("Press enter to type", false),
        }
        Ok(())
    }

    fn paste(&mut self, text: String) {
        if let Some(inp) = self.input.as_mut() {
            let line = text.split(['\n', '\r']).next().unwrap_or("");
            if std::mem::take(&mut inp.fresh) {
                inp.text.clear();
                inp.pos = 0;
            }
            if inp.body {
                inp.insert(&text.replace("\r\n", "\n").replace('\r', "\n"));
                return;
            }
            inp.insert(line);
            // the rest of a whole commit message is its description
            let whole = text.replace("\r\n", "\n").replace('\r', "\n");
            let (_, rest) = split_message(&whole);
            if inp.is_message() && !rest.trim().is_empty() {
                inp.other.0 = join_message(&inp.other.0, rest).trim_start().to_string();
                inp.other.1 = inp.other.0.chars().count();
            }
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
        self.mouse = Some((m.column, m.row));
        self.browse.mouse = self.mouse;
        if self.input.is_some() {
            // a click elsewhere cancels the box, and a find's marks go with it
            if matches!(m.kind, MouseEventKind::Down(_)) {
                let finding = self.input.as_ref().is_some_and(|i| matches!(i.kind, InputKind::Find | InputKind::Replace { .. } | InputKind::ReplaceWith { .. }));
                if let Some(e) = self.editor.as_mut().filter(|_| finding) {
                    e.find("", false);
                }
                // what was typed of a commit message comes back with C
                if let Some(inp) = self.input.take().filter(|i| matches!(i.kind, InputKind::Commit { .. })) {
                    self.draft = Some(inp.message()).filter(|t| !t.trim().is_empty());
                }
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

/// Splits text into rows of at most `w` chars, as (start, end) char ranges. A row
/// ends at a line break, which is in no row, or after a space when it can.
fn wrap_ranges(chars: &[char], w: usize) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut a = 0;
    loop {
        let end = chars[a..].iter().position(|c| *c == '\n').map_or(chars.len(), |i| a + i);
        while end - a > w {
            let b = (a + 1..=a + w).rev().find(|&i| chars[i - 1] == ' ').unwrap_or(a + w);
            out.push((a, b));
            a = b;
        }
        out.push((a, end));
        if end == chars.len() {
            return out;
        }
        a = end + 1;
    }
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
        'H' => Act::FileLog,
        'R' => Act::Unread,
        _ => Act::Stash,
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// Commits that are here and not on the remote, as the top bar and the branch list say it.
fn to_push(n: usize) -> String {
    format!("↑ {} to push", plural(n, "commit"))
}

/// Commits that are on the remote and not here.
fn to_pull(n: usize) -> String {
    format!("↓ {} to pull", plural(n, "commit"))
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

fn run(term: &mut DefaultTerminal, app: &mut App, stop: &std::sync::atomic::AtomicBool) -> Result<()> {
    // a closed terminal (SIGHUP) or a kill (SIGTERM) ends the loop like q does
    while !app.quit && !stop.load(std::sync::atomic::Ordering::Relaxed) {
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
        // a bar cursor while typing, a block otherwise. Both are
        // steady: each frame moves the cursor, which restarts a blink timer
        let bar = app.input.is_some() || (app.view == View::Edit && app.editor.as_ref().is_some_and(|e| e.typing));
        if bar != app.cursor_bar {
            app.cursor_bar = bar;
            let shape = if bar { crossterm::cursor::SetCursorStyle::SteadyBar } else { crossterm::cursor::SetCursorStyle::SteadyBlock };
            crossterm::execute!(std::io::stdout(), shape)?;
        }
        // a job, a previewing list or a loading image wants a quick wake-up
        let busy = app.job.is_some() || app.checking.is_some() || app.browse.is_loading() || app.pane_preview || app.picker.as_ref().is_some_and(|p| p.is_preview());
        let wait = if busy { 50 } else { 500 };
        let res = if event::poll(Duration::from_millis(wait))? {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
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
                _ if std::mem::take(&mut app.pane_preview) => app.preview_file_log(),
                Some(Act::ShowCommit(c)) => app.show(git::commit_args(&c)),
                Some(Act::ShowStash(s)) => app.show(vec![format!("{s}^"), s]),
                Some(Act::ShowCheckpoint(c)) => app.checkpoint_args(&c).and_then(|a| app.show(a)),
                _ => Ok(()),
            }
        };
        // timed work runs even while mouse moves keep events coming
        let res = res.and_then(|_| if app.ticked.elapsed() >= Duration::from_millis(500) { app.ticked = Instant::now(); app.tick() } else { Ok(()) }).and_then(|_| app.finish_check());
        if let Err(e) = res {
            app.toast(format!("{e:#}"), true);
        }
        app.ide_sync();
    }
    Ok(())
}

/// Asks the terminal how to draw images. Inside tmux without allow-passthrough
/// the question is dropped, and waiting for the answer took 2 seconds.
fn image_picker() -> ratatui_image::picker::Picker {
    use ratatui_image::picker::{cap_parser::QueryStdioOptions, Picker};
    let mut options = QueryStdioOptions::default();
    if std::env::var_os("TMUX").is_some() {
        let pass = std::process::Command::new("tmux").args(["show-options", "-Apv", "allow-passthrough"]).output();
        let pass = pass.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        if pass != "on" && pass != "all" {
            options.timeout_ms = 1;
        }
    }
    Picker::from_query_stdio_with_options(options).unwrap_or_else(|_| Picker::halfblocks())
}

/// How many single-character edits turn `a` into `b`.
fn edits(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut prev = row[0];
        row[0] = i;
        for j in 1..=b.len() {
            let cur = row[j];
            row[j] = (prev + usize::from(a[i - 1] != b[j - 1])).min(row[j] + 1).min(row[j - 1] + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// Removes the selection file when this window wrote what is in it:
/// another kelp window on the repository may have written a newer one.
fn remove_own(shared: &std::sync::Mutex<Option<(PathBuf, String)>>) {
    if let Some((file, raw)) = shared.lock().unwrap().take()
        && std::fs::read_to_string(&file).is_ok_and(|t| t == raw) {
            let _ = std::fs::remove_file(&file);
        }
}

/// Ends kelp when its terminal is closed or it is told to stop and the
/// main loop cannot: with the terminal gone, waiting for a key never returns.
fn watch_terminal(
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
    lock: Option<PathBuf>,
    shared: std::sync::Arc<std::sync::Mutex<Option<(PathBuf, String)>>>,
) {
    use std::sync::atomic::Ordering::Relaxed;
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(100));
        let gone = !std::io::IsTerminal::is_terminal(&std::io::stdin());
        if !stop.load(Relaxed) && !gone {
            continue;
        }
        if !gone {
            // told to stop with the terminal still there: a resize signal ends the
            // main loop's wait for a key, and it then leaves and restores the screen
            let _ = signal_hook::low_level::raise(signal_hook::consts::SIGWINCH);
            for _ in 0..50 {
                if finished.load(Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        // no wait when the terminal is gone: a kelp started next takes this one's port
        // what a normal exit removes: the lock Claude Code reads, and the selection
        if let Some(l) = &lock {
            let _ = std::fs::remove_file(l);
        }
        remove_own(&shared);
        if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            let _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture, crossterm::event::DisableBracketedPaste);
            ratatui::restore();
        }
        std::process::exit(0);
    });
}

const HELP: &str = "\
kelp: browse files, review changes and edit, in one window

Usage:
  kelp                  open here; shows Changes when there are any
  kelp <folder>         browse a folder
  kelp <file>           edit only this file; 1 or 2 shows Files and Changes too.
                        a new name opens an empty file, made on save
  kelp edit [file]      edit a file, also when a branch or command has its name;
                        with no file, an untitled one: saving asks for the name
  kelp +<line>[,<column>] <file>  edit a file from that line on
  kelp <revision>       show changes since a commit or branch, e.g. main or HEAD~3
  kelp diff [args]      show changes; args go to git diff (a commit, a range, --cached)
  kelp note list [--open] [--json]
  kelp note add <file>:<line> [--old] <text>
  kelp note reply <id> <text>
  kelp note rm <id>
  kelp config [path|init]  check the settings file, say where it is, or make one
  kelp setup [agent...]  install the hooks below into Claude Code, Codex and opencode
                        (t3code uses the Claude Code and Codex ones)
  kelp setup --remove [agent...]  take them out again
  kelp hook prompt|stop [--agent <name>]  agent hooks: a checkpoint per prompt, and new notes
  kelp pr [number] [--all]  add the open review threads of a GitHub pull request as
                        notes (default: the pull request of this branch; needs gh).
                        only comments by people of the repository, or --all
  kelp --help | --version | --licenses

Keys (press ? in kelp for all of them):
  lowercase letters act on what is under the cursor:
    / find  v select  y copy  x cut  p paste  d delete  e edit
    in Changes: s stages the hunk under the cursor, a the whole file;
      with lines selected (v), s and d act on only those lines
      f marks the file read (it folds) and goes to the next one not read
      + and - show more or fewer lines around the hunk, w wraps long lines
    in a commit or checkpoint: d reverts the hunk (or selected lines) in your files
  capitals act on the whole repository, on every tab:
    C commit  A stage all  P push  U pull  F fetch  B branches  L log  S stash
    K checkpoints (saved at each agent prompt)  W worktrees
    H history of the file or folder under the cursor: its commits are listed in
      the git pane, → on one compares with it or restores the file from it
    R what is new since you read it: only the changes after you marked a file read
  esc backs out one level; 1 2 3 switch tabs; q quits
  ctrl+z undoes on every tab (u does too, except while typing in the editor)
  the editor opens ready to type: ctrl+s saves, ctrl+z undoes, ctrl+f finds,
    ctrl+r replaces. alt+click or ctrl+alt+up/down adds a cursor.
    esc stops typing, so the keys above work; then enter types again and
    x closes the file
    after esc, b shows who last changed each line; H then opens the
    history on the commit that last changed the cursor's line
    the bars left of the text and in the scrollbar mark lines that differ
    from git, and the status bar counts them
  mouse: what a click acts on is lighter under the pointer; every list has a
    scrollbar to click or drag; drag the line between two columns to resize

Agents: after kelp setup, lines you select (v, or in the editor) go with your next prompt,
once per selection. In Claude Code, /ide and picking kelp also works.
";

/// The part of `HELP` about one command: its lines, and the deeper ones that go on from them.
fn help_for(command: &str) -> String {
    let mut on = false;
    let mut out = String::new();
    for l in HELP.lines().skip_while(|l| *l != "Usage:").take_while(|l| !l.is_empty()) {
        if let Some(rest) = l.strip_prefix("  kelp ") {
            on = rest.split(' ').next() == Some(command);
        }
        if on {
            out += &format!("{l}\n");
        }
    }
    out
}

/// `+12` or `+12,5`, as other editors take it: the line and the column to start at.
fn start_place(arg: &str) -> Option<(usize, usize)> {
    let (line, col) = arg.strip_prefix('+')?.split_once(',').unwrap_or((&arg[1..], "1"));
    Some((line.parse().ok()?, col.parse().ok()?))
}

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if let [cmd, h, ..] = args.as_slice()
        && matches!(h.as_str(), "-h" | "--help")
        && !help_for(cmd).is_empty() {
            return cli::say(&help_for(cmd));
        }
    match args.first().map(String::as_str) {
        Some("-h" | "--help" | "help") => {
            return cli::say(HELP);
        }
        // those of the syntax definitions, which are part of the binary
        Some("--licenses") => return cli::say(&two_face::acknowledgement::listing().to_md()),
        Some("-V" | "--version") => {
            println!("kelp {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some(a) if a.starts_with('-') && !args.iter().any(|x| x == "diff") => {
            anyhow::bail!("Unknown option {a}. See kelp --help");
        }
        Some("note") => return cli::note(&args[1..]),
        Some("hook") => return cli::hook(&args[1..]),
        Some("config") => return config::run(&args[1..]),
        Some("setup") => return setup::setup(&args[1..]),
        Some("pr") => return pr::run(&args[1..]),
        _ => {}
    }
    sudo::init();
    // `kelp <folder>` browses it; `kelp diff ...` or a ref shows changes
    let mut start = std::env::current_dir()?;
    let mut view = None;
    let mut new_file = None;
    let mut untitled = false;
    let named = args.first().is_some_and(|a| a == "edit");
    if named {
        args.remove(0);
    }
    let place = args.first().and_then(|a| start_place(a));
    if place.is_some() {
        args.remove(0);
    }
    if named || place.is_some() {
        match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            [] => untitled = true,
            [a] if a.starts_with('-') => anyhow::bail!("Unknown option {a}. For a file with this name: kelp edit ./{a}"),
            [a] => {
                let p = start.join(a);
                if p.is_dir() {
                    anyhow::bail!("{a} is a folder. To browse it: kelp {a}");
                }
                if p.exists() {
                    start = std::fs::canonicalize(p)?;
                } else {
                    new_file = Some(p);
                }
            }
            _ => anyhow::bail!("kelp edits one file at a time: kelp edit [file]"),
        }
        args.clear();
        view = Some(View::Files);
    } else if args.first().is_some_and(|a| a == "diff") {
        args.remove(0);
        view = Some(View::Changes);
    } else if let Some(p) = args.first().map(PathBuf::from).filter(|p| p.exists()) {
        start = std::fs::canonicalize(p)?;
        args.clear();
        view = Some(View::Files);
    } else if let [a] = args.as_slice() {
        // one word that is neither a path nor a git revision is a new file
        let rev = git::git(&["rev-parse", "-q", "--revs-only", a]).is_ok_and(|o| !o.trim().is_empty());
        // unless it is a command with a typo: `kelp stup` should not open an empty file
        let near = ["note", "hook", "setup", "diff", "help", "config"].into_iter().find(|c| edits(a, c) <= if a.len() > 4 { 2 } else { 1 });
        if let (false, Some(cmd)) = (rev, near.filter(|_| !a.contains(['.', '/']))) {
            anyhow::bail!("Unknown command {a}. Did you mean: kelp {cmd}? For a new file with this name: kelp ./{a}");
        }
        if !rev {
            new_file = Some(start.join(a));
            args.clear();
        }
    }
    let start_dir = if start.is_dir() { start.clone() } else { start.parent().map(PathBuf::from).unwrap_or(start.clone()) };
    std::env::set_current_dir(&start_dir)?;
    // the paths typed after -- count from the folder kelp was started in
    if let Some(i) = args.iter().position(|a| a == "--") {
        let prefix = git::git(&["rev-parse", "--show-prefix"]).unwrap_or_default();
        for p in args[i + 1..].iter_mut().filter(|p| !p.starts_with([':', '/'])) {
            p.insert_str(0, prefix.trim_end_matches('\n'));
        }
        let _ = git::TYPED.set(args.clone());
    }
    // git prints paths from the repository root, so work from there
    let root = git::git(&["rev-parse", "--show-toplevel"]).ok().map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    let in_git = root.is_some();
    if let Some(r) = &root {
        std::env::set_current_dir(r)?;
    }
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        anyhow::bail!("kelp draws its window on a terminal, and this is not one. For scripts there are kelp note and kelp hook: see kelp --help");
    }
    let store = notes::Store::open_or_empty(std::path::Path::new("."));
    let notes_file = store.path.clone();
    let hl = syntax::Highlighter::new();
    let tints = style::Tints::detect_cached();

    let mut term = ratatui::init();
    // a crash puts the screen back (ratatui) and also stops the mouse reports,
    // which would fill the shell with codes. The lock file goes on the next start
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture, crossterm::event::DisableBracketedPaste, crossterm::cursor::SetCursorStyle::DefaultUserShape);
        hook(info);
    }));
    let images = Some(image_picker());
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
        search_text: String::new(),
        search_row: 0,
        undo: vec![],
        git_undos: vec![],
        undo_order: vec![],
        synced: None,
        ide: if config::get().ide.enabled { ide::Ide::start(&std::env::current_dir()?.to_string_lossy()) } else { None },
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
        agents: agents::Watch::new(&notes_file),
        stashes: vec![],
        git_hover: None,
        stage_buttons: vec![],
        file_log: None,
        pane_preview: false,
        details: Default::default(),
        git_rows: vec![],
        git_sel: 0,
        git_scroll: 0,
        sidebar: true,
        sidebar_w: 260,
        diff_split: 500,
        drag: Drag::None,
        bar_hot: Drag::None,
        mouse: None,
        files_area: Rect::default(),
        diff_bar: Rect::default(),
        pane_bar: Rect::default(),
        commit_limit: 50,
        followed: None,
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
        loads: 0,
        checking: None,
        title: None,
        read: read::Read::open(&notes_file, &std::env::current_dir()?),
        review: None,
        review_fresh: false,
        loaded_at: std::time::SystemTime::now(),
        refold: true,
        other_diff: false,
        checked: Instant::now(),
        check_every: Duration::from_secs(1),
        ticked: Instant::now(),
        diff_drag: false,
        cursor_bar: true,
        quit: false,
        draft: None,
        git_key: None,
        shared: None,
        shared_file: Default::default(),
    };
    settings::load(&mut app);
    settings::remember_folder(&root.unwrap_or(start_dir.to_string_lossy().into_owned()));
    let loaded = app.reload();
    // with no folder given, open on the changes when there are any
    app.view = view.unwrap_or(if in_git && !app.diff.files.is_empty() { View::Changes } else { View::Files });
    // `kelp <file>` opens the file in the editor
    app.solo = new_file.is_some() || start.is_file() || untitled;
    if untitled {
        app.editor = Some(edit::Editor::untitled(&start));
        app.view = View::Edit;
    } else if let Some(p) = new_file.filter(|_| !start.is_file()) {
        if let Err(e) = app.run_act(Act::EditFile(p, 1), false) {
            app.toast(format!("{e:#}"), true);
        }
    } else if start.is_file()
        && let Err(e) = app.run_act(Act::EditFile(start.clone(), 1), false) {
            app.toast(format!("{e:#}"), true);
        }
    if let (Some((line, col)), Some(e)) = (place, app.editor.as_mut()) {
        e.goto_place(line, col);
    }
    if let Some(e) = config::error() {
        app.toast(format!("The settings are not used. {}", e.split_whitespace().collect::<Vec<_>>().join(" ")), true);
    }
    // these signals set a flag instead of ending the process, so the lock
    // file is removed and the terminal is put back on the way out
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGHUP, signal_hook::consts::SIGTERM] {
        let _ = signal_hook::flag::register(sig, stop.clone());
    }
    // ctrl+c in a program that kelp opened over its window reaches kelp too: it is not for kelp
    let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, Default::default());
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    watch_terminal(stop.clone(), finished.clone(), app.ide.as_ref().map(|i| i.lock_path()), app.shared_file.clone());
    let res = loaded.and_then(|_| run(&mut term, &mut app, &stop));
    finished.store(true, std::sync::atomic::Ordering::Relaxed);
    settings::save(&app);
    // a closed window has nothing selected
    app.share_selection(None);
    // the lock file goes first. With the terminal gone, restoring it prints an
    // error to that terminal, which ends the process before anything after it.
    drop(app.ide.take());
    let gone = !std::io::IsTerminal::is_terminal(&std::io::stdin());
    if gone {
        // dropping it would try to show the cursor and print that this failed
        std::mem::forget(term);
    } else {
        let _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture, crossterm::event::DisableBracketedPaste, crossterm::cursor::SetCursorStyle::DefaultUserShape);
        ratatui::restore();
    }
    // with the terminal gone, drawing fails; that is not worth reporting
    if stop.load(std::sync::atomic::Ordering::Relaxed) || gone { Ok(()) } else { res }
}

/// Tests that start processes hold this, so a forked child cannot keep a
/// port open while the IDE test binds it again.
#[cfg(test)]
pub static SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_message_has_a_subject_and_a_description() {
        let mut i = Input { kind: InputKind::Commit { all: false }, text: "fix: it".into(), pos: 7, at: Rect::default(), other: Default::default(), body: false, fresh: false, missed: false };
        assert_eq!(i.message(), "fix: it");
        i.swap();
        i.insert("- one\n- two\n");
        assert_eq!((i.message().as_str(), i.line()), ("fix: it\n\n- one\n- two", (12, 12)));
        // a message that comes back is split the same way
        assert_eq!(split_message(&i.message()), ("fix: it", "- one\n- two"));
        assert_eq!(split_message("fix: it"), ("fix: it", ""));
    }

    #[test]
    fn text_wraps_at_spaces_and_line_breaks() {
        let rows = |t: &str| {
            let c: Vec<char> = t.chars().collect();
            wrap_ranges(&c, 6).into_iter().map(|(a, b)| c[a..b].iter().collect::<String>()).collect::<Vec<_>>()
        };
        assert_eq!(rows("one two\n\nabcdefgh\n"), ["one ", "two", "", "abcdef", "gh", ""]);
        assert_eq!(rows(""), [""]);
    }
}
