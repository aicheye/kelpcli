use crate::git::{File, Kind, Section};
use std::collections::HashSet;
use crate::notes::Note;
use crate::style::{self, Tints};
use crate::syntax::Highlighter;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Unified,
    Split,
}

/// One screen row of the diff. Indexes point into `files`.
#[derive(Clone, Copy)]
enum Row {
    File(usize),
    Hunk(usize, usize),
    Line(usize, usize, usize),
    Pair(usize, usize, Option<usize>, Option<usize>),
    /// index into `note_rows`
    Note(usize),
    /// a line of explanation under a file with no hunks to show
    Message(usize),
    /// the heading above the staged files or the unstaged ones, with a file count
    Section(Section, usize),
    Gap,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Top,
    Body,
    Bottom,
}

/// One wrapped line of a note as shown under its diff line.
struct NoteRow {
    note: usize,
    part: Part,
    text: String,
}

pub struct Diff {
    pub files: Vec<File>,
    /// spans[file][hunk][line], None until the hunk is first on screen
    spans: Vec<Vec<Option<Vec<Vec<Span<'static>>>>>>,
    tints: Tints,
    pub mode: Mode,
    rows: Vec<Row>,
    pub cursor: usize,
    pub scroll: usize,
    pub height: usize,
    pub notes: Vec<Note>,
    note_rows: Vec<NoteRow>,
    width: u16,
    /// where the old/new columns meet, in thousandths of the width
    split: u16,
    /// folded files by section and path; reload moves a fold with its file
    pub folded: HashSet<(Section, String)>,
    /// whether the diff has the keys; the cursor row is bold only then
    pub focused: bool,
    /// the other end of a selection of rows, made with shift+arrows or a drag
    pub anchor: Option<usize>,
    /// the selection came from v, so moving extends it instead of ending it
    pub visual: bool,
    /// the row under the mouse and whether on the left column, for the [+] button
    pub hover: Option<(usize, bool)>,
}

/// What the cursor is on, for the hints and the right-click menu.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum At {
    File(Section),
    Hunk(Section),
    Note,
    Nothing,
}

impl Diff {
    pub fn new(files: Vec<File>, tints: Tints) -> Self {
        // filled in by `highlight` for the hunks on screen
        let spans = files.iter().map(|f| vec![None; f.hunks.len()]).collect();
        let mut d = Diff { files, spans, tints, mode: Mode::Split, rows: vec![], cursor: 0, scroll: 0, height: 1, notes: vec![], note_rows: vec![], width: 80, split: 500, folded: HashSet::new(), focused: true, anchor: None, visual: false, hover: None };
        d.build_rows();
        d
    }

    /// Colours the hunks with rows on screen. Hunks over 3000 lines stay
    /// plain, since colouring one takes about 70 ms per 3000 lines.
    pub fn highlight(&mut self, hl: &Highlighter) {
        let end = (self.scroll + self.height).min(self.rows.len());
        for i in self.scroll..end {
            let (f, h) = match self.rows[i] {
                Row::Line(f, h, _) | Row::Pair(f, h, ..) | Row::Hunk(f, h) => (f, h),
                _ => continue,
            };
            if self.spans[f][h].is_some() {
                continue;
            }
            let (file, hunk) = (&self.files[f], &self.files[f].hunks[h]);
            let mut out = vec![Vec::new(); hunk.lines.len()];
            if hunk.lines.len() <= 3000 {
                // each side is highlighted as its own stretch of the file
                for keep in [Kind::Add, Kind::Del] {
                    let idx: Vec<usize> = (0..hunk.lines.len()).filter(|&i| hunk.lines[i].kind != keep).collect();
                    let text: Vec<&str> = idx.iter().map(|&i| hunk.lines[i].text.as_str()).collect();
                    for (&i, s) in idx.iter().zip(hl.lines(&file.path, &text)) {
                        if out[i].is_empty() || hunk.lines[i].kind != Kind::Ctx {
                            out[i] = s;
                        }
                    }
                }
            } else {
                out = hunk.lines.iter().map(|l| vec![Span::raw(l.text.clone())]).collect();
            }
            self.spans[f][h] = Some(out);
        }
    }

