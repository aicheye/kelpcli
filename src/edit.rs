//! The Edit tab: a text editor with the keys of a desktop editor (ctrl+s,
//! ctrl+z, shift+arrows), syntax colours, find and mouse selection.
//! ratatui-textarea keeps the text, cursor, selection and undo history.
use crate::style;
use crate::syntax::Highlighter;
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui_textarea::{CursorMove, TextArea};
use std::path::PathBuf;

const TAB: usize = 4;
/// selected text; one step lighter than the cursor line
const SELECTION: Color = Color::Indexed(239);

pub struct Editor {
    pub path: PathBuf,
    /// typing inserts text; otherwise keys are commands, as in vim
    pub insert: bool,
    /// the first key of a two-key command: dd, yy, gg
    pub pending: Option<char>,
    /// v was pressed: moves extend the selection
    pub visual: bool,
    pub ta: TextArea<'static>,
    /// the text as last saved, to tell whether there are unsaved changes
    saved: Vec<String>,
    crlf: bool,
    final_newline: bool,
    /// first shown row and column
    top: usize,
    left: usize,
    colours: crate::syntax::Incremental,
    /// the file as staged in git, for the change marks; None outside git
    base: Option<Vec<String>>,
    mark: Vec<u8>,
    marked: Vec<String>,
    /// the file's time on disk when read or saved
    mtime: Option<std::time::SystemTime>,
    pub area: Rect,
    gutter: u16,
    dragging: bool,
    /// whether the view keeps the cursor in sight; the wheel turns this
    /// off, and the cursor moving turns it on again
    follow: bool,
    /// the cursor at the last draw, to see that it moved
    seen: (usize, usize),
    last_click: Option<(std::time::Instant, u16, u16)>,
    /// undo steps, each a burst of typing or one other edit, as in desktop editors
    past: Vec<Snap>,
    future: Vec<Snap>,
    last_kind: u8,
    last_at: std::time::Instant,
}

#[derive(Clone)]
struct Snap {
    lines: Vec<String>,
    cursor: (usize, usize),
}

/// Screen column of char `c` in `line`, with tabs as four columns.
fn col_of(line: &str, c: usize) -> usize {
    line.chars().take(c).map(|ch| if ch == '\t' { TAB } else { 1 }).sum()
}

/// The char at screen column `x` of `line`.
fn char_at(line: &str, x: usize) -> usize {
    let mut col = 0;
    for (i, ch) in line.chars().enumerate() {
        let w = if ch == '\t' { TAB } else { 1 };
        if col + w > x {
            return i;
        }
        col += w;
    }
    line.chars().count()
}

