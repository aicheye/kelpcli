//! The Changes tab: the git pane on the left (branch, commit box, staged and
//! unstaged files, recent commits) and the diff on the right.
use crate::actions::{self, Act};
use crate::diff::At;
use crate::git::{self, Section};
use crate::picker::Picker;
use crate::{style, App, Drag, Focus};
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Widget};

/// One row of the git pane.
#[derive(Clone, PartialEq)]
pub enum GitRow {
    Heading(&'static str, usize),
    File(usize),
    /// a place in the stash list
    Stash(usize),
    /// a place in the list of recent commits
    Commit(usize),
    Gap,
}

/// What a git pane row shows, apart from where it is in the list.
#[derive(Clone, PartialEq)]
pub enum GitKey {
    /// section, path, and the file's place among the files of its section
    File(Section, String, usize),
    /// a stash or a commit, by its hash
    Stash(String),
    Commit(String),
}

impl App {
    fn git_key_at(&self, rows: &[GitRow], i: usize) -> Option<GitKey> {
        let files = &self.diff.files;
        match rows.get(i)? {
            GitRow::File(f) => {
                let file = files.get(*f)?;
                let nth = files[..*f].iter().filter(|g| g.section == file.section).count();
                Some(GitKey::File(file.section, file.path.clone(), nth))
            }
            GitRow::Stash(i) => Some(GitKey::Stash(self.stashes.get(*i)?.hash.clone())),
            GitRow::Commit(i) => Some(GitKey::Commit(self.recent.get(*i)?.hash.clone())),
            _ => None,
        }
    }

    /// The rows under the commit box: files by section, stashes, then recent commits.
    pub fn build_git_rows(&mut self) {
        let files = &self.diff.files;
        let mut rows = Vec::new();
        if self.args.is_empty() {
            for (sec, title) in [(Section::Conflicts, "Conflicts"), (Section::Staged, "Staged"), (Section::Changes, "Changes")] {
                let mine: Vec<usize> = (0..files.len()).filter(|&i| files[i].section == sec).collect();
                if !mine.is_empty() {
                    rows.push(GitRow::Heading(title, mine.len()));
                    rows.extend(mine.into_iter().map(GitRow::File));
                    rows.push(GitRow::Gap);
                }
            }
        } else {
            rows.push(GitRow::Heading("Files", files.len()));
            rows.extend((0..files.len()).map(GitRow::File));
            rows.push(GitRow::Gap);
        }
        if !self.stashes.is_empty() {
            rows.push(GitRow::Heading("Stashes", self.stashes.len()));
            rows.extend((0..self.stashes.len()).map(GitRow::Stash));
            rows.push(GitRow::Gap);
        }
        rows.push(GitRow::Heading("Commits", self.recent.len()));
        rows.extend((0..self.recent.len()).map(GitRow::Commit));
        // the selection follows its file or commit when rows above it come and go;
        // a file that left its section gives its place to the next one there
        if let Some((at, key)) = self.git_key.clone().filter(|(at, _)| *at == self.git_sel) {
            let keys: Vec<Option<GitKey>> = (0..rows.len()).map(|i| self.git_key_at(&rows, i)).collect();
            // a file is the same file wherever it stands in its section
            let like = |k: &Option<GitKey>| match (k, &key) {
                (Some(GitKey::File(s, p, _)), GitKey::File(s2, p2, _)) => s == s2 && p == p2,
                (k, _) => k.as_ref() == Some(&key),
            };
            let same = keys.iter().position(like);
            let place = || match &key {
                GitKey::File(sec, _, nth) => {
                    let mine: Vec<usize> = (0..rows.len()).filter(|&i| matches!(&keys[i], Some(GitKey::File(s, ..)) if s == sec)).collect();
                    mine.get((*nth).min(mine.len().saturating_sub(1))).copied()
                }
                GitKey::Stash(_) | GitKey::Commit(_) => None,
            };
            self.git_sel = same.or_else(place).unwrap_or(at);
        }
        self.git_sel = self.git_sel.min(rows.len().saturating_sub(1));
        // headings and gaps cannot be selected: take the nearest file or commit
        let pick = |i: &usize| matches!(rows.get(*i), Some(GitRow::File(_) | GitRow::Stash(_) | GitRow::Commit(_)));
        if !pick(&self.git_sel) {
            let near = (self.git_sel..rows.len()).find(pick).or_else(|| (0..self.git_sel).rev().find(pick));
            self.git_sel = near.unwrap_or(self.git_sel);
        }
        self.git_key = self.git_key_at(&rows, self.git_sel).map(|k| (self.git_sel, k));
        self.git_rows = rows;
    }