    /// The layout drawn: two columns only when each gets 42 or more.
    pub fn shown(&self) -> Mode {
        if self.width < 84 { Mode::Unified } else { self.mode }
    }

    pub fn toggle_mode(&mut self) {
        let file = self.current_file();
        self.mode = if self.mode == Mode::Split { Mode::Unified } else { Mode::Split };
        self.build_rows();
        self.goto_file(file);
    }

    pub fn set_notes(&mut self, notes: Vec<Note>) {
        self.notes = notes;
        self.build_rows();
    }

    /// Notes wrap to the view width, so a new width rebuilds the rows.
    pub fn set_width(&mut self, w: u16) {
        if w != self.width {
            self.width = w;
            self.build_rows();
        }
    }

    /// Note boxes follow the column split, so a new split rebuilds the rows.
    pub fn set_split(&mut self, split: u16) {
        if split != self.split {
            self.split = split;
            self.build_rows();
        }
    }

    /// The width of the old column in two-column mode.
    pub fn half(&self) -> u16 {
        (self.width as u32 * self.split as u32 / 1000) as u16
    }

    /// Adds the rows of every thread anchored at `side`:`line` of `path`.
    fn push_notes(&mut self, rows: &mut Vec<Row>, path: &str, at: &[(&str, u32)]) {
        let starts: Vec<usize> = (0..self.notes.len())
            .filter(|&i| {
                let n = &self.notes[i];
                n.parent.is_none() && n.file == path && at.iter().any(|(s, l)| n.side == *s && n.line == *l)
            })
            .collect();
        for start in starts {
            let id = self.notes[start].id.clone();
            let thread: Vec<usize> = (0..self.notes.len())
                .filter(|&i| i == start || self.notes[i].parent.as_deref() == Some(&id))
                .collect();
            for i in thread {
                let (_, w) = self.note_box(i);
                let mut push = |part, text: String| {
                    rows.push(Row::Note(self.note_rows.len()));
                    self.note_rows.push(NoteRow { note: i, part, text });
                };
                push(Part::Top, String::new());
                for text in textwrap::wrap(&self.notes[i].body, (w as usize).saturating_sub(4).max(1)) {
                    push(Part::Body, text.to_string());
                }
                push(Part::Bottom, String::new());
            }
        }
    }

    /// Where a note's box goes, as in hunk: under its line, on the side of
    /// the line in two columns, indented two more for a reply. (x, width)
    fn note_box(&self, i: usize) -> (u16, u16) {
        let n = &self.notes[i];
        self.box_for(&n.side, n.parent.is_some())
    }

    /// The box for a note on `side`, also used for the box you type one in.
    pub fn box_for(&self, side: &str, reply: bool) -> (u16, u16) {
        let w = self.width;
        let indent = if reply { 4 } else { 0 };
        let half = self.half();
        let (x, bw) = match (self.shown(), side) {
            (Mode::Split, "new") if w >= 84 => (half + indent, w - half - indent),
            (Mode::Split, _) if w >= 84 => (indent, half - indent),
            _ => (4 + indent, w.saturating_sub(4 + indent)),
        };
        (x, bw.max(20).min(w))
    }