impl Editor {
    pub fn open(path: PathBuf) -> Result<Self> {
        // a file that does not exist yet opens empty and is made on save
        let bytes = if path.exists() { std::fs::read(&path)? } else { vec![] };
        if bytes.contains(&0) {
            anyhow::bail!("{} is a binary file", path.display());
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let crlf = text.contains("\r\n");
        let final_newline = text.ends_with('\n') || text.is_empty();
        let lines: Vec<String> = text.lines().map(String::from).collect();
        let mut ta = TextArea::new(if lines.is_empty() { vec![String::new()] } else { lines });
        ta.set_max_histories(1000);
        // a file indented with tabs keeps tabs
        let tabs = ta.lines().iter().filter(|l| l.starts_with('\t')).count();
        let spaces = ta.lines().iter().filter(|l| l.starts_with("  ")).count();
        ta.set_hard_tab_indent(tabs > spaces);
        ta.set_tab_length(TAB as u8);
        let saved = ta.lines().to_vec();
        Ok(Editor {
            insert: false,
            pending: None,
            visual: false,
            path: path.clone(),
            ta,
            saved,
            crlf,
            final_newline,
            top: 0,
            left: 0,
            colours: Default::default(),
            base: git_base(&path),
            mark: vec![],
            marked: vec![],
            mtime: std::fs::metadata(&path).and_then(|m| m.modified()).ok(),
            area: Rect::default(),
            gutter: 0,
            dragging: false,
            follow: true,
            seen: (0, 0),
            last_click: None,
            past: vec![],
            future: vec![],
            last_kind: 0,
            last_at: std::time::Instant::now(),
        })
    }

    pub fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    pub fn dirty(&self) -> bool {
        self.ta.lines() != self.saved.as_slice()
    }

    pub fn save(&mut self) -> Result<()> {
        let nl = if self.crlf { "\r\n" } else { "\n" };
        let mut text = self.ta.lines().join(nl);
        if self.final_newline {
            text.push_str(nl);
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.path, text)?;
        self.saved = self.ta.lines().to_vec();
        self.base = git_base(&self.path);
        self.marked.clear();
        self.mtime = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        Ok(())
    }

    /// Reads the file again when another program changed it and there are
    /// no unsaved edits here. Returns whether it did.
    pub fn reload_if_changed(&mut self) -> bool {
        let now = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if now == self.mtime || self.dirty() {
            return false;
        }
        let Ok(mut fresh) = Editor::open(self.path.clone()) else { return false };
        let c = self.ta.cursor();
        fresh.ta.move_cursor(CursorMove::Jump(c.0 as u16, c.1 as u16));
        fresh.top = self.top;
        *self = fresh;
        true
    }

    pub fn goto_line(&mut self, line: usize) {
        self.ta.cancel_selection();
        self.ta.move_cursor(CursorMove::Jump(line.saturating_sub(1).min(u16::MAX as usize) as u16, 0));
        let h = self.area.height.max(1) as usize;
        self.top = self.ta.cursor().0.saturating_sub(h / 3);
    }

    /// Moves the cursor, extending the selection when shift is held.
    pub fn go(&mut self, m: CursorMove, shift: bool) {
        if shift && !self.ta.is_selecting() {
            self.ta.start_selection();
        } else if !shift && self.ta.is_selecting() {
            self.ta.cancel_selection();
        }
        self.ta.move_cursor(m);
    }

    fn selected_text(&mut self) -> Option<String> {
        let ((r1, c1), (r2, c2)) = self.ta.selection_range()?;
        let lines = self.ta.lines();
        let mut out = String::new();
        for (r, l) in lines.iter().enumerate().take(r2 + 1).skip(r1) {
            let a = if r == r1 { c1 } else { 0 };
            let b = if r == r2 { c2 } else { l.chars().count() };
            out.extend(l.chars().skip(a).take(b.saturating_sub(a)));
            if r != r2 {
                out.push('\n');
            }
        }
        Some(out)
    }

    /// Copies the selection, or the whole line when nothing is selected,
    /// as desktop editors do. Returns the text for the system clipboard.
    pub fn copy(&mut self, cut: bool) -> Option<String> {
        let before = self.snap();
        let t = self.copy_inner(cut);
        self.record(before, 3, false);
        t
    }

    fn copy_inner(&mut self, cut: bool) -> Option<String> {
        if !self.ta.is_selecting() || self.ta.selection_range().is_some_and(|(a, b)| a == b) {
            self.ta.cancel_selection();
            self.ta.move_cursor(CursorMove::Head);
            self.ta.start_selection();
            let last = self.ta.cursor().0 + 1 == self.ta.lines().len();
            self.ta.move_cursor(if last { CursorMove::End } else { CursorMove::Down });
            if !last {
                self.ta.move_cursor(CursorMove::Head);
            }
        }
        let text = self.selected_text();
        if cut {
            self.ta.cut();
        } else {
            self.ta.copy();
            self.ta.cancel_selection();
        }
        text
    }

    pub fn paste_text(&mut self, text: &str) {
        let before = self.snap();
        self.paste_inner(text);
        self.record(before, 3, false);
    }

    fn paste_inner(&mut self, text: &str) {
        if self.ta.is_selecting() {
            self.ta.cut();
        }
        self.ta.insert_str(text.replace("\r\n", "\n"));
    }

    pub fn find(&mut self, pattern: &str, back: bool) -> bool {
        let _ = self.ta.set_search_pattern(regex::escape(pattern));
        if pattern.is_empty() {
            return false;
        }
        let found = if back { self.ta.search_back(false) } else { self.ta.search_forward(true) };
        self.ta.cancel_selection();
        found
    }

    /// Editing keys. Returns false for keys the editor does not use, so the
    /// window can handle them.
    fn snap(&self) -> Snap {
        let c = self.ta.cursor();
        Snap { lines: self.ta.lines().to_vec(), cursor: (c.0, c.1) }
    }

    fn restore(&mut self, s: Snap) {
        let mut ta = TextArea::new(s.lines);
        ta.set_hard_tab_indent(self.ta.hard_tab_indent());
        ta.set_tab_length(TAB as u8);
        ta.set_yank_text(self.ta.yank_text());
        ta.move_cursor(CursorMove::Jump(s.cursor.0 as u16, s.cursor.1 as u16));
        self.ta = ta;
        self.last_kind = 0;
    }

    pub fn undo(&mut self) {
        if let Some(s) = self.past.pop() {
            self.future.push(self.snap());
            self.restore(s);
        }
    }

    pub fn redo(&mut self) {
        if let Some(s) = self.future.pop() {
            self.past.push(self.snap());
            self.restore(s);
        }
    }

    /// Records `before` as an undo step when an edit starts a new step:
    /// another kind of edit, a pause of a second, or a new word.
    fn record(&mut self, before: Snap, kind: u8, space: bool) {
        if self.ta.lines() == before.lines.as_slice() {
            return;
        }
        let new_step = kind != self.last_kind || kind == 3 || space || self.last_at.elapsed().as_millis() > 1000;
        if new_step {
            self.past.push(before);
            if self.past.len() > 500 {
                self.past.remove(0);
            }
        }
        self.future.clear();
        self.last_kind = kind;
        self.last_at = std::time::Instant::now();
    }

    pub fn key(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::Char('z') if ctrl && !shift => return {
                self.undo();
                true
            },
            KeyCode::Char('z' | 'Z' | 'y') if ctrl => return {
                self.redo();
                true
            },
            _ => {}
        }
        let before = self.snap();
        let kind = match k.code {
            KeyCode::Char(_) if !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => 1,
            KeyCode::Backspace | KeyCode::Delete => 2,
            _ => 3,
        };
        let space = matches!(k.code, KeyCode::Char(' ')) && self.last_kind == 1;
        let used = self.key_inner(k);
        self.record(before, kind, space);
        used
    }