    pub fn view_name(&self) -> String {
        if self.args.is_empty() {
            return "Working tree".into();
        }
        if let Some(l) = self.labels.get(&self.args) {
            return l.clone();
        }
        if let Some(c) = self.commit() {
            return git::git(&["log", "-1", "--format=%h %s", &c]).map_or(c, |s| s.trim().to_string());
        }
        if let Some(s) = self.shown_stash() {
            return format!("Stash: {}", s.name);
        }
        self.args.join(" ")
    }

    /// The stash the diff shows, if it shows one.
    fn shown_stash(&self) -> Option<&git::Stash> {
        let [_, id] = self.args.as_slice() else { return None };
        self.stashes.iter().find(|s| s.id == *id)
    }

    /// The status bar for Changes: a mode word and the few keys that
    /// matter where the cursor is. The rest are under ?.
    pub fn changes_hints(&self) -> (&'static str, Vec<(&'static str, &'static str)>) {
        let mut h = if self.focus == Focus::Git {
            match self.git_rows.get(self.git_sel) {
                Some(GitRow::File(f)) => match self.diff.files[*f].section {
                    Section::Staged => vec![("enter", "show"), ("s", "unstage"), ("C", "commit")],
                    Section::Conflicts => vec![("e", "edit"), ("s", "mark resolved")],
                    _ => vec![("enter", "show"), ("s", "stage"), ("d", "discard"), ("C", "commit")],
                },
                Some(GitRow::Stash(_) | GitRow::Commit(_)) => vec![("enter", "open"), ("→", "more")],
                _ => vec![],
            }
        } else {
            let lines = self.diff.anchor.is_some();
            match self.diff.at() {
                At::File(Section::Staged) | At::Hunk(Section::Staged) if lines => vec![("s", "unstage lines"), ("y", "copy")],
                At::File(Section::Changes) | At::Hunk(Section::Changes) if lines => vec![("s", "stage lines"), ("d", "discard lines"), ("y", "copy")],
                At::File(Section::Commit) | At::Hunk(Section::Commit) if lines => vec![("d", "revert lines"), ("y", "copy")],
                At::Note => vec![("c", "reply"), ("d", "delete")],
                At::File(Section::Conflicts) | At::Hunk(Section::Conflicts) => vec![("e", "edit"), ("s", "mark resolved")],
                At::File(Section::Staged) | At::Hunk(Section::Staged) => vec![("s", "unstage hunk"), ("a", "unstage file"), ("C", "commit")],
                At::File(Section::Changes) | At::Hunk(Section::Changes) => vec![("s", "stage hunk"), ("a", "stage file"), ("d", "discard"), ("c", "note")],
                At::Hunk(Section::Commit) => vec![("d", "revert hunk"), ("c", "note"), ("]", "next hunk"), ("esc", "back")],
                At::File(Section::Commit) => vec![("c", "note"), ("]", "next hunk"), ("esc", "back")],
                At::Nothing => vec![],
            }
        };
        let mut mode = if self.focus == Focus::Git { "GIT" } else { "DIFF" };
        if self.diff.anchor.is_some() && self.focus == Focus::Diff {
            mode = "SELECT";
            h.push(("esc", "clear"));
        }
        if self.diff.files.is_empty() && self.focus == Focus::Diff {
            h = if self.args.is_empty() { vec![("U", "pull"), ("P", "push"), ("L", "log")] } else { vec![("esc", "back")] };
        }
        if let Some(op) = self.state.op {
            mode = op;
            h.insert(0, ("ctrl+p", "continue or abort"));
        }
        (mode, h)
    }