    fn build_rows(&mut self) {
        let mut rows = Vec::new();
        self.note_rows.clear();
        let files = std::mem::take(&mut self.files);
        // headings only when both staged and unstaged files are shown
        let sections: HashSet<Section> = files.iter().map(|f| f.section).collect();
        let headed = sections.contains(&Section::Staged) && sections.len() > 1;
        for (fi, f) in files.iter().enumerate() {
            if fi > 0 {
                rows.push(Row::Gap);
            }
            if headed && (fi == 0 || files[fi - 1].section != f.section) {
                let n = files.iter().filter(|g| g.section == f.section).count();
                rows.push(Row::Section(f.section, n));
            }
            rows.push(Row::File(fi));
            if self.folded.contains(&(f.section, f.path.clone())) {
                continue;
            }
            if f.hunks.is_empty() {
                rows.push(Row::Message(fi));
            }
            // notes whose line is no longer in the diff go under the file name
            let shown = |n: &Note| {
                f.hunks.iter().flat_map(|h| &h.lines).any(|l| {
                    (n.side == "new" && l.new == Some(n.line)) || (n.side == "old" && l.old == Some(n.line) && l.kind == Kind::Del)
                })
            };
            let lost: Vec<(String, u32)> = self
                .notes
                .iter()
                .filter(|n| n.parent.is_none() && n.file == f.path && !shown(n))
                .map(|n| (n.side.clone(), n.line))
                .collect();
            for (side, line) in lost {
                self.push_notes(&mut rows, &f.path, &[(side.as_str(), line)]);
            }
            for (hi, h) in f.hunks.iter().enumerate() {
                rows.push(Row::Hunk(fi, hi));
                let anchor = |l: &crate::git::Line| -> Vec<(&'static str, u32)> {
                    let mut v = Vec::new();
                    if let Some(n) = l.new {
                        v.push(("new", n));
                    }
                    if l.kind == Kind::Del {
                        v.push(("old", l.old.unwrap_or(0)));
                    }
                    v
                };
                if self.shown() == Mode::Unified {
                    for (li, l) in h.lines.iter().enumerate() {
                        rows.push(Row::Line(fi, hi, li));
                        self.push_notes(&mut rows, &f.path, &anchor(l));
                    }
                    continue;
                }
                // pair each run of removed lines with the added lines after it
                let mut i = 0;
                while i < h.lines.len() {
                    if h.lines[i].kind == Kind::Ctx {
                        rows.push(Row::Pair(fi, hi, Some(i), Some(i)));
                        self.push_notes(&mut rows, &f.path, &anchor(&h.lines[i]));
                        i += 1;
                        continue;
                    }
                    let dels: Vec<usize> = (i..h.lines.len()).take_while(|&j| h.lines[j].kind == Kind::Del).collect();
                    i += dels.len();
                    let adds: Vec<usize> = (i..h.lines.len()).take_while(|&j| h.lines[j].kind == Kind::Add).collect();
                    i += adds.len();
                    for k in 0..dels.len().max(adds.len()) {
                        let (a, b) = (dels.get(k).copied(), adds.get(k).copied());
                        rows.push(Row::Pair(fi, hi, a, b));
                        let mut at = Vec::new();
                        for x in [a, b].into_iter().flatten() {
                            at.extend(anchor(&h.lines[x]));
                        }
                        self.push_notes(&mut rows, &f.path, &at);
                    }
                }
            }
        }
        self.files = files;
        self.rows = rows;
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    /// Where a note on the cursor row goes: (file, side, line). `left` picks
    /// the old side of a two-column row that has both.
    pub fn cursor_anchor(&self, left: bool) -> Option<(String, &'static str, u32)> {
        let line = |f: usize, h: usize, l: usize| &self.files[f].hunks[h].lines[l];
        let (f, l) = match *self.rows.get(self.cursor)? {
            Row::Line(f, h, l) => (f, line(f, h, l)),
            Row::Pair(f, h, a, b) => match (a, b) {
                (Some(a), _) if left || b.is_none() => (f, line(f, h, a)),
                (_, Some(b)) => (f, line(f, h, b)),
                _ => return None,
            },
            _ => return None,
        };
        let path = self.files[f].path.clone();
        match (l.kind, l.new, l.old) {
            (Kind::Del, _, Some(o)) => Some((path, "old", o)),
            (_, Some(n), _) => Some((path, "new", n)),
            _ => None,
        }
    }

    /// The file and hunk under the cursor; no hunk on a file name.
    pub fn cursor_target(&self) -> Option<(usize, Option<usize>)> {
        self.rows[..(self.cursor + 1).min(self.rows.len())].iter().rev().find_map(|r| match *r {
            Row::File(f) => Some(Some((f, None))),
            Row::Hunk(f, h) | Row::Line(f, h, _) | Row::Pair(f, h, _, _) => Some(Some((f, Some(h)))),
            Row::Gap | Row::Section(..) => Some(None),
            Row::Message(f) => Some(Some((f, None))),
            Row::Note(_) => None,
        })?
    }

    /// The note under the cursor, if the cursor is on one.
    pub fn cursor_note(&self) -> Option<&Note> {
        match self.rows.get(self.cursor)? {
            Row::Note(k) => self.notes.get(self.note_rows[*k].note),
            _ => None,
        }
    }

    pub fn current_file(&self) -> usize {
        let end = (self.cursor + 1).min(self.rows.len());
        self.rows[..end]
            .iter()
            .rev()
            .find_map(|r| match r {
                Row::File(f) | Row::Hunk(f, _) | Row::Line(f, _, _) | Row::Pair(f, _, _, _) | Row::Message(f) => Some(*f),
                Row::Gap | Row::Note(_) | Row::Section(..) => None,
            })
            .unwrap_or(0)
    }

    pub fn goto_file(&mut self, file: usize) {
        if let Some(i) = self.rows.iter().position(|r| matches!(r, Row::File(f) if *f == file)) {
            self.cursor = i;
            self.scroll = i;
        }
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1) as isize;
        self.cursor = (self.cursor as isize + delta).clamp(0, last) as usize;
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + self.height {
            self.scroll = self.cursor + 1 - self.height;
        }
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max = self.rows.len().saturating_sub(self.height) as isize;
        self.scroll = (self.scroll as isize + delta).clamp(0, max) as usize;
        self.cursor = self.cursor.clamp(self.scroll, (self.scroll + self.height).saturating_sub(1));
    }

