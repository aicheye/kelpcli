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

/// The button on a hunk's first row that shows more of the file around it.
pub const MORE_BUTTON: &str = "[more lines]";

/// How many lines one press shows above a hunk, and as many below it.
const STEP: usize = 10;

/// Lines over this many bytes are cut, not wrapped: one of 370 KB would take thousands of rows.
const NO_WRAP: usize = 5000;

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
    /// an unchanged line near hunk (file, hunk) that git's diff leaves out: its old and new number
    Around(usize, usize, u32, u32),
    /// the rest of a wrapped line: this many rows below the row the line starts on
    Wrap(usize),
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

/// The unchanged lines shown around the hunks of one file, past the three git gives.
struct Extra {
    /// the object that holds the old side, and its lines
    blob: String,
    lines: Vec<String>,
    /// for each hunk, how many lines show above it and below it
    around: Vec<(usize, usize)>,
    /// colours by old line number, made when a line is first on screen
    colours: HashMap<u32, Vec<Span<'static>>>,
}

/// One side of a row of code.
struct Code<'a> {
    file: usize,
    kind: Kind,
    old: Option<u32>,
    new: Option<u32>,
    text: &'a str,
    spans: Option<&'a Vec<Span<'static>>>,
    marks: &'a [(usize, usize)],
}

impl Code<'_> {
    /// See `stable`.
    fn number(&self, section: Section) -> Option<u32> {
        if section == Section::Staged { self.old } else { self.new }
    }
}

/// Where the rows of a wrapped line start, counted in characters with each tab
/// as four spaces, and how far the rows after the first are indented. A row
/// ends after a space or a sign when there is one in its second half.
fn wrap_at(text: &str, room: usize) -> (Vec<usize>, usize) {
    if room < 16 || text.len() > NO_WRAP || (text.len() <= room && !text.contains('\t')) {
        return (vec![0], 0);
    }
    let c: Vec<char> = text.replace('\t', "    ").chars().collect();
    let indent = c.iter().take_while(|c| **c == ' ').count().min(room / 2);
    let (mut starts, mut a, mut w) = (vec![0], 0, room);
    loop {
        let (mut b, mut used) = (a, 0);
        while b < c.len() && used + cols(c[b]) <= w {
            used += cols(c[b]);
            b += 1;
        }
        if b >= c.len() {
            return (starts, indent);
        }
        a = (a + (b - a) / 2..b).rev().find(|&i| !c[i].is_alphanumeric() && c[i] != '_').map_or(b, |i| i + 1);
        starts.push(a);
        w = room - indent;
    }
}

