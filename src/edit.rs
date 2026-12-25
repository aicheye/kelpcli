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

/// The commit that last changed a line. No hash: the line is not committed yet.
#[derive(Clone, Default, PartialEq)]
pub struct BlameLine {
    pub hash: String,
    pub who: String,
    pub time: u64,
    pub subject: String,
}

/// `git blame` of the text in the editor, and that text: an edit makes it stale.
pub struct Blame {
    text: Vec<String>,
    pub lines: Vec<BlameLine>,
}

/// How wide the blame column is: an age, a name and a space.
const BLAME_W: u16 = 14;

/// Marks for the lines of `new` against `base`, as `style::mark_cells`
/// draws them: 1 added, 2 changed, 3 lines removed below, 4 changed with
/// lines removed below. One more than the lines, for a removal at the end.
/// With them, how many lines were added, changed and removed: an edited
/// line counts once, as changed, not as one added and one removed.
pub fn change_marks(base: &[String], new: &[String]) -> (Vec<u8>, [usize; 3]) {
    let mut m = vec![0u8; new.len() + 1];
    let (mut added, mut changed, mut removed) = (0, 0, 0);
    // a foot under line `at`, which keeps its own bar if it is a changed line
    let foot = |m: &mut Vec<u8>, at: usize| {
        m[at] = match m[at] {
            0 => 3,
            2 => 4,
            other => other,
        }
    };
    for op in similar::capture_diff_slices(similar::Algorithm::Myers, base, new) {
        match op {
            similar::DiffOp::Insert { new_index, new_len, .. } => {
                m[new_index..new_index + new_len].fill(1);
                added += new_len;
            }
            // old lines replaced by new ones: as many are changed as both sides have,
            // the rest of the new side is added, the rest of the old side removed
            similar::DiffOp::Replace { new_index, new_len, old_len, .. } => {
                let both = old_len.min(new_len);
                m[new_index..new_index + both].fill(2);
                m[new_index + both..new_index + new_len].fill(1);
                (changed, added, removed) = (changed + both, added + new_len - both, removed + old_len - both);
                if old_len > both {
                    foot(&mut m, new_index + both - 1);
                }
            }
            similar::DiffOp::Delete { new_index, old_len, .. } => {
                foot(&mut m, new_index.saturating_sub(1));
                removed += old_len;
            }
            _ => {}
        }
    }
    (m, [added, changed, removed])
}

pub struct Editor {
    /// for an untitled file: the folder its name will count from, and "untitled"
    pub path: PathBuf,
    /// The file sudoedit made `path` as a copy of.
    pub real: Option<PathBuf>,
    /// it has no name yet, so saving asks for one
    pub untitled: bool,
    /// keys type text. After esc they are commands, as on the other tabs
    pub typing: bool,
    pub ta: TextArea<'static>,
    /// the text as last saved, to tell whether there are unsaved changes
    saved: Vec<String>,
    crlf: bool,
    /// The file is not UTF-8: it is read and saved one byte per character.
    pub latin1: bool,
    final_newline: bool,
    /// first shown row and column
    top: usize,
    left: usize,
    colours: crate::syntax::Incremental,
    /// the file in the last commit, for the change marks; None outside git
    base: Option<Vec<String>>,
    mark: Vec<u8>,
    marked: Vec<String>,
    /// how many lines of the text are added, changed and removed against that file; None outside git
    pub delta: Option<[usize; 3]>,
    /// the file's time on disk when read or saved
    mtime: Option<std::time::SystemTime>,
    /// the time on disk of a change already reported, so it is said once
    warned: Option<std::time::SystemTime>,
    /// the file was removed on disk while open: the text here is all that is left
    gone: bool,
    pub area: Rect,
    gutter: u16,
    dragging: bool,
    /// the mouse holds the scrollbar
    scrolling: bool,
    /// the mouse is on the scrollbar
    pub hot: bool,
    /// who last changed each line, shown left of the line numbers
    pub blame: Option<Blame>,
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
    /// the other cursors, as (row, column): alt+click and ctrl+alt+up or
    /// down add them, and a key then types or moves at every cursor
    more: Vec<(usize, usize)>,
}

/// Moves the cursor to a row and column. The text area's own jump stops at
/// row 65535, so the rest of the way is made of single moves.
fn jump(ta: &mut TextArea, (row, col): (usize, usize)) {
    const MAX: usize = u16::MAX as usize;
    let row = row.min(ta.lines().len().saturating_sub(1));
    let col = col.min(ta.lines()[row].chars().count());
    let len = ta.lines()[row].chars().count();
    ta.move_cursor(CursorMove::Jump(row.min(MAX) as u16, if row <= MAX { col.min(MAX) as u16 } else { 0 }));
    if row <= MAX && col <= MAX {
        return;
    }
    for _ in MAX..row {
        ta.move_cursor(CursorMove::Down);
    }
    if col == len {
        return ta.move_cursor(CursorMove::End);
    }
    // each step costs the length of the line so far: a far column inside a line is not reached
    for _ in 0..if row > MAX { col.min(2000) } else { 0 } {
        ta.move_cursor(CursorMove::Forward);
    }
}

/// What happened to the open file on disk, from `Editor::disk_change`.
#[derive(PartialEq)]
pub enum Disk {
    Same,
    /// read again; there were no unsaved edits
    Loaded,
    /// changed while there are unsaved edits here
    Conflict,
    /// removed or renamed away
    Gone,
}