    /// Jumps to the next (+1) or previous (-1) hunk header.
    /// `]` and `[`, as in hunk: select the next or previous hunk across all
    /// files, stopping at the ends. The view keeps a quarter of its height
    /// above the hunk but scrolls further to fit the whole hunk; moving
    /// forward into another file puts that file's name on the top row.
    pub fn jump_hunk(&mut self, dir: isize) {
        let starts: Vec<usize> = (0..self.rows.len()).filter(|&i| matches!(self.rows[i], Row::Hunk(..))).collect();
        if starts.is_empty() {
            return;
        }
        let cur = starts.iter().rposition(|&r| r <= self.cursor).unwrap_or(0);
        let next = (cur as isize + dir).clamp(0, starts.len() as isize - 1) as usize;
        if next == cur && self.cursor >= starts[0] {
            return;
        }
        let top = starts[next];
        let end = (top + 1..self.rows.len())
            .find(|&i| matches!(self.rows[i], Row::Hunk(..) | Row::File(_) | Row::Gap | Row::Section(..)))
            .unwrap_or(self.rows.len());
        let file_of = |r: usize| match self.rows[r] {
            Row::Hunk(f, _) => f,
            _ => 0,
        };
        self.cursor = top;
        self.scroll = if dir > 0 && file_of(top) != file_of(starts[cur]) {
            (0..top).rev().find(|&i| matches!(self.rows[i], Row::File(_))).map_or(top, |i| if i > 0 && matches!(self.rows[i - 1], Row::Section(..)) { i - 1 } else { i })
        } else {
            let h = self.height;
            let wanted = top.saturating_sub((h / 4).max(2));
            if end - top <= h { wanted.max(end.saturating_sub(h)) } else { wanted }
        };
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(self.height));
    }

    /// Moves the cursor to the clicked row. A click on a file's ▾ or ▸
    /// folds or unfolds it.
    pub fn click(&mut self, row: u16, col: u16) {
        self.select_row(row);
        if let Some(Row::File(f)) = self.rows.get(self.cursor).copied()
            && col < 2 && self.scroll + row as usize == self.cursor {
                let folded = self.is_folded(f);
                self.fold(f, !folded);
            }
    }

    pub fn select_row(&mut self, row: u16) {
        let i = self.scroll + row as usize;
        if i < self.rows.len() {
            self.cursor = i;
        }
    }

    pub fn is_folded(&self, f: usize) -> bool {
        self.folded.contains(&(self.files[f].section, self.files[f].path.clone()))
    }

    /// Folds or unfolds file `f` and puts the cursor on its name.
    pub fn fold(&mut self, f: usize, fold: bool) {
        let key = (self.files[f].section, self.files[f].path.clone());
        if fold {
            self.folded.insert(key);
        } else {
            self.folded.remove(&key);
        }
        self.build_rows();
        if let Some(i) = self.rows.iter().position(|r| matches!(r, Row::File(x) if *x == f)) {
            self.cursor = i;
            self.move_cursor(0);
        }
    }

    /// `←` folds the file under the cursor, `→` unfolds it.
    pub fn fold_cursor(&mut self, fold: bool) {
        if let Some((f, _)) = self.cursor_target() {
            self.fold(f, fold);
        }
    }

    /// Folds every file, or unfolds every file when all are folded.
    pub fn fold_all(&mut self) {
        let all = (0..self.files.len()).all(|f| self.is_folded(f));
        self.folded = if all { HashSet::new() } else { self.files.iter().map(|f| (f.section, f.path.clone())).collect() };
        self.build_rows();
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.move_cursor(0);
    }

    pub fn at(&self) -> At {
        match self.rows.get(self.cursor) {
            Some(Row::Note(_)) => At::Note,
            Some(Row::File(f) | Row::Message(f)) => At::File(self.files[*f].section),
            Some(Row::Hunk(f, _) | Row::Line(f, _, _) | Row::Pair(f, _, _, _)) => At::Hunk(self.files[*f].section),
            _ => At::Nothing,
        }
    }

    fn numw(&self) -> usize {
        let max = self
            .files
            .iter()
            .flat_map(|f| f.hunks.iter().flat_map(|h| h.lines.iter()))
            .flat_map(|l| [l.old, l.new])
            .flatten()
            .max()
            .unwrap_or(1);
        max.to_string().len()
    }

    /// The row with a file's name, status and line counts.
    fn file_header(&self, buf: &mut Buffer, r: Rect, f: usize, sel: bool) {
        let file = &self.files[f];
        let st = if sel { style::selected() } else { style::focus() };
        buf.set_style(r, st);
        let status = Span::styled(format!("{} ", file.status), Style::new().fg(style::status(file.status)));
        let (label, label_style) = match file.section {
            Section::Staged => ("  ✓ staged", Style::new().fg(style::ADD)),
            Section::Conflicts => ("  conflict", Style::new().fg(style::DEL)),
            _ => ("", style::chrome()),
        };
        let chevron = if self.is_folded(f) { "▸ " } else { "▾ " };
        Line::from(vec![
            Span::styled(chevron, style::chrome()),
            status,
            Span::styled(file.path.clone(), st),
            Span::styled(label, label_style),
        ])
        .render(r, buf);
        let counts = Line::from(vec![
            Span::styled(format!("+{}", file.added), Style::new().fg(style::ADD)),
            Span::raw(" "),
            Span::styled(format!("-{} ", file.removed), Style::new().fg(style::DEL)),
        ])
        .right_aligned();
        if !file.hunks.is_empty() {
            counts.render(r, buf);
        }
    }

    /// One row of a note's box: the top border with who wrote it, a line of
    /// text, or the bottom border with the keys when the cursor is in it.
    fn note_row(&self, buf: &mut Buffer, r: Rect, k: usize) {
        let nr = &self.note_rows[k];
        let n = &self.notes[nr.note];
        let active = matches!(self.rows.get(self.cursor), Some(Row::Note(c)) if self.note_rows[*c].note == nr.note);
        let (x, w) = self.note_box(nr.note);
        let x = r.x + x.min(r.width.saturating_sub(w));
        let w = w.min(r.width) as usize;
        let border = if active && self.focused { style::focus() } else { style::chrome() };
        let inner = w.saturating_sub(2);
        let spans = match nr.part {
            Part::Top => {
                let who = match (n.is_user(), n.parent.is_some()) {
                    (true, false) => "Your note".to_string(),
                    (true, true) => "Your reply".to_string(),
                    (false, false) => format!("{} note", n.author),
                    (false, true) => format!("{} reply", n.author),
                };
                let mark = if active { "● " } else { "" };
                let title = format!(" {mark}{who} ");
                let fill = inner.saturating_sub(title.chars().count() + 1);
                vec![Span::styled("┌─", border), Span::styled(title, style::focus()), Span::styled(format!("{}┐", "─".repeat(fill)), border)]
            }
            Part::Body => {
                let pad = inner.saturating_sub(nr.text.chars().count() + 2);
                vec![Span::styled("│ ", border), Span::raw(nr.text.clone()), Span::raw(" ".repeat(pad)), Span::styled(" │", border)]
            }
            Part::Bottom => {
                let keys = if active && self.focused { " reply: c | delete: del " } else { "" };
                let fill = inner.saturating_sub(keys.chars().count() + 1);
                vec![Span::styled(format!("└{}─", "─".repeat(fill)), border), Span::styled(keys, style::chrome()), Span::styled("┘", border)]
            }
        };
        // a reply hangs off the note above it
        if n.parent.is_some() && x >= r.x + 3 {
            let link = if nr.part == Part::Top { "╰──" } else { "   " };
            Line::styled(link, style::chrome()).render(Rect { x: x - 3, width: 3, ..r }, buf);
        }
        Line::from(spans).render(Rect { x, width: w as u16, ..r }, buf);
    }

    /// Paints one side of a line: rail, number, sign, code.
    fn cell(&self, buf: &mut Buffer, area: Rect, (f, h, l): (usize, usize, Option<usize>), unified: bool, sel: bool) {
        let Some(li) = l else {
            if sel {
                buf.set_style(area, Style::new().bg(style::SEL));
            }
            return;
        };
        let line = &self.files[f].hunks[h].lines[li];
        let (rail, bg, sign) = match line.kind {
            Kind::Add => (style::ADD, Some(self.tints.add), "+"),
            Kind::Del => (style::DEL, Some(self.tints.del), "-"),
            Kind::Ctx => (style::GREY, None, " "),
        };
        let row_style = if sel {
            style::selected()
        } else {
            bg.map_or(Style::new(), |c| Style::new().bg(c))
        };
        buf.set_style(area, row_style);
        let w = self.numw();
        let num = |n: Option<u32>| n.map_or(" ".repeat(w), |n| format!("{n:>w$}"));
        let gutter = if unified {
            format!("{} {} ", num(line.old), num(line.new))
        } else {
            format!("{} ", num(if line.kind == Kind::Del { line.old } else { line.new }))
        };
        let sign_style = match line.kind {
            Kind::Add => Style::new().fg(style::ADD),
            Kind::Del => Style::new().fg(style::DEL),
            Kind::Ctx => style::chrome(),
        };
        let mut spans = vec![
            Span::styled("▌", Style::new().fg(rail)),
            Span::styled(gutter, style::chrome()),
            Span::styled(format!("{sign} "), sign_style),
        ];
        match &self.spans[f][h] {
            Some(hunk) => spans.extend(hunk[li].iter().cloned()),
            None => spans.push(Span::raw(line.text.clone())),
        }
        Line::from(spans).style(row_style).render(area, buf);
    }
}

