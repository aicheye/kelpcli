//! Everything cuvie can do. Keys, the command palette and the right-click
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
    AmendKeepMessage,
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
    Checkout(String),
    Stash,
    StashPop,
    Stashes,
    StashMenu(String),
    StashRun(&'static str, String),
    ShowStash(String),
    Back,
    Forward,
    WorkingTree,
    Edit,
    Note,
    DeleteNote,
    Fold(bool),
    FoldAll,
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
    SaveThen(Box<Act>),
    DiscardThen(Box<Act>),
    CloseEditor,
    GoToLine,
    OpenPath(std::path::PathBuf),
    Undo,
}

/// The command palette: every action with its key.
/// The command palette: what you can do here first, then the repository
/// actions that work on every tab (capital letters), then moving around.
pub fn palette(app: &App) -> Vec<Item> {
    let mut v = Vec::new();
    match app.view {
        View::Files => v.extend(crate::files::palette_items()),
        View::Edit => v.extend([
            item("Type", "i", Act::Nothing),
            item("Save", ":w", Act::Save),
            item("Close file", ":q", Act::CloseEditor),
            item("Find", "/", Act::Find),
            item("Go to line", ":", Act::GoToLine),
        ]),
        View::Changes => {
            if let Some(op) = app.state.op {
                v.push(item(format!("Continue {}", op.to_lowercase()), "", Act::Continue));
                v.push(item(format!("Abort {}", op.to_lowercase()), "", Act::Abort));
            }
            if let Some(c) = app.commit() {
                v.extend(commit_items(&c));
            }
            v.extend([
                item("Stage or unstage", "s", Act::Stage),
                item("Discard changes", "d", Act::Discard),
                item("Undo last stage or discard", "u", Act::Undo),
                item("Add note", "c", Act::Note),
                item("Open in editor", "e", Act::Edit),
                item("Find in the diff", "/", Act::Find),
                item("Select lines", "v", Act::Mark),
                item("Copy selected lines", "y", Act::Copy),
                item("Unstage all", "", Act::UnstageAll),
                item("Fold file", "left", Act::Fold(true)),
                item("Unfold file", "right", Act::Fold(false)),
                item("Fold or unfold all files", "=", Act::FoldAll),
                item("Two columns or one", "|", Act::ToggleView),
                item("Show or hide git pane", "ctrl+b", Act::ToggleFiles),
                item("Working tree", "alt+home", Act::WorkingTree),
            ]);
        }
    }
    if app.in_git {
        v.extend([
            item("Commit", "C", Act::Commit),
            item("Stage all", "A", Act::StageAll),
            item("Push", "P", Act::Push),
            item("Pull (update)", "U", Act::Pull),
            item("Fetch", "F", Act::Fetch),
            item("Branches", "B", Act::Branches),
            item("New branch", "", Act::NewBranch),
            item("Log", "L", Act::Log),
            item("Stash changes", "S", Act::Stash),
            item("Pop stash", "", Act::StashPop),
            item("Stashes", "", Act::Stashes),
            item("Commit in editor", "", Act::CommitInEditor),
            item("Amend last commit", "", Act::Amend),
            item("Amend last commit, keep message", "", Act::AmendKeepMessage),
        ]);
    }
    v.extend([
        item("Files", "1", Act::Mode(View::Files)),
        item("Changes", "2", Act::Mode(View::Changes)),
    ]);
    if app.editor.is_some() {
        v.push(item("Editor", "3", Act::Mode(View::Edit)));
    }
    v.extend([
        item("Back", "esc", Act::Back),
        item("Forward", "alt+right", Act::Forward),
        item("Reload", "F5", Act::Reload),
        item("Quit", "q", Act::Quit),
    ]);
    v
}

