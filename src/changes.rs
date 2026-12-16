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
    Commit(String, String),
    Gap,
}

impl App {
    /// The rows under the commit box: files by section, then recent commits.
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
        rows.push(GitRow::Heading("Commits", self.recent.len()));
        rows.extend(self.recent.iter().map(|(h, s)| GitRow::Commit(h.clone(), s.clone())));
        self.git_rows = rows;
        self.git_sel = self.git_sel.min(self.git_rows.len().saturating_sub(1));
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
        if let [base, stash] = self.args.as_slice()
            && base.starts_with("stash@") {
                return stash.clone();
            }
        self.args.join(" ")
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
                Some(GitRow::Commit(..)) => vec![("enter", "open"), ("→", "more")],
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
        let label = match (self.args.is_empty(), staged) {
            (false, _) => "Back to working tree: alt+home".to_string(),
            (true, 0) if self.state.changed > 0 => "Commit all changes: C".to_string(),
            (true, 0) => "Nothing to commit".to_string(),
            (true, n) => format!("Commit {n} staged: C"),
        };
        let block = Block::bordered().border_style(style::chrome());
        let inner = block.inner(boxr);
        block.render(boxr, buf);
        Line::styled(label, style::chrome()).render(inner, buf);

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
        for (y, row) in self.git_rows.iter().enumerate().skip(self.git_scroll).take(h) {
            let r = Rect { y: list.y + (y - self.git_scroll) as u16, height: 1, ..list };
            let cursor = focused && y == self.git_sel;
            match row {
                GitRow::Gap => {}
                GitRow::Heading(t, n) => {
                    Line::from(vec![Span::styled(format!(" {t} "), style::focus()), Span::styled(n.to_string(), style::chrome())]).render(r, buf);
                }
                GitRow::File(i) => {
                    let file = &self.diff.files[*i];
                    let here = *i == current && !self.diff.files.is_empty();
                    let st = if cursor { style::selected() } else if here { Style::new().bg(style::SEL) } else { Style::new() };
                    buf.set_style(r, st);
                    let name = file.path.rsplit('/').next().unwrap_or(&file.path).to_string();
                    let dir = file.path.strip_suffix(&name).unwrap_or("").trim_end_matches('/').to_string();
                    Line::from(vec![
                        Span::raw("  "),
                        Span::styled(format!("{} ", file.status), Style::new().fg(style::status(file.status))),
                        Span::styled(name, st),
                        Span::styled(if dir.is_empty() { String::new() } else { format!("  {dir}") }, style::chrome()),
                    ])
                    .render(r, buf);
                    // a button to stage or unstage, as in an editor's git view
                    let button = match file.section {
                        Section::Staged => "−",
                        Section::Commit => "",
                        _ => "+",
                    };
                    Line::styled(format!("{button} "), style::chrome().patch(st)).right_aligned().render(r, buf);
                }
                GitRow::Commit(hash, subject) => {
                    let here = shown_commit.as_deref() == Some(hash.as_str());
                    let st = if cursor { style::selected() } else if here { Style::new().bg(style::SEL) } else { Style::new() };
                    buf.set_style(r, st);
                    Line::from(vec![Span::styled(format!("  {} ", &hash[..7.min(hash.len())]), style::chrome().patch(st)), Span::styled(subject.clone(), st)]).render(r, buf);
                }
            }
        }
        // push and pull buttons at the bottom
        let mut push = format!("↑ Push{}", if self.state.ahead > 0 { format!(" {}", self.state.ahead) } else { String::new() });
        if !self.state.upstream {
            push = "↑ Publish".into();
        }
        let pull = format!("↓ Pull{}", if self.state.behind > 0 { format!(" {}", self.state.behind) } else { String::new() });
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let push_st = if self.state.ahead > 0 || !self.state.upstream { bold } else { style::chrome() };
        let pull_st = if self.state.behind > 0 { bold } else { style::chrome() };
        self.push_button = Rect { x: footer.x + 1, width: push.chars().count() as u16, ..footer };
        self.pull_button = Rect { x: footer.x + 3 + push.chars().count() as u16, width: pull.chars().count() as u16, ..footer };
        Line::from(vec![Span::raw(" "), Span::styled(push, push_st), Span::raw("  "), Span::styled(pull, pull_st)]).render(footer, buf);
    }

    /// Enter in the git pane: show a file in the diff, or open a commit.
    fn git_open(&mut self) -> Result<()> {
        match self.git_rows.get(self.git_sel).cloned() {
            Some(GitRow::File(f)) => {
                self.diff.goto_file(f);
                self.focus = Focus::Diff;
            }
            Some(GitRow::Commit(h, _)) => self.act(Act::ShowCommit(h))?,
            _ => {}
        }
        Ok(())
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
                    if matches!(s.git_rows[i as usize], GitRow::File(_) | GitRow::Commit(..)) {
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
                KeyCode::Enter | KeyCode::Right if !matches!(self.git_rows.get(self.git_sel), Some(GitRow::Commit(..))) || k.code == KeyCode::Enter => {
                    return self.git_open()
                }
                KeyCode::Right => {
                    if let Some(GitRow::Commit(h, _)) = self.git_rows.get(self.git_sel).cloned() {
                        return self.act(Act::CommitMenu(h));
                    }
                }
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
                    self.act(Act::Commit)?;
                } else if inside(self.push_button) {
                    self.act(Act::Push)?;
                } else if inside(self.pull_button) {
                    self.act(Act::Pull)?;
                } else if inside(self.git_list) {
                    self.focus = Focus::Git;
                    let i = self.git_scroll + (m.row - self.git_list.y) as usize;
                    if !matches!(self.git_rows.get(i), Some(GitRow::File(_) | GitRow::Commit(..))) {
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
                    Some(GitRow::Commit(h, _)) => {
                        self.git_sel = i;
                        self.act(Act::CommitMenu(h))?;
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