impl Widget for &Diff {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render_rows(area, buf);
        // the name of the file at the top stays pinned while its lines scroll
        if self.scroll > 0 && !matches!(self.rows.get(self.scroll), Some(Row::File(_) | Row::Gap | Row::Section(..))) {
            let f = self.rows[..self.scroll.min(self.rows.len())].iter().rev().find_map(|r| match r {
                Row::File(f) => Some(*f),
                _ => None,
            });
            if let Some(f) = f {
                let r = Rect { height: 1, ..area };
                ratatui::widgets::Clear.render(r, buf);
                self.file_header(buf, r, f, false);
            }
        }
    }
}

impl Diff {
    fn render_rows(&self, area: Rect, buf: &mut Buffer) {
        for y in 0..area.height as usize {
            let i = self.scroll + y;
            let Some(row) = self.rows.get(i) else { break };
            let sel = self.selected_rows().contains(&i);
            let r = Rect { y: area.y + y as u16, height: 1, ..area };
            match *row {
                Row::Gap => {}
                Row::Section(sec, n) => {
                    // staged files will be committed; a full-width rule marks the split
                    let (title, what, color) = match sec {
                        Section::Staged => ("Staged", "will be committed", style::ADD),
                        Section::Conflicts => ("Conflicts", "fix these first", style::DEL),
                        _ => ("Changes", "not staged", style::MOD),
                    };
                    let files = if n == 1 { "1 file".to_string() } else { format!("{n} files") };
                    let head = vec![
                        Span::styled("━━ ", Style::new().fg(color)),
                        Span::styled(title, Style::new().fg(color).add_modifier(ratatui::style::Modifier::BOLD)),
                        Span::styled(format!("  {files}, {what} "), style::chrome()),
                    ];
                    let used: usize = head.iter().map(|s| s.content.chars().count()).sum();
                    let mut spans = head;
                    spans.push(Span::styled("━".repeat((r.width as usize).saturating_sub(used)), Style::new().fg(color)));
                    Line::from(spans).render(r, buf);
                }
                Row::Message(f) => {
                    let file = &self.files[f];
                    let text = match (file.status, file.binary) {
                        ('U', _) => "Conflict: fix it in your editor (e), then mark it resolved (s)",
                        (_, true) => "Binary file, not shown",
                        _ => "No changes to show, only a mode or name change",
                    };
                    if sel {
                        buf.set_style(r, style::selected());
                    }
                    Line::from(Span::styled(format!("  {text}"), style::chrome())).render(r, buf);
                }
                Row::Note(k) => self.note_row(buf, r, k),
                Row::File(f) => self.file_header(buf, r, f, sel),
                Row::Hunk(f, h) => {
                    if sel {
                        buf.set_style(r, style::selected());
                    }
                    let text = self.files[f].hunks[h].header.clone();
                    Line::from(vec![Span::styled("▌", style::chrome()), Span::styled(text, style::chrome())]).render(r, buf);
                }
                Row::Line(f, h, l) => self.cell(buf, r, (f, h, Some(l)), true, sel),
                Row::Pair(f, h, a, b) => {
                    let half = self.half().min(r.width);
                    let left = Rect { width: half, ..r };
                    let right = Rect { x: r.x + half, width: r.width - half, ..r };
                    self.cell(buf, left, (f, h, a), false, sel);
                    self.cell(buf, right, (f, h, b), false, sel);
                }
            }
            // a button that adds a note on this line, as in hunk
            if let Some((x, _)) = self.plus_at(i) {
                buf.set_string(r.x + x, r.y, "[+]", style::chrome());
            }
        }
    }
}

