use crate::git::{File, Kind, Section};
use std::collections::{HashMap, HashSet};
use crate::notes::Note;
use crate::style::{self, Tints};
use crate::syntax::Highlighter;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

/// The button that adds a note on a line. A word, since + already marks added lines.
pub const NOTE_BUTTON: &str = "[note]";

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
    /// the note's line is not in the diff, so the box names it
    lost: bool,
}

pub struct Diff {
    pub files: Vec<File>,
    /// spans[file][hunk][line], None until the hunk is first on screen
    spans: Vec<Vec<Option<Vec<Vec<Span<'static>>>>>>,
    /// words[file][hunk]: the changed words of each line, None until on screen
    words: Vec<Vec<Option<Marks>>>,
    /// columns of code scrolled off to the left
    pub left: usize,
    tints: Tints,
    pub mode: Mode,
    rows: Vec<Row>,
    pub cursor: usize,
    pub scroll: usize,
    pub height: usize,
    pub notes: Vec<Note>,
    note_rows: Vec<NoteRow>,
    width: u16,
    /// how many digits the longest line number has
    numw: usize,
    /// the longest line of code in columns, counted when first asked for
    longest: std::cell::OnceCell<usize>,
    /// where the old/new columns meet, in thousandths of the width
    split: u16,
    /// folded files by section and path, each with `seen` of its diff then: a
    /// reload moves a fold with its file, and drops it when the diff changed
    pub folded: HashMap<(Section, String), u64>,
    /// conflicted files whose text has no conflict markers left
    pub unmarked: HashSet<String>,
    /// whether the diff has the keys; the cursor row is bold only then
    pub focused: bool,
    /// the other end of a selection of rows, made with shift+arrows or a drag
    pub anchor: Option<usize>,
    /// the selection came from v, so moving extends it instead of ending it
    pub visual: bool,
    /// the row under the mouse and whether on the left column, for the note button
    pub hover: Option<(usize, bool)>,
}

/// What a row shows, in terms that outlast a reload, to find it again.
pub struct Mark {
    section: Section,
    path: String,
    /// the file's place among the files of its section
    file_i: usize,
    /// the hunk's place in the file and the lines it covers, see `stable`
    hunk: Option<(usize, (u32, u32))>,
    /// the line: kind, text, number (see `stable`), rows below the hunk header
    line: Option<(Kind, String, Option<u32>, usize)>,
    /// a note's id and the row within its box
    note: Option<(String, usize)>,
    row: usize,
    /// rows between the top of the view and this row
    from_top: usize,
}

/// The line number that staging leaves alone: the old file's for staged
/// changes, the new file's otherwise.
fn stable(section: Section, l: &crate::git::Line) -> Option<u32> {
    if section == Section::Staged { l.old } else { l.new }
}

/// The first and last `stable` line numbers of a hunk.
fn span(section: Section, h: &crate::git::Hunk) -> (u32, u32) {
    let nums = || h.lines.iter().filter_map(|l| stable(section, l));
    (nums().min().unwrap_or(0), nums().max().unwrap_or(0))
}

/// For each line of a hunk, the char ranges of the words that changed.
type Marks = Vec<Vec<(usize, usize)>>;

/// Which line numbers a cell shows: both in one column, else its side's.
#[derive(Clone, Copy, PartialEq)]
enum Col {
    Both,
    Old,
    New,
}

/// A number that changes when the file's diff does, to tell whether a folded file was read as it is now.
fn seen(f: &File) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (f.status, f.binary).hash(&mut h);
    for hunk in &f.hunks {
        hunk.raw.hash(&mut h);
    }
    h.finish()
}

/// The columns a character takes: two for wide ones, four for a tab.
fn cols(c: char) -> usize {
    if c == '\t' { 4 } else { unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) }
}