    fn key_inner(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let page = self.area.height.max(2) as i32 - 1;
        match k.code {
            KeyCode::Char('a') if ctrl => self.ta.select_all(),
            KeyCode::Char('v') if ctrl => drop(self.ta.paste()),
            KeyCode::Char('d') if ctrl => {
                // duplicate the line
                let ratatui_textarea::DataCursor(r, _) = self.ta.cursor();
                let line = self.ta.lines()[r].clone();
                self.ta.cancel_selection();
                self.ta.move_cursor(CursorMove::End);
                self.ta.insert_newline();
                self.ta.delete_line_by_head();
                self.ta.insert_str(line);
            }
            KeyCode::Left if ctrl => self.go(CursorMove::WordBack, shift),
            KeyCode::Right if ctrl => self.go(CursorMove::WordForward, shift),
            KeyCode::Home if ctrl => self.go(CursorMove::Top, shift),
            KeyCode::End if ctrl => self.go(CursorMove::Bottom, shift),
            KeyCode::Up if alt => self.move_line(-1),
            KeyCode::Down if alt => self.move_line(1),
            KeyCode::Left => self.go(CursorMove::Back, shift),
            KeyCode::Right => self.go(CursorMove::Forward, shift),
            KeyCode::Up => self.go(CursorMove::Up, shift),
            KeyCode::Down => self.go(CursorMove::Down, shift),
            KeyCode::Home => {
                // first press goes to the indent, a second to the line start
                let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
                let indent = self.ta.lines()[r].chars().take_while(|c| c.is_whitespace()).count();
                self.go(CursorMove::Jump(r as u16, if c == indent { 0 } else { indent as u16 }), shift);
            }
            KeyCode::End => self.go(CursorMove::End, shift),
            KeyCode::PageUp | KeyCode::PageDown => {
                let d = if k.code == KeyCode::PageUp { -page } else { page };
                let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
                let to = (r as i32 + d).clamp(0, self.ta.lines().len() as i32 - 1);
                self.top = (self.top as i32 + d).max(0) as usize;
                self.go(CursorMove::Jump(to as u16, c as u16), shift);
            }
            // Ghostty sends ctrl+backspace as ctrl+w
            KeyCode::Backspace if ctrl || alt => drop(self.ta.delete_word()),
            KeyCode::Char('w' | 'h') if ctrl => drop(self.ta.delete_word()),
            KeyCode::Delete if ctrl => drop(self.ta.delete_next_word()),
            KeyCode::Backspace => drop(self.ta.delete_char()),
            KeyCode::Delete => drop(self.ta.delete_next_char()),
            KeyCode::Enter => {
                // keep the indent of the line above
                let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
                let indent: String = self.ta.lines()[r].chars().take_while(|ch| *ch == ' ' || *ch == '\t').take(c).collect();
                if self.ta.is_selecting() {
                    self.ta.cut();
                }
                self.ta.insert_newline();
                self.ta.insert_str(indent);
            }
            KeyCode::Tab => drop(self.ta.insert_tab()),
            KeyCode::BackTab => {
                let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
                let ind = self.ta.indent().len();
                let lead = self.ta.lines()[r].chars().take_while(|ch| *ch == ' ').count().min(ind);
                let lead = if lead == 0 && self.ta.lines()[r].starts_with('\t') { 1 } else { lead };
                self.ta.move_cursor(CursorMove::Head);
                self.ta.delete_str(lead);
                self.ta.move_cursor(CursorMove::Jump(r as u16, c.saturating_sub(lead) as u16));
            }
            KeyCode::Char(c) if !ctrl && !alt || (ctrl && alt) => {
                if self.ta.is_selecting() {
                    self.ta.cut();
                }
                self.ta.insert_char(c);
            }
            _ => return false,
        }
        true
    }