impl Diff {
    /// How many note rows follow the cursor, to place a reply box under them.
    pub fn note_rows_below(&self) -> u16 {
        self.rows[(self.cursor + 1).min(self.rows.len())..].iter().take_while(|r| matches!(r, Row::Note(_))).count() as u16
    }
}

impl Diff {
    /// Keeps folds from before a reload. A file that moved section, such as
    /// one just staged, keeps its fold in the new section.
    pub fn keep_folds(&mut self, old: HashSet<(Section, String)>) {
        let here: HashSet<(Section, String)> = self.files.iter().map(|f| (f.section, f.path.clone())).collect();
        self.folded = old
            .into_iter()
            .map(|(sec, path)| {
                if here.contains(&(sec, path.clone())) {
                    return (sec, path);
                }
                let moved = self.files.iter().find(|f| f.path == path).map_or(sec, |f| f.section);
                (moved, path)
            })
            .collect();
        self.build_rows();
    }
}

impl Diff {
    /// The text of the line under the cursor, on the side `cursor_anchor` picks.
    pub fn cursor_text(&self, left: bool) -> Option<String> {
        let line = |f: usize, h: usize, l: usize| &self.files[f].hunks[h].lines[l];
        let l = match *self.rows.get(self.cursor)? {
            Row::Line(f, h, l) => line(f, h, l),
            Row::Pair(f, h, a, b) => match (a, b) {
                (Some(a), _) if left || b.is_none() => line(f, h, a),
                (_, Some(b)) => line(f, h, b),
                _ => return None,
            },
            _ => return None,
        };
        Some(l.text.clone())
    }
}

