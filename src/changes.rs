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
    /// under the last commit read, while older ones are left: scrolling here reads them, and so does a click
    More,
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
            GitRow::Commit(i) => Some(GitKey::Commit(self.pane_commits().get(*i)?.hash.clone())),
            _ => None,
        }
    }

    /// The commits the git pane lists: the history of one file while that
    /// is open, otherwise the newest commits.
    fn pane_commits(&self) -> &[git::Commit] {
        self.file_log.as_ref().map_or(&self.recent, |l| &l.commits)
    }

    /// Shows the commit selected in a file's history, without recording it for back.
    pub fn preview_file_log(&mut self) -> Result<()> {
        let (Some(_), Some(GitRow::Commit(i))) = (&self.file_log, self.git_rows.get(self.git_sel).cloned()) else { return Ok(()) };
        let Some(c) = self.pane_commits().get(i).cloned() else { return Ok(()) };
        let args = self.commit_file_args(&c);
        if args != self.args {
            self.show(args)?;
        }
        Ok(())
    }

    /// The rows under the commit box: files by section, stashes, then recent commits.
    pub fn build_git_rows(&mut self) {
        let files = &self.diff.files;
        let mut rows = Vec::new();
        // a history comes first, so its rows stay in place from commit to commit.
        // The files of the selected commit follow for a folder; a file's own row would say nothing new
        if let Some(log) = &self.file_log {
            rows.push(GitRow::Heading("History", log.commits.len()));
            rows.extend((0..log.commits.len()).map(GitRow::Commit));
            if log.more {
                rows.push(GitRow::More);
            }
            if log.dir {
                rows.push(GitRow::Gap);
                rows.push(GitRow::Heading("Files", files.len()));
                rows.extend((0..files.len()).map(GitRow::File));
            }
        } else if self.args.is_empty() {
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
        if self.file_log.is_none() {
            if !self.stashes.is_empty() {
                rows.push(GitRow::Heading("Stashes", self.stashes.len()));
                rows.extend((0..self.stashes.len()).map(GitRow::Stash));
                rows.push(GitRow::Gap);
            }
            // what Pull would bring, what Push would send, then the rest
            let kind = |c: &git::Commit| if c.incoming { 0 } else if c.unpushed { 1 } else { 2 };
            for (k, title) in ["To pull", "Not pushed", "Commits"].into_iter().enumerate() {
                let mine: Vec<usize> = (0..self.recent.len()).filter(|&i| kind(&self.recent[i]) == k).collect();
                if !mine.is_empty() {
                    rows.push(GitRow::Heading(title, mine.len()));
                    rows.extend(mine.into_iter().map(GitRow::Commit));
                    rows.push(GitRow::Gap);
                }
            }
            if rows.last() == Some(&GitRow::Gap) {
                rows.pop();
            }
            // as many commits as were asked for: there may be older ones
            if self.recent.iter().filter(|c| !c.incoming).count() >= self.commit_limit {
                rows.push(GitRow::More);
            }
        }
        // the selection follows its file or commit when rows above it come and go;
        // a file that left its section gives its place to the next one there
        if let Some((at, key)) = self.git_key.clone().filter(|(at, _)| *at == self.git_sel) {
            // a file is the same file wherever it stands in its section
            let like = |r: &GitRow| match (r, &key) {
                (GitRow::File(f), GitKey::File(sec, path, _)) => files[*f].section == *sec && files[*f].path == *path,
                (GitRow::Stash(i), GitKey::Stash(hash)) => self.stashes[*i].hash == *hash,
                (GitRow::Commit(i), GitKey::Commit(hash)) => self.pane_commits()[*i].hash == *hash,
                _ => false,
            };
            let same = rows.iter().position(like);
            let place = || match &key {
                GitKey::File(sec, _, nth) => {
                    let mine: Vec<usize> = (0..rows.len()).filter(|&i| matches!(rows[i], GitRow::File(f) if files[f].section == *sec)).collect();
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

    pub fn view_name(&mut self) -> String {
        if let Some((_, name)) = self.title.as_ref().filter(|(args, _)| *args == self.args) {
            return name.clone();
        }
        let name = self.name_view();
        self.title = Some((self.args.clone(), name.clone()));
        name
    }

    fn name_view(&self) -> String {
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
                    // a commit, a stash or a checkpoint: nothing to stage in it
                    Section::Commit => vec![("enter", "show"), ("esc", "back")],
                    Section::Changes => vec![("enter", "show"), ("s", "stage"), ("d", "discard"), ("C", "commit")],
                },
                Some(GitRow::Commit(_)) if self.file_log.is_some() => vec![("↑↓", "older, newer"), ("enter", "read"), ("→", "more"), ("esc", "back")],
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
                At::File(Section::Staged) | At::Hunk(Section::Staged) => vec![("s", "unstage hunk"), ("a", "unstage file"), ("f", "read, next file"), ("C", "commit")],
                At::File(Section::Changes) | At::Hunk(Section::Changes) => vec![("s", "stage hunk"), ("a", "stage file"), ("f", "read, next file"), ("d", "discard"), ("c", "note")],
                At::Hunk(Section::Commit) => vec![("f", "read, next file"), ("d", "revert hunk"), ("c", "note"), ("esc", "back")],
                At::File(Section::Commit) => vec![("f", "read, next file"), ("]", "next hunk"), ("esc", "back")],
                At::Nothing => vec![],
            }
        };
        // reading one commit of a file's history: tab goes back to the list
        if self.file_log.is_some() && self.focus == Focus::Diff {
            h.insert(0, ("tab", "history"));
        }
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
        // a file's history is listed in the sidebar: it gets room for the subjects and line counts
        let side_w = if self.file_log.is_some() { side_w.max(38.min(body.width * 2 / 5)) } else { side_w };
        let rule = u16::from(side_w > 0);
        self.files_area = Rect { width: side_w, ..body };
        let diff = Rect { x: body.x + side_w + rule, width: body.width.saturating_sub(side_w + rule), ..body };
        // the last column is the diff's scrollbar
        self.diff_bar = Rect { x: diff.x + diff.width.saturating_sub(1), width: diff.width.min(1), ..diff };
        self.diff_area = Rect { width: diff.width.saturating_sub(1), ..diff };
        self.build_git_rows();
        // a bar is bold while the mouse is on it or drags it
        let hot = |d: Drag| self.drag == d || (self.drag == Drag::None && self.bar_hot == d);
        let (side_hot, split_hot) = (hot(Drag::Sidebar), hot(Drag::DiffSplit));
        if side_w > 0 {
            self.draw_git_pane(self.files_area, buf);
            let (bar, st) = style::bar(side_hot);
            for y in body.y..body.y + body.height {
                buf[(body.x + side_w, y)].set_symbol(bar).set_style(st);
            }
        }
        self.diff.height = self.diff_area.height as usize;
        self.diff.set_width(self.diff_area.width);
        self.diff.set_split(self.diff_split);
        self.diff.focused = self.focus == Focus::Diff;
        self.diff.highlight(&self.hl);
        (&self.diff).render(self.diff_area, buf);
        // no marks in it: nearly every row of a diff is a change
        if self.diff_bar.width > 0 {
            let hot = self.over(self.diff_bar) || self.drag == Drag::DiffBar;
            style::scrollbar(buf, (self.diff_bar.x, self.diff_bar.y), self.diff.height, self.diff.row_count(), self.diff.scroll, &[], hot);
        }
        // the two buttons in the diff: the arrow that folds a file, and the one that adds a note
        if let Some((mx, my)) = self.mouse.filter(|_| self.over(self.diff_area)) {
            let (i, col) = (self.diff.scroll + (my - self.diff_area.y) as usize, mx - self.diff_area.x);
            if self.diff.name_at(my - self.diff_area.y).is_some() && col < 2 {
                style::lit(buf, Rect { x: self.diff_area.x, y: my, width: 2, height: 1 });
            } else if let Some((x, w)) = self.diff.button_at(i).map(|(x, name, _)| (x, name.len() as u16)).filter(|&(x, w)| col >= x && col < x + w) {
                style::lit(buf, Rect { x: self.diff_area.x + x, y: my, width: w, height: 1 });
            }
        }
        // the old and new sides have no line between them: one shows where the mouse can drag it
        if split_hot {
            let (bar, st) = style::bar(true);
            for y in body.y..body.y + body.height {
                buf[(self.diff_area.x + self.diff.half(), y)].set_symbol(bar).set_style(st);
            }
        }
        if self.diff.files.is_empty() {
            let msg = if self.args.is_empty() { " No changes. Everything is committed." } else { if self.is_review() { " Nothing new since you read it" } else { " No differences" } };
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
            (true, _) if self.state.conflicts > 0 => (vec!["Fix the conflicts first".into(), "Fix conflicts".into()], "", bold.fg(style::del())),
            (true, _) if self.state.op.is_some() => (vec![format!("Continue {}", self.state.op.unwrap_or_default().to_lowercase()), "Continue".into()], "C", bold),
            (true, 0) if self.state.changed > 0 => (vec!["Commit all changes".into(), "Commit all".into()], "C", bold),
            (true, 0) => (vec!["Nothing to commit".into(), "No changes".into()], "", style::chrome()),
            (true, n) => (vec![format!("Commit {}", crate::plural(n, "staged file")), format!("Commit {}", crate::plural(n, "file")), "Commit".into()], "C", bold),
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
        // while the diff shows a commit, its whole message is under the list,
        // which has room for a few words of it; going back to the working tree takes it away
        let list = match self.commit() {
            Some(hash) => {
                if self.details.hash != hash {
                    self.details = git::details(&hash);
                }
                let used = self.draw_details(Rect { y: list.y, ..list }, buf);
                Rect { height: list.height - used, ..list }
            }
            None => list,
        };
        // the last column is the list's scrollbar
        self.pane_bar = Rect { x: list.x + list.width.saturating_sub(1), width: list.width.min(1), ..list };
        let list = Rect { width: list.width.saturating_sub(1), ..list };
        self.git_list = list;
        let h = list.height as usize;
        let current = self.diff.current_file();
        if self.git_sel < self.git_scroll {
            self.git_scroll = self.git_sel;
        } else if self.git_sel >= self.git_scroll + h {
            self.git_scroll = self.git_sel + 1 - h;
        }
        let hot = self.over(self.pane_bar) || self.drag == Drag::PaneBar;
        style::scrollbar(buf, (self.pane_bar.x, self.pane_bar.y), h, self.git_rows.len(), self.git_scroll, &[], hot);
        let shown_commit = self.commit();
        let shown_stash = self.shown_stash().map(|s| s.hash.clone());
        let mut buttons = vec![];
        for (y, row) in self.git_rows.iter().enumerate().skip(self.git_scroll).take(h) {
            let r = Rect { y: list.y + (y - self.git_scroll) as u16, height: 1, ..list };
            let cursor = focused && y == self.git_sel;
            // one filled row: the cursor with the keys here, else what the diff shows
            let fill = |here: bool| if cursor { style::selected() } else if here && !focused { Style::new().bg(style::sel()) } else { Style::new() };
            let indent = || Span::raw("  ");
            // the row's text on the left, cut to leave room for what is on the right
            let draw = |buf: &mut Buffer, st: Style, left: Vec<Span>, right: Vec<Span>| {
                buf.set_style(r, st);
                let rw: usize = right.iter().map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref())).sum();
                Line::from(style::fit(left, (r.width as usize).saturating_sub(rw + 1))).render(r, buf);
                Line::from(right).right_aligned().render(r, buf);
            };
            match row {
                GitRow::Gap => {}
                GitRow::More => draw(buf, Style::new(), vec![Span::styled("  … scroll for older commits", style::chrome())], vec![]),
                GitRow::Heading(t, n) => {
                    // the colours of the section rules in the diff and of the counts in the status bar
                    let color = match *t {
                        "Changes" | "Not pushed" => bold.fg(style::changed()),
                        "To pull" => bold.fg(style::remote()),
                        "Conflicts" => bold.fg(style::del()),
                        "Stashes" => bold.fg(style::stash()),
                        _ => bold,
                    };
                    // older ones are read when the list is scrolled to its end
                    let more = *t == "History" && self.file_log.as_ref().is_some_and(|l| l.more);
                    // the lists are cut at 30 and 300: those counts would not be the number of commits
                    let count = match *t {
                        // "Commits" are the pushed ones of the newest 30: not a number worth showing
                        "Commits" => String::new(),
                        // not all of them are read yet
                        "To pull" | "Not pushed" if *n >= self.commit_limit => String::new(),
                        _ if more => format!("{n}+"),
                        _ => n.to_string(),
                    };
                    let title = match &self.file_log {
                        Some(l) if *t == "History" => format!(" History of {}{} ", l.rel.rsplit('/').next().unwrap_or(&l.rel), if l.dir { "/" } else { "" }),
                        _ => format!(" {t} "),
                    };
                    // the count says what it counts, where the heading does not ("Stashes" and "Files" do)
                    let unit = match *t {
                        "Conflicts" | "Staged" | "Changes" => "file",
                        "To pull" | "Not pushed" | "History" => "commit",
                        _ => "",
                    };
                    let with_unit = match unit {
                        "" => count.clone(),
                        _ if count.is_empty() => String::new(),
                        u if more => format!("{count} {u}s"),
                        u => crate::plural(*n, u),
                    };
                    // a narrow pane has room for the number only
                    let count = if title.chars().count() + with_unit.chars().count() < r.width as usize { with_unit } else { count };
                    let room = (r.width as usize).saturating_sub(count.chars().count() + 1);
                    let mut spans = style::fit(vec![Span::styled(title, color)], room);
                    spans.push(Span::styled(count, style::chrome()));
                    Line::from(spans).render(r, buf);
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
                    // the indent, the status letter and the name
                    let name_w = 4 + unicode_width::UnicodeWidthStr::width(name.as_str());
                    let left = vec![
                        indent(),
                        Span::styled(format!("{} ", file.status), Style::new().fg(style::status(file.status))),
                        Span::styled(name, if read { style::chrome().patch(st) } else { st }),
                        Span::styled(if dir.is_empty() { String::new() } else { format!("  {dir}") }, style::chrome()),
                    ];
                    let tint = |c| if read { style::chrome() } else { Style::new().fg(c) };
                    let mut counts = vec![];
                    if file.binary {
                        counts.push(Span::styled("binary", style::chrome()));
                    }
                    if file.added > 0 {
                        counts.push(Span::styled(format!("+{}", file.added), tint(style::add())));
                    }
                    if file.removed > 0 {
                        counts.push(Span::styled(format!(" −{}", file.removed), tint(style::del())));
                    }
                    // a button to stage or unstage, on the row the keys or the mouse are on.
                    // It is a word: + and − on this row are the lines added and removed
                    let button = match file.section {
                        _ if !cursor && self.git_hover != Some(y) => "",
                        Section::Staged => "[unstage]",
                        Section::Conflicts => "[mark resolved]",
                        Section::Commit => "",
                        Section::Changes => "[stage]",
                    };
                    counts.push(Span::raw("  "));
                    let wide = |spans: &[Span]| spans.iter().map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref())).sum::<usize>();
                    let bw = button.chars().count() as u16;
                    // where the name, the button and the counts do not all fit, the counts go:
                    // the diff's header has them too
                    if !button.is_empty() && name_w + 1 + bw as usize + 1 + wide(&counts) > r.width as usize {
                        counts.clear();
                        counts.push(Span::raw("  "));
                    }
                    let mut right = vec![];
                    if !button.is_empty() {
                        // left of the counts, which stay in their column
                        let rw = wide(&counts);
                        let at = Rect { x: (r.x + r.width).saturating_sub(rw as u16 + 1 + bw).max(r.x), width: bw, ..r };
                        // lit while the mouse is on the button itself
                        let on = self.over(at);
                        right.push(Span::styled(button, if on { st.add_modifier(Modifier::REVERSED) } else { st.patch(style::chrome()) }));
                        right.push(Span::raw(" "));
                        buttons.push(at);
                    }
                    right.extend(counts);
                    draw(buf, st, left, right);
                }
                GitRow::Stash(i) => {
                    let stash = &self.stashes[*i];
                    let here = shown_stash.as_deref() == Some(stash.hash.as_str());
                    let st = fill(here);
                    let left = vec![indent(), Span::styled("≡ ", Style::new().fg(style::stash())), Span::styled(stash.name.clone(), st)];
                    draw(buf, st, left, vec![Span::styled(format!("{}  ", git::age(stash.time)), style::chrome())]);
                }
                GitRow::Commit(i) => {
                    let c = &self.pane_commits()[*i];
                    // a row with no hash heads a file's history: what is not committed
                    let here = if c.hash.is_empty() { self.args.first().is_some_and(|a| a == "HEAD") } else { shown_commit.as_deref() == Some(c.hash.as_str()) };
                    let st = fill(here);
                    // the arrows and colours of the Push and Pull buttons: ↑ is a commit to push, ↓ one to pull
                    let dot = match (c.hash.is_empty(), c.unpushed, c.incoming) {
                        (true, ..) => Span::styled("◌ ", Style::new().fg(style::changed())),
                        (_, true, _) => Span::styled("↑ ", Style::new().fg(style::changed())),
                        (_, _, true) => Span::styled("↓ ", Style::new().fg(style::remote())),
                        _ => Span::styled("○ ", style::chrome()),
                    };
                    let (scope, rest) = c.subject.split_at(scope_len(&c.subject));
                    let left = vec![indent(), dot, Span::styled(scope.to_string(), Style::new().fg(style::remote())), Span::styled(rest.to_string(), st)];
                    // in a file's history: the lines each commit added and removed, when there is room
                    let mut right = vec![];
                    if self.file_log.is_some() && r.width >= 34 {
                        if c.added > 0 {
                            right.push(Span::styled(format!("+{}", c.added), Style::new().fg(style::add())));
                        }
                        if c.removed > 0 {
                            right.push(Span::styled(format!(" −{}", c.removed), Style::new().fg(style::del())));
                        }
                        right.push(Span::raw(" "));
                    }
                    right.push(Span::styled(format!("{:>3}  ", git::age(c.time)), style::chrome()));
                    draw(buf, st, left, right);
                }
            }
        }
        self.stage_buttons = buttons;
        // a lighter background under the mouse where a click opens something
        if self.over(self.commit_box) {
            style::hover(buf, self.commit_box);
        }
        if let Some((_, my)) = self.mouse.filter(|_| self.over(list)) {
            let i = self.git_scroll + (my - list.y) as usize;
            if matches!(self.git_rows.get(i), Some(GitRow::File(_) | GitRow::Stash(_) | GitRow::Commit(_) | GitRow::More)) {
                style::hover(buf, Rect { y: my, height: 1, ..list });
            }
        }
        // push and pull buttons at the bottom, when there is a remote to use them on
        if !self.state.remote {
            (self.push_button, self.pull_button) = (Rect::default(), Rect::default());
            return;
        }
        // each count says it counts commits; a narrow pane has room for the numbers only
        let labels = |unit: bool| {
            let count = |n: u32| match (n, unit) {
                (0, _) => String::new(),
                (n, true) => format!(" {}", crate::plural(n as usize, "commit")),
                (n, false) => format!(" {n}"),
            };
            let push = if self.state.upstream { format!("↑ Push{}", count(self.state.ahead)) } else { "↑ Publish".to_string() };
            (push, format!("↓ Pull{}", count(self.state.behind)))
        };
        let (push, pull) = labels(true);
        let (push, pull) = if push.chars().count() + pull.chars().count() + 3 <= footer.width as usize { (push, pull) } else { labels(false) };
        let push_st = if self.state.ahead > 0 || !self.state.upstream { bold.fg(style::changed()) } else { style::chrome() };
        let pull_st = if self.state.behind > 0 { bold.fg(style::remote()) } else { style::chrome() };
        self.push_button = Rect { x: footer.x + 1, width: push.chars().count() as u16, ..footer };
        self.pull_button = Rect { x: footer.x + 3 + push.chars().count() as u16, width: pull.chars().count() as u16, ..footer };
        Line::from(vec![Span::raw(" "), Span::styled(push, push_st), Span::raw("  "), Span::styled(pull, pull_st)]).render(footer, buf);
        for button in [self.push_button, self.pull_button] {
            if self.over(button) {
                style::hover(buf, button);
            }
        }
    }

    /// Draws the selected commit's message at the bottom of `list`: the
    /// subject, who and when, then the body. Returns the rows it took, at
    /// most two fifths of the list.
    fn draw_details(&self, list: Rect, buf: &mut Buffer) -> u16 {
        let d = &self.details;
        let w = (list.width as usize).saturating_sub(2).max(1);
        let short: String = d.hash.chars().take(7).collect();
        let mut lines: Vec<Line> = textwrap::wrap(&d.subject, w).into_iter().map(|l| Line::styled(format!(" {l}"), style::focus())).collect();
        lines.extend(textwrap::wrap(&format!("{}  {short}", d.who), w).into_iter().map(|l| Line::styled(format!(" {l}"), style::chrome())));
        if !d.body.is_empty() {
            lines.push(Line::default());
        }
        for l in &joined(&d.body) {
            // an empty line stays one: wrapping it would give none
            lines.extend(if l.is_empty() { vec![Line::default()] } else { textwrap::wrap(l, w).into_iter().map(|l| Line::raw(format!(" {l}"))).collect() });
        }
        let room = (list.height * 2 / 5).saturating_sub(1) as usize;
        if room < 2 {
            return 0;
        }
        // what does not fit ends in …
        if lines.len() > room {
            lines.truncate(room);
            lines[room - 1] = Line::styled(" …", style::chrome());
            // no empty line right above the …
            if lines[room - 2].width() == 0 {
                lines.remove(room - 2);
            }
        }
        let top = list.y + list.height - lines.len() as u16 - 1;
        Line::styled("─".repeat(list.width as usize), style::chrome()).render(Rect { y: top, height: 1, ..list }, buf);
        for (i, l) in lines.iter().enumerate() {
            l.render(Rect { y: top + 1 + i as u16, height: 1, ..list }, buf);
        }
        lines.len() as u16 + 1
    }

    /// Reads the next older commits into the pane's list, when scrolling or
    /// the keys brought its end into view, or with `now`, after a click on
    /// the row that says there are more. Nothing is read before that.
    fn more_commits(&mut self, now: bool) {
        if !now && self.git_scroll + self.git_list.height as usize + 5 < self.git_rows.len() && self.git_sel + 5 < self.git_rows.len() {
            return;
        }
        if let Some(log) = self.file_log.as_mut() {
            if log.more {
                let have = log.commits.iter().filter(|c| !c.hash.is_empty()).count();
                let page = git::file_log(&log.rel, log.dir, self.state.remote, have, git::PAGE);
                log.more = page.len() == git::PAGE;
                log.commits.extend(page);
            }
            return;
        }
        let have = self.recent.iter().filter(|c| !c.incoming).count();
        // fewer than were asked for: the list has them all
        if have >= self.commit_limit {
            self.recent.extend(git::older(self.state.remote, have, git::PAGE));
            self.commit_limit = have + git::PAGE;
        }
    }

    /// Enter in the git pane: show a file in the diff, or open a stash or a commit.
    fn git_open(&mut self) -> Result<()> {
        match self.git_rows.get(self.git_sel).cloned() {
            Some(GitRow::File(f)) => {
                self.diff.goto_file(f);
                self.focus = Focus::Diff;
            }
            Some(GitRow::Stash(i)) => self.act(Act::ShowStash(self.stashes[i].id.clone()))?,
            // a commit of a file's history is on screen already: enter moves the keys to it
            Some(GitRow::Commit(_)) if self.file_log.is_some() => {
                self.preview_file_log()?;
                self.focus = Focus::Diff;
            }
            Some(GitRow::Commit(i)) => self.act(Act::ShowCommit(self.recent[i].hash.clone()))?,
            _ => {}
        }
        Ok(())
    }

    /// The menu of the stash or commit selected in the git pane.
    fn git_more(&mut self, i: usize) -> Result<()> {
        match self.git_rows.get(i).cloned() {
            Some(GitRow::Stash(s)) => self.act(Act::StashMenu(self.stashes[s].id.clone())),
            Some(GitRow::Commit(c)) => {
                let c = self.pane_commits()[c].clone();
                let Some(log) = &self.file_log else { return self.act(Act::CommitMenu(c.hash)) };
                // what is not committed has no commit to act on
                if c.hash.is_empty() {
                    return Ok(());
                }
                // in a file's history: what can be done with this version of the file, then with the commit
                let short: String = c.hash.chars().take(7).collect();
                let name = log.rel.rsplit('/').next().unwrap_or(&log.rel).to_string();
                let mut paths = vec![c.path.clone()];
                if c.path != log.rel {
                    paths.push(log.rel.clone());
                }
                let mut items = vec![crate::picker::item(format!("Changes to {name} since {short}"), "", Act::SinceCommit(c.hash.clone(), paths))];
                if !log.dir {
                    items.push(crate::picker::item(format!("Restore {name} as it was in {short}"), "", Act::RestoreFile(c.hash.clone(), c.path.clone(), log.rel.clone())));
                }
                items.extend(actions::commit_items(&c.hash));
                self.picker = Some(Picker::new(short, items));
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Whether the diff shows what is new since the user read each file.
    pub fn is_review(&self) -> bool {
        !self.args.is_empty() && self.review.as_ref() == Some(&self.args)
    }

    /// Runs `change`, which can fold or unfold files. A file folded in the working tree counts as
    /// read in the version on screen, and one unfolded does not.
    pub fn folding(&mut self, change: impl FnOnce(&mut crate::diff::Diff)) -> Result<()> {
        // in another commit a fold is only a fold
        if !self.args.is_empty() && !self.is_review() {
            change(&mut self.diff);
            return Ok(());
        }
        let (before, _) = self.diff.files_read();
        change(&mut self.diff);
        let (after, _) = self.diff.files_read();
        let (mut now, not): (Vec<String>, Vec<String>) = (after.difference(&before).cloned().collect(), before.difference(&after).cloned().collect());
        if now.is_empty() && not.is_empty() {
            return Ok(());
        }
        // written after the diff was loaded: what is on disk is not what was on screen
        let newer = |p: &String| std::fs::symlink_metadata(p).and_then(|m| m.modified()).is_ok_and(|t| t >= self.loaded_at);
        let late: Vec<String> = now.iter().filter(|p| newer(p)).cloned().collect();
        now.retain(|p| !late.contains(p));
        self.read.mark(&now)?;
        self.read.unmark(&not)?;
        if !late.is_empty() {
            self.diff.folded.retain(|(_, p), _| !late.contains(p));
            self.reload()?;
            self.toast(format!("{} changed while you read it: this is how it is now", late[0]), false);
        }
        self.name_changed();
        Ok(())
    }

    /// Tells the diff which files were read before and changed since.
    pub fn name_changed(&mut self) {
        let (read, _) = self.diff.files_read();
        self.diff.changed_since = if self.args.is_empty() || self.is_review() {
            self.diff.files.iter().map(|f| &f.path).filter(|p| self.read.has(p) && !read.contains(*p)).cloned().collect()
        } else {
            Default::default()
        };
    }

    /// The file under the cursor is read: fold it and go to the next one that is not.
    pub fn read_next(&mut self) -> Result<()> {
        if self.focus == Focus::Git && !self.git_target() {
            return Ok(());
        }
        if self.diff.files.is_empty() {
            return Ok(());
        }
        let f = self.diff.current_file();
        self.diff.anchor = None;
        self.diff.visual = false;
        self.folding(|d| {
            if !d.is_folded(f) {
                d.fold(f, true);
            }
        })?;
        match self.diff.next_unread(f.min(self.diff.files.len().max(1) - 1)) {
            Some(next) => self.diff.goto_file(next),
            None => {
                let n = self.diff.files_read().1;
                self.toast(if n == 1 { "The file is read".to_string() } else { format!("All {n} files are read") }, false);
            }
        }
        self.pane_follows_diff();
        Ok(())
    }

    /// Puts the diff cursor on the file selected in the git pane, so stage
    /// and discard act on it.
    /// With the keys in the git pane on a file, the filled row follows the diff
    /// when it moves to another file, so one row says which file is shown.
    fn pane_follows_diff(&mut self) {
        if self.focus != Focus::Git || !matches!(self.git_rows.get(self.git_sel), Some(GitRow::File(_))) {
            return;
        }
        let cur = self.diff.current_file();
        if let Some(i) = self.git_rows.iter().position(|r| matches!(r, GitRow::File(f) if *f == cur)) {
            self.git_sel = i;
        }
    }

    pub fn git_target(&mut self) -> bool {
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
                        // the filled row of a file is the file the diff shows
                        s.git_target();
                        // in a file's history the diff follows the selected commit
                        s.pane_preview = s.file_log.is_some();
                        return;
                    }
                }
            };
            match k.code {
                KeyCode::Down | KeyCode::Char('j') => return {
                    let _: () = step(self, 1);
                    self.more_commits(false);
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
            // keys from other programs, such as ctrl+s to save or ctrl+u to scroll, change nothing here
            KeyCode::Char('s' | 'a' | 'd' | 'e' | 'u' | 'v' | 'y') if ctrl => return Ok(()),
            KeyCode::Char('y') => Act::Copy,
            KeyCode::Char('v') => Act::Mark,
            // ctrl+z undoes on every tab; u is the same key without the modifier
            KeyCode::Char('z') if ctrl => Act::Undo,
            KeyCode::Char('u') => Act::Undo,
            KeyCode::Char('/') => Act::Find,
            KeyCode::Char('n' | 'N') => {
                let t = self.find_text.clone();
                self.diff.search(&t, k.code == KeyCode::Char('N'));
                self.pane_follows_diff();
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
            KeyCode::Char('f') if !ctrl => Act::ReadNext,
            KeyCode::Char('w') if !ctrl => Act::ToggleWrap,
            KeyCode::Char('+') => Act::Around(true),
            KeyCode::Char('-') => Act::Around(false),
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
                self.pane_follows_diff();
                return Ok(());
            }
        };
        self.act(act)
    }

    pub fn changes_mouse(&mut self, m: MouseEvent) -> Result<()> {
        let inside = |r: Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        // the bar the mouse is on: right of the git pane, or where the diff's old and new sides meet
        let bar = if self.files_area.width > 0 && m.column == self.files_area.x + self.files_area.width && inside(Rect { width: self.files_area.width + 1, ..self.files_area }) {
            Drag::Sidebar
        } else if self.diff.shown() == crate::diff::Mode::Split && inside(self.diff_area) && m.column == self.diff_area.x + self.diff.half() {
            Drag::DiffSplit
        } else {
            Drag::None
        };
        match m.kind {
            MouseEventKind::Moved => {
                self.bar_hot = bar;
                self.git_hover = inside(self.git_list).then(|| self.git_scroll + (m.row - self.git_list.y) as usize);
                self.diff.hover = None;
                if inside(self.diff_area)
                    && let Some(i) = self.diff.row_at(m.row - self.diff_area.y) {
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
            MouseEventKind::ScrollRight if inside(self.diff_area) && !self.diff.wrap => self.diff.left = (self.diff.left + 6).min(self.diff.longest().saturating_sub(20)),
            MouseEventKind::ScrollLeft if inside(self.diff_area) => self.diff.left = self.diff.left.saturating_sub(6),
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if inside(self.diff_area) => {
                self.diff.scroll_by(if matches!(m.kind, MouseEventKind::ScrollDown) { 3 } else { -3 });
                self.pane_follows_diff();
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if inside(self.git_list) => {
                let down = matches!(m.kind, MouseEventKind::ScrollDown);
                let max = self.git_rows.len().saturating_sub(self.git_list.height as usize);
                self.git_scroll = if down { (self.git_scroll + 3).min(max) } else { self.git_scroll.saturating_sub(3) };
                self.git_sel = self.git_sel.clamp(self.git_scroll, self.git_scroll + self.git_list.height as usize - 1);
                if down {
                    self.more_commits(false);
                }
            }
            // a scrollbar: a press or a drag puts that part of the list in the middle
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left)
                if self.drag == Drag::DiffBar || (inside(self.diff_bar) && self.drag == Drag::None && matches!(m.kind, MouseEventKind::Down(_))) =>
            {
                self.drag = Drag::DiffBar;
                let top = style::scrollbar_top(m.row.saturating_sub(self.diff_bar.y) as usize, self.diff.height, self.diff.row_count());
                self.diff.scroll_by(top as isize - self.diff.scroll as isize);
                self.pane_follows_diff();
            }
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left)
                if self.drag == Drag::PaneBar || (inside(self.pane_bar) && self.drag == Drag::None && matches!(m.kind, MouseEventKind::Down(_))) =>
            {
                self.drag = Drag::PaneBar;
                let h = self.git_list.height as usize;
                self.git_scroll = style::scrollbar_top(m.row.saturating_sub(self.pane_bar.y) as usize, h, self.git_rows.len());
                self.git_sel = self.git_sel.clamp(self.git_scroll, self.git_scroll + h.max(1) - 1);
                self.more_commits(false);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if bar != Drag::None {
                    self.drag = bar;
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
                    if self.git_rows.get(i) == Some(&GitRow::More) {
                        self.more_commits(true);
                    }
                    if !matches!(self.git_rows.get(i), Some(GitRow::File(_) | GitRow::Stash(_) | GitRow::Commit(_))) {
                        return Ok(());
                    }
                    self.git_sel = i;
                    // the selection stays on this row's commit when opening it puts other rows above
                    self.git_key = self.git_key_at(&self.git_rows, i).map(|k| (i, k));
                    // the button on the row stages or unstages
                    let on_button = self.stage_buttons.iter().any(|b| b.contains((m.column, m.row).into()));
                    if let Some(GitRow::File(f)) = self.git_rows.get(i).cloned() {
                        self.diff.goto_file(f);
                        if on_button {
                            self.act(Act::StageFile)?;
                        }
                    } else if self.file_log.is_some() && matches!(self.git_rows.get(i), Some(GitRow::Commit(_))) {
                        // a click in a file's history shows that commit and keeps the keys in the list
                        self.pane_preview = true;
                    } else {
                        self.git_open()?;
                    }
                } else if inside(self.diff_area) {
                    self.focus = Focus::Diff;
                    let i = self.diff.scroll + (m.row - self.diff_area.y) as usize;
                    // the buttons: a note on this line, or more lines around this hunk
                    if let Some((x, name, left)) = self.diff.button_at(i) {
                        let col = m.column - self.diff_area.x;
                        if col >= x && col < x + name.len() as u16 {
                            self.diff.anchor = None;
                            self.diff.select_row(m.row - self.diff_area.y);
                            self.left = left;
                            if name == crate::diff::MORE_BUTTON {
                                return self.act(Act::Around(true));
                            }
                            self.start_note();
                            return Ok(());
                        }
                    }
                    self.left = m.column < self.diff_area.x + self.diff.half();
                    let (row, col) = (m.row - self.diff_area.y, m.column - self.diff_area.x);
                    self.folding(|d| d.click(row, col))?;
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
                // the pane keeps the 16 columns it needs to show, and the diff its 40
                let total = self.diff_area.right().saturating_sub(self.files_area.x).max(1) as u32;
                let x = (m.column.saturating_sub(self.files_area.x) as u32).clamp(16, total.saturating_sub(41).max(16));
                // rounded up, so the bar is on the mouse's column
                self.sidebar_w = (x * 1000).div_ceil(total).min(700) as u16;
            }
            MouseEventKind::Drag(MouseButton::Left) if self.drag == Drag::DiffSplit => {
                let x = m.column.saturating_sub(self.diff_area.x) as u32;
                self.diff_split = (x * 1000 / self.diff_area.width.max(1) as u32).clamp(150, 850) as u16;
            }
            MouseEventKind::Up(_) => {
                self.drag = Drag::None;
                self.bar_hot = bar;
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

/// The lines of a commit message, with a list item that was wrapped at a fixed
/// width in one piece: the pane wraps it again at its own width.
fn joined(body: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut item = false;
    for l in body {
        let (text, indent) = (l.trim_start(), l.len() - l.trim_start().len());
        let bullet = ["- ", "* "].iter().any(|b| text.starts_with(b));
        if item && indent >= 2 && !bullet && !text.is_empty() {
            let last = out.last_mut().unwrap();
            last.push(' ');
            last.push_str(text);
            continue;
        }
        item = bullet;
        out.push(l.clone());
    }
    out
}

/// The length of the "scope: " a commit subject starts with, as in
/// "diff: fold read files" or "fix(parser): keep the last line". 0 without one.
fn scope_len(subject: &str) -> usize {
    match subject.split_once(": ") {
        Some((head, _)) if head.len() <= 24 && !head.contains(char::is_whitespace) => head.len() + 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_wrapped_list_item_is_one_line_and_other_lines_stay() {
        let body: Vec<String> = ["- first item that", "  goes on", "- second", "", "Text", "  indented"].map(String::from).to_vec();
        assert_eq!(super::joined(&body), ["- first item that goes on", "- second", "", "Text", "  indented"]);
    }
}