#[derive(Clone)]
struct Snap {
    lines: Vec<String>,
    cursor: (usize, usize),
}

/// Screen columns of a character: four for a tab, two for wide ones, none for
/// combining marks, one for a control character (drawn as its picture).
fn width(ch: char) -> usize {
    match ch {
        '\t' => TAB,
        c if c.is_control() => 1,
        c => unicode_width::UnicodeWidthChar::width(c).unwrap_or(0),
    }
}

/// Screen column of char `c` in `line`.
fn col_of(line: &str, c: usize) -> usize {
    line.chars().take(c).map(width).sum()
}

/// The char at screen column `x` of `line`.
fn char_at(line: &str, x: usize) -> usize {
    let mut col = 0;
    for (i, ch) in line.chars().enumerate() {
        let w = width(ch);
        if col + w > x {
            return i;
        }
        col += w;
    }
    line.chars().count()
}

/// File bytes as text, and whether they were not UTF-8. Such a file is read as
/// Latin-1, one character per byte, so saving writes back the same bytes.
pub fn decode(bytes: &[u8]) -> (String, bool) {
    match std::str::from_utf8(bytes) {
        Ok(t) => (t.to_string(), false),
        Err(_) => (bytes.iter().map(|&b| b as char).collect(), true),
    }
}

/// The lines of a file, and whether every line break is CR LF. In a file that
/// mixes both kinds, a CR stays in its line (drawn as ␍) and is saved as it was.
fn split(text: &str) -> (Vec<String>, bool) {
    let mut lines: Vec<&str> = text.split('\n').collect();
    // what follows the last line break: a last line without one, or nothing
    let last = lines.pop().filter(|l| !l.is_empty());
    let crlf = !lines.is_empty() && lines.iter().all(|l| l.ends_with('\r'));
    let cut = |l: &str| if crlf { l[..l.len() - 1].to_string() } else { l.to_string() };
    (lines.iter().map(|l| cut(l)).chain(last.map(String::from)).collect(), crlf)
}

impl Editor {
    pub fn open(path: PathBuf) -> Result<Self> {
        // a file that does not exist yet opens empty and is made on save
        let bytes = if path.exists() { std::fs::read(&path)? } else { vec![] };
        Self::with(path, bytes, false)
    }

    /// An empty file without a name. A file called "untitled" in `dir` is not read.
    pub fn untitled(dir: &std::path::Path) -> Self {
        Self::with(dir.join("untitled"), vec![], true).expect("no bytes are not a binary file")
    }

    fn with(path: PathBuf, bytes: Vec<u8>, untitled: bool) -> Result<Self> {
        if bytes.contains(&0) {
            anyhow::bail!("{} is a binary file", path.display());
        }
        let (text, latin1) = decode(&bytes);
        let final_newline = text.ends_with('\n') || text.is_empty();
        let (lines, crlf) = split(&text);
        let mut ta = TextArea::new(if lines.is_empty() { vec![String::new()] } else { lines });
        ta.set_max_histories(1000);
        // a file indented with tabs keeps tabs
        let tabs = ta.lines().iter().filter(|l| l.starts_with('\t')).count();
        let spaces = ta.lines().iter().filter(|l| l.starts_with("  ")).count();
        ta.set_hard_tab_indent(tabs > spaces);
        ta.set_tab_length(TAB as u8);
        let saved = ta.lines().to_vec();
        Ok(Editor {
            typing: true,
            path: path.clone(),
            real: if untitled { None } else { crate::sudo::original(&path) },
            untitled,
            ta,
            saved,
            crlf,
            latin1,
            final_newline,
            top: 0,
            left: 0,
            colours: Default::default(),
            base: if untitled { None } else { git_base(&path) },
            mark: vec![],
            marked: vec![],
            delta: None,
            mtime: if untitled { None } else { std::fs::metadata(&path).and_then(|m| m.modified()).ok() },
            warned: None,
            gone: false,
            area: Rect::default(),
            gutter: 0,
            dragging: false,
            scrolling: false,
            hot: false,
            blame: None,
            follow: true,
            seen: (0, 0),
            last_click: None,
            past: vec![],
            future: vec![],
            last_kind: 0,
            last_at: std::time::Instant::now(),
            more: vec![],
        })
    }

    /// How many cursors there are.
    pub fn cursors(&self) -> usize {
        self.more.len() + 1
    }

    /// Goes back to one cursor. Returns whether there were more.
    pub fn one_cursor(&mut self) -> bool {
        !std::mem::take(&mut self.more).is_empty()
    }

    /// Adds a cursor at `at`, which becomes the one the view follows. On a cursor, removes it.
    pub fn add_cursor(&mut self, at: (usize, usize)) {
        let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
        self.ta.cancel_selection();
        if let Some(i) = self.more.iter().position(|&p| p == at) {
            self.more.remove(i);
        } else if at == (r, c) {
            // the cursor under the click goes; another one takes its place
            if let Some(p) = self.more.pop() {
                jump(&mut self.ta, p);
            }
        } else {
            self.more.push((r, c));
            jump(&mut self.ta, at);
        }
    }