    fn move_line(&mut self, d: i32) {
        let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
        let n = self.ta.lines().len();
        let to = r as i32 + d;
        if to < 0 || to as usize >= n {
            return;
        }
        let mut lines = self.ta.lines().to_vec();
        lines.swap(r, to as usize);
        // rebuild through an edit so undo covers it
        self.ta.cancel_selection();
        self.ta.select_all();
        self.ta.cut();
        self.ta.insert_str(lines.join("\n"));
        self.ta.move_cursor(CursorMove::Jump(to as u16, c as u16));
    }

    pub fn mouse(&mut self, m: MouseEvent) {
        let a = self.area;
        let inside = m.column >= a.x && m.column < a.x + a.width && m.row >= a.y && m.row < a.y + a.height;
        let at = |me: &Self| {
            let r = (me.top + m.row.saturating_sub(a.y) as usize).min(me.ta.lines().len() - 1);
            let x = (m.column.saturating_sub(a.x + me.gutter)) as usize + me.left;
            (r, char_at(&me.ta.lines()[r], x))
        };
        match m.kind {
            MouseEventKind::ScrollDown if inside => {
                // stop at the last line at the bottom of the view
                let max = self.ta.lines().len().saturating_sub(a.height as usize);
                self.top = (self.top + 3).min(max.max(self.top));
                self.follow = false;
            }
            MouseEventKind::ScrollUp if inside => {
                self.top = self.top.saturating_sub(3);
                self.follow = false;
            }
            MouseEventKind::ScrollRight if inside => {
                self.left += 6;
                self.follow = false;
            }
            MouseEventKind::ScrollLeft if inside => {
                self.left = self.left.saturating_sub(6);
                self.follow = false;
            }
            MouseEventKind::Down(MouseButton::Left) if inside => {
                let (r, c) = at(self);
                let double = self.last_click.is_some_and(|(t, x, y)| x == m.column && y == m.row && t.elapsed().as_millis() < 400);
                self.last_click = Some((std::time::Instant::now(), m.column, m.row));
                self.ta.cancel_selection();
                self.ta.move_cursor(CursorMove::Jump(r as u16, c as u16));
                if double {
                    // select the word
                    self.ta.move_cursor(CursorMove::WordBack);
                    let wb = self.ta.cursor();
                    if wb.0 != r {
                        self.ta.move_cursor(CursorMove::Jump(r as u16, 0));
                    }
                    self.ta.start_selection();
                    self.ta.move_cursor(CursorMove::WordEnd);
                    self.ta.move_cursor(CursorMove::Forward);
                    self.last_click = None;
                } else {
                    self.ta.start_selection();
                    self.dragging = true;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                let (r, c) = at(self);
                self.ta.move_cursor(CursorMove::Jump(r as u16, c as u16));
                if m.row < a.y {
                    self.top = self.top.saturating_sub(1);
                } else if m.row >= a.y + a.height {
                    self.top += 1;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.dragging = false;
                if self.ta.selection_range().is_some_and(|(a, b)| a == b) {
                    self.ta.cancel_selection();
                }
            }
            _ => {}
        }
    }

    /// Marks for the gutter from the file as staged in git: 1 added,
    /// 2 changed, 3 lines removed below. Made again only after edits.
    fn marks(&mut self) {
        let Some(base) = &self.base else { return };
        if self.marked == self.ta.lines() {
            return;
        }
        let new = self.ta.lines();
        let mut m = vec![0u8; new.len() + 1];
        for op in similar::capture_diff_slices(similar::Algorithm::Myers, base, new) {
            match op {
                similar::DiffOp::Insert { new_index, new_len, .. } => m[new_index..new_index + new_len].fill(1),
                similar::DiffOp::Replace { new_index, new_len, .. } => m[new_index..new_index + new_len].fill(2),
                similar::DiffOp::Delete { new_index, .. } => {
                    let at = new_index.saturating_sub(1);
                    if m[at] == 0 {
                        m[at] = 3;
                    }
                }
                _ => {}
            }
        }
        self.mark = m;
        self.marked = new.to_vec();
    }

    /// Draws the text and returns where the terminal cursor goes.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, hl: &Highlighter, focused: bool) -> Option<Position> {
        self.area = area;
        let n = self.ta.lines().len();
        let numw = n.to_string().len().max(3);
        self.gutter = numw as u16 + 2;
        let h = area.height as usize;
        let w = area.width.saturating_sub(self.gutter) as usize;
        let ratatui_textarea::DataCursor(cr, cc) = self.ta.cursor();
        // keep the cursor in view, with a margin above and below
        let margin = (h / 6).min(3);
        if (cr, cc) != self.seen {
            self.seen = (cr, cc);
            self.follow = true;
        }
        if !self.dragging && self.follow {
            if cr < self.top + margin {
                self.top = cr.saturating_sub(margin);
            } else if cr + margin >= self.top + h {
                self.top = (cr + margin + 1).saturating_sub(h);
            }
        }
        self.top = self.top.min(n.saturating_sub(1));
        let ccol = col_of(&self.ta.lines()[cr], cc);
        if !self.follow {
        } else if ccol < self.left {
            self.left = ccol;
        } else if ccol >= self.left + w.max(1) {
            self.left = ccol + 1 - w.max(1);
        }
        let lines = self.ta.lines().to_vec();
        self.colours.update(hl, &self.path.to_string_lossy(), &lines, self.top + h);
        self.marks();
        let sel = self.ta.selection_range();
        let pattern = self.ta.search_pattern().cloned();
        let lines = self.ta.lines();
        for y in 0..h {
            let r = self.top + y;
            if r >= n {
                break;
            }
            let row = Rect { x: area.x, y: area.y + y as u16, width: area.width, height: 1 };
            let is_cur = r == cr;
            if is_cur {
                buf.set_style(row, Style::new().bg(style::SEL));
            }
            let num_style = if is_cur { style::focus() } else { style::chrome() };
            buf.set_string(area.x, row.y, format!("{:>numw$}  ", r + 1), num_style);
            // a bar for added or changed lines, as desktop editors show
            let (bar, c) = match self.mark.get(r) {
                Some(1) => ("▎", style::ADD),
                Some(2) => ("▎", style::MOD),
                Some(3) => ("▁", style::DEL),
                _ => (" ", style::GREY),
            };
            buf.set_string(area.x + numw as u16, row.y, bar, Style::new().fg(c));
            // the text, coloured, shifted left by the horizontal scroll
            let mut col = 0usize;
            let x0 = area.x + self.gutter;
            let spans: Vec<Span> = self.colours.colours.get(r).cloned().unwrap_or_else(|| vec![Span::raw(lines[r].replace('\t', "    "))]);
            'outer: for sp in &spans {
                for ch in sp.content.chars() {
                    if col >= self.left {
                        let x = col - self.left;
                        if x >= w {
                            break 'outer;
                        }
                        buf[(x0 + x as u16, row.y)].set_char(ch).set_style(sp.style);
                    }
                    col += 1;
                }
            }
            let line = &lines[r];
            let paint = |buf: &mut Buffer, a: usize, b: usize, st: Style| {
                let (a, b) = (col_of(line, a).max(self.left), col_of(line, b));
                for c in a..b {
                    let x = c - self.left;
                    if x < w {
                        buf[(x0 + x as u16, row.y)].set_style(st);
                    }
                }
            };
            if let Some(re) = &pattern {
                for m in re.find_iter(line) {
                    let a = line[..m.start()].chars().count();
                    let b = a + m.as_str().chars().count();
                    paint(buf, a, b, Style::new().bg(Color::Indexed(3)).fg(Color::Indexed(0)));
                }
            }
            if let Some(((r1, c1), (r2, c2))) = sel
                && r >= r1 && r <= r2 {
                    let a = if r == r1 { c1 } else { 0 };
                    let b = if r == r2 { c2 } else { line.chars().count() };
                    // a selected line break shows as one cell after the text
                    if r != r2 {
                        let end = col_of(line, b);
                        if end >= self.left && end - self.left < w {
                            buf[(x0 + (end - self.left) as u16, row.y)].set_style(Style::new().bg(SELECTION));
                        }
                    }
                    paint(buf, a, b, Style::new().bg(SELECTION));
                }
        }
        if n == 1 && lines[0].is_empty() {
            buf.set_string(area.x + self.gutter, area.y, "Empty file", style::chrome().add_modifier(Modifier::ITALIC));
        }
        let y = cr.checked_sub(self.top).filter(|&y| y < h)?;
        focused.then(|| Position::new(area.x + self.gutter + (ccol - self.left) as u16, area.y + y as u16))
    }