pub struct Diff {
    pub files: Vec<File>,
    /// spans[file][hunk][line], None until the hunk is first on screen
    spans: Vec<Vec<Option<Vec<Vec<Span<'static>>>>>>,
    /// words[file][hunk]: the changed words of each line, None until on screen
    words: Vec<Vec<Option<Marks>>>,
    /// extra[file]: more lines around its hunks, once asked for
    extra: Vec<Option<Extra>>,
    /// long lines go on in the next row instead of being cut
    pub wrap: bool,
    /// files read before that changed since: their name says so
    pub changed_since: HashSet<String>,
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
    // staging a new file makes its ? an A and changes nothing in it
    (if f.status == '?' { 'A' } else { f.status }, f.binary).hash(&mut h);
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
        let extra = files.iter().map(|_| None).collect();
        Diff { files, spans, words, extra, wrap: false, changed_since: HashSet::new(), left: 0, tints, mode: Mode::Split, rows: vec![], cursor: 0, scroll: 0, height: 1, notes: vec![], note_rows: vec![], width: 80, numw, longest: Default::default(), split: 500, folded: HashMap::new(), unmarked: HashSet::new(), focused: true, anchor: None, visual: false, hover: None }
    }

    /// `files` in place of the ones in `old`, laid out the same way. Hunks that
    /// did not change keep their colours. Also returns the paths of files that
    /// were folded and are open again, since their diff changed.
    pub fn replacing(old: Diff, files: Vec<File>, notes: Vec<Note>) -> (Diff, Vec<String>) {
        let mut d = Self::unbuilt(files, old.tints);
        (d.mode, d.width, d.split, d.height) = (old.mode, old.width, old.split, old.height);
        (d.left, d.hover, d.focused, d.notes, d.wrap) = (old.left, old.hover, old.focused, notes, old.wrap);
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
        // the lines shown around a hunk stay with it
        for (was, x) in old.files.iter().zip(old.extra) {
            let Some(x) = x else { continue };
            let Some(fi) = d.files.iter().position(|f| f.section == was.section && f.path == was.path) else { continue };
            let f = &d.files[fi];
            let around: Vec<(usize, usize)> =
                f.hunks.iter().map(|h| was.hunks.iter().position(|o| o.raw[1..] == h.raw[1..]).map_or((0, 0), |k| x.around[k])).collect();
            let Some(blob) = f.old_blob().map(String::from).filter(|_| around.iter().any(|a| *a != (0, 0))) else { continue };
            // staging part of the file changes its old side
            let (lines, colours) = if blob == x.blob { (x.lines, x.colours) } else { (crate::git::blob(&blob).unwrap_or_default(), HashMap::new()) };
            d.set_extra(fi, Extra { blob, lines, around, colours });
        }
        let opened = d.keep_folds(old.folded);
        (d, opened)
    }

    /// Colours the hunks with rows on screen. Hunks over 3000 lines stay
    /// plain, since colouring one takes about 70 ms per 3000 lines.
    pub fn highlight(&mut self, hl: &Highlighter) {
        let end = (self.scroll + self.height).min(self.rows.len());
        for i in self.scroll..end {
            if let Row::Around(f, h, old, _) = self.rows[self.head(i)] {
                self.colour_around(hl, f, h, old);
                continue;
            }
            let (f, h) = match self.rows[self.head(i)] {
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
                out = hunk.lines.iter().map(|l| vec![Span::raw(l.text.replace('\t', "    "))]).collect();
            }
            self.spans[f][h] = Some(out);
        }
    }

    /// Colours the unchanged lines shown around a hunk, from the first of the run that holds line `old`.
    fn colour_around(&mut self, hl: &Highlighter, f: usize, h: usize, old: u32) {
        let Some(x) = self.extra[f].as_mut().filter(|x| !x.colours.contains_key(&old)) else { return };
        let mut run: Vec<u32> = self.rows.iter().filter_map(|r| if let Row::Around(a, b, o, _) = *r { Some((a, b, o)) } else { None }).filter(|r| (r.0, r.1) == (f, h)).map(|r| r.2).collect();
        // the lines above the hunk are one run, those below it another
        let split = run.windows(2).position(|w| w[1] != w[0] + 1).map_or(run.len(), |i| i + 1);
        if split < run.len() && run[split] <= old {
            run.drain(..split);
        } else {
            run.truncate(split);
        }
        // as for hunks: a run of thousands of lines stays plain
        if run.len() > 3000 {
            return;
        }
        let text: Vec<&str> = run.iter().filter_map(|&o| x.lines.get(o as usize - 1)).map(String::as_str).collect();
        let colours = hl.lines(&self.files[f].path, &text);
        x.colours.extend(run.iter().copied().zip(colours));
    }

    fn set_extra(&mut self, f: usize, x: Extra) {
        // lines further down can have longer numbers
        self.numw = self.numw.max((x.lines.len() + self.files[f].added).to_string().len());
        self.extra[f] = Some(x);
        // a change between two hunks leaves less room than there was: each line shows once
        for h in 0..self.files[f].hunks.len() {
            let (above, below) = (self.gap(f, h), self.gap(f, h + 1));
            let x = self.extra[f].as_mut().unwrap();
            let taken = if h > 0 { x.around[h - 1].1 } else { 0 };
            x.around[h] = (x.around[h].0.min(above.saturating_sub(taken)), x.around[h].1.min(below));
        }
    }

    /// The old and new number of the first or last line of a hunk, when that line is
    /// unchanged: only then the file goes on past it.
    fn edge(&self, f: usize, h: usize, last: bool) -> Option<(u32, u32)> {
        let lines = &self.files[f].hunks.get(h)?.lines;
        let l = if last { lines.last() } else { lines.first() }?;
        Some((l.old?, l.new?))
    }

    /// How many lines the diff leaves out above hunk `h`, or after the last hunk.
    fn gap(&self, f: usize, h: usize) -> usize {
        let total = self.extra[f].as_ref().map_or(0, |x| x.lines.len());
        let before = if h == 0 { Some(0) } else { self.edge(f, h - 1, true).map(|e| e.0 as usize) };
        let after = if h == self.files[f].hunks.len() { Some(total + 1) } else { self.edge(f, h, false).map(|e| e.0 as usize) };
        before.zip(after).map_or(0, |(a, b)| b.saturating_sub(a + 1))
    }

    /// Shows more (or fewer) unchanged lines around the hunk under the cursor. Returns whether any came or went.
    pub fn more_around(&mut self, more: bool) -> anyhow::Result<bool> {
        let Some((f, h)) = self.cursor_target() else { return Ok(false) };
        // on a file's name: its first hunk
        let h = h.unwrap_or(0);
        if self.files[f].hunks.is_empty() || self.is_folded(f) {
            return Ok(false);
        }
        if self.extra[f].is_none() {
            let Some(blob) = self.files[f].old_blob().map(String::from).filter(|_| more) else { return Ok(false) };
            let lines = crate::git::blob(&blob)?;
            let around = vec![(0, 0); self.files[f].hunks.len()];
            self.set_extra(f, Extra { blob, lines, around, colours: HashMap::new() });
        }
        let (above, below) = (self.gap(f, h), self.gap(f, h + 1));
        let x = self.extra[f].as_mut().unwrap();
        // lines between two hunks can show under the one and above the other, each line once
        let above = above.saturating_sub(if h > 0 { x.around[h - 1].1 } else { 0 });
        let below = below.saturating_sub(x.around.get(h + 1).map_or(0, |a| a.0));
        let was = x.around[h];
        let step = |n: usize, most: usize| if more { (n + STEP).min(most) } else { n.saturating_sub(STEP) };
        x.around[h] = (step(was.0, above), step(was.1, below));
        if x.around[h] == was {
            return Ok(false);
        }
        self.rebuild();
        Ok(true)
    }

    /// Cuts long lines, or lets them go on in the next row.
    pub fn set_wrap(&mut self, wrap: bool) {
        if wrap != self.wrap {
            self.wrap = wrap;
            self.left = 0;
            self.rebuild();
        }
    }

    /// The row the line on row `i` starts on.
    fn head(&self, i: usize) -> usize {
        match self.rows.get(i) {
            Some(Row::Wrap(k)) => i - k,
            _ => i,
        }
    }

    /// How many more rows the line that starts on row `i` takes.
    pub fn wraps(&self, i: usize) -> usize {
        self.rows.iter().skip(i + 1).take_while(|r| matches!(r, Row::Wrap(_))).count()
    }

    /// The line of hunk (`f`, `h`) at `l`.
    fn code(&self, f: usize, h: usize, l: usize) -> Code<'_> {
        let line = &self.files[f].hunks[h].lines[l];
        let marks = self.words[f][h].as_ref().and_then(|m| m.get(l)).map_or(&[][..], |m| m.as_slice());
        let spans = self.spans[f][h].as_ref().map(|s| &s[l]);
        Code { file: f, kind: line.kind, old: line.old, new: line.new, text: &line.text, spans, marks }
    }

    /// The code on row `i`: the old and the new side, or one line that stands for both.
    fn sides(&self, i: usize) -> [Option<Code<'_>>; 2] {
        match self.rows.get(i) {
            Some(&Row::Line(f, h, l)) => [Some(self.code(f, h, l)), None],
            Some(&Row::Pair(f, h, a, b)) => [a, b].map(|l| l.map(|l| self.code(f, h, l))),
            Some(&Row::Around(f, _, old, new)) => {
                let x = self.extra[f].as_ref();
                let text = x.and_then(|x| x.lines.get(old as usize - 1)).map_or("", String::as_str);
                let spans = x.and_then(|x| x.colours.get(&old));
                [Some(Code { file: f, kind: Kind::Ctx, old: Some(old), new: Some(new), text, spans, marks: &[] }), None]
            }
            _ => [None, None],
        }
    }

    /// The code on row `i` that a note or a copy takes: the old side with `left`, when the row has both.
    fn side(&self, i: usize, left: bool) -> Option<Code<'_>> {
        match self.sides(i) {
            [Some(a), b] if left || b.is_none() => Some(a),
            [_, b] => b,
        }
    }

    /// How many rows the line that starts on row `i` takes at this width.
    fn rows_of(&self, i: usize) -> usize {
        let n = |c: &Option<Code>, room| c.as_ref().map_or(1, |c| wrap_at(c.text, room).0.len());
        let sides = self.sides(i);
        if self.shown() == Mode::Unified {
            return n(&sides[0], self.code_room(self.width, Col::Both));
        }
        let (left, right) = (self.code_room(self.half(), Col::Old), self.code_room(self.width - self.half(), Col::New));
        // an unchanged line is drawn on both sides
        let b = if matches!(self.rows[i], Row::Around(..)) { &sides[0] } else { &sides[1] };
        n(&sides[0], left).max(n(b, right))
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
            // the unchanged lines shown above and below each hunk, as (old, new) numbers
            let around: Vec<[Vec<(u32, u32)>; 2]> = match &self.extra[fi] {
                Some(x) => (0..f.hunks.len())
                    .map(|h| {
                        let (first, last) = (f.hunks[h].lines.first(), f.hunks[h].lines.last());
                        let at = |l: Option<&crate::git::Line>| l.and_then(|l| l.old.zip(l.new));
                        let (up, down) = (x.around[h].0 as u32, x.around[h].1 as u32);
                        let above = at(first).map_or(vec![], |(o, n)| (1..=up).rev().filter(|k| *k < o && *k < n).map(|k| (o - k, n - k)).collect());
                        let below = at(last).map_or(vec![], |(o, n)| (1..=down).map(|k| (o + k, n + k)).collect());
                        [above, below]
                    })
                    .collect(),
                None => vec![],
            };
            let is_around = |line: u32| around.iter().flatten().flatten().any(|a| a.1 == line);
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
                .filter(|n| n.parent.is_none() && n.file == f.path && last_entry && !(n.side == "new" && is_around(n.line)) && !files.iter().any(|g| g.path == f.path && shown(g, n)))
                .map(|n| (n.side.clone(), n.line))
                .collect();
            // one call: two notes on the same line are each listed once
            if !lost.is_empty() {
                let at: Vec<(&str, u32)> = lost.iter().map(|(s, l)| (s.as_str(), *l)).collect();
                self.push_notes(&mut rows, &f.path, &at, true);
            }
            for (hi, h) in f.hunks.iter().enumerate() {
                rows.push(Row::Hunk(fi, hi));
                let more = |d: &mut Self, rows: &mut Vec<Row>, below: usize| {
                    for &(old, new) in around.get(hi).map_or(&[][..], |a| &a[below]) {
                        rows.push(Row::Around(fi, hi, old, new));
                        d.push_notes(rows, &f.path, &[("new", new)], false);
                    }
                };
                more(self, &mut rows, 0);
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
                    more(self, &mut rows, 1);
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
                more(self, &mut rows, 1);
            }
        }
        self.files = files;
        self.rows = rows;
        if self.wrap {
            let mut rows = Vec::with_capacity(self.rows.len());
            for i in 0..self.rows.len() {
                rows.push(self.rows[i]);
                rows.extend((1..self.rows_of(i)).map(Row::Wrap));
            }
            self.rows = rows;
        }
        self.cursor = self.head(self.cursor.min(self.rows.len().saturating_sub(1)));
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
                Row::Hunk(f, h) | Row::Line(f, h, _) | Row::Pair(f, h, ..) | Row::Around(f, h, ..) => Some((f, Some(h))),
                _ => None,
            })?,
        };
        let file = &self.files[f];
        let sec = file.section;
        let head = h.and_then(|h| self.rows[..=i].iter().rposition(|r| matches!(r, Row::Hunk(a, b) if (*a, *b) == (f, h))));
        // a note stands for the line it is on: when the note is deleted, the cursor goes there
        let at = (0..=i).rev().find(|&j| !matches!(self.rows[j], Row::Note(_) | Row::Wrap(_))).unwrap_or(i);
        // of two sides, the one whose number staging leaves alone, the new one first
        let mut sides: Vec<Code> = self.sides(at).into_iter().flatten().collect();
        sides.reverse();
        sides.sort_by_key(|c| c.number(sec).is_none());
        let line = sides.first();
        Some(Mark {
            section: sec,
            path: file.path.clone(),
            file_i: self.files[..f].iter().filter(|g| g.section == sec).count(),
            hunk: h.map(|h| (h, span(sec, &file.hunks[h]))),
            line: line.map(|l| (l.kind, l.text.to_string(), l.number(sec), at - head.unwrap_or(at))),
            note,
            row: i,
            from_top: i.saturating_sub(self.scroll),
        })
    }

    /// The row `m` describes: the same line, else its hunk, else the hunk
    /// or file now in its place (the next one after a stage).
    pub fn find(&self, m: &Mark) -> usize {
        self.head(self.find_row(m))
    }

    fn find_row(&self, m: &Mark) -> usize {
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
        let end = (head + 1..self.rows.len()).find(|&i| !matches!(self.rows[i], Row::Line(..) | Row::Pair(..) | Row::Around(..) | Row::Wrap(_) | Row::Note(_))).unwrap_or(self.rows.len());
        let has = |i: usize, test: &dyn Fn(&Code) -> bool| self.sides(i).iter().flatten().any(test);
        let by_num = (head + 1..end).find(|&i| has(i, &|l| num.is_some() && l.number(m.section) == *num && l.text == *text));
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
        let l = self.side(self.cursor, left)?;
        let path = self.files[l.file].path.clone();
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
            Row::Hunk(f, h) | Row::Line(f, h, _) | Row::Pair(f, h, _, _) | Row::Around(f, h, ..) => Some(Some((f, Some(h)))),
            Row::Gap | Row::Section(..) => Some(None),
            Row::Message(f) => Some(Some((f, None))),
            Row::Note(_) | Row::Wrap(_) => None,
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
                Row::File(f) | Row::Hunk(f, _) | Row::Line(f, _, _) | Row::Pair(f, _, _, _) | Row::Around(f, ..) | Row::Message(f) => Some(*f),
                Row::Gap | Row::Wrap(_) | Row::Note(_) | Row::Section(..) => None,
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
        self.cursor = self.on_head((self.cursor as isize + delta).clamp(0, last) as usize, delta > 0);
        if self.cursor < self.first_shown() {
            self.scroll = self.cursor;
            // the row above goes under the pinned file name, so the cursor's row stays in view
            self.scroll -= usize::from(self.pinned().is_some());
        } else {
            // all rows of a wrapped line are in view, when the view has room for them
            let end = self.cursor + self.wraps(self.cursor);
            if end >= self.scroll + self.height {
                self.scroll = (end + 1 - self.height).min(self.cursor.saturating_sub(usize::from(self.height > 2))).max(self.scroll);
            }
        }
    }

    /// Row `i`, or when a wrapped line goes on there, the row it starts on; with `down`, the next line.
    fn on_head(&self, i: usize, down: bool) -> usize {
        let next = i + self.rows.iter().skip(i).take_while(|r| matches!(r, Row::Wrap(_))).count();
        if down && next < self.rows.len() { next } else { self.head(i) }
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max = self.rows.len().saturating_sub(self.height) as isize;
        self.scroll = (self.scroll as isize + delta).clamp(0, max) as usize;
        let first = self.first_shown();
        let last = (self.scroll + self.height).saturating_sub(1).max(first);
        let cursor = self.cursor.clamp(first, last);
        // the next line may start below the view: then the cursor stays on the one that fills it
        self.cursor = Some(self.on_head(cursor, cursor > self.cursor)).filter(|c| *c <= last).unwrap_or(self.head(cursor));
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
        (i >= self.first_shown() && i < self.rows.len()).then(|| self.head(i))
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
            self.cursor = self.head(i);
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

    /// Folds these files, wherever they are listed.
    pub fn fold_paths(&mut self, paths: &HashSet<String>) {
        if !paths.is_empty() {
            for f in self.files.iter().filter(|f| paths.contains(&f.path)) {
                self.folded.insert((f.section, f.path.clone()), seen(f));
            }
            self.rebuild();
        }
    }

    /// The files read, and how many there are: a file is read when it is folded
    /// everywhere it is listed. One with staged and unstaged changes counts once.
    pub fn files_read(&self) -> (std::collections::BTreeSet<String>, usize) {
        let mut all: HashMap<&str, bool> = HashMap::new();
        for (i, f) in self.files.iter().enumerate() {
            *all.entry(&f.path).or_insert(true) &= self.is_folded(i);
        }
        let n = all.len();
        (all.into_iter().filter(|(_, read)| *read).map(|(p, _)| p.to_string()).collect(), n)
    }

    /// The next file after `f` that is not folded, from the top again at the end.
    pub fn next_unread(&self, f: usize) -> Option<usize> {
        let n = self.files.len();
        (1..=n).map(|k| (f + k) % n).find(|&i| !self.is_folded(i))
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
            Some(Row::Hunk(f, _) | Row::Line(f, _, _) | Row::Pair(f, _, _, _) | Row::Around(f, ..)) => At::Hunk(self.files[*f].section),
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
            Section::Conflicts => ("  conflict", Style::new().fg(style::del())),
            _ => ("", style::chrome()),
        };
        // words, since nothing else on the row tells it from a file not read yet
        let since = if self.changed_since.contains(&file.path) { "  changed since you read it" } else { "" };
        let chevron = if self.is_folded(f) { "▸ " } else { "▾ " };
        let from = file.renamed_from().map_or(String::new(), |old| format!("{old} → "));
        Line::from(vec![
            Span::styled(chevron, style::chrome()),
            status,
            Span::styled(from, style::chrome().patch(st)),
            Span::styled(file.path.clone(), st),
            Span::styled(label, label_style),
            Span::styled(since, Style::new().fg(style::changed())),
        ])
        .render(r, buf);
        // as in the git pane: a count of zero is left out
        let mut counts = vec![];
        if file.added > 0 {
            counts.push(Span::styled(format!("+{}", file.added), Style::new().fg(style::add())));
        }
        if file.removed > 0 {
            counts.push(Span::styled(format!(" −{}", file.removed), Style::new().fg(style::del())));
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
        let long = |l: &usize| self.files[f].hunks[h].lines[*l].text.len() > NO_WRAP;
        if self.wrap && !lines.iter().flatten().any(long) {
            return 0;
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
    /// of the code are off to the left; `part` is the row of a wrapped line.
    fn cell(&self, buf: &mut Buffer, area: Rect, line: Option<&Code>, col: Col, sel: bool, (shift, part): (usize, usize)) {
        let Some(line) = line else {
            if sel {
                buf.set_style(area, Style::new().bg(style::sel()));
            }
            return;
        };
        let (rail, bg, sign) = match line.kind {
            Kind::Add => (style::add(), Some(self.tints.add), "+"),
            Kind::Del => (style::del(), Some(self.tints.del), "-"),
            Kind::Ctx => (style::grey(), None, " "),
        };
        let row_style = if sel {
            style::selected()
        } else {
            bg.map_or(Style::new(), |c| Style::new().bg(c))
        };
        buf.set_style(area, row_style);
        let w = self.numw;
        // the number and the sign are on the line's first row
        let num = |n: Option<u32>| n.filter(|_| part == 0).map_or(" ".repeat(w), |n| format!("{n:>w$}"));
        let gutter = match col {
            Col::Both => format!("{} {} ", num(line.old), num(line.new)),
            Col::Old => format!("{} ", num(line.old)),
            Col::New => format!("{} ", num(line.new)),
        };
        let sign_style = match line.kind {
            Kind::Add => Style::new().fg(style::add()),
            Kind::Del => Style::new().fg(style::del()),
            Kind::Ctx => style::chrome(),
        };
        let mut spans = vec![
            Span::styled("▌", Style::new().fg(rail)),
            Span::styled(gutter, style::chrome()),
            Span::styled(format!("{} ", if part == 0 { sign } else { " " }), sign_style),
        ];
        let plain;
        let code = match line.spans {
            Some(s) => s,
            None => {
                plain = vec![Span::raw(line.text.replace('\t', "    "))];
                &plain
            }
        };
        // the words that changed get a stronger tint
        let strong = if line.kind == Kind::Add { self.tints.add_strong } else { self.tints.del_strong };
        // the part that fits, counted in columns: wide characters take two.
        // Only that part is collected, since a line can be megabytes long.
        let room = self.code_room(area.width, col);
        let (from, to) = if self.wrap {
            let (starts, indent) = wrap_at(line.text, room);
            if part > 0 {
                spans.push(Span::raw(" ".repeat(indent)));
            }
            // the other side can take more rows than this one
            (starts.get(part).copied().unwrap_or(usize::MAX), starts.get(part + 1).copied().unwrap_or(usize::MAX))
        } else {
            (0, usize::MAX)
        };
        let (mut skipped, mut used, mut more) = (0, 0, false);
        let mut shown: Vec<(char, Style)> = vec![];
        for (i, (c, st)) in code.iter().flat_map(|s| s.content.chars().map(move |c| (c, s.style))).enumerate().skip(from) {
            let w = cols(c);
            if i >= to {
                break;
            }
            if skipped < shift {
                skipped += w;
            } else if used + w > room {
                more = true;
                break;
            } else {
                used += w;
                shown.push((c, if line.marks.iter().any(|&(a, b)| a <= i && i < b) { st.bg(strong) } else { st }));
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
            if i >= self.rows.len() {
                break;
            }
            // a wrapped line is one line: selected and drawn from the row it starts on
            let head = self.head(i);
            let (row, part) = (&self.rows[head], i - head);
            let sel = self.selected_rows().contains(&head);
            let r = Rect { y: area.y + y as u16, height: 1, ..area };
            match *row {
                Row::Gap | Row::Wrap(_) => {}
                Row::Section(sec, n) => {
                    // staged files will be committed; a full-width rule marks the split
                    let (title, what, color) = match sec {
                        Section::Staged => ("Staged", "will be committed", ratatui::style::Color::Reset),
                        Section::Conflicts => ("Conflicts", "fix these first", style::del()),
                        _ => ("Changes", "not staged", style::changed()),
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
                        ('U', _) if file.half_deleted() => "Deleted or renamed on one side, changed on the other. Keep or delete it, then mark it resolved (s)",
                        ('U', _) if self.unmarked.contains(&file.path) => "No conflict markers are left in the file: mark it resolved (s)",
                        ('U', _) => "Conflict: fix it in your editor (e), then mark it resolved (s)",
                        (_, true) => "Binary file, not shown",
                        _ if file.large => "A large file, not shown: a stages it",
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
                Row::Line(..) | Row::Pair(..) | Row::Around(..) => {
                    let sides = self.sides(head);
                    let (f, h, lines) = match *row {
                        Row::Line(f, h, l) => (f, h, [Some(l), None]),
                        Row::Pair(f, h, a, b) => (f, h, [a, b]),
                        _ => (0, 0, [None, None]),
                    };
                    let shift = |room| if matches!(row, Row::Around(..)) { self.left } else { self.reveal(f, h, lines, room) };
                    if self.shown() == Mode::Unified {
                        let shift = shift(self.code_room(r.width, Col::Both));
                        self.cell(buf, r, sides[0].as_ref(), Col::Both, sel, (shift, part));
                    } else {
                        let half = self.half().min(r.width);
                        let left = Rect { width: half, ..r };
                        let right = Rect { x: r.x + half, width: r.width - half, ..r };
                        // both sides shift alike, so the changed words line up
                        let shift = shift(self.code_room(left.width.min(right.width), Col::Old));
                        // an unchanged line is the same on both sides
                        let new = if matches!(row, Row::Around(..)) { &sides[0] } else { &sides[1] };
                        self.cell(buf, left, sides[0].as_ref(), Col::Old, sel, (shift, part));
                        self.cell(buf, right, new.as_ref(), Col::New, sel, (shift, part));
                    }
                }
            }
            // a button that adds a note on this line, as in hunk, or shows more lines around a hunk
            if let Some((x, name, _)) = self.button_at(i) {
                buf.set_string(r.x + x, r.y, name, style::chrome());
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
        Some(self.side(self.cursor, left)?.text.to_string())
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
        let f = self.selected_rows().find_map(|i| self.side(i, left)).map(|l| l.file)?;
        let mut nums = vec![];
        let mut text = vec![];
        for i in self.selected_rows() {
            let Some(l) = self.side(i, left).filter(|l| l.file == f) else { continue };
            // a removed line has no number in the new file; use the old one on the left
            let n = if left && l.kind == Kind::Del { l.old } else { l.new.or(l.old) };
            if let Some(n) = n {
                nums.push(n);
            }
            text.push(l.text);
        }
        let (first, last) = (*nums.iter().min()?, *nums.iter().max()?);
        Some((self.files[f].path.clone(), first, last, text.join("\n")))
    }

    /// The button on row `i`, for the cursor row and the row under the mouse: its
    /// column, its name, and whether it is on the old side. On a line of code it
    /// adds a note, on the right end of the side; on a hunk's first row it shows more lines.
    pub fn button_at(&self, i: usize) -> Option<(u16, &'static str, bool)> {
        let head = self.head(i);
        // the last row of a wrapped line has the most room
        if i != head + self.wraps(head) {
            return None;
        }
        let left = match self.hover {
            Some((h, l)) if h == head => l,
            _ if head == self.cursor && self.anchor.is_none() => false,
            _ => return None,
        };
        let w = self.width;
        let end = |name: &str, of: u16| of.saturating_sub(name.len() as u16 + 1);
        let split = self.shown() == Mode::Split;
        match self.rows.get(head)? {
            Row::Hunk(f, h) => {
                // a new file is shown whole; what is left below is known once the file was read
                let x = self.extra[*f].as_ref();
                let left_out = |g: usize| {
                    let below = x.filter(|_| g > 0).map_or(0, |x| x.around[g - 1].1);
                    let above = x.and_then(|x| x.around.get(g)).map_or(0, |a| a.0);
                    self.gap(*f, g) > below + above
                };
                let some = left_out(*h) || left_out(h + 1) || (x.is_none() && h + 1 == self.files[*f].hunks.len());
                (some && self.files[*f].old_blob().is_some()).then(|| (end(MORE_BUTTON, w), MORE_BUTTON, false))
            }
            // only on a side that has a line
            Row::Pair(_, _, a, b) if (left && a.is_none()) || (!left && b.is_none()) => None,
            Row::Line(..) | Row::Pair(..) | Row::Around(..) if split && left => Some((end(NOTE_BUTTON, self.half()), NOTE_BUTTON, true)),
            Row::Line(..) | Row::Pair(..) | Row::Around(..) => Some((end(NOTE_BUTTON, w), NOTE_BUTTON, false)),
            _ => None,
        }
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
        let text = |i: usize| -> String {
            match self.rows[i] {
                Row::File(f) => self.files[f].path.clone(),
                _ => self.sides(i).iter().flatten().map(|l| l.text).collect::<Vec<_>>().join(" "),
            }
        };
        for k in 1..=n {
            let i = if back { (self.cursor + n - k) % n } else { (self.cursor + k) % n };
            if text(i).to_lowercase().contains(&q) {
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
        let note = Note { id: "n1".into(), file: "a.txt".into(), side: "new".into(), line: 1, body: "x".into(), author: "user".into(), parent: None, anchor: vec![], stale: false, source: None, heard: 0 };
        after.set_notes(vec![note]);
        after.restore(&mark);
        assert!(matches!(after.rows[after.cursor], Row::Line(0, 1, 2)));
        assert_eq!(after.cursor, line + 3);
    }

    #[test]
    fn notes_that_go_or_lose_their_line() {
        let note = |id: &str, line| Note { id: id.into(), file: "a.txt".into(), side: "new".into(), line, body: "x".into(), author: "user".into(), parent: None, anchor: vec![], stale: false, source: None, heard: 0 };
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
    fn a_long_line_wraps_after_a_sign_and_keeps_its_indent() {
        assert_eq!(wrap_at("short", 20), (vec![0], 0));
        let text = "    let value = first_name(second, third);";
        let (starts, indent) = wrap_at(text, 24);
        assert_eq!((starts.clone(), indent), (vec![0, 16, 35], 4));
        assert_eq!(&text[16..35], "first_name(second, ");
        // no row is wider than the room, and tabs are four columns
        assert_eq!(wrap_at(&"x".repeat(50), 20).0, [0, 20, 40]);
        assert_eq!(wrap_at("\tabcdefghijklmnopqrst", 20).0, [0, 20]);
    }

    #[test]
    fn a_wrapped_line_is_one_line_for_the_cursor() {
        let long = TWO.replace("+ELEVEN", &format!("+{}", "word ".repeat(40)));
        let mut d = diff(&long);
        d.set_width(60);
        d.set_wrap(true);
        let at = d.rows.iter().position(|r| matches!(r, Row::Line(0, 1, 2))).unwrap();
        let n = d.wraps(at);
        assert!(n >= 3);
        // down goes to the next line, up comes back to the start of this one
        d.cursor = at;
        d.move_cursor(1);
        assert_eq!(d.cursor, at + n + 1);
        d.move_cursor(-1);
        assert_eq!(d.cursor, at);
        // a click on any of its rows is a click on the line
        d.select_row((at + 2 - d.scroll) as u16);
        assert_eq!((d.cursor, d.cursor_anchor(false).unwrap().2), (at, 11));
        // the last line wraps too: the end of the diff is that line, not its last row
        d.set_wrap(false);
        assert_eq!(d.cursor, at);
        assert!(d.rows.iter().all(|r| !matches!(r, Row::Wrap(_))));
    }

    #[test]
    fn lines_around_a_hunk_show_once_and_can_take_a_note() {
        let mut d = diff(TWO);
        // the file has 20 lines; git left out 4 to 9 and 13 to 20
        d.set_extra(0, Extra { blob: "x".into(), lines: (1..=20).map(|i| format!("line {i}")).collect(), around: vec![(0, 0); 2], colours: HashMap::new() });
        d.goto_file(0);
        assert!(d.more_around(true).unwrap());
        let shown = |d: &Diff| d.rows.iter().filter_map(|r| if let Row::Around(_, h, o, _) = r { Some((*h, *o)) } else { None }).collect::<Vec<_>>();
        assert_eq!(shown(&d), (4..=9).map(|o| (0, o)).collect::<Vec<_>>());
        assert!(!d.more_around(true).unwrap());
        // the second hunk has nothing left above, and all of the end below
        d.jump_hunk(1);
        assert!(d.more_around(true).unwrap());
        assert_eq!(shown(&d)[6..], (13..=20).map(|o| (1, o)).collect::<Vec<_>>());
        d.cursor = d.rows.iter().position(|r| matches!(r, Row::Around(_, _, 15, _))).unwrap();
        assert_eq!(d.cursor_anchor(false), Some(("a.txt".into(), "new", 15)));
        assert_eq!(d.selected_lines(false).unwrap().3, "line 15");
        // they stay after a reload, with the cursor on its line, and are no part of the hunk
        let mark = d.mark(d.cursor).unwrap();
        assert!(!d.files[0].patch(1, false).contains("line 15"));
        d.files[0].head.push("index abc..def 100644".into());
        d.extra[0].as_mut().unwrap().blob = "abc".into();
        let mut files = crate::git::parse(TWO, Section::Changes);
        files[0].head.push("index abc..def 100644".into());
        let (mut after, _) = Diff::replacing(d, files, vec![]);
        after.restore(&mark);
        assert!(matches!(after.rows[after.cursor], Row::Around(_, 1, 15, 15)));
        assert!(after.more_around(false).unwrap());
        assert_eq!(shown(&after), (4..=9).map(|o| (0, o)).collect::<Vec<_>>());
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