    /// Adds a cursor on the line above (-1) or below (1) all the cursors, in the column of this one.
    pub fn add_cursor_line(&mut self, d: i32) {
        let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
        let rows = self.more.iter().map(|p| p.0).chain([r]);
        let edge = if d < 0 { rows.min() } else { rows.max() }.unwrap_or(r) as i32;
        if let Some(line) = usize::try_from(edge + d).ok().and_then(|to| self.ta.lines().get(to).map(|l| (to, l.chars().count()))) {
            self.add_cursor((line.0, c.min(line.1)));
        }
    }

    /// Runs `edit` at every cursor, the last one first. An edit leaves the
    /// text after it as it was, so a cursor that is done keeps its place when
    /// counted from the end of the file and of its line.
    fn at_each(&mut self, mut edit: impl FnMut(&mut Self) -> bool) -> bool {
        let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
        self.ta.cancel_selection();
        // (place, is the one the view follows)
        let mut all: Vec<((usize, usize), bool)> = self.more.iter().map(|&p| (p, false)).chain([((r, c), true)]).collect();
        all.sort_by_key(|&(p, main)| (p, !main));
        all.dedup_by_key(|a| a.0);
        let mut used = false;
        let mut from_end = vec![];
        for &(p, main) in all.iter().rev() {
            jump(&mut self.ta, p);
            used |= edit(self);
            let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
            let lines = self.ta.lines();
            from_end.push(((lines.len() - 1 - r, lines[r].chars().count() - c), main));
        }
        let lines = self.ta.lines();
        let place = |(rows, cols): (usize, usize)| {
            let r = (lines.len() - 1).saturating_sub(rows);
            (r, lines[r].chars().count().saturating_sub(cols))
        };
        let here = from_end.iter().find(|a| a.1).map(|a| place(a.0)).unwrap_or((r, c));
        // cursors that met are one cursor
        let mut more: Vec<(usize, usize)> = from_end.iter().filter(|a| !a.1).map(|a| place(a.0)).filter(|&p| p != here).collect();
        more.sort();
        more.dedup();
        self.more = more;
        jump(&mut self.ta, here);
        used
    }

    /// Whether a key does the same thing at every cursor: typing, deleting
    /// and moving. Any other key goes back to one cursor first.
    fn for_each_cursor(k: &KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match k.code {
            KeyCode::Char('w' | 'h' | 'v') if ctrl && !alt => true,
            KeyCode::Char(_) => !ctrl && !alt || (ctrl && alt),
            KeyCode::Backspace | KeyCode::Delete | KeyCode::Enter | KeyCode::Tab | KeyCode::BackTab => true,
            KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => !alt,
            _ => false,
        }
    }

