//! Everything kelp can do. Keys, the command palette and the right-click
//! menu all run an `Act`. Git work goes through the git command; slow
//! commands run as background jobs.
use crate::diff::At;
use crate::git::{self, Section};
use crate::jobs::Job;
use crate::picker::{item, Item, Picker};
use crate::{App, InputKind, View};
use anyhow::{bail, Result};

#[derive(Clone)]
pub enum Act {
    Stage,
    Discard,
    StageAll,
    UnstageAll,
    Commit,
    CommitInEditor,
    Amend,
    Push,
    Pull,
    Fetch,
    Continue,
    Abort,
    Branches,
    NewBranch,
    BranchMenu(String),
    Switch(String),
    Merge(String),
    Rebase(String),
    DeleteBranch(String, bool),
    CompareBranch(String),
    Log,
    ShowCommit(String),
    CommitMenu(String),
    CherryPick(String),
    Revert(String),
    Reset(String, &'static str),
    /// asks what a reset does with the changes
    ResetMenu(String),
    Checkout(String),
    Stash,
    StashPop,
    Stashes,
    StashMenu(String),
    StashRun(&'static str, String),
    ShowStash(String),
    Checkpoints,
    NewCheckpoint,
    NewBranchFrom(String),
    /// writes a file as it was in a commit over the one in the working tree: commit, path then, path now
    RestoreFile(String, String, String),
    /// what changed from a commit to the working tree, in these paths
    SinceCommit(String, Vec<String>),
    RenameBranch(String),
    PushBranch(String),
    DeleteRemoteBranch(String),
    /// switch, carrying uncommitted changes through a stash
    SwitchCarry(String),
    /// pull, carrying uncommitted changes through a stash
    PullCarry,
    Worktrees,
    NewWorktree,
    /// open branch `b` in a worktree, making one when it has none
    WorktreeFor(String),
    OpenWorktree(String),
    WorktreeMenu(String),
    RemoveWorktree(String, bool),
    CheckpointMenu(String),
    /// what changed after this checkpoint's prompt, up to the next one
    ShowCheckpoint(String),
    /// everything that changed since this checkpoint
    CheckpointSince(String),
    RestoreCheckpoint(String),
    /// puts the files back as they were when the last prompt was sent
    Rewind,
    Back,
    Forward,
    WorkingTree,
    Edit,
    Note,
    DeleteNote,
    Fold(bool),
    FoldAll,
    /// the file under the cursor is read: folds it and goes to the next one that is not
    ReadNext,
    /// shows only what is new since each file was read
    Unread,
    /// more unchanged lines around the hunk, or fewer
    Around(bool),
    /// how the diff is laid out: columns, long lines, whitespace
    Layout,
    ToggleWrap,
    ToggleView,
    ToggleFiles,
    Reload,
    Palette,
    Quit,
    Mode(View),
    // browse mode, see files.rs
    Open,
    OpenSystem,
    Up,
    Create,
    Rename,
    Trash,
    Copy,
    Cut,
    Paste,
    Mark,
    SelectAll,
    ClearSelection,
    Find,
    ToggleHidden,
    CopyPath,
    GoTo,
    GoHome,
    StageFile,
    ShowChanges,
    /// the yes of a confirm box: runs the action without asking again
    Confirmed(Box<Act>),
    Nothing,
    // the editor, see edit.rs
    EditFile(std::path::PathBuf, usize),
    Save,
    /// read the open file again, dropping unsaved edits
    ReloadFile,
    SaveThen(Box<Act>),
    DiscardThen(Box<Act>),
    CloseEditor,
    GoToLine,
    OpenPath(std::path::PathBuf),
    Undo,
    /// a key with no action of its own, run as if typed; '\t' is tab
    Key(char),
    /// hides or shows changes that are only spaces or tabs
    ToggleSpace,
    /// the commits that changed the file under the cursor
    FileLog,
    /// in the editor: shows or hides who last changed each line
    Blame,
    /// asks for text and lists the lines in all files that hold it
    Search,
    /// in the editor: asks for a text and what to put in its place
    Replace,
    /// in the editor: one more cursor, on the line above (-1) or below (1)
    AddCursor(i32),
    /// opens a search result: file, line, and its row in the list
    OpenMatch(std::path::PathBuf, usize, usize),
    /// the list of notes, and jumping to one by id
    Notes,
    GoNote(String),
    /// adds the open review threads of this branch's pull request as notes
    PullRequestNotes,
    /// the folders kelp was opened in, to open one of them here
    Folders,
    OpenFolder(String),
}

/// The command palette: this tab's actions, the repository's, then moving around.
/// One row per thing: its other actions are in its own list. Opposite keys share a row.
pub fn palette(app: &App) -> Vec<Item> {
    let mut v = Vec::new();
    match app.view {
        View::Files => v.extend(crate::files::palette_items()),
        View::Edit => v.extend([
            item("Save", "ctrl+s", Act::Save),
            item("Close file", "esc x", Act::CloseEditor),
            item("Find", "ctrl+f", Act::Find),
            item("Replace in this file, or in the selected lines", "ctrl+r", Act::Replace),
            item("Go to line", "ctrl+g", Act::GoToLine),
            item("Add a cursor on the line above or below", "ctrl+alt+up or down", Act::AddCursor(1)),
            item("Blame: who last changed each line", "esc b", Act::Blame),
            item("New file or folder (end with /)", "", Act::Create),
        ]),
        View::Changes => {
            if let Some(op) = app.state.op {
                v.push(item(format!("Continue {}", op.to_lowercase()), "", Act::Continue));
                v.push(item(format!("Abort {}", op.to_lowercase()), "", Act::Abort));
            }
            if let Some(c) = app.commit() {
                v.extend(commit_items(&c));
            }
            let folded = app.diff.cursor_target().is_some_and(|(f, _)| app.diff.is_folded(f));
            v.extend([
                item("Stage or unstage hunk", "s", Act::Stage),
                item("Stage or unstage whole file", "a", Act::StageFile),
                item("Discard changes", "d", Act::Discard),
                item("Undo last stage, discard or restore", "ctrl+z", Act::Undo),
                item("Add note", "c", Act::Note),
                item("Open in editor", "e", Act::Edit),
                item("Find in the diff", "/", Act::Find),
                item("Next or previous match", "n or N", Act::Key('n')),
                item("Select lines", "v", Act::Mark),
                item("Copy selected lines", "y", Act::Copy),
            ]);
            if app.state.staged > 0 {
                v.push(item("Unstage all", "", Act::UnstageAll));
            }
            v.extend([
                item("Fold or unfold file", "left or right", Act::Fold(!folded)),
                item("Fold or unfold all files", "=", Act::FoldAll),
                item("Mark file read, go to the next one not read", "f", Act::ReadNext),
                item("More or fewer lines around the hunk", "+ or -", Act::Around(true)),
                item("Layout: columns, wrap long lines, hide whitespace changes", "", Act::Layout),
                item("Show or hide git pane", "ctrl+b", Act::ToggleFiles),
                item("New file or folder (end with /)", "", Act::Create),
                item("Working tree", "alt+home", Act::WorkingTree),
                item("Next or previous hunk", "] or [", Act::Key(']')),
                item("Next or previous file", "} or {", Act::Key('}')),
                item("First or last row", "g or G", Act::Key('g')),
                item("Page down", "space", Act::Key(' ')),
                item("Git pane or diff", "tab", Act::Key('\t')),
            ]);
        }
    }
    if app.in_git {
        v.extend([
            item("Commit", "C", Act::Commit),
            item("Commit in your editor", "", Act::CommitInEditor),
            item("Amend last commit", "", Act::Amend),
            item("Stage all", "A", Act::StageAll),
            item("Push", "P", Act::Push),
            item("Pull (update)", "U", Act::Pull),
            item("Fetch", "F", Act::Fetch),
            item("Branches: switch, new, merge, delete", "B", Act::Branches),
            item("Worktrees: open, new, remove", "W", Act::Worktrees),
            item("Log", "L", Act::Log),
            item("New since you read it", "R", Act::Unread),
            item("History of this file", "H", Act::FileLog),
            item("Stash changes", "S", Act::Stash),
        ]);
        // nothing to pop or list without a stash
        if !git::stashes().is_empty() {
            v.push(item("Pop stash", "", Act::StashPop));
            v.push(item("Stashes: show, apply, drop", "", Act::Stashes));
        }
        v.extend([
            item("Checkpoints: one per agent prompt, or save one now", "K", Act::Checkpoints),
            item("Rewind: restore files to before the last prompt", "", Act::Rewind),
            item("Notes, and review comments from the pull request", "", Act::Notes),
        ]);
    }
    v.extend([item("Search in all files", "", Act::Search), item("Open folder: recent ones first", "", Act::Folders)]);
    // the other tabs: the one that is open needs no row
    if app.view != View::Files {
        v.push(item("Files", "1", Act::Mode(View::Files)));
    }
    if app.view != View::Changes {
        v.push(item("Changes", "2", Act::Mode(View::Changes)));
    }
    if app.editor.is_some() && app.view != View::Edit {
        v.push(item("Editor", "3", Act::Mode(View::Edit)));
    }
    // in Files esc goes up a folder, so back is alt+left there
    let back = if app.view == View::Files { "alt+left or alt+right" } else { "esc or alt+right" };
    v.extend([
        item("Back or forward", back, Act::Back),
        item("Reload", "F5", Act::Reload),
        item("Quit", "q", Act::Quit),
    ]);
    v
}

pub fn commit_items(c: &str) -> Vec<Item> {
    let short: String = c.chars().take(7).collect();
    vec![
        item(format!("New branch from {short}"), "", Act::NewBranchFrom(c.into())),
        item(format!("Cherry-pick {short} onto this branch"), "", Act::CherryPick(c.into())),
        item(format!("Revert {short}"), "", Act::Revert(c.into())),
        item(format!("Check out {short}"), "", Act::Checkout(c.into())),
        item(format!("Reset to {short}: keep or drop changes"), "", Act::ResetMenu(c.into())),
    ]
}

/// The right-click menu for the row under the mouse.
pub fn context(app: &App) -> Vec<Item> {
    let mut v = Vec::new();
    match app.diff.at() {
        At::Note => return vec![item("Reply", "c", Act::Note), item("Delete note", "d", Act::DeleteNote)],
        At::File(sec) | At::Hunk(sec) => {
            let what = if matches!(app.diff.at(), At::Hunk(_)) { "hunk" } else { "file" };
            match sec {
                Section::Conflicts => v.push(item("Mark resolved", "s", Act::Stage)),
                Section::Staged => {
                    v.push(item("Unstage hunk", "s", Act::Stage));
                    v.push(item("Unstage file", "a", Act::StageFile));
                }
                Section::Changes => {
                    v.push(item("Stage hunk", "s", Act::Stage));
                    v.push(item("Stage file", "a", Act::StageFile));
                    v.push(item(format!("Discard {what}"), "d", Act::Discard));
                }
                Section::Commit if what == "hunk" => v.push(item("Revert hunk in your files", "d", Act::Discard)),
                Section::Commit => {}
            }
            if what == "hunk" {
                v.push(item("Add note", "c", Act::Note));
            }
            v.push(item("Open in editor", "e", Act::Edit));
        }
        At::Nothing => {}
    }
    if let Some(c) = app.commit() {
        v.extend(commit_items(&c));
    }
    v.push(item("All keys", "?", Act::Palette));
    v
}

/// The commit that the diff `args` shows, whole or one file of it.
pub fn commit_in(args: &[String]) -> Option<String> {
    // "-- path" limits the diff to a file
    let args = &args[..args.iter().position(|a| a == "--").unwrap_or(args.len())];
    match args {
        [one] => one.strip_suffix("^!").map(String::from),
        [a, b] if git::is_empty_tree(a) => Some(b.clone()),
        _ => None,
    }
}

/// Worktrees of this repository: (path, branch or short commit).
pub fn worktrees() -> Result<Vec<(String, String)>> {
    let mut out = vec![];
    let (mut path, mut head) = (String::new(), String::new());
    for l in git::git(&["worktree", "list", "--porcelain"])?.lines().chain([""]) {
        if let Some(p) = l.strip_prefix("worktree ") {
            path = p.into();
        } else if let Some(h) = l.strip_prefix("HEAD ") {
            head = h.chars().take(7).collect();
        } else if let Some(b) = l.strip_prefix("branch ") {
            head = b.trim_start_matches("refs/heads/").into();
        } else if l.is_empty() && !path.is_empty() {
            out.push((std::mem::take(&mut path), std::mem::take(&mut head)));
        }
    }
    Ok(out)
}

/// Where a new worktree for `branch` goes: beside the main one, named
/// <repo>-<branch>, e.g. ~/code/app-fix-login.
pub fn worktree_path(branch: &str) -> Result<String> {
    let main = worktrees()?.into_iter().next().map(|w| w.0).unwrap_or_default();
    let main = std::path::Path::new(&main);
    let name = format!("{}-{}", main.file_name().unwrap_or_default().to_string_lossy(), branch.replace('/', "-"));
    let p = main.parent().unwrap_or(main).join(name);
    if p.exists() {
        bail!("{} already exists", p.display());
    }
    Ok(p.to_string_lossy().into_owned())
}

fn tilde(p: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match p.strip_prefix(&home) {
        Some(r) if !home.is_empty() => format!("~{r}"),
        _ => p.to_string(),
    }
}

/// A checkpoint's prompt, short enough for the top line.
fn checkpoint_name(c: &str) -> String {
    let s = git::git(&["log", "-1", "--format=%s", c]).unwrap_or_default();
    let s = s.trim();
    if s.chars().count() > 50 { format!("{}…", s.chars().take(50).collect::<String>()) } else { s.to_string() }
}

fn lines(args: &[&str]) -> Result<Vec<String>> {
    Ok(git::git(args)?.lines().filter(|l| !l.is_empty()).map(String::from).collect())
}

impl App {
    /// The diff that holds what is not read yet.
    pub fn read_args(&mut self) -> Result<Vec<String>> {
        // a file written from here on was not read
        self.loaded_at = std::time::SystemTime::now();
        let args = self.read.trees()?.to_vec();
        self.labels.insert(args.clone(), "New since you read it".into());
        Ok(args)
    }

    /// The diff for checkpoint `c`: from it to the next checkpoint, or to
    /// the files now when it is the newest.
    pub fn checkpoint_args(&mut self, c: &str) -> Result<Vec<String>> {
        let here = std::path::Path::new(".");
        let all = crate::checkpoints::list(here);
        let i = all.iter().position(|x| x.0 == c);
        let next = match i {
            Some(i) if i > 0 => all[i - 1].0.clone(),
            _ => crate::checkpoints::snapshot(here)?,
        };
        let args = vec![c.to_string(), next];
        self.labels.insert(args.clone(), format!("After prompt: {}", checkpoint_name(c)));
        Ok(args)
    }

    /// The commit shown, when the view is one commit.
    pub fn commit(&self) -> Option<String> {
        if self.is_review() {
            return None;
        }
        commit_in(&self.args)
    }

    /// Starts a background git command. `done` is the message prefix on success.
    fn job(&mut self, running: &str, done: &str, args: &[&str]) {
        self.job = Some((Job::git(running, args), done.into()));
    }

    pub fn act(&mut self, a: Act) -> Result<()> {
        self.run_act(a, false)
    }

    /// Runs `a`. Actions that lose work first ask, and a yes runs them
    /// again with `confirmed` set.
    pub fn run_act(&mut self, a: Act, confirmed: bool) -> Result<()> {
        let ask = |app: &mut App, q: String, a: Act| {
            app.ask(q, a);
            Ok(())
        };
        // a remote added in a shell changes no file, so nothing has loaded it yet
        if matches!(a, Act::Push | Act::Pull | Act::Fetch) {
            self.state = git::state();
        }
        if let Act::Key(c) = a {
            use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
            // already typing: the key would go into the file
            if self.view == View::Edit && self.editor.as_ref().is_some_and(|e| e.typing) {
                return Ok(());
            }
            let code = if c == '\t' { KeyCode::Tab } else { KeyCode::Char(c) };
            return self.key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        if self.view == View::Edit && matches!(a, Act::Find) {
            // the selected text when there is some, else the last search
            if let Some(text) = self.editor.as_mut().and_then(|e| e.find_selected()) {
                self.find_text = text;
            }
            self.start_input(InputKind::Find, self.find_text.clone());
            return Ok(());
        }
        if self.view == View::Files && (app_is_files_act(&a) || matches!(a, Act::Back | Act::Forward | Act::Undo)) {
            return self.files_act(a, confirmed);
        }
        match a {
            Act::Confirmed(inner) => return self.run_act(*inner, true),
            Act::Nothing => return Ok(()),
            Act::Mode(v) => {
                if v == View::Edit && self.editor.is_none() {
                    return Ok(());
                }
                if v != View::Edit {
                    self.solo = false;
                }
                if self.view != View::Edit {
                    self.edit_from = self.view;
                }
                self.view = v;
                match v {
                    View::Changes => self.sync_repo(true)?,
                    View::Files => self.browse.load(),
                    View::Edit => {}
                }
                return Ok(());
            }
            Act::EditFile(path, line) => {
                let other = self.editor.as_ref().is_some_and(|e| e.path != path && e.dirty());
                if other && !confirmed {
                    self.ask_save(Act::EditFile(path, line));
                    return Ok(());
                }
                if self.editor.as_ref().is_none_or(|e| e.path != path) {
                    let e = crate::edit::Editor::open(path)?;
                    if e.latin1 {
                        self.toast(format!("{} is not UTF-8: read as Latin-1, and saved the same way", e.name()), false);
                    }
                    self.editor = Some(e);
                }
                if self.view != View::Edit {
                    self.edit_from = self.view;
                }
                self.view = View::Edit;
                if line > 1 {
                    self.editor.as_mut().unwrap().goto_line(line);
                }
                return Ok(());
            }
            Act::Save => {
                // another program wrote the file since it was read here
                if !confirmed && self.editor.as_ref().is_some_and(|e| e.dirty() && e.changed_on_disk() && e.path.exists()) {
                    self.ask_overwrite(Act::Save);
                    return Ok(());
                }
                if let Some(e) = self.editor.as_mut() {
                    e.save()?;
                    let name = e.name();
                    self.toast(format!("Saved {name}"), false);
                }
                return Ok(());
            }
            Act::SaveThen(next) => {
                if !confirmed && self.editor.as_ref().is_some_and(|e| e.dirty() && e.changed_on_disk() && e.path.exists()) {
                    self.ask_overwrite(Act::SaveThen(next));
                    return Ok(());
                }
                if let Some(e) = self.editor.as_mut() {
                    e.save()?;
                }
                return self.run_act(*next, true);
            }
            Act::ReloadFile => {
                if let Some(e) = self.editor.as_mut() {
                    e.reload()?;
                    let name = e.name();
                    self.toast(format!("Loaded {name} from disk"), false);
                }
                return Ok(());
            }
            Act::DiscardThen(next) => {
                self.editor = None;
                if self.view == View::Edit {
                    self.view = self.edit_from;
                }
                return self.run_act(*next, true);
            }
            Act::CloseEditor => {
                if self.editor.as_ref().is_some_and(|e| e.dirty()) && !confirmed {
                    self.ask_save(Act::CloseEditor);
                    return Ok(());
                }
                self.editor = None;
                self.view = self.edit_from;
                return Ok(());
            }
            // Files runs this in files_act; the other tabs make it beside what they show
            Act::Create => {
                self.start_input(InputKind::Create, String::new());
                return Ok(());
            }
            Act::Search => {
                // from the editor: the selected text, or the word the cursor is in. A word that
                // holds the last search is where that search led, so the search stays as it was
                let last = self.search_text.clone();
                let word = self.editor.as_mut().filter(|_| self.view == View::Edit).and_then(|e| e.word());
                let text = word.filter(|w| last.is_empty() || !w.to_lowercase().contains(&last.to_lowercase())).unwrap_or(last);
                self.start_input(InputKind::Search, text);
            }
            Act::AddCursor(d) => {
                if let Some(e) = self.editor.as_mut().filter(|_| self.view == View::Edit) {
                    e.add_cursor_line(d);
                }
                return Ok(());
            }
            Act::Replace => {
                let Some(e) = self.editor.as_mut().filter(|_| self.view == View::Edit) else { bail!("Open a file in the editor first") };
                let rows = e.selected_rows();
                let text = e.word().unwrap_or(self.find_text.clone());
                self.start_input(InputKind::Replace { rows }, text);
            }
            Act::OpenMatch(path, line, row) => {
                // the list opens on this row the next time
                self.search_row = row;
                self.run_act(Act::EditFile(path.clone(), line), confirmed)?;
                let text = self.search_text.clone();
                if let Some(e) = self.editor.as_mut().filter(|e| e.path == path) {
                    e.show_match(&text);
                    self.find_text = text;
                }
            }
            Act::GoToLine => {
                self.start_input(InputKind::GoLine, String::new());
                return Ok(());
            }
            Act::Stage | Act::StageFile => {
                self.save_index("stage");
                self.stage(matches!(a, Act::StageFile))?
            }
            Act::Undo => self.git_undo()?,
            Act::Mark => {
                // v starts or ends a selection of lines
                self.diff.anchor = if self.diff.anchor.is_some() { None } else { Some(self.diff.cursor) };
                self.diff.visual = self.diff.anchor.is_some();
            }
            Act::Copy => {
                let Some((_, _, _, text)) = self.diff.selected_lines(self.left) else { bail!("Put the cursor on a line first") };
                let n = text.lines().count();
                crate::files::copy_to_clipboard(&text);
                self.diff.anchor = None;
                self.diff.visual = false;
                self.toast(format!("Copied {n} line{}", if n == 1 { "" } else { "s" }), false);
            }
            Act::Find => self.start_input(InputKind::Find, self.find_text.clone()),
            Act::Discard => {
                // with lines selected (v), only those lines; in a commit or
                // checkpoint, d takes the change back out of your files
                let lines = self.diff.selected_changes();
                let target = lines.as_ref().map(|(f, _)| (*f, None)).or_else(|| self.diff.cursor_target());
                let Some((f, h)) = target else { bail!("Put the cursor on a file or hunk first") };
                let file = &self.diff.files[f];
                let revert = file.section == Section::Commit;
                match file.section {
                    Section::Staged => bail!("This is staged: unstage it first with s"),
                    Section::Conflicts => bail!("To drop the whole merge, use Abort in the command palette (ctrl+p)"),
                    Section::Commit if h.is_none() && lines.is_none() => bail!("Put the cursor on a hunk to revert it, or select lines with v"),
                    _ => {}
                }
                if (h.is_some() || lines.is_some()) && file.status != '?' {
                    whole_hunks()?;
                }
                let verb = if revert { "Revert" } else { "Discard" };
                if !confirmed {
                    let what = match (&lines, h) {
                        (Some(_), _) => "the selected lines of",
                        (None, Some(_)) => "this hunk of",
                        (None, None) => "all changes to",
                    };
                    let place = if revert { " in your files" } else { "" };
                    return ask(self, format!("{verb} {what} {}{place}?", file.path), a);
                }
                // keep the file as it was, so u can bring the changes back
                let before = Kept::read(&file.path);
                self.push_git_undo(GitUndo::Files(vec![(file.path.clone(), before)], verb.to_lowercase()));
                let file = &self.diff.files[f];
                match (file.status, h, &lines) {
                    (_, _, Some((_, sel))) => git::apply(&file.patch_lines(sel, true), &["-R"])?,
                    ('?', _, None) => std::fs::remove_file(&file.path)?,
                    (_, Some(h), None) => git::apply(&file.patch(h, true), &["-R"])?,
                    (_, None, None) => git::run(&["restore", "--", &file.path])?,
                }
                self.diff.anchor = None;
                self.diff.visual = false;
                let done = if revert { "Reverted in" } else { "Discarded changes to" };
                self.toast(format!("{done} {}; ctrl+z undoes it", self.diff.files[f].path), false);
            }
            Act::StageAll => {
                self.save_index("stage all");
                git::run(&["add", "-A"])?
            }
            Act::UnstageAll => {
                self.save_index("unstage all");
                git::run(&["reset", "-q"])?
            }
            Act::Commit => {
                if self.state.conflicts > 0 {
                    bail!("Fix the conflicts first: e opens the file, s marks it resolved, then C continues");
                }
                // a merge or rebase with its conflicts resolved has its message already
                if self.state.op.is_some() {
                    return self.run_act(Act::Continue, false);
                }
                let all = self.state.staged == 0;
                if all && self.state.changed == 0 {
                    bail!("Nothing to commit");
                }
                // a message from a commit that failed or was cancelled comes back
                let draft = self.draft.clone().unwrap_or_default();
                self.start_input(InputKind::Commit { all }, draft);
            }
            Act::CommitInEditor => self.pending = Some(vec!["git".into(), "commit".into()]),
            Act::Amend => {
                let msg = git::git(&["log", "-1", "--format=%B"])?.trim().to_string();
                self.start_input(InputKind::Amend, msg);
            }
            Act::Push => {
                if !self.state.remote {
                    bail!("This repository has no remote to push to");
                }
                if self.state.upstream {
                    self.job("Pushing", "Pushed", &["push"]);
                } else {
                    self.job("Pushing", "Pushed", &["push", "-u", &git::publish_remote(), "HEAD"]);
                }
            }
            Act::Pull => {
                if !self.state.remote {
                    bail!("This repository has no remote to pull from");
                }
                if !self.state.upstream {
                    bail!("{} is not on the remote yet, so there is nothing to pull. P publishes it", self.state.branch);
                }
                self.job("Pulling", "Pulled", &["pull", "--no-edit"]);
            }
            // a different success word, so a second clash is reported, not asked about again
            Act::PullCarry => self.job("Pulling", "Pulled, with your changes put back", &["pull", "--no-edit", "--autostash"]),
            Act::Fetch => {
                if !self.state.remote {
                    bail!("This repository has no remote to fetch from");
                }
                self.job("Fetching", "Fetched", &["fetch", "--all", "--prune"]);
            }
            Act::Continue | Act::Abort => {
                let cmd = match self.state.op {
                    Some("Merging") => "merge",
                    Some("Rebasing") => "rebase",
                    Some("Cherry-picking") => "cherry-pick",
                    Some("Reverting") => "revert",
                    _ => bail!("No merge, rebase, cherry-pick or revert in progress"),
                };
                if matches!(a, Act::Continue) {
                    self.job("Continuing", "Continued", &[cmd, "--continue"]);
                } else {
                    self.job("Aborting", "Aborted", &[cmd, "--abort"]);
                }
            }
            Act::Branches => {
                let (mut items, mut remotes) = (vec![item("New branch", "", Act::NewBranch)], vec![]);
                let open: std::collections::HashMap<String, String> = worktrees().unwrap_or_default().into_iter().map(|(p, b)| (b, p)).collect();
                let fmt = "--format=%(HEAD)\t%(refname:short)\t%(committerdate:relative)\t%(upstream:track,nobracket)\t%(refname)";
                // local branches first, newest first, then remote ones
                for l in lines(&["branch", "-a", "--sort=-committerdate", fmt])? {
                    let p: Vec<&str> = l.split('\t').collect();
                    let [head, name, when, track, full] = p[..] else { continue };
                    if name.ends_with("/HEAD") || name.is_empty() || name.starts_with('(') {
                        continue;
                    }
                    let remote = full.starts_with("refs/remotes/");
                    // ahead and behind its upstream, in the words of the top bar
                    let said = |t: &str| match t.split_once(' ') {
                        Some(("ahead", n)) => crate::to_push(n.parse().unwrap_or(0)),
                        Some(("behind", n)) => crate::to_pull(n.parse().unwrap_or(0)),
                        _ => t.to_string(),
                    };
                    let track = track.split(", ").map(said).collect::<Vec<_>>().join("  ");
                    let mut label = name.to_string();
                    if head == "*" {
                        label += "  (current)";
                    } else if let Some(path) = open.get(name).filter(|p| **p != self.state.root) {
                        label += &format!("  (in {})", tilde(path));
                    }
                    let hint = if track.is_empty() { when.to_string() } else { format!("{track}  {when}") };
                    let it = item(label, hint, Act::Switch(name.into())).more(Act::BranchMenu(name.into()));
                    if remote { remotes.push(it) } else { items.push(it) }
                }
                items.extend(remotes);
                self.picker = Some(Picker::new("Branches", items).footer("Switch: enter | More: right"));
            }
            Act::NewBranch => self.start_input(InputKind::NewBranch { from: None }, String::new()),
            Act::NewBranchFrom(c) => self.start_input(InputKind::NewBranch { from: Some(c) }, String::new()),
            Act::RenameBranch(b) => self.start_input(InputKind::RenameBranch(b.clone()), b),
            Act::PushBranch(b) => self.job("Pushing", "Pushed", &["push", "-u", &git::publish_remote(), &b]),
            Act::DeleteRemoteBranch(ref b) => {
                let Some((remote, name)) = b.split_once('/') else { bail!("{b} is not a remote branch") };
                if !confirmed {
                    return ask(self, format!("Delete {name} on {remote}? Others lose it too."), a.clone());
                }
                self.job("Deleting", "Deleted", &["push", remote, "--delete", name]);
            }
            Act::SwitchCarry(b) => {
                // stash, switch, and put the changes back on the new branch
                git::run(&["stash", "push", "-u", "-m", "kelp: carried to another branch"])?;
                if let Err(e) = git::run(&["switch", &b]) {
                    git::run(&["stash", "pop"])?;
                    return Err(e);
                }
                self.job("Bringing your changes", &format!("Switched to {b} with your changes"), &["stash", "pop"]);
            }
            Act::Worktrees => {
                let mut items = vec![item("New branch in a new worktree", "", Act::NewWorktree)];
                for (path, branch) in worktrees()? {
                    let here = path == self.state.root;
                    let label = format!("{}{}", branch, if here { "  (open)" } else { "" });
                    items.push(item(label, tilde(&path), Act::OpenWorktree(path.clone())).more(Act::WorktreeMenu(path)));
                }
                self.picker = Some(Picker::new("Worktrees", items).footer("Open: enter | More: right"));
            }
            Act::NewWorktree => self.start_input(InputKind::NewWorktree, String::new()),
            Act::WorktreeFor(b) => {
                // a remote branch like origin/x gets a local x that tracks it
                let local = if b.contains('/') && git::run(&["show-ref", "-q", "--verify", &format!("refs/heads/{b}")]).is_err() {
                    b.split_once('/').map_or(b.as_str(), |(_, l)| l).to_string()
                } else {
                    b.clone()
                };
                if let Some((path, _)) = worktrees()?.into_iter().find(|(_, br)| *br == local) {
                    return self.run_act(Act::OpenWorktree(path), false);
                }
                let path = worktree_path(&local)?;
                git::run(&["worktree", "add", &path, &local])?;
                return self.run_act(Act::OpenWorktree(path), false);
            }
            Act::OpenWorktree(path) => {
                self.browse.cd(path.clone().into());
                self.view = View::Changes;
                self.sync_repo(true)?;
                self.toast(format!("Opened worktree {}", tilde(&path)), false);
                return Ok(());
            }
            Act::WorktreeMenu(path) => {
                let items = vec![
                    item("Open", "enter", Act::OpenWorktree(path.clone())),
                    item("Remove", "", Act::RemoveWorktree(path.clone(), false)),
                ];
                self.picker = Some(Picker::new(tilde(&path), items));
            }
            Act::RemoveWorktree(ref path, force) => {
                if *path == self.state.root {
                    bail!("This worktree is open. Open another one first (W)");
                }
                if !confirmed {
                    let q = if force { format!("Remove {} and lose its uncommitted changes?", tilde(path)) } else { format!("Remove worktree {}?", tilde(path)) };
                    return ask(self, q, a.clone());
                }
                let mut args = vec!["worktree", "remove"];
                if force {
                    args.push("--force");
                }
                args.push(path);
                if let Err(e) = git::run(&args) {
                    if !force && format!("{e}").contains("modified or untracked") {
                        return ask(self, format!("{} has uncommitted changes. Remove it anyway?", tilde(path)), Act::RemoveWorktree(path.clone(), true));
                    }
                    return Err(e);
                }
                self.toast(format!("Removed worktree {}", tilde(path)), false);
            }
            Act::BranchMenu(b) => {
                let remote = git::run(&["show-ref", "-q", "--verify", &format!("refs/remotes/{b}")]).is_ok();
                let cur = self.state.branch.clone();
                // the branch you are on cannot be switched to, compared or merged with itself
                let mut items = vec![item(format!("New branch from {b}"), "", Act::NewBranchFrom(b.clone()))];
                if b != cur {
                    items = vec![
                        item(format!("Switch to {b}"), "", Act::Switch(b.clone())),
                        item("Open in its own worktree", "", Act::WorktreeFor(b.clone())),
                        item(format!("New branch from {b}"), "", Act::NewBranchFrom(b.clone())),
                        item(format!("Compare {cur} with {b}"), "", Act::CompareBranch(b.clone())),
                        item(format!("Merge {b} into {cur}"), "", Act::Merge(b.clone())),
                        item(format!("Rebase {cur} onto {b}"), "", Act::Rebase(b.clone())),
                    ];
                }
                if remote {
                    items.push(item(format!("Delete {b} on the remote"), "", Act::DeleteRemoteBranch(b.clone())));
                } else {
                    items.push(item(format!("Rename {b}"), "", Act::RenameBranch(b.clone())));
                    items.push(item(format!("Push {b}"), "", Act::PushBranch(b.clone())));
                    if b != cur {
                        items.push(item(format!("Delete {b}"), "", Act::DeleteBranch(b.clone(), false)));
                        items.push(item(format!("Force delete {b}"), "", Act::DeleteBranch(b.clone(), true)));
                    }
                }
                self.picker = Some(Picker::new(b, items));
            }
            Act::Switch(b) => {
                // a remote branch like origin/x switches to a local x that tracks it
                let is_local = git::run(&["show-ref", "-q", "--verify", &format!("refs/heads/{b}")]).is_ok();
                let local = if is_local { b.as_str() } else { b.split_once('/').map_or(b.as_str(), |(_, l)| l) };
                if let Some((path, _)) = worktrees()?.into_iter().find(|(p, br)| br == local && *p != self.state.root) {
                    // git refuses a branch that another worktree has; open that one
                    return self.run_act(Act::OpenWorktree(path), false);
                }
                if let Err(e) = git::run(&["switch", local]) {
                    if format!("{e}").contains("would be overwritten") {
                        let q = format!("Your changes clash with {local}. Carry them over with a stash?");
                        return ask(self, q, Act::SwitchCarry(local.to_string()));
                    }
                    return Err(e);
                }
                self.toast(format!("Switched to {local}"), false);
            }
            Act::Merge(b) => self.job("Merging", "Merged", &["merge", "--no-edit", &b]),
            Act::Rebase(b) => self.job("Rebasing", "Rebased", &["rebase", &b]),
            Act::DeleteBranch(ref b, force) => {
                if force && !confirmed {
                    return ask(self, format!("Force delete {b}? Its unmerged commits are lost."), a.clone());
                }
                git::run(&["branch", if force { "-D" } else { "-d" }, b])?;
                self.toast(format!("Deleted {b}"), false);
            }
            Act::CompareBranch(b) => self.navigate(vec![format!("{b}...HEAD")])?,
            Act::Log => {
                let items = lines(&["log", "-500", "--format=%H\t%h  %s\t%an, %ar"])?
                    .into_iter()
                    .filter_map(|l| {
                        let mut p = l.split('\t');
                        let (h, s, who) = (p.next()?, p.next()?, p.next().unwrap_or(""));
                        Some(item(s, who, Act::ShowCommit(h.into())).more(Act::CommitMenu(h.into())))
                    })
                    .collect();
                self.picker = Some(Picker::new("Log", items).preview().footer("Open: enter | More: right"));
                self.picker_from = Some(self.args.clone());
            }
            Act::ToggleSpace => {
                let hide = !git::HIDE_SPACE.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                self.toast(if hide { "Changes that are only spaces or tabs are hidden" } else { "Whitespace changes are shown again" }, false);
            }
            Act::Blame => {
                let Some(e) = self.editor.as_mut().filter(|_| self.view == View::Edit) else { bail!("Open a file in the editor first") };
                // blame is for reading: the keys stop typing, so b hides it again
                if e.toggle_blame()? {
                    e.typing = false;
                }
                return Ok(());
            }
            Act::FileLog => {
                // in the git pane the file is the selected row's
                if self.view == View::Changes && self.focus == crate::Focus::Git {
                    self.git_target();
                }
                // in Files a folder has a history too: the commits that changed anything in it
                let picked = match (self.view, self.browse.selected()) {
                    (View::Files, Some(e)) => Some((e.path.to_string_lossy().into_owned(), e.dir)),
                    _ => self.ide_selection().map(|s| (s.path, false)),
                };
                let Some((path, dir)) = picked else { bail!("Put the cursor on a file first") };
                let Some(rel) = path.strip_prefix(&format!("{}/", self.state.root)).map(String::from) else { bail!("{path} is not in this repository") };
                // with the blame shown, the history opens on the commit that last changed the cursor's line,
                // which may be an old one: more is read at once to find it
                let at = self.editor.as_ref().filter(|_| self.view == View::Edit).and_then(|e| e.blame_at_cursor()).map(|b| b.hash.clone());
                let first_page = if at.is_some() { 300 } else { 50 };
                let mut commits = git::file_log(&rel, dir, self.state.remote, 0, first_page);
                let more = commits.len() == first_page;
                if commits.is_empty() {
                    bail!("{rel} is in no commit yet");
                }
                // what is not committed yet comes first, so the list runs from now back
                commits.splice(0..0, git::uncommitted(&rel));
                let first = commits.iter().find(|c| Some(&c.hash) == at.as_ref()).unwrap_or(&commits[0]).clone();
                // the commits are listed in the git pane; the keys go there, and the diff follows them
                self.file_log = Some(crate::FileLog { more, rel, dir, commits, from: self.view, base: 0 });
                self.sidebar = true;
                self.focus = crate::Focus::Git;
                let args = self.commit_file_args(&first);
                self.navigate(args)?;
                if let Some(log) = self.file_log.as_mut() {
                    log.base = self.hpos;
                }
                self.git_key = Some((self.git_sel, crate::changes::GitKey::Commit(first.hash)));
                return Ok(());
            }
            Act::SinceCommit(c, paths) => {
                let short: String = c.chars().take(7).collect();
                let mut args = vec![c, "--".to_string()];
                args.extend(paths);
                self.labels.insert(args.clone(), format!("Since {short}: {}", args.last().cloned().unwrap_or_default()));
                self.navigate(args)?;
                self.focus = crate::Focus::Diff;
                return Ok(());
            }
            Act::RestoreFile(ref c, ref then, ref now) => {
                let short: String = c.chars().take(7).collect();
                if !confirmed {
                    return ask(self, format!("Replace {now} with its version from {short}? ctrl+z brings this one back"), a.clone());
                }
                let old = crate::git::cmd().args(["show", &format!("{c}:{then}")]).output()?;
                if !old.status.success() {
                    bail!("{then} is not in {short}");
                }
                // keep the file as it is, so u can bring it back
                self.push_git_undo(GitUndo::Files(vec![(now.clone(), Kept::read(now))], "restore".into()));
                // the file may be gone, and its folder with it
                if let Some(dir) = std::path::Path::new(now).parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(dir)?;
                }
                crate::disk::save(std::path::Path::new(now), &old.stdout)?;
                self.toast(format!("{now} is as it was in {short}. ctrl+z undoes this"), false);
            }
            Act::ShowCommit(c) => self.navigate(git::commit_args(&c))?,
            Act::CommitMenu(c) => {
                let short: String = c.chars().take(7).collect();
                self.picker = Some(Picker::new(short, commit_items(&c)));
            }
            Act::CherryPick(c) => self.job("Cherry-picking", "Cherry-picked", &["cherry-pick", &c]),
            Act::Revert(c) => self.job("Reverting", "Reverted", &["revert", "--no-edit", &c]),
            Act::Checkout(c) => git::run(&["switch", "--detach", &c])?,
            Act::ResetMenu(c) => {
                let short: String = c.chars().take(7).collect();
                let items = vec![
                    item("Keep changes", "", Act::Reset(c.clone(), "--mixed")),
                    item("Keep changes, staged", "", Act::Reset(c.clone(), "--soft")),
                    item("Drop changes", "", Act::Reset(c.clone(), "--hard")),
                ];
                self.picker = Some(Picker::new(format!("Reset to {short}"), items));
            }
            Act::Reset(ref c, mode) => {
                if mode == "--hard" && !confirmed {
                    return ask(self, format!("Reset to {c} and drop all changes?"), a.clone());
                }
                git::run(&["reset", "-q", mode, c])?;
            }
            Act::Stash => {
                // git exits 0 and prints this when there is nothing to stash
                if git::git(&["stash", "push", "-u"])?.contains("No local changes to save") {
                    bail!("Nothing to stash");
                }
                self.toast("Stashed your changes; Pop stash is in ?", false);
            }
            Act::StashPop => self.job = Some((Job::git("Popping stash", &["stash", "pop"]).quiet(), "Popped the stash".into())),
            Act::Stashes => {
                let items: Vec<Item> = lines(&["stash", "list", "--format=%gd\t%s\t%cr"])?
                    .into_iter()
                    .filter_map(|l| {
                        let mut p = l.split('\t');
                        let (id, s, when) = (p.next()?, p.next()?, p.next().unwrap_or(""));
                        Some(item(s, when, Act::ShowStash(id.into())).more(Act::StashMenu(id.into())))
                    })
                    .collect();
                if items.is_empty() {
                    bail!("No stashes");
                }
                self.picker = Some(Picker::new("Stashes", items).preview().footer("Open: enter | More: right"));
                self.picker_from = Some(self.args.clone());
            }
            Act::StashMenu(s) => {
                let items = vec![
                    item("Apply", "", Act::StashRun("apply", s.clone())),
                    item("Pop", "", Act::StashRun("pop", s.clone())),
                    item("Drop", "", Act::StashRun("drop", s.clone())),
                ];
                self.picker = Some(Picker::new(s, items));
            }
            Act::StashRun("drop", ref s) => {
                if !confirmed {
                    return ask(self, "Drop this stash? Its changes are deleted".into(), a.clone());
                }
                // the stash is a commit, which git keeps for a while: u stores it again
                let hash = git::git(&["rev-parse", s])?.trim().to_string();
                let name = git::git(&["log", "-1", "--format=%gs", "-g", s])?.trim().to_string();
                git::run(&["stash", "drop", s])?;
                self.push_git_undo(GitUndo::Stash(hash, name));
                self.toast("Dropped the stash; ctrl+z brings it back", false);
            }
            Act::StashRun(how, s) => self.job("Working", &format!("Stash {how}"), &["stash", how, &s]),
            Act::ShowStash(s) => self.navigate(vec![format!("{s}^"), s])?,
            Act::Checkpoints => {
                let here = std::path::Path::new(".");
                let mut items = vec![item("Save a checkpoint now", "", Act::NewCheckpoint)];
                items.extend(
                    crate::checkpoints::list(here).into_iter().map(|(c, prompt, when)| item(prompt, when, Act::ShowCheckpoint(c.clone())).more(Act::CheckpointMenu(c))),
                );
                let none = if items.len() == 1 { "No checkpoints yet. One is saved each time you send an agent a prompt here" } else { "" };
                // opens on the newest checkpoint, as before the first row was added
                let picker = Picker::new("Checkpoints: changes after each prompt", items).preview().at_row(1).placeholder(none);
                self.picker = Some(picker.footer("enter: what it changed | →: restore files to before it"));
                self.picker_from = Some(self.args.clone());
            }
            Act::NewCheckpoint => {
                crate::checkpoints::create(std::path::Path::new("."), "Saved by hand")?;
                self.toast("Saved a checkpoint; see them with K", false);
            }
            Act::CheckpointMenu(c) => {
                let items = vec![
                    item("Show what this prompt changed", "", Act::ShowCheckpoint(c.clone())),
                    item("Show every change from this prompt until now", "", Act::CheckpointSince(c.clone())),
                    item("Restore files to before this prompt", "", Act::RestoreCheckpoint(c.clone())),
                ];
                self.picker = Some(Picker::new("Checkpoint", items));
            }
            Act::ShowCheckpoint(c) => {
                let args = self.checkpoint_args(&c)?;
                self.navigate(args)?;
            }
            Act::CheckpointSince(c) => {
                let now = crate::checkpoints::snapshot(std::path::Path::new("."))?;
                let args = vec![c.clone(), now];
                self.labels.insert(args.clone(), format!("Since checkpoint: {}", checkpoint_name(&c)));
                self.navigate(args)?;
            }
            Act::Rewind => {
                // the newest checkpoint is the files as they were when the last prompt was sent
                let Some((c, ..)) = crate::checkpoints::list(std::path::Path::new(".")).into_iter().next() else {
                    bail!("No checkpoints yet. One is saved each time you send an agent a prompt in this repository");
                };
                return self.run_act(Act::RestoreCheckpoint(c), false);
            }
            Act::RestoreCheckpoint(ref c) => {
                if !confirmed {
                    return ask(self, format!("Restore files to before \"{}\"? Current files are saved first", checkpoint_name(c)), a.clone());
                }
                let (saved, left) = crate::checkpoints::restore(std::path::Path::new("."), c)?;
                self.push_git_undo(GitUndo::Checkpoint(saved));
                self.browse.load();
                // too large, or in another repository
                let but = if left == 0 { String::new() } else { format!(" {} not touched: checkpoints leave them out, so ctrl+z could not bring them back", crate::plural(left, "file")) };
                self.toast(format!("Restored the files. ctrl+z brings them back.{but}").trim_end_matches('.').to_string(), false);
            }
            Act::Back => {
                // in a file's history, back goes one level at a time: from a comparison
                // to the commit, from the diff to the list, from the list out
                let log = self.file_log.as_ref().map(|l| (l.from, l.base));
                let deeper = log.is_some_and(|(_, base)| self.hpos > base);
                if log.is_some() && !deeper && self.view == View::Changes && self.focus == crate::Focus::Diff {
                    self.focus = crate::Focus::Git;
                    return Ok(());
                }
                self.go(-1)?;
                if self.file_log.is_some() {
                    // the diff shows the commit selected in the list again
                    self.focus = crate::Focus::Git;
                    self.pane_preview = true;
                } else if let Some((v, _)) = log.filter(|(v, _)| *v != View::Edit || self.editor.is_some()) {
                    // out of the history: the tab it was opened from
                    self.view = v;
                }
            }
            Act::Forward => self.go(1)?,
            Act::WorkingTree => self.navigate(vec![])?,
            Act::Edit if self.view == View::Files => {
                let Some(e) = self.browse.selected().cloned() else { return Ok(()) };
                return self.run_act(Act::EditFile(e.path, 1), false);
            }
            Act::Edit => {
                let Some((f, _)) = self.diff.cursor_target() else { bail!("Put the cursor on a file first") };
                let path = std::path::Path::new(&self.state.root).join(&self.diff.files[f].path);
                let line = self.diff.cursor_anchor(self.left).map_or(1, |(_, _, l)| l as usize);
                return self.run_act(Act::EditFile(path, line), false);
            }
            Act::Note => self.start_note(),
            Act::Notes => {
                // one row per thread: where it is, what it says, who has answered
                let notes = &self.store.notes;
                let mut items = vec![item("Add the review comments of this branch's pull request", "", Act::PullRequestNotes)];
                let threads = notes
                    .iter()
                    .filter(|n| n.parent.is_none())
                    .map(|n| {
                        let replies = notes.iter().filter(|r| r.parent.as_deref() == Some(&n.id)).count();
                        let hint = match replies {
                            0 => n.author.clone(),
                            1 => format!("{}, 1 reply", n.author),
                            r => format!("{}, {r} replies", n.author),
                        };
                        item(format!("{}  {}", n.place(), n.body), hint, Act::GoNote(n.id.clone()))
                    });
                items.extend(threads);
                let none = if items.len() == 1 { "No notes yet. In Changes, c adds one on the line under the cursor" } else { "" };
                self.picker = Some(Picker::new("Notes", items).at_row(1).placeholder(none).footer("Go to: enter"));
                return Ok(());
            }
            Act::GoNote(id) => {
                let Some(n) = self.store.notes.iter().find(|n| n.id == id).cloned() else { bail!("That note is gone") };
                if !self.args.is_empty() && !self.diff.files.iter().any(|f| f.path == n.file) {
                    self.navigate(vec![])?;
                }
                self.view = View::Changes;
                self.focus = crate::Focus::Diff;
                let mut found = false;
                self.folding(|d| found = d.goto_note(&id))?;
                if !found {
                    // the file has no changes to show the note under
                    let path = std::path::Path::new(&self.state.root).join(&n.file);
                    self.toast(format!("{} has no changes here, so the note shows only in this list", n.file), false);
                    return self.run_act(Act::EditFile(path, n.line as usize), false);
                }
                return Ok(());
            }
            Act::DeleteNote => {
                if let Some(id) = self.diff.cursor_note().map(|n| n.id.clone()) {
                    let gone = self.store.remove(&id)?;
                    let what = if gone.len() > 1 { "Deleted the note and its replies" } else { "Deleted the note" };
                    self.push_git_undo(GitUndo::Notes(gone));
                    self.diff.set_notes(self.store.notes.clone());
                    self.toast(format!("{what}; ctrl+z brings it back"), false);
                }
                return Ok(());
            }
            Act::Fold(fold) => {
                return self.folding(|d| d.fold_cursor(fold));
            }
            Act::FoldAll => {
                return self.folding(|d| d.fold_all());
            }
            Act::ToggleView => {
                self.diff.toggle_mode();
                return Ok(());
            }
            Act::ToggleWrap => {
                let wrap = !self.diff.wrap;
                self.diff.set_wrap(wrap);
                self.toast(if wrap { "Long lines wrap; w cuts them again" } else { "Long lines are cut; w wraps them" }, false);
                return Ok(());
            }
            Act::Layout => {
                // each row says what it does now
                let split = self.diff.mode == crate::diff::Mode::Split;
                let hidden = git::HIDE_SPACE.load(std::sync::atomic::Ordering::Relaxed);
                let items = vec![
                    item(if split { "Show the old and new lines in one column" } else { "Show the old and new side in two columns" }, "|", Act::ToggleView),
                    item(if self.diff.wrap { "Cut long lines" } else { "Wrap long lines" }, "w", Act::ToggleWrap),
                    item(if hidden { "Show whitespace changes" } else { "Hide whitespace changes" }, "", Act::ToggleSpace),
                ];
                self.picker = Some(Picker::new("Layout", items));
                return Ok(());
            }
            Act::Around(more) => {
                if !self.diff.more_around(more)? {
                    self.toast(if more { "No more lines around this hunk" } else { "Only the changed lines and three around them show" }, false);
                }
                return Ok(());
            }
            Act::ReadNext => return self.read_next(),
            Act::Unread => {
                if self.read.is_empty() {
                    bail!("No file is marked read yet. In Changes, f marks one; R then shows what changed after it");
                }
                let args = self.read_args()?;
                if args[0] == args[1] {
                    bail!("Nothing is new: you have read every change");
                }
                self.review = Some(args.clone());
                self.review_fresh = true;
                self.focus = crate::Focus::Diff;
                self.navigate(args)?;
                return Ok(());
            }
            Act::ToggleFiles => {
                self.sidebar = !self.sidebar;
                return Ok(());
            }
            Act::Reload => {
                self.browse.load();
            }
            Act::PullRequestNotes => {
                // `kelp pr` in the background: it asks GitHub, which takes a second
                let exe = std::env::current_exe()?.to_string_lossy().into_owned();
                self.job = Some((Job::run("Reading the pull request", &exe, &["pr"]), String::new()));
                return Ok(());
            }
            Act::Folders => {
                let here = if self.in_git { self.state.root.clone() } else { self.browse.cwd.to_string_lossy().into_owned() };
                let recent = crate::settings::recent_folders();
                let row = |p: &String| {
                    let name = std::path::Path::new(p).file_name().map_or(p.clone(), |n| n.to_string_lossy().into_owned());
                    let label = if *p == here { format!("{name}  (open)") } else { name };
                    item(label, tilde(p), Act::OpenFolder(p.clone()))
                };
                let mut items: Vec<Item> = recent.iter().map(row).collect();
                items.extend(crate::settings::neighbours(&recent).iter().map(row));
                self.picker = Some(Picker::new("Open folder", items).placeholder("Recent folders first, then the repositories next to them").footer("Open: enter"));
                return Ok(());
            }
            Act::OpenFolder(path) => {
                self.browse.cd(path.clone().into());
                self.sync_repo(true)?;
                crate::settings::remember_folder(&path);
                self.solo = false;
                // as at the start: the changes when there are any
                self.view = if self.in_git && !self.diff.files.is_empty() { View::Changes } else { View::Files };
                self.toast(format!("Opened {}", tilde(&path)), false);
                return Ok(());
            }
            Act::Palette => {
                let mut items = palette(self);
                items.extend(self.file_items());
                self.picker = Some(Picker::new(" Commands and files ", items).placeholder("Type a command or part of a file name"));
                return Ok(());
            }
            Act::OpenPath(path) => {
                if crate::edit::is_text(&path) {
                    return self.run_act(Act::EditFile(path, 1), false);
                }
                // anything else is shown in Files, where enter opens it
                if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
                    self.browse.cd(dir.to_path_buf());
                    self.browse.select_name(&name.to_string_lossy());
                    self.view = View::Files;
                }
                return Ok(());
            }
            Act::Quit => {
                if self.editor.as_ref().is_some_and(|e| e.dirty()) && !confirmed {
                    self.ask_save(Act::Quit);
                    return Ok(());
                }
                self.quit = true;
                return Ok(());
            }
            // browse-mode actions went to files_act above
            _ => {}
        }
        if self.picker.is_none() && self.input.is_none() && self.in_git {
            self.reload()?;
        }
        Ok(())
    }

    /// `s`: stage or unstage the hunk under the cursor; `a`: the whole file.
    /// On a conflict either marks it resolved.
    fn stage(&mut self, whole_file: bool) -> Result<()> {
        // with lines selected, s stages or unstages only those lines
        if let (false, Some((f, sel))) = (whole_file, self.diff.selected_changes()) {
            whole_hunks()?;
            let file = &self.diff.files[f];
            match file.section {
                Section::Changes => git::apply(&file.patch_lines(&sel, false), &["--cached"])?,
                Section::Staged => git::apply(&file.patch_lines(&sel, true), &["--cached", "-R"])?,
                _ => bail!("Line staging works on staged or unstaged changes"),
            }
            self.diff.anchor = None;
            self.diff.visual = false;
            return Ok(());
        }
        let Some((f, h)) = self.diff.cursor_target() else { bail!("Put the cursor on a file or hunk first") };
        let file = &self.diff.files[f];
        // s works on one hunk; on a file name it takes the first, and a takes the file
        let h = if whole_file { None } else { h.or((!file.hunks.is_empty()).then_some(0)) };
        let path = file.path.as_str();
        match (file.section, h) {
            (Section::Commit, _) => bail!("Staging works in the working tree: alt+home"),
            (Section::Conflicts, _) => git::run(&["add", "--", path])?,
            (Section::Changes, _) if file.status == '?' => git::run(&["add", "--", path])?,
            (Section::Changes, Some(h)) => whole_hunks().and_then(|_| git::apply(&file.patch(h, false), &["--cached"]))?,
            (Section::Changes, None) => git::run(&["add", "-A", "--", path])?,
            (Section::Staged, Some(h)) => whole_hunks().and_then(|_| git::apply(&file.patch(h, true), &["--cached", "-R"]))?,
            (Section::Staged, None) => git::run(&["restore", "--staged", "--", path])?,
        }
        Ok(())
    }
}

/// Refuses to apply a hunk while whitespace changes are hidden: the hunk on
/// screen then leaves part of the change out, and git would not take it.
fn whole_hunks() -> Result<()> {
    if git::HIDE_SPACE.load(std::sync::atomic::Ordering::Relaxed) {
        bail!("Whitespace changes are hidden, so this is not the whole change. Show them (ctrl+p, whitespace), or press a for the whole file");
    }
    Ok(())
}

fn app_is_files_act(a: &Act) -> bool {
    matches!(
        a,
        Act::Open
            | Act::OpenSystem
            | Act::Up
            | Act::Create
            | Act::Rename
            | Act::Trash
            | Act::Copy
            | Act::Cut
            | Act::Paste
            | Act::Mark
            | Act::SelectAll
            | Act::ClearSelection
            | Act::Find
            | Act::ToggleHidden
            | Act::CopyPath
            | Act::GoTo
            | Act::GoHome
            | Act::StageFile
            | Act::ShowChanges
    )
}

/// A git change that u can take back.
/// A file as it was on disk: its bytes and mode, or where a link pointed.
pub enum Kept {
    File(Vec<u8>, std::fs::Permissions),
    Link(std::path::PathBuf),
}

impl Kept {
    fn read(path: &str) -> Option<Kept> {
        let m = std::fs::symlink_metadata(path).ok()?;
        if m.file_type().is_symlink() {
            return std::fs::read_link(path).ok().map(Kept::Link);
        }
        Some(Kept::File(std::fs::read(path).ok()?, m.permissions()))
    }