    /// Line and column for the top bar.
    pub fn position(&self) -> String {
        let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
        let mut s = format!("Ln {}, Col {}", r + 1, c + 1);
        if let Some(((r1, c1), (r2, c2))) = self.ta.selection_range() {
            let n = if r1 == r2 { c2 - c1 } else { r2 - r1 + 1 };
            let what = if r1 == r2 { "chars" } else { "lines" };
            if (r1, c1) != (r2, c2) {
                s = format!("{n} {what} selected  {s}");
            }
        }
        s
    }
}

/// Whether a file looks like text: no NUL byte in its first 8 KB.
pub fn is_text(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut buf = [0u8; 8192];
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let n = f.read(&mut buf).unwrap_or(0);
    !buf[..n].contains(&0)
}

/// The file as staged in git (the index), or None outside git. A new file
/// has an empty base, so every line shows as added.
fn git_base(path: &std::path::Path) -> Option<Vec<String>> {
    let dir = path.parent()?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let inside = std::process::Command::new("git").arg("-C").arg(dir).args(["rev-parse", "--is-inside-work-tree"]).output().ok()?;
    if !inside.status.success() {
        return None;
    }
    let out = std::process::Command::new("git").arg("-C").arg(dir).args(["show", &format!(":./{name}")]).env("GIT_OPTIONAL_LOCKS", "0").output().ok()?;
    if !out.status.success() {
        return Some(vec![]);
    }
    Some(String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect())
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    #[test]
    fn ctrl_w_deletes_word() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join("kelp-ctrlw.txt");
        std::fs::write(&p, "hello world\n").unwrap();
        let mut e = super::Editor::open(p).unwrap();
        e.ta.move_cursor(ratatui_textarea::CursorMove::End);
        e.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(e.ta.lines()[0], "hello ");
    }
}