/// Code split into words, runs of spaces, and single other characters.
fn tokens(s: &str) -> Vec<&str> {
    let class = |c: char| if c.is_alphanumeric() || c == '_' { 1 } else if c.is_whitespace() { 2 } else { 0 };
    let (mut out, mut start, mut prev) = (vec![], 0, None);
    for (i, c) in s.char_indices() {
        let k = class(c);
        if prev.is_some_and(|p| p != k || k == 0) {
            out.push(&s[start..i]);
            start = i;
        }
        prev = Some(k);
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// For each line of a hunk, the char ranges that differ from the line it
/// replaced or was replaced by. Lines with under a third in common get none.
fn word_marks(hunk: &crate::git::Hunk) -> Marks {
    use similar::DiffOp;
    let n = hunk.lines.len();
    let mut out = vec![vec![]; n];
    let mut i = 0;
    while i < n {
        // the k-th removed line of a run pairs with the k-th added one after it
        let dels: Vec<usize> = (i..n).take_while(|&j| hunk.lines[j].kind == Kind::Del).collect();
        i += dels.len();
        let adds: Vec<usize> = (i..n).take_while(|&j| hunk.lines[j].kind == Kind::Add).collect();
        i += adds.len().max(usize::from(dels.is_empty()));
        for (&d, &a) in dels.iter().zip(&adds) {
            // tabs are four columns, as the highlighter draws them
            let (old, new) = (hunk.lines[d].text.replace('\t', "    "), hunk.lines[a].text.replace('\t', "    "));
            if old.len().max(new.len()) > 5000 {
                // too long to compare word by word: mark what lies between the common start and end
                let (x, y): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
                let pre = x.iter().zip(&y).take_while(|(p, q)| p == q).count();
                let post = x[pre..].iter().rev().zip(y[pre..].iter().rev()).take_while(|(p, q)| p == q).count();
                if (pre + post) * 3 >= x.len().max(y.len()) {
                    out[d] = vec![(pre, x.len() - post)];
                    out[a] = vec![(pre, y.len() - post)];
                }
                continue;
            }
            let (x, y) = (tokens(&old), tokens(&new));
            let starts = |t: &[&str]| -> Vec<usize> {
                let mut at = vec![0];
                at.extend(t.iter().scan(0, |n, s| {
                    *n += s.chars().count();
                    Some(*n)
                }));
                at
            };
            let (xs, ys) = (starts(&x), starts(&y));
            let (mut same, mut dm, mut am) = (0, vec![], vec![]);
            for op in similar::capture_diff_slices(similar::Algorithm::Myers, &x, &y) {
                match op {
                    DiffOp::Equal { old_index, len, .. } => same += xs[old_index + len] - xs[old_index],
                    DiffOp::Delete { old_index, old_len, .. } => dm.push((xs[old_index], xs[old_index + old_len])),
                    DiffOp::Insert { new_index, new_len, .. } => am.push((ys[new_index], ys[new_index + new_len])),
                    DiffOp::Replace { old_index, old_len, new_index, new_len } => {
                        dm.push((xs[old_index], xs[old_index + old_len]));
                        am.push((ys[new_index], ys[new_index + new_len]));
                    }
                }
            }
            if same * 3 >= old.chars().count().max(new.chars().count()) {
                out[d] = dm;
                out[a] = am;
            }
        }
    }
    out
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
        let mut d = Self::unbuilt(files, tints);
        d.build_rows();
        d
    }

    /// A diff whose rows are not made yet.
    fn unbuilt(files: Vec<File>, tints: Tints) -> Self {
        // filled in by `highlight` for the hunks on screen
        let spans = files.iter().map(|f| vec![None; f.hunks.len()]).collect();
        let words = files.iter().map(|f| vec![None; f.hunks.len()]).collect();
        let last = files.iter().flat_map(|f| &f.hunks).flat_map(|h| &h.lines).flat_map(|l| [l.old, l.new]).flatten().max().unwrap_or(1);
        let numw = last.to_string().len();
        Diff { files, spans, words, left: 0, tints, mode: Mode::Split, rows: vec![], cursor: 0, scroll: 0, height: 1, notes: vec![], note_rows: vec![], width: 80, numw, longest: Default::default(), split: 500, folded: HashMap::new(), unmarked: HashSet::new(), focused: true, anchor: None, visual: false, hover: None }
    }

    /// `files` in place of the ones in `old`, laid out the same way. Hunks that
    /// did not change keep their colours. Also returns the paths of files that
    /// were folded and are open again, since their diff changed.
    pub fn replacing(old: Diff, files: Vec<File>, notes: Vec<Note>) -> (Diff, Vec<String>) {
        let mut d = Self::unbuilt(files, old.tints);
        (d.mode, d.width, d.split, d.height) = (old.mode, old.width, old.split, old.height);
        (d.left, d.hover, d.focused, d.notes) = (old.left, old.hover, old.focused, notes);
        let mut done: HashMap<&str, Vec<(&crate::git::Hunk, Option<_>, Option<_>)>> = HashMap::new();
        for ((f, spans), words) in old.files.iter().zip(old.spans).zip(old.words) {
            for ((h, s), w) in f.hunks.iter().zip(spans).zip(words) {
                if s.is_some() {
                    done.entry(&f.path).or_default().push((h, s, w));
                }
            }
        }
        for (fi, f) in d.files.iter().enumerate() {
            let Some(known) = done.get_mut(f.path.as_str()) else { continue };
            for (hi, h) in f.hunks.iter().enumerate() {
                // the first line holds the line numbers, which an edit above moves
                if let Some(k) = known.iter().position(|(o, ..)| o.raw[1..] == h.raw[1..]) {
                    let (_, s, w) = known.swap_remove(k);
                    (d.spans[fi][hi], d.words[fi][hi]) = (s, w);
                }
            }
        }
        let opened = d.keep_folds(old.folded);
        (d, opened)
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
                self.words[f][h] = Some(word_marks(hunk));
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
        let (cursor, anchor) = (self.mark(self.cursor), self.anchor.and_then(|a| self.mark(a)));
        self.notes = notes;
        self.build_rows();
        self.anchor = anchor.map(|a| self.find(&a));
        if let Some(c) = cursor {
            self.restore(&c);
        }
    }

    /// Notes wrap to the view width, so a new width rebuilds the rows.
    pub fn set_width(&mut self, w: u16) {
        if w != self.width {
            self.width = w;
            self.rebuild();
        }
    }

    /// Note boxes follow the column split, so a new split rebuilds the rows.
    pub fn set_split(&mut self, split: u16) {
        if split != self.split {
            self.split = split;
            self.rebuild();
        }
    }

    pub fn width(&self) -> u16 {
        self.width
    }

    /// The width of the old column in two-column mode.
    pub fn half(&self) -> u16 {
        (self.width as u32 * self.split as u32 / 1000) as u16
    }

    /// Adds the rows of every thread anchored at `side`:`line` of `path`.
    fn push_notes(&mut self, rows: &mut Vec<Row>, path: &str, at: &[(&str, u32)], lost: bool) {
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
                    self.note_rows.push(NoteRow { note: i, part, text, lost });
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
            if self.folded.contains_key(&(f.section, f.path.clone())) {
                continue;
            }
            if f.hunks.is_empty() {
                rows.push(Row::Message(fi));
            }
            // notes whose line is in no hunk go under the file name, once: a
            // file both staged and changed has them under its second name
            let shown = |g: &File, n: &Note| {
                g.hunks.iter().flat_map(|h| &h.lines).any(|l| {
                    (n.side == "new" && l.new == Some(n.line)) || (n.side == "old" && l.old == Some(n.line) && l.kind == Kind::Del)
                })
            };
            let last_entry = !self.notes.is_empty() && !files[fi + 1..].iter().any(|g| g.path == f.path);
            let lost: Vec<(String, u32)> = self
                .notes
                .iter()
                .filter(|n| n.parent.is_none() && n.file == f.path && last_entry && !files.iter().any(|g| g.path == f.path && shown(g, n)))
                .map(|n| (n.side.clone(), n.line))
                .collect();
            // one call: two notes on the same line are each listed once
            if !lost.is_empty() {
                let at: Vec<(&str, u32)> = lost.iter().map(|(s, l)| (s.as_str(), *l)).collect();
                self.push_notes(&mut rows, &f.path, &at, true);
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
                        self.push_notes(&mut rows, &f.path, &anchor(l), false);
                    }
                    continue;
                }
                // pair each run of removed lines with the added lines after it
                let mut i = 0;
                while i < h.lines.len() {
                    if h.lines[i].kind == Kind::Ctx {
                        rows.push(Row::Pair(fi, hi, Some(i), Some(i)));
                        self.push_notes(&mut rows, &f.path, &anchor(&h.lines[i]), false);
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
                        self.push_notes(&mut rows, &f.path, &at, false);
                    }
                }
            }
        }
        self.files = files;
        self.rows = rows;
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    /// Describes row `i` so `find` can locate it after the rows are rebuilt.
    pub fn mark(&self, i: usize) -> Option<Mark> {
        let row = *self.rows.get(i)?;
        let note = match row {
            Row::Note(k) => {
                let n = self.note_rows[k].note;
                let same = |j: &usize| matches!(self.rows[*j], Row::Note(x) if self.note_rows[x].note == n);
                let first = (0..=i).rev().take_while(same).last()?;
                Some((self.notes[n].id.clone(), i - first))
            }
            _ => None,
        };
        // a gap or heading belongs to the file below it, other rows to the one above
        let (f, h) = match row {
            Row::Gap | Row::Section(..) => self.rows[i..].iter().find_map(|r| match *r {
                Row::File(f) => Some((f, None)),
                _ => None,
            })?,
            _ => self.rows[..=i].iter().rev().find_map(|r| match *r {
                Row::File(f) | Row::Message(f) => Some((f, None)),
                Row::Hunk(f, h) | Row::Line(f, h, _) | Row::Pair(f, h, ..) => Some((f, Some(h))),
                _ => None,
            })?,
        };
        let file = &self.files[f];
        let sec = file.section;
        let head = h.and_then(|h| self.rows[..=i].iter().rposition(|r| matches!(r, Row::Hunk(a, b) if (*a, *b) == (f, h))));
        // a note stands for the line it is on: when the note is deleted, the cursor goes there
        let at = (0..=i).rev().find(|&j| !matches!(self.rows[j], Row::Note(_))).unwrap_or(i);
        let line = match (self.rows[at], h) {
            (Row::Line(_, _, l), Some(h)) => Some(&file.hunks[h].lines[l]),
            (Row::Pair(_, _, a, b), Some(h)) => {
                let both = [b, a].into_iter().flatten().map(|x| &file.hunks[h].lines[x]);
                both.clone().find(|l| stable(sec, l).is_some()).or(both.clone().next())
            }
            _ => None,
        };
        Some(Mark {
            section: sec,
            path: file.path.clone(),
            file_i: self.files[..f].iter().filter(|g| g.section == sec).count(),
            hunk: h.map(|h| (h, span(sec, &file.hunks[h]))),
            line: line.map(|l| (l.kind, l.text.clone(), stable(sec, l), at - head.unwrap_or(at))),
            note,
            row: i,
            from_top: i.saturating_sub(self.scroll),
        })
    }

    /// The row `m` describes: the same line, else its hunk, else the hunk
    /// or file now in its place (the next one after a stage).
    pub fn find(&self, m: &Mark) -> usize {
        let last = self.rows.len().saturating_sub(1);
        if let Some((id, off)) = &m.note {
            let is = |r: &Row| matches!(r, Row::Note(k) if self.notes[self.note_rows[*k].note].id == *id);
            if let Some(first) = self.rows.iter().position(is) {
                let n = self.rows[first..].iter().take_while(|r| is(r)).count();
                return first + (*off).min(n - 1);
            }
        }
        let mine: Vec<usize> = (0..self.files.len()).filter(|&f| self.files[f].section == m.section).collect();
        let same = mine.iter().copied().find(|&f| self.files[f].path == m.path);
        let Some(f) = same.or_else(|| mine.get(m.file_i.min(mine.len().saturating_sub(1))).copied()) else { return m.row.min(last) };
        let file_row = self.rows.iter().position(|r| matches!(r, Row::File(x) if *x == f)).unwrap_or(m.row.min(last));
        let hunks = &self.files[f].hunks;
        let (Some((hi, was)), true) = (m.hunk, same.is_some() && !hunks.is_empty() && !self.is_folded(f)) else { return file_row };
        let overlap = (0..hunks.len()).find(|&h| {
            let now = span(m.section, &hunks[h]);
            now.0 <= was.1 && was.0 <= now.1
        });
        let h = overlap.unwrap_or(hi.min(hunks.len() - 1));
        let Some(head) = self.rows.iter().position(|r| matches!(r, Row::Hunk(a, b) if (*a, *b) == (f, h))) else { return file_row };
        let (Some((kind, text, num, off)), Some(_)) = (&m.line, overlap) else { return head };
        let end = (head + 1..self.rows.len()).find(|&i| !matches!(self.rows[i], Row::Line(..) | Row::Pair(..) | Row::Note(_))).unwrap_or(self.rows.len());
        let has = |i: usize, test: &dyn Fn(&crate::git::Line) -> bool| match self.rows[i] {
            Row::Line(_, _, l) => test(&hunks[h].lines[l]),
            Row::Pair(_, _, a, b) => [a, b].into_iter().flatten().any(|x| test(&hunks[h].lines[x])),
            _ => false,
        };
        let by_num = (head + 1..end).find(|&i| has(i, &|l| num.is_some() && stable(m.section, l) == *num && l.text == *text));
        let by_text = || (head + 1..end).filter(|&i| has(i, &|l| l.kind == *kind && l.text == *text)).min_by_key(|&i| (i - head).abs_diff(*off));
        by_num.or_else(by_text).unwrap_or((head + off).min(end - 1))
    }

    /// Puts the cursor on the row `m` describes, at the same height in the view.
    pub fn restore(&mut self, m: &Mark) {
        self.cursor = self.find(m);
        self.scroll = self.cursor.saturating_sub(m.from_top).min(self.rows.len().saturating_sub(self.height));
        self.move_cursor(0);
    }

    /// Rebuilds the rows and keeps the cursor and selection on what they were on.
    fn rebuild(&mut self) {
        let (cursor, anchor) = (self.mark(self.cursor), self.anchor.and_then(|a| self.mark(a)));
        self.build_rows();
        self.anchor = anchor.map(|a| self.find(&a));
        if let Some(c) = cursor {
            self.restore(&c);
        }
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

    /// Puts the cursor on the note with this id, unfolding its file.
    /// Returns false when the diff does not show the note.
    pub fn goto_note(&mut self, id: &str) -> bool {
        let Some(path) = self.notes.iter().find(|n| n.id == id).map(|n| n.file.clone()) else { return false };
        if self.folded.keys().any(|(_, p)| *p == path) {
            self.folded.retain(|(_, p), _| *p != path);
            self.build_rows();
        }
        let Some(i) = self.rows.iter().position(|r| matches!(r, Row::Note(k) if self.notes[self.note_rows[*k].note].id == id)) else { return false };
        self.cursor = i;
        self.scroll = i.saturating_sub(self.height / 3).min(self.rows.len().saturating_sub(self.height));
        self.move_cursor(0);
        true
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
        if self.cursor < self.first_shown() {
            self.scroll = self.cursor;
            // the row above goes under the pinned file name, so the cursor's row stays in view
            self.scroll -= usize::from(self.pinned().is_some());
        } else if self.cursor >= self.scroll + self.height {
            self.scroll = self.cursor + 1 - self.height;
        }
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max = self.rows.len().saturating_sub(self.height) as isize;
        self.scroll = (self.scroll as isize + delta).clamp(0, max) as usize;
        let first = self.first_shown();
        self.cursor = self.cursor.clamp(first, (self.scroll + self.height).saturating_sub(1).max(first));
    }

    /// The file whose name is drawn over the top row, since its own row is scrolled away.
    fn pinned(&self) -> Option<usize> {
        // a view of one or two rows has no room for it
        if self.scroll == 0 || self.height < 3 || matches!(self.rows.get(self.scroll), None | Some(Row::File(_) | Row::Gap | Row::Section(..))) {
            return None;
        }
        self.rows[..self.scroll].iter().rev().find_map(|r| match r {
            Row::File(f) => Some(*f),
            _ => None,
        })
    }

    /// The first row in view: the pinned file name covers the one at the top.
    fn first_shown(&self) -> usize {
        self.scroll + usize::from(self.pinned().is_some())
    }

    /// The file whose name is on row `row` of the view, pinned or in its place.
    pub fn name_at(&self, row: u16) -> Option<usize> {
        match (row, self.pinned()) {
            (0, Some(f)) => Some(f),
            _ => match self.rows.get(self.scroll + row as usize) {
                Some(Row::File(f)) => Some(*f),
                _ => None,
            },
        }
    }

    /// The row of the diff drawn on row `row` of the view; None under the pinned name and past the end.
    pub fn row_at(&self, row: u16) -> Option<usize> {
        let i = self.scroll + row as usize;
        (i >= self.first_shown() && i < self.rows.len()).then_some(i)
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
        let Some(f) = self.name_at(row) else { return self.select_row(row) };
        if col < 2 {
            let folded = self.is_folded(f);
            self.fold(f, !folded);
        } else if row == 0 && self.pinned().is_some() {
            // the pinned name leads to the top of its file
            self.goto_file(f);
        } else {
            self.select_row(row);
        }
    }

    /// How many rows the diff has, shown or not.
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn select_row(&mut self, row: u16) {
        let i = (self.scroll + row as usize).max(self.first_shown());
        if i < self.rows.len() {
            self.cursor = i;
        }
    }

    pub fn is_folded(&self, f: usize) -> bool {
        self.folded.contains_key(&(self.files[f].section, self.files[f].path.clone()))
    }

    /// Folds or unfolds file `f` and puts the cursor on its name.
    pub fn fold(&mut self, f: usize, fold: bool) {
        let key = (self.files[f].section, self.files[f].path.clone());
        if fold {
            self.folded.insert(key, seen(&self.files[f]));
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
        self.folded = if all { HashMap::new() } else { self.files.iter().map(|f| ((f.section, f.path.clone()), seen(f))).collect() };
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

    /// The row with a file's name, status and line counts.
    fn file_header(&self, buf: &mut Buffer, r: Rect, f: usize, sel: bool) {
        let file = &self.files[f];
        let st = if sel { style::selected() } else { style::focus() };
        buf.set_style(r, st);
        let status = Span::styled(format!("{} ", file.status), Style::new().fg(style::status(file.status)));
        let (label, label_style) = match file.section {
            Section::Staged => ("  ✓ staged", style::focus()),
            Section::Conflicts => ("  conflict", Style::new().fg(style::DEL)),
            _ => ("", style::chrome()),
        };
        let chevron = if self.is_folded(f) { "▸ " } else { "▾ " };
        let from = file.renamed_from().map_or(String::new(), |old| format!("{old} → "));
        Line::from(vec![
            Span::styled(chevron, style::chrome()),
            status,
            Span::styled(from, style::chrome().patch(st)),
            Span::styled(file.path.clone(), st),
            Span::styled(label, label_style),
        ])
        .render(r, buf);
        // as in the git pane: a count of zero is left out
        let mut counts = vec![];
        if file.added > 0 {
            counts.push(Span::styled(format!("+{}", file.added), Style::new().fg(style::ADD)));
        }
        if file.removed > 0 {
            counts.push(Span::styled(format!(" −{}", file.removed), Style::new().fg(style::DEL)));
        }
        counts.push(Span::raw(" "));
        if !file.hunks.is_empty() {
            Line::from(counts).right_aligned().render(r, buf);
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
                // a note outside the hunks says which line it is on
                let place = match (nr.lost && n.parent.is_none(), n.side.as_str()) {
                    (false, _) => String::new(),
                    (true, "old") => format!(" on old line {}", n.line),
                    (true, _) => format!(" on line {}", n.line),
                };
                let stale = if n.stale && n.parent.is_none() { ", line changed since" } else { "" };
                let title = format!(" {mark}{who}{place}{stale} ");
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

    /// How far a row's code shifts left so its first changed word shows,
    /// when that word starts past the `room` columns the code has.
    fn reveal(&self, f: usize, h: usize, lines: [Option<usize>; 2], room: usize) -> usize {
        if self.left > 0 {
            return self.left;
        }
        let Some(Some(marks)) = self.words[f].get(h) else { return 0 };
        // the column of a line's first changed character
        let column = |l: usize| {
            let at = marks.get(l)?.first()?.0;
            // the marks count characters with each tab as four spaces
            Some(self.files[f].hunks[h].lines[l].text.replace('\t', "    ").chars().take(at).map(cols).sum::<usize>())
        };
        let first = lines.into_iter().flatten().filter_map(column).min();
        match first {
            Some(c) if c + 4 > room => c.saturating_sub(room / 4),
            _ => 0,
        }
    }

    /// The columns code gets in a cell `width` wide, after rail, numbers and sign.
    fn code_room(&self, width: u16, col: Col) -> usize {
        let nums = if col == Col::Both { 2 * self.numw + 2 } else { self.numw + 1 };
        (width as usize).saturating_sub(nums + 3)
    }

    /// The longest line of code, in columns, to stop scrolling right past it.
    pub fn longest(&self) -> usize {
        *self.longest.get_or_init(|| self.files.iter().flat_map(|f| &f.hunks).flat_map(|h| &h.lines).map(|l| l.text.chars().map(cols).sum()).max().unwrap_or(0))
    }

    /// Paints one side of a line: rail, number, sign, code. `shift` columns
    /// of the code are off to the left.
    fn cell(&self, buf: &mut Buffer, area: Rect, (f, h, l): (usize, usize, Option<usize>), col: Col, sel: bool, shift: usize) {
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
        let w = self.numw;
        let num = |n: Option<u32>| n.map_or(" ".repeat(w), |n| format!("{n:>w$}"));
        let gutter = match col {
            Col::Both => format!("{} {} ", num(line.old), num(line.new)),
            Col::Old => format!("{} ", num(line.old)),
            Col::New => format!("{} ", num(line.new)),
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
        let code = match &self.spans[f][h] {
            Some(hunk) => hunk[li].clone(),
            None => vec![Span::raw(line.text.clone())],
        };
        // the words that changed get a stronger tint
        let strong = if line.kind == Kind::Add { self.tints.add_strong } else { self.tints.del_strong };
        let marks: &[(usize, usize)] = self.words[f][h].as_ref().and_then(|m| m.get(li)).map_or(&[], |m| m.as_slice());
        // the part that fits, counted in columns: wide characters take two.
        // Only that part is collected, since a line can be megabytes long.
        let room = self.code_room(area.width, col);
        let (mut skipped, mut used, mut more) = (0, 0, false);
        let mut shown: Vec<(char, Style)> = vec![];
        for (i, (c, st)) in code.iter().flat_map(|s| s.content.chars().map(move |c| (c, s.style))).enumerate() {
            let w = cols(c);
            if skipped < shift {
                skipped += w;
            } else if used + w > room {
                more = true;
                break;
            } else {
                used += w;
                shown.push((c, if marks.iter().any(|&(a, b)| a <= i && i < b) { st.bg(strong) } else { st }));
            }
        }
        // a … marks code cut off at either end
        if let (true, Some(c)) = (shift > 0, shown.first_mut()) {
            *c = ('…', style::chrome());
        }
        if let (true, Some(c)) = (more, shown.last_mut()) {
            *c = ('…', style::chrome());
        }
        // runs of one style become one span again
        let mut code: Vec<Span> = vec![];
        for (c, st) in shown {
            match code.last_mut() {
                Some(last) if last.style == st => last.content.to_mut().push(c),
                _ => code.push(Span::styled(c.to_string(), st)),
            }
        }
        spans.extend(code);
        Line::from(spans).style(row_style).render(area, buf);
    }
}

impl Widget for &Diff {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render_rows(area, buf);
        // the name of the file at the top stays pinned while its lines scroll
        if let Some(f) = self.pinned() {
            let r = Rect { height: 1, ..area };
            ratatui::widgets::Clear.render(r, buf);
            self.file_header(buf, r, f, false);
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
                        Section::Staged => ("Staged", "will be committed", ratatui::style::Color::Reset),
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
                        ('U', _) if file.section == Section::Commit => "Changed on both sides of a merge; the combined diff is not shown",
                        ('U', _) if self.unmarked.contains(&file.path) => "No conflict markers are left in the file: mark it resolved (s)",
                        ('U', _) => "Conflict: fix it in your editor (e), then mark it resolved (s)",
                        (_, true) => "Binary file, not shown",
                        ('?', _) if file.path.ends_with('/') => "A folder with its own git repository: its files are not shown here",
                        ('?' | 'A', _) => "An empty file",
                        ('D', _) => "An empty file, removed",
                        // lines changed, and none of them shows: whitespace is hidden
                        _ if file.added + file.removed > 0 => "Only spaces or tabs changed here",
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
                Row::Line(f, h, l) => {
                    let shift = self.reveal(f, h, [Some(l), None], self.code_room(r.width, Col::Both));
                    self.cell(buf, r, (f, h, Some(l)), Col::Both, sel, shift)
                }
                Row::Pair(f, h, a, b) => {
                    let half = self.half().min(r.width);
                    let left = Rect { width: half, ..r };
                    let right = Rect { x: r.x + half, width: r.width - half, ..r };
                    // both sides shift alike, so the changed words line up
                    let shift = self.reveal(f, h, [a, b], self.code_room(left.width.min(right.width), Col::Old));
                    self.cell(buf, left, (f, h, a), Col::Old, sel, shift);
                    self.cell(buf, right, (f, h, b), Col::New, sel, shift);
                }
            }
            // a button that adds a note on this line, as in hunk
            if let Some((x, _)) = self.plus_at(i) {
                buf.set_string(r.x + x, r.y, NOTE_BUTTON, style::chrome());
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
    /// one just staged, keeps its fold in the new section. A file whose diff
    /// changed opens again: returns the paths of those.
    pub fn keep_folds(&mut self, old: HashMap<(Section, String), u64>) -> Vec<String> {
        let mut changed = vec![];
        self.folded = HashMap::new();
        for ((sec, path), was) in old {
            let same = self.files.iter().find(|f| f.section == sec && f.path == path);
            let Some(f) = same.or_else(|| self.files.iter().find(|f| f.path == path)) else { continue };
            if seen(f) == was {
                self.folded.insert((f.section, path), was);
            } else if !changed.contains(&path) {
                changed.push(path);
            }
        }
        self.build_rows();
        changed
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

    /// Where the button that adds a note is drawn on row `i`: the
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
        let room = NOTE_BUTTON.len() as u16 + 1;
        let x = match (self.shown(), left) {
            (Mode::Split, true) => self.half().saturating_sub(room),
            _ => w.saturating_sub(room),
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

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: &str = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n one\n-let x = 1;\n+let x = 2;\n three\n@@ -10,3 +10,3 @@\n ten\n-eleven\n+ELEVEN\n twelve\n";

    fn diff(text: &str) -> Diff {
        let c = ratatui::style::Color::Reset;
        let mut d = Diff::new(crate::git::parse(text, Section::Changes), Tints { add: c, del: c, add_strong: c, del_strong: c, dark: true, hover: c });
        d.height = 30;
        d
    }

    #[test]
    fn cursor_takes_the_next_hunk_when_its_hunk_is_staged() {
        let d = diff(TWO);
        let on_change = d.rows.iter().position(|r| matches!(r, Row::Line(0, 0, 1))).unwrap();
        let mark = d.mark(on_change).unwrap();
        // staging the first hunk leaves only the second in this section
        let rest = format!("{}@@ -10,3 +10,3 @@\n ten\n-eleven\n+ELEVEN\n twelve\n", TWO.split("@@ -1,3").next().unwrap());
        let mut after = diff(&rest);
        after.restore(&mark);
        assert!(matches!(after.rows[after.cursor], Row::Hunk(0, 0)));
    }

    #[test]
    fn cursor_stays_on_its_line_when_rows_are_added_above() {
        let d = diff(TWO);
        let line = d.rows.iter().position(|r| matches!(r, Row::Line(0, 1, 2))).unwrap();
        let mark = d.mark(line).unwrap();
        let mut after = diff(TWO);
        let note = Note { id: "n1".into(), file: "a.txt".into(), side: "new".into(), line: 1, body: "x".into(), author: "user".into(), parent: None, anchor: vec![], stale: false, source: None };
        after.set_notes(vec![note]);
        after.restore(&mark);
        assert!(matches!(after.rows[after.cursor], Row::Line(0, 1, 2)));
        assert_eq!(after.cursor, line + 3);
    }

    #[test]
    fn notes_that_go_or_lose_their_line() {
        let note = |id: &str, line| Note { id: id.into(), file: "a.txt".into(), side: "new".into(), line, body: "x".into(), author: "user".into(), parent: None, anchor: vec![], stale: false, source: None };
        // the cursor is on a note under "+ELEVEN"; the note is deleted: the cursor takes that line
        let mut d = diff(TWO);
        d.set_notes(vec![note("n1", 11)]);
        let on_note = d.rows.iter().position(|r| matches!(r, Row::Note(_))).unwrap();
        let mark = d.mark(on_note + 1).unwrap();
        let mut after = diff(TWO);
        after.restore(&mark);
        assert!(matches!(after.rows[after.cursor], Row::Line(0, 1, 2)));
        // two notes on a line that is in no hunk are each listed once
        let mut d = diff(TWO);
        d.set_notes(vec![note("n1", 50), note("n2", 50)]);
        assert_eq!(d.note_rows.iter().filter(|r| matches!(r.part, Part::Top)).count(), 2);
    }

    #[test]
    fn the_cursor_is_never_under_the_pinned_file_name() {
        let mut d = diff(TWO);
        d.height = 4;
        d.move_cursor(isize::MAX / 2);
        while d.cursor > 0 {
            d.move_cursor(-1);
            assert!(d.row_at((d.cursor - d.scroll) as u16) == Some(d.cursor), "row {} with {} at the top", d.cursor, d.scroll);
        }
        // the wheel takes the cursor along, also below the name
        d.scroll_by(3);
        assert_eq!((d.scroll, d.cursor), (3, 4));
        // the pinned name is the file's: a click beside its arrow goes to the top of the file
        assert_eq!((d.name_at(0), d.name_at(1)), (Some(0), None));
        d.click(0, 10);
        assert_eq!((d.scroll, d.cursor), (0, 0));
    }

    #[test]
    fn a_hunk_that_only_moved_keeps_its_colours() {
        let mut d = diff(TWO);
        d.highlight(&Highlighter::new());
        // two lines were added above the second hunk, and the first one changed
        let moved = TWO.replace("@@ -10,3 +10,3 @@", "@@ -10,3 +12,3 @@").replace("let x = 2;", "let x = 3;");
        let (after, _) = Diff::replacing(d, crate::git::parse(&moved, Section::Changes), vec![]);
        assert!(after.spans[0][0].is_none() && after.spans[0][1].is_some());
        assert!(after.words[0][1].is_some());
        assert_eq!(after.height, 30);
    }

    #[test]
    fn a_folded_file_opens_again_when_its_diff_changes() {
        let mut d = diff(TWO);
        d.fold(0, true);
        // the same diff after a reload: still folded
        let mut same = diff(TWO);
        assert!(same.keep_folds(d.folded.clone()).is_empty());
        assert!(same.is_folded(0));
        // one more changed line: open again, and named
        let mut changed = diff(&TWO.replace(" twelve", "+TWELVE"));
        assert_eq!(changed.keep_folds(d.folded.clone()), ["a.txt"]);
        assert!(!changed.is_folded(0));
    }

    #[test]
    fn changed_words_are_marked_when_lines_are_alike() {
        let files = crate::git::parse(TWO, Section::Changes);
        // "let x = 1;" became "let x = 2;": only the digit
        assert_eq!(word_marks(&files[0].hunks[0]), vec![vec![], vec![(8, 9)], vec![(8, 9)], vec![]]);
        // "eleven" and "ELEVEN" share nothing, so the whole lines count as changed
        assert!(word_marks(&files[0].hunks[1]).iter().all(|m| m.is_empty()));
    }
}