impl Diff {
    /// The rows selected: from the anchor to the cursor, or the cursor row.
    pub fn selected_rows(&self) -> std::ops::RangeInclusive<usize> {
        let a = self.anchor.unwrap_or(self.cursor);
        a.min(self.cursor)..=a.max(self.cursor)
    }

    /// With lines selected (v), the changed lines in the selection, in the
    /// first file it touches: (file, [(hunk, line indexes)]).
    pub fn selected_changes(&self) -> Option<(usize, crate::git::LinePick)> {
        self.anchor?;
        let mut file = None;
        let mut sel: crate::git::LinePick = vec![];
        for i in self.selected_rows() {
            let (f, h, ls) = match self.rows.get(i)? {
                Row::Line(f, h, l) => (*f, *h, [Some(*l), None]),
                Row::Pair(f, h, a, b) => (*f, *h, [*a, *b]),
                _ => continue,
            };
            if *file.get_or_insert(f) != f {
                break;
            }
            if sel.last().is_none_or(|(x, _)| *x != h) {
                sel.push((h, HashSet::new()));
            }
            let set = &mut sel.last_mut().unwrap().1;
            set.extend(ls.into_iter().flatten().filter(|&l| self.files[f].hunks[h].lines[l].kind != Kind::Ctx));
        }
        sel.retain(|(_, s)| !s.is_empty());
        Some((file?, sel)).filter(|(_, s)| !s.is_empty())
    }