    pub fn name(&self) -> String {
        self.shown().file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// The path to show: under sudoedit the real file, not the copy being edited.
    pub fn shown(&self) -> &std::path::Path {
        self.real.as_ref().unwrap_or(&self.path)
    }

    pub fn dirty(&self) -> bool {
        self.gone || self.ta.lines() != self.saved.as_slice()
    }

    pub fn save(&mut self) -> Result<()> {
        let nl = if self.crlf { "\r\n" } else { "\n" };
        let mut text = self.ta.lines().join(nl);
        if self.final_newline {
            text.push_str(nl);
        }
        let bytes = if self.latin1 {
            let byte = |c: char| u8::try_from(c as u32).map_err(|_| anyhow::anyhow!("{} is not UTF-8 text, so {c} cannot be saved in it", self.name()));
            text.chars().map(byte).collect::<Result<Vec<u8>>>()?
        } else {
            text.into_bytes()
        };
        crate::disk::save(&self.path, &bytes)?;
        self.gone = false;
        self.saved = self.ta.lines().to_vec();
        self.base = git_base(&self.path);
        self.marked.clear();
        self.mtime = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        Ok(())
    }

    /// Gives an untitled file its name and saves it. When that fails it stays untitled.
    pub fn save_as(&mut self, path: PathBuf) -> Result<()> {
        let before = std::mem::replace(&mut self.path, path);
        if let Err(e) = self.save() {
            self.path = before;
            return Err(e);
        }
        self.untitled = false;
        // the name says what the syntax is
        self.colours = Default::default();
        Ok(())
    }

    /// Whether another program wrote or removed the file since it was
    /// read or saved here.
    pub fn changed_on_disk(&self) -> bool {
        !self.untitled && std::fs::metadata(&self.path).and_then(|m| m.modified()).ok() != self.mtime
    }

    /// Reads the file again, dropping unsaved edits. The cursor stays.
    pub fn reload(&mut self) -> Result<()> {
        let mut fresh = Editor::open(self.path.clone())?;
        let c = self.ta.cursor();
        jump(&mut fresh.ta, (c.0, c.1));
        fresh.top = self.top;
        fresh.typing = self.typing;
        *self = fresh;
        Ok(())
    }

    /// Follows a change another program made to the file. Without unsaved
    /// edits the file is read again; with them the text here stays.
    pub fn disk_change(&mut self) -> Disk {
        if self.untitled {
            return Disk::Same;
        }
        let now = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if now == self.mtime {
            return Disk::Same;
        }
        if now.is_none() {
            // the text stays, and counts as unsaved so closing asks
            self.mtime = None;
            self.gone = true;
            return Disk::Gone;
        }
        // edits made here; a file that only went missing and came back is read again
        if self.ta.lines() != self.saved.as_slice() {
            // said once per change; undoing the edits here loads the file after all
            let told = now == self.warned;
            self.warned = now;
            return if told { Disk::Same } else { Disk::Conflict };
        }
        if self.reload().is_ok() { Disk::Loaded } else { Disk::Same }
    }

    pub fn goto_line(&mut self, line: usize) {
        self.goto_place(line, 1);
    }

    /// Goes to a line and column, both counted from 1.
    pub fn goto_place(&mut self, line: usize, col: usize) {
        self.more.clear();
        self.ta.cancel_selection();
        jump(&mut self.ta, (line.saturating_sub(1), col.saturating_sub(1)));
        let h = self.area.height.max(1) as usize;
        self.top = self.ta.cursor().0.saturating_sub(h / 3);
    }

    /// Moves the cursor, extending the selection when shift is held.
    pub fn go(&mut self, m: CursorMove, shift: bool) {
        self.select(shift);
        self.ta.move_cursor(m);
    }

    /// `go` to a row and column.
    fn go_to(&mut self, to: (usize, usize), shift: bool) {
        self.select(shift);
        jump(&mut self.ta, to);
    }

    fn select(&mut self, shift: bool) {
        if shift && !self.ta.is_selecting() {
            self.ta.start_selection();
        } else if !shift && self.ta.is_selecting() {
            self.ta.cancel_selection();
        }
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
        self.more.clear();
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
        self.at_each(|e| {
            e.paste_inner(text);
            true
        });
        self.record(before, 3, false);
    }

    fn paste_inner(&mut self, text: &str) {
        if self.ta.is_selecting() {
            self.ta.cut();
        }
        self.ta.insert_str(text.replace("\r\n", "\n"));
    }

    /// The selected text when it is on one line, or else the word the cursor is in or next to.
    pub fn word(&mut self) -> Option<String> {
        if let Some(t) = self.selected_text().filter(|t| !t.is_empty()) {
            return (!t.contains('\n')).then_some(t);
        }
        let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
        let line: Vec<char> = self.ta.lines()[r].chars().collect();
        let in_word = |i: &usize| line[*i].is_alphanumeric() || line[*i] == '_';
        let c = c.min(line.len());
        let start = (0..c).rev().take_while(in_word).last().unwrap_or(c);
        let end = (c..line.len()).take_while(in_word).last().map_or(c, |i| i + 1);
        (start < end).then(|| line[start..end].iter().collect())
    }

    /// The selected text when it is on one line, for a find box to open with. Every place
    /// it is in gets marked, and the cursor goes to the start of the selected one.
    pub fn find_selected(&mut self) -> Option<String> {
        let (start, _) = self.ta.selection_range()?;
        let text = self.selected_text().filter(|t| !t.is_empty() && !t.contains('\n'))?;
        self.ta.cancel_selection();
        jump(&mut self.ta, start);
        self.find(&text, false);
        Some(text)
    }

    /// Whether matches of a find are marked in the text.
    pub fn finding(&self) -> bool {
        self.ta.search_pattern().is_some()
    }

    /// The first and last row of a selection that covers more than one line.
    pub fn selected_rows(&self) -> Option<(usize, usize)> {
        let ((r1, _), (r2, c2)) = self.ta.selection_range()?;
        // a selection that ends at the start of a line does not hold that line
        let last = if c2 == 0 { r2.saturating_sub(1) } else { r2 };
        (r1 != r2).then_some((r1, last))
    }

    /// How many times `find` is in the file, or in `rows` of it.
    pub fn count(&self, find: &str, rows: Option<(usize, usize)>) -> usize {
        let (a, b) = rows.unwrap_or((0, usize::MAX));
        if find.is_empty() {
            return 0;
        }
        self.ta.lines().iter().enumerate().filter(|(i, _)| (a..=b).contains(i)).map(|(_, l)| l.matches(find).count()).sum()
    }

    /// Replaces every `find` in the file, or in `rows` of it, as one undo step. Returns how many.
    pub fn replace_all(&mut self, find: &str, with: &str, rows: Option<(usize, usize)>) -> usize {
        let n = self.count(find, rows);
        if n == 0 {
            return 0;
        }
        let (a, b) = rows.unwrap_or((0, usize::MAX));
        let before = self.snap();
        let lines = before.lines.iter().enumerate().map(|(i, l)| if (a..=b).contains(&i) { l.replace(find, with) } else { l.clone() }).collect();
        // after a replace in selected lines the cursor is on the first of them
        let cursor = rows.map_or(before.cursor, |(a, _)| (a, 0));
        self.restore(Snap { lines, cursor });
        self.record(before, 3, false);
        n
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

    /// The next match after the cursor, or with `back` the one before it. `find` stays
    /// on a match under the cursor, which is right while its text is still being typed.
    pub fn find_step(&mut self, pattern: &str, back: bool) -> bool {
        let _ = self.ta.set_search_pattern(regex::escape(pattern));
        if pattern.is_empty() {
            return false;
        }
        let found = if back { self.ta.search_back(false) } else { self.ta.search_forward(false) };
        self.ta.cancel_selection();
        found
    }

    /// Marks every `text` in the file and moves to the first one at or after
    /// the cursor. A capital in `text` makes the case count, as in the search.
    pub fn show_match(&mut self, text: &str) {
        let any_case = if text.chars().any(char::is_uppercase) { "" } else { "(?i)" };
        let _ = self.ta.set_search_pattern(format!("{any_case}{}", regex::escape(text)));
        self.ta.search_forward(true);
        self.ta.cancel_selection();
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
        jump(&mut ta, (s.cursor.0, s.cursor.1));
        self.ta = ta;
        self.more.clear();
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
        // an edit ends a find: its marks go
        let _ = self.ta.set_search_pattern("");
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
        // ctrl+alt+up and down add a cursor on the next line
        if let (KeyCode::Up | KeyCode::Down, true) = (k.code, ctrl && k.modifiers.contains(KeyModifiers::ALT)) {
            self.add_cursor_line(if k.code == KeyCode::Up { -1 } else { 1 });
            return true;
        }
        let before = self.snap();
        let kind = match k.code {
            KeyCode::Char(_) if !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => 1,
            KeyCode::Backspace | KeyCode::Delete => 2,
            _ => 3,
        };
        let space = matches!(k.code, KeyCode::Char(' ')) && self.last_kind == 1;
        let used = if self.more.is_empty() {
            self.key_inner(k)
        } else if Self::for_each_cursor(&k) {
            // without shift: several cursors have no selections
            let k = KeyEvent::new(k.code, k.modifiers - KeyModifiers::SHIFT);
            self.at_each(|e| e.key_inner(k))
        } else {
            self.more.clear();
            self.key_inner(k)
        };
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
                self.go_to((r, if c == indent { 0 } else { indent }), shift);
            }
            KeyCode::End => self.go(CursorMove::End, shift),
            KeyCode::PageUp | KeyCode::PageDown => {
                let d = if k.code == KeyCode::PageUp { -page } else { page };
                let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
                let to = (r as i32 + d).clamp(0, self.ta.lines().len() as i32 - 1);
                self.top = (self.top as i32 + d).max(0) as usize;
                self.go_to((to as usize, c), shift);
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
                jump(&mut self.ta, (r, c.saturating_sub(lead)));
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
        jump(&mut self.ta, (to as usize, c));
    }

    pub fn mouse(&mut self, m: MouseEvent) {
        let a = self.area;
        let inside = m.column >= a.x && m.column < a.x + a.width && m.row >= a.y && m.row < a.y + a.height;
        let at = |me: &Self| {
            let r = (me.top + m.row.saturating_sub(a.y) as usize).min(me.ta.lines().len() - 1);
            let x = (m.column.saturating_sub(a.x + me.gutter)) as usize + me.left;
            (r, char_at(&me.ta.lines()[r], x))
        };
        // the scrollbar: a press or a drag puts that part of the file in the middle of the view
        let on_bar = inside && m.column == a.x + a.width - 1;
        if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) && on_bar {
            self.scrolling = true;
        }
        if self.scrolling && matches!(m.kind, MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left)) {
            self.top = style::scrollbar_top(m.row.saturating_sub(a.y) as usize, a.height as usize, self.ta.lines().len());
            self.follow = false;
            return;
        }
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
            // alt+click adds a cursor, or removes the one under it
            MouseEventKind::Down(MouseButton::Left) if inside && m.modifiers.contains(KeyModifiers::ALT) => {
                let to = at(self);
                self.add_cursor(to);
            }
            MouseEventKind::Down(MouseButton::Left) if inside => {
                self.more.clear();
                let (r, c) = at(self);
                let double = self.last_click.is_some_and(|(t, x, y)| x == m.column && y == m.row && t.elapsed().as_millis() < 400);
                self.last_click = Some((std::time::Instant::now(), m.column, m.row));
                self.ta.cancel_selection();
                jump(&mut self.ta, (r, c));
                if double {
                    // select the word
                    self.ta.move_cursor(CursorMove::WordBack);
                    let wb = self.ta.cursor();
                    if wb.0 != r {
                        jump(&mut self.ta, (r, 0));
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
                jump(&mut self.ta, (r, c));
                if m.row < a.y {
                    self.top = self.top.saturating_sub(1);
                } else if m.row >= a.y + a.height {
                    self.top += 1;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.scrolling = false;
                self.dragging = false;
                if self.ta.selection_range().is_some_and(|(a, b)| a == b) {
                    self.ta.cancel_selection();
                }
            }
            _ => {}
        }
    }

    /// Shows or hides who last changed each line. The blame is of the text
    /// here, saved or not, so its lines match the ones on screen.
    pub fn toggle_blame(&mut self) -> Result<bool> {
        if self.blame.take().is_some() {
            return Ok(false);
        }
        use std::io::Write;
        if self.untitled {
            anyhow::bail!("Save the file first: ctrl+s");
        }
        let (Some(dir), Some(name)) = (self.path.parent(), self.path.file_name()) else { anyhow::bail!("No file to blame") };
        let mut git = crate::git::cmd()
            .arg("-C")
            .arg(dir)
            .args(["blame", "--line-porcelain", "--contents", "-", "--"])
            .arg(name)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let text = self.ta.lines().join("\n") + "\n";
        // git reads all of it before it answers, so writing first cannot block
        git.stdin.take().map(|mut i| i.write_all(text.as_bytes()));
        let out = git.wait_with_output()?;
        if !out.status.success() {
            anyhow::bail!("{} is in no commit yet", self.name());
        }
        let lines = parse_blame(&String::from_utf8_lossy(&out.stdout));
        if lines.len() != self.ta.lines().len() {
            anyhow::bail!("git blame gave {} lines for {} here", lines.len(), self.ta.lines().len());
        }
        self.blame = Some(Blame { text: self.ta.lines().to_vec(), lines });
        Ok(true)
    }

    /// The commit that last changed the cursor's line, when the blame is shown.
    pub fn blame_at_cursor(&self) -> Option<&BlameLine> {
        self.blame.as_ref()?.lines.get(self.ta.cursor().0).filter(|b| !b.hash.is_empty())
    }

    /// Marks for the gutter from the file in the last commit: 1 added,
    /// 2 changed, 3 lines removed below. Made again only after edits.
    fn marks(&mut self) {
        let Some(base) = &self.base else { return };
        if self.marked == self.ta.lines() {
            return;
        }
        let new = self.ta.lines();
        let (m, delta) = change_marks(base, new);
        self.delta = Some(delta);
        self.mark = m;
        // keeps the allocations of the copy made last time
        new.clone_into(&mut self.marked);
    }

    /// Draws the text and returns where the terminal cursor goes.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, hl: &Highlighter, focused: bool) -> Option<Position> {
        self.area = area;
        let n = self.ta.lines().len();
        let numw = n.to_string().len().max(3);
        // a blame of other text than this is stale: an edit hides it
        if self.blame.as_ref().is_some_and(|b| b.text != self.ta.lines()) {
            self.blame = None;
        }
        // a narrow editor has room for the age only
        let blame_w = match self.blame {
            Some(_) if area.width >= 60 => BLAME_W,
            Some(_) => 4,
            None => 0,
        };
        self.gutter = blame_w + numw as u16 + 2;
        let h = area.height as usize;
        // the last column is the scrollbar
        let w = area.width.saturating_sub(self.gutter + 1) as usize;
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
        self.colours.update(hl, &self.real.as_ref().unwrap_or(&self.path).to_string_lossy(), self.ta.lines(), self.top + h);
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
                buf.set_style(row, Style::new().bg(style::sel()));
            }
            let num_style = if is_cur { style::focus() } else { style::chrome() };
            // who last changed the line and how long ago, on the first line of each run of one commit
            if let (true, Some(b)) = (blame_w > 0, self.blame.as_ref().and_then(|b| b.lines.get(r))) {
                let first = y == 0 || self.blame.as_ref().and_then(|x| x.lines.get(r - 1)) != Some(b);
                let label = match (first, b.hash.is_empty()) {
                    (false, _) => String::new(),
                    (true, true) => "  ◌ no commit".into(),
                    (true, false) => format!("{:>3} {}", crate::git::age(b.time), b.who),
                };
                buf.set_stringn(area.x, row.y, label, blame_w as usize - 1, num_style);
            }
            buf.set_string(area.x + blame_w, row.y, format!("{:>numw$}  ", r + 1), num_style);
            // a bar for added or changed lines, as desktop editors show
            for (i, (sign, c)) in style::mark_cells(self.mark.get(r).copied().unwrap_or(0)).into_iter().enumerate() {
                buf.set_string(area.x + blame_w + numw as u16 + i as u16, row.y, sign, Style::new().fg(c));
            }
            // the text, coloured, shifted left by the horizontal scroll
            let mut col = 0usize;
            let x0 = area.x + self.gutter;
            let spans: Vec<Span> = self.colours.colours.get(r).cloned().unwrap_or_else(|| vec![Span::raw(lines[r].replace('\t', "    "))]);
            let mut last = None;
            'outer: for sp in &spans {
                for ch in sp.content.chars() {
                    let ch = style::visible(ch);
                    let cw = width(ch);
                    let Some(x) = col.checked_sub(self.left) else {
                        col += cw;
                        continue;
                    };
                    if cw == 0 {
                        // a combining mark joins the character before it
                        if let Some(at) = last {
                            let joined = format!("{}{ch}", buf[(at, row.y)].symbol());
                            buf[(at, row.y)].set_symbol(&joined);
                        }
                        continue;
                    }
                    if x + cw > w {
                        break 'outer;
                    }
                    last = Some(x0 + x as u16);
                    buf[(x0 + x as u16, row.y)].set_char(ch).set_style(sp.style);
                    // the second cell of a wide character stays empty
                    for extra in 1..cw {
                        buf[(x0 + (x + extra) as u16, row.y)].reset();
                    }
                    col += cw;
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
            // the other cursors: the terminal draws only one, so these are cells in reverse
            for &(_, c) in self.more.iter().filter(|p| p.0 == r) {
                let x = col_of(line, c);
                if x >= self.left && x - self.left < w {
                    buf[(x0 + (x - self.left) as u16, row.y)].set_style(Style::new().add_modifier(Modifier::REVERSED));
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
                            buf[(x0 + (end - self.left) as u16, row.y)].set_style(Style::new().bg(style::text_sel()));
                        }
                    }
                    paint(buf, a, b, Style::new().bg(style::text_sel()));
                }
        }
        if n == 1 && lines[0].is_empty() {
            buf.set_string(area.x + self.gutter, area.y, "Empty file", style::chrome().add_modifier(Modifier::ITALIC));
        }
        // after the cursor's line, the commit that last changed it
        if let (Some(b), Some(y)) = (self.blame_at_cursor(), cr.checked_sub(self.top).filter(|&y| y < h)) {
            let end = col_of(&lines[cr], lines[cr].chars().count()).saturating_sub(self.left) + 3;
            let note = format!("{}  {:.7}", b.subject, b.hash);
            if end + 12 < w {
                let x = area.x + self.gutter + end as u16;
                buf.set_stringn(x, area.y + y as u16, note, w - end, style::chrome().add_modifier(Modifier::ITALIC));
            }
        }
        // the scrollbar: a lighter part for the lines on screen, and a mark
        // in each row that stands for lines that differ from git
        if area.width > self.gutter + 1 {
            style::scrollbar(buf, (area.x + area.width - 1, area.y), h, n, self.top, &self.mark, self.hot);
        }
        let y = cr.checked_sub(self.top).filter(|&y| y < h)?;
        focused.then(|| Position::new(area.x + self.gutter + (ccol - self.left) as u16, area.y + y as u16))
    }

    /// Line and column for the top bar.
    pub fn position(&self) -> String {
        let ratatui_textarea::DataCursor(r, c) = self.ta.cursor();
        let mut s = format!("Ln {}, Col {}", r + 1, c + 1);
        if !self.more.is_empty() {
            s = format!("{} cursors  {s}", self.cursors());
        }
        if let Some(((r1, c1), (r2, c2))) = self.ta.selection_range() {
            // lines count as in `selected_rows`, which Replace works on
            let (n, what) = self.selected_rows().map_or((c2 - c1, "char"), |(a, b)| (b + 1 - a, "line"));
            if (r1, c1) != (r2, c2) {
                s = format!("{n} {what}{} selected  {s}", if n == 1 { "" } else { "s" });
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

/// The lines of `git blame --line-porcelain`: a header per line of the file
/// ("<hash> <line then> <line now>"), its fields, then the line after a tab.
fn parse_blame(out: &str) -> Vec<BlameLine> {
    let (mut lines, mut cur) = (vec![], BlameLine::default());
    for l in out.lines() {
        if l.starts_with('\t') {
            lines.push(std::mem::take(&mut cur));
        } else if let Some(who) = l.strip_prefix("author ") {
            cur.who = who.to_string();
        } else if let Some(t) = l.strip_prefix("author-time ") {
            cur.time = t.parse().unwrap_or(0);
        } else if let Some(s) = l.strip_prefix("summary ") {
            cur.subject = s.to_string();
        } else if cur.hash.is_empty() && l.split(' ').next().is_some_and(|h| h.len() >= 40 && h.bytes().all(|b| b.is_ascii_hexdigit())) {
            // forty zeros stand for a line that is not committed
            let hash = l.split(' ').next().unwrap_or("");
            cur.hash = if hash.bytes().all(|b| b == b'0') { String::new() } else { hash.to_string() };
            cur.who.clear();
        }
    }
    lines
}

/// The file in the last commit, or None outside git. A new file is empty
/// there, and a renamed one is read under its old name.
pub fn git_base(path: &std::path::Path) -> Option<Vec<String>> {
    let dir = path.parent()?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let git = |args: &[&str]| {
        let out = crate::git::cmd().arg("-C").arg(dir).args(args).env("GIT_OPTIONAL_LOCKS", "0").output().ok()?;
        out.status.success().then_some(out.stdout)
    };
    let prefix = decode(&git(&["rev-parse", "--show-prefix"])?).0;
    let old = git(&["show", &format!("HEAD:./{name}")]).or_else(|| {
        let moved = git(&["diff", "HEAD", "-M", "--no-relative", "--no-ext-diff", "--diff-filter=R", "--name-status", "-z"])?;
        let moved = decode(&moved).0;
        // each rename is three parts: a score, the old name and the new one
        let parts: Vec<&str> = moved.split('\0').collect();
        let here = format!("{}{name}", prefix.trim_end_matches('\n'));
        let from = parts.as_chunks::<3>().0.iter().find(|p| p[2] == here)?[1];
        git(&["show", &format!("HEAD:{from}")])
    });
    Some(old.map_or(vec![], |b| split(&decode(&b).0).0))
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn blame_and_change_marks() {
        // two lines of one commit, then a line that is not committed
        let h = "a".repeat(40);
        let out = format!(
            "{h} 1 1 2\nauthor Ada\nauthor-time 100\nsummary First\nfilename f\n\tone\n{h} 2 2\nauthor Ada\nauthor-time 100\nsummary First\n\ttwo\n{} 3 3 1\nauthor Not Committed Yet\nauthor-time 200\nsummary x\n\tthree\n",
            "0".repeat(40)
        );
        let b = super::parse_blame(&out);
        assert_eq!(b.len(), 3);
        assert_eq!((b[0].hash.as_str(), b[0].who.as_str(), b[0].time, b[0].subject.as_str()), (h.as_str(), "Ada", 100, "First"));
        assert!(b[0] == b[1] && b[2].hash.is_empty());
        // changed, kept, added; the removed line leaves a mark on the line above it
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(super::change_marks(&v("a b c d"), &v("A b c x y")), (vec![2, 0, 0, 2, 1, 0], [1, 2, 0]));
        assert_eq!(super::change_marks(&v("a b c"), &v("a c n")), (vec![3, 0, 1, 0], [1, 0, 1]));
        // one line edited and the two after it deleted: one changed line with a foot, two removed
        assert_eq!(super::change_marks(&v("a b c d e"), &v("a B e")), (vec![0, 4, 0, 0], [0, 1, 2]));
        // a press on a scrollbar row shows that part of the file, and stops at its end
        assert_eq!(crate::style::scrollbar_top(0, 10, 100), 0);
        assert_eq!(crate::style::scrollbar_top(5, 10, 100), 45);
        assert_eq!(crate::style::scrollbar_top(9, 10, 100), 85);
        assert_eq!(crate::style::scrollbar_top(9, 10, 4), 0);
    }
    #[test]
    fn keys_work_at_every_cursor() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("kelp-cursors-{}.txt", std::process::id()));
        std::fs::write(&p, "let a = 1;\nlet b = 2;\nlet c = 3;\n").unwrap();
        let mut e = super::Editor::open(p.clone()).unwrap();
        let key = |e: &mut super::Editor, code, m| e.key(KeyEvent::new(code, m));
        let text = |e: &super::Editor| e.ta.lines().join("|");
        // a cursor on each line, after "let "
        for _ in 0..4 {
            key(&mut e, KeyCode::Right, KeyModifiers::NONE);
        }
        key(&mut e, KeyCode::Down, KeyModifiers::CONTROL | KeyModifiers::ALT);
        key(&mut e, KeyCode::Down, KeyModifiers::CONTROL | KeyModifiers::ALT);
        assert_eq!((e.cursors(), e.position().as_str()), (3, "3 cursors  Ln 3, Col 5"));
        key(&mut e, KeyCode::Char('m'), KeyModifiers::NONE);
        key(&mut e, KeyCode::Char('_'), KeyModifiers::NONE);
        assert_eq!(text(&e), "let m_a = 1;|let m_b = 2;|let m_c = 3;");
        key(&mut e, KeyCode::Backspace, KeyModifiers::NONE);
        key(&mut e, KeyCode::End, KeyModifiers::NONE);
        key(&mut e, KeyCode::Enter, KeyModifiers::NONE);
        key(&mut e, KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(text(&e), "let ma = 1;|x|let mb = 2;|x|let mc = 3;|x");
        // one undo step for each key, at every cursor; undo leaves one cursor
        e.undo();
        e.undo();
        assert_eq!((text(&e), e.cursors()), ("let ma = 1;|let mb = 2;|let mc = 3;".to_string(), 1));
        // two cursors on one line, and a paste at both; cursors that meet become one
        e.goto_line(1);
        e.add_cursor((0, 4));
        e.paste_text("<>");
        assert_eq!(text(&e), "<>let <>ma = 1;|let mb = 2;|let mc = 3;");
        key(&mut e, KeyCode::Home, KeyModifiers::NONE);
        assert_eq!(e.cursors(), 1);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn replace_all_in_the_file_or_in_rows() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("kelp-replace-{}.txt", std::process::id()));
        std::fs::write(&p, "a total\ntotal total\nend total\n").unwrap();
        let mut e = super::Editor::open(p.clone()).unwrap();
        assert_eq!((e.count("total", None), e.count("total", Some((1, 1)))), (4, 2));
        assert_eq!(e.replace_all("total", "n", Some((1, 1))), 2);
        assert_eq!(e.ta.lines().join("|"), "a total|n n|end total");
        assert_eq!(e.replace_all("total", "", None), 2);
        e.undo();
        assert_eq!(e.ta.lines().join("|"), "a total|n n|end total");
        // the word the cursor is in, for the search and replace boxes
        e.goto_line(3);
        assert_eq!(e.word().as_deref(), Some("end"));
        let _ = std::fs::remove_file(p);
    }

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

    #[test]
    fn odd_files_are_saved_byte_for_byte() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("kelp-odd-{}.txt", std::process::id()));
        let cases: [&[u8]; 8] = [
            b"caf\xe9 latin-1\nplain\n",
            b"unix\ndos\r\nunix2\n",
            b"all\r\ndos\r\n",
            b"dos\r\nno final break",
            b"\xef\xbb\xbfbyte-order mark\n",
            b"no final break",
            b"\n",
            b"\n\n",
        ];
        for bytes in cases {
            std::fs::write(&p, bytes).unwrap();
            let mut e = super::Editor::open(p.clone()).unwrap();
            // type a letter at the start and remove it, so the save writes the buffer
            e.ta.insert_char('x');
            e.ta.delete_char();
            e.save().unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), bytes, "{:?}", String::from_utf8_lossy(bytes));
        }
        // Latin-1: é typed into the file is saved as the byte E9, and 文 is refused
        std::fs::write(&p, b"caf\xe9\n").unwrap();
        let mut e = super::Editor::open(p.clone()).unwrap();
        assert_eq!(e.ta.lines()[0], "café");
        e.ta.insert_char('é');
        e.save().unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"\xe9caf\xe9\n");
        e.ta.insert_char('文');
        assert!(e.save().is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"\xe9caf\xe9\n");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn the_cursor_reaches_lines_past_65535() {
        let _lock = crate::SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("kelp-long-{}.txt", std::process::id()));
        std::fs::write(&p, "  ab\n".repeat(70_000)).unwrap();
        let mut e = super::Editor::open(p.clone()).unwrap();
        e.goto_line(69_000);
        assert_eq!(e.ta.cursor().0, 68_999);
        // Home and End stay on the line
        e.key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        e.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!((e.ta.cursor().0, e.ta.cursor().1), (68_999, 2));
        let _ = std::fs::remove_file(&p);
    }
}