    /// Puts `kept` back at `path`. A link that is there now is removed first:
    /// writing to it would change the file it points to.
    fn put_back(path: &str, kept: Option<Kept>) -> Result<()> {
        let link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
        if link || !matches!(kept, Some(Kept::File(..))) {
            let _ = std::fs::remove_file(path);
        }
        match kept {
            Some(Kept::File(bytes, mode)) => {
                crate::disk::save(std::path::Path::new(path), &bytes)?;
                std::fs::set_permissions(path, mode)?;
            }
            Some(Kept::Link(to)) => std::os::unix::fs::symlink(to, path)?,
            None => {}
        }
        Ok(())
    }
}

pub enum GitUndo {
    /// the index before a stage or unstage, as a tree
    Index(String, String),
    /// files as they were before a discard; None when the file did not exist
    Files(Vec<(String, Option<Kept>)>, String),
    /// a deleted note and its replies
    Notes(Vec<crate::notes::Note>),
    /// a dropped stash: its commit and its name in the list
    Stash(String, String),
    /// the checkpoint of the files as they were before a restore
    Checkpoint(String),
}

impl App {
    /// The diff of one file in commit `c`, with its name for the top bar.
    pub fn commit_file_args(&mut self, c: &git::Commit) -> Vec<String> {
        // no hash: what is not committed, as the changes since the last commit
        if c.hash.is_empty() {
            let args = vec!["HEAD".to_string(), "--".to_string(), c.path.clone()];
            self.labels.insert(args.clone(), format!("Uncommitted changes: {}", c.path));
            return args;
        }
        let mut args = git::commit_args(&c.hash);
        args.push("--".to_string());
        // with both names the commit that renamed the file shows a rename, not a new file
        args.extend(c.old.clone());
        args.push(c.path.clone());
        let c = c.hash.as_str();
        // the pane lists the subject and the age; the top bar adds who and the date,
        // before the subject, which is what a narrow window cuts
        let name = git::git(&["log", "-1", "--format=%h  %an, %ad  %s", "--date=short", c]).map_or(c.to_string(), |s| s.trim().to_string());
        self.labels.insert(args.clone(), name);
        args
    }