    /// The code lines in the selection on one side, in the cursor's file:
    /// (file, first line, last line, text). Lines count from 1.
    pub fn selected_lines(&self, left: bool) -> Option<(String, u32, u32, String)> {
        // the file of the first code line selected
        let f = self.selected_rows().find_map(|i| match self.rows.get(i)? {
            Row::Line(f, ..) | Row::Pair(f, ..) => Some(*f),
            _ => None,
        })?;
        let mut nums = vec![];
        let mut text = vec![];
        for i in self.selected_rows() {
            let l = match self.rows.get(i)? {
                Row::Line(rf, h, l) if *rf == f => &self.files[f].hunks[*h].lines[*l],
                Row::Pair(rf, h, a, b) if *rf == f => {
                    let pick = if left { a.or(*b) } else { b.or(*a) };
                    match pick {
                        Some(x) => &self.files[f].hunks[*h].lines[x],
                        None => continue,
                    }
                }
                _ => continue,
            };
            // a removed line has no number in the new file; use the old one on the left
            let n = if left && l.kind == Kind::Del { l.old } else { l.new.or(l.old) };
            if let Some(n) = n {
                nums.push(n);
            }
            text.push(l.text.clone());
        }
        let (first, last) = (*nums.iter().min()?, *nums.iter().max()?);
        Some((self.files[f].path.clone(), first, last, text.join("\n")))
    }

    /// Where the [+] button for adding a note is drawn on row `i`: the
    /// right end of the side, for the cursor row and the row under the mouse.
    pub fn plus_at(&self, i: usize) -> Option<(u16, bool)> {
        if !matches!(self.rows.get(i), Some(Row::Line(..) | Row::Pair(..))) {
            return None;
        }
        let left = match self.hover {
            Some((h, l)) if h == i => l,
            _ if i == self.cursor && self.anchor.is_none() => false,
            _ => return None,
        };
        let w = self.width;
        let x = match (self.shown(), left) {
            (Mode::Split, true) => self.half().saturating_sub(4),
            _ => w.saturating_sub(4),
        };
        // only on a side that has a line
        if let Some(Row::Pair(_, _, a, b)) = self.rows.get(i)
            && ((left && a.is_none()) || (!left && b.is_none())) {
                return None;
            }
        Some((x, left && self.shown() == Mode::Split))
    }
}

impl Diff {
    /// Moves to the next row (or previous with `back`) whose code or file
    /// name contains `q`, ignoring case. Returns whether one was found.
    pub fn search(&mut self, q: &str, back: bool) -> bool {
        if q.is_empty() {
            return false;
        }
        let q = q.to_lowercase();
        let n = self.rows.len();
        let text = |r: &Row| -> String {
            let line = |f: usize, h: usize, l: usize| self.files[f].hunks[h].lines[l].text.clone();
            match *r {
                Row::File(f) => self.files[f].path.clone(),
                Row::Line(f, h, l) => line(f, h, l),
                Row::Pair(f, h, a, b) => format!("{} {}", a.map(|a| line(f, h, a)).unwrap_or_default(), b.map(|b| line(f, h, b)).unwrap_or_default()),
                _ => String::new(),
            }
        };
        for k in 1..=n {
            let i = if back { (self.cursor + n - k) % n } else { (self.cursor + k) % n };
            if text(&self.rows[i]).to_lowercase().contains(&q) {
                let d = i as isize - self.cursor as isize;
                self.move_cursor(d);
                return true;
            }
        }
        false
    }
}