    /// Draws the git pane and the diff into `body`.
    pub fn draw_changes(&mut self, body: Rect, buf: &mut Buffer) {
        // the diff keeps at least 40 columns; a sidebar under 16 is hidden
        let side_w = (body.width as u32 * self.sidebar_w as u32 / 1000) as u16;
        let side_w = if self.sidebar { side_w.min(body.width.saturating_sub(40)) } else { 0 };
        let side_w = if side_w < 16 { 0 } else { side_w };
        let rule = u16::from(side_w > 0);
        self.files_area = Rect { width: side_w, ..body };
        self.diff_area = Rect { x: body.x + side_w + rule, width: body.width.saturating_sub(side_w + rule), ..body };
        self.build_git_rows();
        if side_w > 0 {
            self.draw_git_pane(self.files_area, buf);
            for y in body.y..body.y + body.height {
                buf[(body.x + side_w, y)].set_symbol("│").set_style(style::chrome());
            }
        }
        self.diff.height = self.diff_area.height as usize;
        self.diff.set_width(self.diff_area.width);
        self.diff.set_split(self.diff_split);
        self.diff.focused = self.focus == Focus::Diff;
        self.diff.highlight(&self.hl);
        (&self.diff).render(self.diff_area, buf);
        if self.diff.files.is_empty() {
            let msg = if self.args.is_empty() { " No changes. Everything is committed." } else { " No differences" };
            Line::styled(msg, style::chrome()).render(self.diff_area, buf);
        }
    }