fn commit_items(c: &str) -> Vec<Item> {
    let short: String = c.chars().take(7).collect();
    vec![
        item(format!("Cherry-pick {short} onto this branch"), "", Act::CherryPick(c.into())),
        item(format!("Revert {short}"), "", Act::Revert(c.into())),
        item(format!("Check out {short}"), "", Act::Checkout(c.into())),
        item(format!("Reset to {short}, keep changes"), "", Act::Reset(c.into(), "--mixed")),
        item(format!("Reset to {short}, keep them staged"), "", Act::Reset(c.into(), "--soft")),
        item(format!("Reset to {short}, drop changes"), "", Act::Reset(c.into(), "--hard")),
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
                Section::Staged => v.push(item(format!("Unstage {what}"), "s", Act::Stage)),
                Section::Changes => {
                    v.push(item(format!("Stage {what}"), "s", Act::Stage));
                    v.push(item(format!("Discard {what}"), "d", Act::Discard));
                }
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

fn lines(args: &[&str]) -> Result<Vec<String>> {
    Ok(git::git(args)?.lines().filter(|l| !l.is_empty()).map(String::from).collect())
}

impl App {
    /// The commit shown, when the view is one commit.
    pub fn commit(&self) -> Option<String> {
        match self.args.as_slice() {
            [one] => one.strip_suffix("^!").map(String::from),
            [a, b] if a == git::EMPTY_TREE => Some(b.clone()),
            _ => None,
        }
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
        if self.view == View::Edit && matches!(a, Act::Find) {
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
                    self.editor = Some(crate::edit::Editor::open(path)?);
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
                if let Some(e) = self.editor.as_mut() {
                    e.save()?;
                    let name = e.name();
                    self.toast(format!("Saved {name}"), false);
                }
                return Ok(());
            }
            Act::SaveThen(next) => {
                if let Some(e) = self.editor.as_mut() {
                    e.save()?;
                }
                return self.run_act(*next, true);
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
            Act::GoToLine => {
                self.start_input(InputKind::GoLine, String::new());
                return Ok(());
            }
            Act::Stage => {
                self.save_index("stage");
                self.stage()?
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
                let Some((f, h)) = self.diff.cursor_target() else { bail!("Put the cursor on a file or hunk first") };
                let file = &self.diff.files[f];
                match file.section {
                    Section::Staged => bail!("This is staged: unstage it first with s"),
                    Section::Conflicts => bail!("To drop the whole merge, use Abort in the command palette (ctrl+p)"),
                    Section::Commit => bail!("Discard works on your uncommitted changes"),
                    Section::Changes => {}
                }
                if !confirmed {
                    let what = if h.is_some() { "this hunk of" } else { "all changes to" };
                    return ask(self, format!("Discard {what} {}?", file.path), a);
                }
                // keep the file as it was, so u can bring the changes back
                let before = std::fs::read(&file.path).ok();
                self.push_git_undo(GitUndo::Files(vec![(file.path.clone(), before)], "discard".into()));
                let file = &self.diff.files[f];
                match (file.status, h) {
                    ('?', _) => std::fs::remove_file(&file.path)?,
                    (_, Some(h)) => git::apply(&file.patch(h), &["-R"])?,
                    (_, None) => git::run(&["restore", "--", &file.path])?,
                }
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
                    bail!("Resolve the conflicts first, then continue with ctrl+p");
                }
                let all = self.state.staged == 0;
                if all && self.state.changed == 0 {
                    bail!("Nothing to commit");
                }
                self.start_input(InputKind::Commit { all }, String::new());
            }
            Act::CommitInEditor => self.pending = Some(vec!["git".into(), "commit".into()]),
            Act::Amend => {
                let msg = git::git(&["log", "-1", "--format=%s"])?.trim().to_string();
                self.start_input(InputKind::Amend, msg);
            }
            Act::AmendKeepMessage => self.job("Amending", "Amended", &["commit", "--amend", "--no-edit"]),
            Act::Push => {
                if git::git(&["remote"])?.trim().is_empty() {
                    bail!("This repository has no remote to push to");
                }
                if self.state.upstream {
                    self.job("Pushing", "Pushed", &["push"]);
                } else {
                    self.job("Pushing", "Pushed", &["push", "-u", "origin", "HEAD"]);
                }
            }
            Act::Pull => self.job("Pulling", "Pulled", &["pull", "--no-edit"]),
            Act::Fetch => self.job("Fetching", "Fetched", &["fetch", "--all", "--prune"]),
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
                let mut items = vec![item("New branch", "B", Act::NewBranch)];
                let fmt = "--format=%(HEAD)\t%(refname:short)\t%(committerdate:relative)";
                for l in lines(&["branch", "-a", "--sort=-committerdate", fmt])? {
                    let mut p = l.split('\t');
                    let (head, name, when) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
                    if name.ends_with("/HEAD") || name.is_empty() || name.starts_with('(') {
                        continue;
                    }
                    let label = if head == "*" { format!("{name}  (current)") } else { name.to_string() };
                    items.push(item(label, when, Act::Switch(name.into())).more(Act::BranchMenu(name.into())));
                }
                self.picker = Some(Picker::new("Branches", items).footer("Switch: enter | More: right"));
            }
            Act::NewBranch => self.start_input(InputKind::NewBranch, String::new()),
            Act::BranchMenu(b) => {
                let items = vec![
                    item(format!("Switch to {b}"), "", Act::Switch(b.clone())),
                    item(format!("Merge {b} into {}", self.state.branch), "", Act::Merge(b.clone())),
                    item(format!("Rebase {} onto {b}", self.state.branch), "", Act::Rebase(b.clone())),
                    item(format!("Compare {} with {b}", self.state.branch), "", Act::CompareBranch(b.clone())),
                    item(format!("Delete {b}"), "", Act::DeleteBranch(b.clone(), false)),
                    item(format!("Force delete {b}"), "", Act::DeleteBranch(b.clone(), true)),
                ];
                self.picker = Some(Picker::new(b, items));
            }
            Act::Switch(b) => {
                // a remote branch like origin/x switches to a local x that tracks it
                let is_local = git::run(&["show-ref", "-q", "--verify", &format!("refs/heads/{b}")]).is_ok();
                let local = if is_local { b.as_str() } else { b.split_once('/').map_or(b.as_str(), |(_, l)| l) };
                git::run(&["switch", local])?;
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
            Act::ShowCommit(c) => self.navigate(git::commit_args(&c))?,
            Act::CommitMenu(c) => {
                let short: String = c.chars().take(7).collect();
                self.picker = Some(Picker::new(short, commit_items(&c)));
            }
            Act::CherryPick(c) => self.job("Cherry-picking", "Cherry-picked", &["cherry-pick", &c]),
            Act::Revert(c) => self.job("Reverting", "Reverted", &["revert", "--no-edit", &c]),
            Act::Checkout(c) => git::run(&["switch", "--detach", &c])?,
            Act::Reset(ref c, mode) => {
                if mode == "--hard" && !confirmed {
                    return ask(self, format!("Reset to {c} and drop all changes?"), a.clone());
                }
                git::run(&["reset", "-q", mode, c])?;
            }
            Act::Stash => {
                git::run(&["stash", "push", "-u"])?;
                self.toast("Stashed your changes; Pop stash is in ?", false);
            }
            Act::StashPop => self.job("Popping stash", "Popped stash", &["stash", "pop"]),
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
            Act::StashRun(how, s) => self.job("Working", &format!("Stash {how}"), &["stash", how, &s]),
            Act::ShowStash(s) => self.navigate(vec![format!("{s}^"), s])?,
            Act::Back => self.go(-1)?,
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
            Act::DeleteNote => {
                if let Some(id) = self.diff.cursor_note().map(|n| n.id.clone()) {
                    self.store.remove(&id)?;
                    self.diff.set_notes(self.store.notes.clone());
                }
                return Ok(());
            }
            Act::Fold(fold) => {
                self.diff.fold_cursor(fold);
                return Ok(());
            }
            Act::FoldAll => {
                self.diff.fold_all();
                return Ok(());
            }
            Act::ToggleView => {
                self.diff.toggle_mode();
                return Ok(());
            }
            Act::ToggleFiles => {
                self.sidebar = !self.sidebar;
                return Ok(());
            }
            Act::Reload => {
                self.browse.load();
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

    /// `s`: stage or unstage the hunk under the cursor, or the whole file
    /// when the cursor is on its name. On a conflict it marks it resolved.
    fn stage(&mut self) -> Result<()> {
        let Some((f, h)) = self.diff.cursor_target() else { bail!("Put the cursor on a file or hunk first") };
        let file = &self.diff.files[f];
        let path = file.path.as_str();
        match (file.section, h) {
            (Section::Commit, _) => bail!("Staging works in the working tree: alt+home"),
            (Section::Conflicts, _) => git::run(&["add", "--", path])?,
            (Section::Changes, _) if file.status == '?' => git::run(&["add", "--", path])?,
            (Section::Changes, Some(h)) => git::apply(&file.patch(h), &["--cached"])?,
            (Section::Changes, None) => git::run(&["add", "-A", "--", path])?,
            (Section::Staged, Some(h)) => git::apply(&file.patch(h), &["--cached", "-R"])?,
            (Section::Staged, None) => git::run(&["restore", "--staged", "--", path])?,
        }
        Ok(())
    }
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
pub enum GitUndo {
    /// the index before a stage or unstage, as a tree
    Index(String, String),
    /// file contents before a discard; None when the file did not exist
    Files(Vec<(String, Option<Vec<u8>>)>, String),
}

impl App {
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
                for (path, bytes) in files {
                    match bytes {
                        Some(b) => std::fs::write(&path, b)?,
                        None => drop(std::fs::remove_file(&path)),
                    }
                }
                what
            }
        };
        self.toast(format!("Undid {what}"), false);
        Ok(())
    }
}