    /// Records the index, so u can undo the stage that follows.
    pub fn save_index(&mut self, what: &str) {
        if let Ok(tree) = git::git(&["write-tree"]) {
            self.push_git_undo(GitUndo::Index(tree.trim().to_string(), what.into()));
        }
    }

    pub fn push_git_undo(&mut self, u: GitUndo) {
        self.git_undos.push(u);
        self.undo_order.push(true);
    }

    pub fn push_undo(&mut self, u: crate::files::Undo) {
        self.undo.push(u);
        self.undo_order.push(false);
    }

    pub fn git_undo(&mut self) -> Result<()> {
        let Some(u) = self.git_undos.pop() else { bail!("Nothing to undo") };
        if let Some(i) = self.undo_order.iter().rposition(|g| *g) {
            self.undo_order.remove(i);
        }
        let what = match u {
            GitUndo::Index(tree, what) => {
                git::run(&["read-tree", &tree])?;
                what
            }
            GitUndo::Files(files, what) => {
                for (path, kept) in files {
                    Kept::put_back(&path, kept)?;
                }
                what
            }
            GitUndo::Notes(notes) => {
                self.store.restore(notes)?;
                self.diff.set_notes(self.store.notes.clone());
                "deleting the note".into()
            }
            GitUndo::Stash(hash, name) => {
                git::run(&["stash", "store", "-m", &name, &hash])?;
                "dropping the stash".into()
            }
            GitUndo::Checkpoint(c) => {
                crate::checkpoints::restore(std::path::Path::new("."), &c)?;
                self.browse.load();
                "the restore: your files are back".into()
            }
        };
        self.toast(format!("Undid {what}"), false);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Kept;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn undo_of_a_discard_keeps_links_and_modes() {
        let d = std::env::temp_dir().join(format!("kelp-kept-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let at = |n: &str| d.join(n).to_string_lossy().into_owned();
        std::fs::write(at("a.txt"), "A").unwrap();
        std::fs::write(at("b.txt"), "B").unwrap();
        // a link that the discard pointed back at a.txt returns to b.txt, and a.txt is not written
        std::os::unix::fs::symlink("b.txt", at("link")).unwrap();
        let kept = Kept::read(&at("link"));
        std::fs::remove_file(at("link")).unwrap();
        std::os::unix::fs::symlink("a.txt", at("link")).unwrap();
        Kept::put_back(&at("link"), kept).unwrap();
        assert_eq!(std::fs::read_link(at("link")).unwrap().to_string_lossy(), "b.txt");
        assert_eq!(std::fs::read_to_string(at("a.txt")).unwrap(), "A");
        // a file gets its text and its mode back
        std::fs::write(at("run.sh"), "new").unwrap();
        std::fs::set_permissions(at("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let kept = Kept::read(&at("run.sh"));
        std::fs::write(at("run.sh"), "old").unwrap();
        std::fs::set_permissions(at("run.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();
        Kept::put_back(&at("run.sh"), kept).unwrap();
        assert_eq!(std::fs::read_to_string(at("run.sh")).unwrap(), "new");
        assert_eq!(std::fs::metadata(at("run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
        // a file that did not exist is removed again
        std::fs::write(at("fresh.txt"), "x").unwrap();
        Kept::put_back(&at("fresh.txt"), None).unwrap();
        assert!(!d.join("fresh.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