    fn draw_git_pane(&mut self, area: Rect, buf: &mut Buffer) {
        let focused = self.focus == Focus::Git;
        // the commit box: three rows, like the message box of an editor's git view
        let boxr = Rect { height: 3.min(area.height), ..area };
        self.commit_box = boxr;
        let staged = self.state.staged;
        let bold = Style::new().add_modifier(Modifier::BOLD);
        // what the box does and its key, longest wording first; bold when there is something to do
        let (labels, key, st): (Vec<String>, &str, Style) = match (self.args.is_empty(), staged) {
            (false, _) => (vec!["Back to working tree".into(), "Working tree".into(), "← Tree".into()], "alt+home", bold),
            (true, _) if self.state.conflicts > 0 => (vec!["Fix the conflicts first".into(), "Fix conflicts".into()], "", bold.fg(style::DEL)),
            (true, _) if self.state.op.is_some() => (vec![format!("Continue {}", self.state.op.unwrap_or_default().to_lowercase()), "Continue".into()], "C", bold),
            (true, 0) if self.state.changed > 0 => (vec!["Commit all changes".into(), "Commit all".into()], "C", bold),
            (true, 0) => (vec!["Nothing to commit".into(), "No changes".into()], "", style::chrome()),
            (true, n) => (vec![format!("Commit {n} staged"), format!("Commit {n}")], "C", bold),
        };
        let block = Block::bordered().border_style(style::chrome());
        let inner = block.inner(boxr);
        block.render(boxr, buf);
        let w = inner.width as usize;
        let with_key = labels.iter().find(|l| l.chars().count() + key.chars().count() + 3 <= w);
        let label = with_key.or_else(|| labels.iter().find(|l| l.chars().count() < w)).or(labels.last()).cloned().unwrap_or_default();
        Line::styled(format!(" {label}"), st).render(inner, buf);
        if with_key.is_some() {
            Line::from(Span::styled(format!("{key} "), style::chrome())).right_aligned().render(inner, buf);
        }

        let list = Rect { y: area.y + boxr.height, height: area.height.saturating_sub(boxr.height + 1), ..area };
        let footer = Rect { y: area.y + area.height.saturating_sub(1), height: 1, ..area };
        self.git_list = list;
        let h = list.height as usize;
        let current = self.diff.current_file();
        if self.git_sel < self.git_scroll {
            self.git_scroll = self.git_sel;
        } else if self.git_sel >= self.git_scroll + h {
            self.git_scroll = self.git_sel + 1 - h;
        }
        let shown_commit = self.commit();
        let shown_stash = self.shown_stash().map(|s| s.hash.clone());
        for (y, row) in self.git_rows.iter().enumerate().skip(self.git_scroll).take(h) {
            let r = Rect { y: list.y + (y - self.git_scroll) as u16, height: 1, ..list };
            let cursor = focused && y == self.git_sel;
            // with the keys here, only the cursor row is filled; a bar marks what the diff shows
            let fill = |here: bool| if cursor { style::selected() } else if here && !focused { Style::new().bg(style::SEL) } else { Style::new() };
            let bar = |here: bool| Span::styled(if here && focused && !cursor { "▎ " } else { "  " }, style::chrome());
            // the row's text on the left, cut to leave room for what is on the right
            let draw = |buf: &mut Buffer, st: Style, left: Vec<Span>, right: Vec<Span>| {
                buf.set_style(r, st);
                let rw: usize = right.iter().map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref())).sum();
                Line::from(style::fit(left, (r.width as usize).saturating_sub(rw + 1))).render(r, buf);
                Line::from(right).right_aligned().render(r, buf);
            };
            match row {
                GitRow::Gap => {}
                GitRow::Heading(t, n) => {
                    // the colours of the section rules in the diff and of the counts in the status bar
                    let color = match *t {
                        "Staged" => bold.fg(style::ADD),
                        "Changes" => bold.fg(style::MOD),
                        "Conflicts" => bold.fg(style::DEL),
                        "Stashes" => bold.fg(style::STASH),
                        _ => bold,
                    };
                    // the commit list is cut at 30: a count of 30 would not be the number of commits
                    let count = if *t == "Commits" && *n >= 30 { String::new() } else { n.to_string() };
                    Line::from(vec![Span::styled(format!(" {t} "), color), Span::styled(count, style::chrome())]).render(r, buf);
                }
                GitRow::File(i) => {
                    let file = &self.diff.files[*i];
                    let here = *i == current && !self.diff.files.is_empty();
                    let st = fill(here);
                    // "sub/" is a folder with its own repository: its name is "sub/"
                    let whole = file.path.trim_end_matches('/');
                    let name = format!("{}{}", whole.rsplit('/').next().unwrap_or(whole), &file.path[whole.len()..]);
                    let dir = file.path.strip_suffix(&name).unwrap_or("").trim_end_matches('/').to_string();
                    // a folded file is one you have read: its name and counts are grey
                    let read = self.diff.is_folded(*i);
                    let left = vec![
                        bar(here),
                        Span::styled(format!("{} ", file.status), Style::new().fg(style::status(file.status))),
                        Span::styled(name, if read { style::chrome().patch(st) } else { st }),
                        Span::styled(if dir.is_empty() { String::new() } else { format!("  {dir}") }, style::chrome()),
                    ];
                    let tint = |c| if read { style::chrome() } else { Style::new().fg(c) };
                    let mut right = vec![];
                    if file.binary {
                        right.push(Span::styled("binary", style::chrome()));
                    }
                    if file.added > 0 {
                        right.push(Span::styled(format!("+{}", file.added), tint(style::ADD)));
                    }
                    if file.removed > 0 {
                        right.push(Span::styled(format!(" −{}", file.removed), tint(style::DEL)));
                    }
                    // a button to stage or unstage, on the row the keys or the mouse are on
                    let button = match file.section {
                        _ if !cursor && self.git_hover != Some(y) => "",
                        Section::Staged => "−",
                        Section::Commit => "",
                        _ => "+",
                    };
                    right.push(Span::styled(format!(" {button:1} "), st));
                    draw(buf, st, left, right);
                }
                GitRow::Stash(i) => {
                    let stash = &self.stashes[*i];
                    let here = shown_stash.as_deref() == Some(stash.hash.as_str());
                    let st = fill(here);
                    let left = vec![bar(here), Span::styled("≡ ", Style::new().fg(style::STASH)), Span::styled(stash.name.clone(), st)];
                    draw(buf, st, left, vec![Span::styled(format!("{}  ", git::age(stash.time)), style::chrome())]);
                }
                GitRow::Commit(i) => {
                    let c = &self.recent[*i];
                    let here = shown_commit.as_deref() == Some(c.hash.as_str());
                    let st = fill(here);
                    // a filled yellow dot is a commit to push; the Push button has the same colour
                    let dot = if c.unpushed { Span::styled("● ", Style::new().fg(style::MOD)) } else { Span::styled("○ ", style::chrome()) };
                    let (scope, rest) = c.subject.split_at(scope_len(&c.subject));
                    let left = vec![bar(here), dot, Span::styled(scope.to_string(), Style::new().fg(style::REMOTE)), Span::styled(rest.to_string(), st)];
                    draw(buf, st, left, vec![Span::styled(format!("{}  ", git::age(c.time)), style::chrome())]);
                }
            }
        }
        // push and pull buttons at the bottom, when there is a remote to use them on
        if !self.state.remote {
            (self.push_button, self.pull_button) = (Rect::default(), Rect::default());
            return;
        }
        let mut push = format!("↑ Push{}", if self.state.ahead > 0 { format!(" {}", self.state.ahead) } else { String::new() });
        if !self.state.upstream {
            push = "↑ Publish".into();
        }
        let pull = format!("↓ Pull{}", if self.state.behind > 0 { format!(" {}", self.state.behind) } else { String::new() });
        let push_st = if self.state.ahead > 0 || !self.state.upstream { bold.fg(style::MOD) } else { style::chrome() };
        let pull_st = if self.state.behind > 0 { bold.fg(style::REMOTE) } else { style::chrome() };
        self.push_button = Rect { x: footer.x + 1, width: push.chars().count() as u16, ..footer };
        self.pull_button = Rect { x: footer.x + 3 + push.chars().count() as u16, width: pull.chars().count() as u16, ..footer };
        Line::from(vec![Span::raw(" "), Span::styled(push, push_st), Span::raw("  "), Span::styled(pull, pull_st)]).render(footer, buf);
    }

    /// Enter in the git pane: show a file in the diff, or open a stash or a commit.
    fn git_open(&mut self) -> Result<()> {
        match self.git_rows.get(self.git_sel).cloned() {
            Some(GitRow::File(f)) => {
                self.diff.goto_file(f);
                self.focus = Focus::Diff;
            }
            Some(GitRow::Stash(i)) => self.act(Act::ShowStash(self.stashes[i].id.clone()))?,
            Some(GitRow::Commit(i)) => self.act(Act::ShowCommit(self.recent[i].hash.clone()))?,
            _ => {}
        }
        Ok(())
    }

    /// The menu of the stash or commit selected in the git pane.
    fn git_more(&mut self, i: usize) -> Result<()> {
        match self.git_rows.get(i).cloned() {
            Some(GitRow::Stash(s)) => self.act(Act::StashMenu(self.stashes[s].id.clone())),
            Some(GitRow::Commit(c)) => self.act(Act::CommitMenu(self.recent[c].hash.clone())),
            _ => Ok(()),
        }
    }

    /// Puts the diff cursor on the file selected in the git pane, so stage
    /// and discard act on it.
    fn git_target(&mut self) -> bool {
        if let Some(GitRow::File(f)) = self.git_rows.get(self.git_sel) {
            let f = *f;
            self.diff.goto_file(f);
            return true;
        }
        false
    }

    pub fn changes_key(&mut self, k: KeyEvent) -> Result<()> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        if k.code == KeyCode::Tab || k.code == KeyCode::BackTab {
            self.focus = if self.focus == Focus::Git { Focus::Diff } else { Focus::Git };
            // the git pane starts on the file the diff is on, unless a commit is selected
            let cur = self.diff.current_file();
            let on_commit = matches!(self.git_rows.get(self.git_sel), Some(GitRow::Stash(_) | GitRow::Commit(_)));
            if let (Focus::Git, false, Some(i)) = (self.focus, on_commit, self.git_rows.iter().position(|r| matches!(r, GitRow::File(f) if *f == cur))) {
                self.git_sel = i;
            }
            return Ok(());
        }
        if self.focus == Focus::Git && !ctrl && !alt {
            let n = self.git_rows.len();
            let step = |s: &mut Self, d: isize| {
                // skip headings and gaps
                let mut i = s.git_sel as isize;
                loop {
                    i += d;
                    if i < 0 || i as usize >= n {
                        return;
                    }
                    if matches!(s.git_rows[i as usize], GitRow::File(_) | GitRow::Stash(_) | GitRow::Commit(_)) {
                        s.git_sel = i as usize;
                        return;
                    }
                }
            };
            match k.code {
                KeyCode::Down | KeyCode::Char('j') => return {
                    let _: () = step(self, 1);
                    Ok(())
                },
                KeyCode::Up | KeyCode::Char('k') => return {
                    let _: () = step(self, -1);
                    Ok(())
                },
                KeyCode::Right if matches!(self.git_rows.get(self.git_sel), Some(GitRow::Stash(_) | GitRow::Commit(_))) => return self.git_more(self.git_sel),
                KeyCode::Enter | KeyCode::Right => return self.git_open(),
                // a file in the list is staged whole
                KeyCode::Char('s' | 'a') => {
                    return if self.git_target() { self.act(Act::StageFile) } else { Ok(()) };
                }
                KeyCode::Char('d' | 'e')
                    if !self.git_target() => {
                        return Ok(());
                    }
                _ => {}
            }
        }
        let page = self.diff.height.max(2) as isize - 1;
        let n = self.diff.files.len().max(1);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        // shift+arrows select lines, to copy them or ask an agent about them
        if matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown) || (matches!(k.code, KeyCode::Char(_)) && !ctrl) {
            if shift && matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown) {
                self.diff.anchor.get_or_insert(self.diff.cursor);
            } else if !self.diff.visual && matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown | KeyCode::Char('j' | 'k' | 'g' | 'G' | '[' | ']' | '{' | '}' | ' ')) {
                self.diff.anchor = None;
            }
        }
        let act = match k.code {
            // esc backs out one level: the selection, then back to the last view
            KeyCode::Esc if self.diff.anchor.is_some() => {
                self.diff.anchor = None;
                self.diff.visual = false;
                return Ok(());
            }
            KeyCode::Esc => Act::Back,
            KeyCode::Char('c') if ctrl => Act::Copy,
            KeyCode::Char('y') => Act::Copy,
            KeyCode::Char('v') => Act::Mark,
            KeyCode::Char('u') => Act::Undo,
            KeyCode::Char('/') => Act::Find,
            KeyCode::Char('n' | 'N') => {
                let t = self.find_text.clone();
                self.diff.search(&t, k.code == KeyCode::Char('N'));
                return Ok(());
            }
            KeyCode::Left if alt => Act::Back,
            KeyCode::Right if alt => Act::Forward,
            KeyCode::Home if alt => Act::WorkingTree,
            KeyCode::Char('b') if ctrl => Act::ToggleFiles,
            KeyCode::Backspace => Act::Back,
            KeyCode::Char('|') => Act::ToggleView,
            KeyCode::Left => Act::Fold(true),
            KeyCode::Right => Act::Fold(false),
            KeyCode::Char('=') => Act::FoldAll,
            KeyCode::Char('c') => Act::Note,
            KeyCode::Enter if self.diff.at() == At::Note => Act::Note,
            KeyCode::Enter if matches!(self.diff.at(), At::File(_)) => {
                let folded = self.diff.cursor_target().is_some_and(|(f, _)| self.diff.is_folded(f));
                Act::Fold(!folded)
            }
            KeyCode::Enter => Act::Note,
            KeyCode::Delete | KeyCode::Char('d') if self.diff.at() == At::Note => Act::DeleteNote,
            KeyCode::Char('s') => Act::Stage,
            KeyCode::Char('a') => Act::StageFile,
            KeyCode::Char('d') => Act::Discard,
            KeyCode::Char('e') => Act::Edit,
            _ => {
                match k.code {
                    KeyCode::Down | KeyCode::Char('j') => self.diff.move_cursor(1),
                    KeyCode::Up | KeyCode::Char('k') => self.diff.move_cursor(-1),
                    KeyCode::PageDown | KeyCode::Char(' ') => self.diff.move_cursor(page),
                    KeyCode::PageUp => self.diff.move_cursor(-page),
                    KeyCode::Home | KeyCode::Char('g') => self.diff.move_cursor(isize::MIN / 2),
                    KeyCode::End | KeyCode::Char('G') => self.diff.move_cursor(isize::MAX / 2),
                    KeyCode::Char(']') => self.diff.jump_hunk(1),
                    KeyCode::Char('[') => self.diff.jump_hunk(-1),
                    KeyCode::Char('}') => self.diff.goto_file((self.diff.current_file() + 1) % n),
                    KeyCode::Char('{') => self.diff.goto_file((self.diff.current_file() + n - 1) % n),
                    _ => {}
                }
                return Ok(());
            }
        };
        self.act(act)
    }

    pub fn changes_mouse(&mut self, m: MouseEvent) -> Result<()> {
        let inside = |r: Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        match m.kind {
            MouseEventKind::Moved => {
                self.git_hover = inside(self.git_list).then(|| self.git_scroll + (m.row - self.git_list.y) as usize);
                self.diff.hover = None;
                if inside(self.diff_area) {
                    let i = self.diff.scroll + (m.row - self.diff_area.y) as usize;
                    let left = self.diff.shown() == crate::diff::Mode::Split && m.column < self.diff_area.x + self.diff.half();
                    self.diff.hover = Some((i, left));
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.diff_drag => {
                if m.row < self.diff_area.y {
                    self.diff.scroll_by(-1);
                } else if m.row >= self.diff_area.y + self.diff_area.height {
                    self.diff.scroll_by(1);
                }
                let row = m.row.clamp(self.diff_area.y, self.diff_area.y + self.diff_area.height.saturating_sub(1)) - self.diff_area.y;
                self.diff.select_row(row);
            }
            // a sideways wheel shows the rest of long lines; the last 20 columns stay
            MouseEventKind::ScrollRight if inside(self.diff_area) => self.diff.left = (self.diff.left + 6).min(self.diff.longest().saturating_sub(20)),
            MouseEventKind::ScrollLeft if inside(self.diff_area) => self.diff.left = self.diff.left.saturating_sub(6),
            MouseEventKind::ScrollDown if inside(self.diff_area) => self.diff.scroll_by(3),
            MouseEventKind::ScrollUp if inside(self.diff_area) => self.diff.scroll_by(-3),
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if inside(self.git_list) => {
                let down = matches!(m.kind, MouseEventKind::ScrollDown);
                let max = self.git_rows.len().saturating_sub(self.git_list.height as usize);
                self.git_scroll = if down { (self.git_scroll + 3).min(max) } else { self.git_scroll.saturating_sub(3) };
                self.git_sel = self.git_sel.clamp(self.git_scroll, self.git_scroll + self.git_list.height as usize - 1);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.sidebar && m.column == self.files_area.x + self.files_area.width && inside(Rect { width: self.files_area.width + 1, ..self.files_area }) {
                    self.drag = Drag::Sidebar;
                } else if self.diff.shown() == crate::diff::Mode::Split && inside(self.diff_area) && m.column == self.diff_area.x + self.diff.half() {
                    // the column where the old and new sides meet
                    self.drag = Drag::DiffSplit;
                } else if inside(self.commit_box) {
                    // the box reads "Back to working tree" while another diff is shown
                    self.act(if self.args.is_empty() { Act::Commit } else { Act::WorkingTree })?;
                } else if inside(self.push_button) {
                    self.act(Act::Push)?;
                } else if inside(self.pull_button) {
                    self.act(Act::Pull)?;
                } else if inside(self.git_list) {
                    self.focus = Focus::Git;
                    let i = self.git_scroll + (m.row - self.git_list.y) as usize;
                    if !matches!(self.git_rows.get(i), Some(GitRow::File(_) | GitRow::Stash(_) | GitRow::Commit(_))) {
                        return Ok(());
                    }
                    self.git_sel = i;
                    // the + or − button at the right edge stages or unstages
                    let on_button = m.column + 3 >= self.git_list.x + self.git_list.width;
                    if let Some(GitRow::File(f)) = self.git_rows.get(i).cloned() {
                        self.diff.goto_file(f);
                        if on_button {
                            self.act(Act::StageFile)?;
                        }
                    } else {
                        self.git_open()?;
                    }
                } else if inside(self.diff_area) {
                    self.focus = Focus::Diff;
                    let i = self.diff.scroll + (m.row - self.diff_area.y) as usize;
                    // the [+] button adds a note on its line
                    if let Some((x, left)) = self.diff.plus_at(i) {
                        let col = m.column - self.diff_area.x;
                        if col >= x && col < x + 3 {
                            self.diff.anchor = None;
                            self.diff.select_row(m.row - self.diff_area.y);
                            self.left = left;
                            self.start_note();
                            return Ok(());
                        }
                    }
                    self.left = m.column < self.diff_area.x + self.diff.half();
                    self.diff.click(m.row - self.diff_area.y, m.column - self.diff_area.x);
                    // dragging from here selects lines
                    self.diff.anchor = Some(self.diff.cursor);
                    self.diff_drag = true;
                }
            }
            MouseEventKind::Down(MouseButton::Right) if inside(self.diff_area) => {
                self.focus = Focus::Diff;
                self.left = m.column < self.diff_area.x + self.diff.half();
                self.diff.select_row(m.row - self.diff_area.y);
                self.picker = Some(Picker::menu(actions::context(self), m.column, m.row + 1));
            }
            MouseEventKind::Down(MouseButton::Right) if inside(self.git_list) => {
                let i = self.git_scroll + (m.row - self.git_list.y) as usize;
                match self.git_rows.get(i).cloned() {
                    Some(GitRow::File(f)) => {
                        self.git_sel = i;
                        self.diff.goto_file(f);
                        self.picker = Some(Picker::menu(actions::context(self), m.column, m.row + 1));
                    }
                    Some(GitRow::Stash(_) | GitRow::Commit(_)) => {
                        self.git_sel = i;
                        self.git_more(i)?;
                    }
                    _ => {}
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.drag == Drag::Sidebar => {
                let x = m.column.saturating_sub(self.files_area.x) as u32;
                self.sidebar_w = (x * 1000 / self.diff_area.right().saturating_sub(self.files_area.x).max(1) as u32).clamp(100, 700) as u16;
            }
            MouseEventKind::Drag(MouseButton::Left) if self.drag == Drag::DiffSplit => {
                let x = m.column.saturating_sub(self.diff_area.x) as u32;
                self.diff_split = (x * 1000 / self.diff_area.width.max(1) as u32).clamp(150, 850) as u16;
            }
            MouseEventKind::Up(_) => {
                self.drag = Drag::None;
                self.diff_drag = false;
                if self.diff.anchor == Some(self.diff.cursor) {
                    self.diff.anchor = None;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// The length of the "scope: " a commit subject starts with, as in
/// "diff: fold read files" or "fix(parser): keep the last line". 0 without one.
fn scope_len(subject: &str) -> usize {
    match subject.split_once(": ") {
        Some((head, _)) if head.len() <= 24 && !head.contains(char::is_whitespace) => head.len() + 1,
        _ => 0,
    }
}
