//! Browse mode: the parent folder, the current folder and a preview of the
//! selected item, side by side, as in yazi.
use crate::style;
use crate::syntax::Highlighter;
use anyhow::{bail, Context, Result};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{StatefulWidget, Widget};
use ratatui_image::picker::Picker as ImagePicker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::StatefulImage;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::SystemTime;

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub dir: bool,
    exec: bool,
    link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

pub use crate::preview::Loaded;

pub enum Preview {
    None,
    Dir(Vec<Entry>),
    Text(Vec<Line<'static>>),
    /// A text file: its lines, their colours as far as they were shown, and
    /// a mark per line that differs from git, as `edit::change_marks` gives them.
    File { name: String, lines: Vec<String>, colours: Box<crate::syntax::Incremental>, marks: Vec<u8> },
    /// an image and a line under it, such as "Page 1 of 12"
    Image(Box<StatefulProtocol>, Option<String>),
    Loading,
    Info(String),
}


pub struct Browse {
    pub cwd: PathBuf,
    all: Vec<Entry>,
    /// `all` without hidden files and filtered by `filter`
    pub entries: Vec<Entry>,
    parent: Vec<Entry>,
    pub sel: usize,
    pub scroll: usize,
    /// folders to go back and forward to
    back: Vec<PathBuf>,
    fwd: Vec<PathBuf>,
    pub hidden: bool,
    pub filter: String,
    pub marked: BTreeSet<PathBuf>,
    /// files copied or cut (true) for a paste
    pub clip: Option<(Vec<PathBuf>, bool)>,
    /// git status letter by absolute path; folders holding changes get one too
    git: Letters,
    /// the name selected in each folder visited, to come back to it
    remembered: HashMap<PathBuf, String>,
    pub preview: Preview,
    preview_for: Option<PathBuf>,
    pub preview_scroll: usize,
    images: Option<ImagePicker>,
    img_tx: Sender<(PathBuf, Loaded)>,
    img_rx: Receiver<(PathBuf, Loaded)>,
    dark: bool,
    dir_mtime: Option<SystemTime>,
    // areas from the last draw, for the mouse
    pub parent_area: Rect,
    pub list_area: Rect,
    pub preview_area: Rect,
    /// the two column borders, in thousandths of the width
    pub borders: [u16; 2],
    /// the border under the mouse or being dragged: it is drawn bold
    pub hot_border: Option<usize>,
    /// where the mouse is: the row under it is drawn lighter
    pub mouse: Option<(u16, u16)>,
}

/// Git status letters by absolute path; a folder that holds changes has one too.
pub type Letters = HashMap<PathBuf, char>;

/// The letters of the repository `dir` is in; none outside one.
pub fn git_letters(dir: &Path) -> Letters {
    let mut all = Letters::new();
    let Some(root) = dir.ancestors().find(|a| a.join(".git").exists()) else { return all };
    let Ok(out) = crate::git::cmd().args(["--no-optional-locks", "status", "--porcelain=v1", "-z"]).current_dir(dir).output() else {
        return all;
    };
    let out = String::from_utf8_lossy(&out.stdout);
    let mut entries = out.split('\0');
    while let Some(entry) = entries.next() {
        let (Some(xy), Some(rel)) = (entry.get(..2), entry.get(3..)) else { continue };
        // the entry after a renamed file is only its old name
        if xy.contains(['R', 'C']) {
            entries.next();
        }
        let c = match xy {
            "??" => '?',
            x if x.contains('U') => 'U',
            x if x.contains('A') => 'A',
            x if x.contains('D') => 'D',
            _ => 'M',
        };
        let path = root.join(rel.trim_end_matches('/'));
        for a in path.ancestors().skip(1) {
            if a == root || !a.starts_with(root) {
                break;
            }
            all.entry(a.to_path_buf()).or_insert('M');
        }
        all.insert(path, c);
    }
    all
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The folder's entries: folders first, then files, in natural order.
fn read_dir(dir: &Path) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<Entry> = rd
        .flatten()
        .map(|e| {
            let path = e.path();
            let link = e.file_type().is_ok_and(|t| t.is_symlink());
            let meta = std::fs::metadata(&path).ok();
            use std::os::unix::fs::PermissionsExt;
            let dir = meta.as_ref().is_some_and(|m| m.is_dir());
            Entry {
                name: e.file_name().to_string_lossy().into_owned(),
                exec: !dir && meta.as_ref().is_some_and(|m| m.permissions().mode() & 0o111 != 0),
                size: meta.as_ref().map_or(0, |m| m.len()),
                modified: meta.as_ref().and_then(|m| m.modified().ok()),
                path,
                dir,
                link,
            }
        })
        .collect();
    v.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| natord::compare_ignore_case(&a.name, &b.name)));
    v
}

pub fn human_size(n: u64) -> String {
    let units = ["B", "K", "M", "G", "T"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n}B") } else { format!("{v:.1}{}", units[i]) }
}

impl Browse {
    pub fn new(cwd: PathBuf, images: Option<ImagePicker>, dark: bool) -> Self {
        let (img_tx, img_rx) = channel();
        let mut b = Browse {
            cwd,
            all: vec![],
            entries: vec![],
            parent: vec![],
            sel: 0,
            scroll: 0,
            back: vec![],
            fwd: vec![],
            hidden: false,
            filter: String::new(),
            marked: BTreeSet::new(),
            clip: None,
            git: HashMap::new(),
            remembered: HashMap::new(),
            preview: Preview::None,
            preview_for: None,
            preview_scroll: 0,
            images,
            img_tx,
            img_rx,
            dark,
            dir_mtime: None,
            parent_area: Rect::default(),
            list_area: Rect::default(),
            preview_area: Rect::default(),
            borders: [125, 625],
            hot_border: None,
            mouse: None,
        };
        b.load();
        b
    }

    pub fn selected(&self) -> Option<&Entry> {
        self.entries.get(self.sel)
    }

    /// The marked paths, or the selected one when nothing is marked.
    pub fn targets(&self) -> Vec<PathBuf> {
        if self.marked.is_empty() {
            self.selected().map(|e| vec![e.path.clone()]).unwrap_or_default()
        } else {
            self.marked.iter().cloned().collect()
        }
    }

    /// The parent folder's entries, without hidden ones unless shown; the
    /// current folder stays even when hidden.
    fn parent_shown(&self) -> Vec<Entry> {
        self.parent.iter().filter(|e| self.hidden || !e.name.starts_with('.') || e.path == self.cwd).cloned().collect()
    }

    /// Reads the folder again, keeping the selection on the same name.
    pub fn load(&mut self) {
        self.git = git_letters(&self.cwd);
        self.load_dir();
    }

    pub fn set_letters(&mut self, letters: Letters) {
        self.git = letters;
    }

    fn load_dir(&mut self) {
        let keep = self.selected().map(|e| e.name.clone()).or_else(|| self.remembered.get(&self.cwd).cloned());
        self.all = read_dir(&self.cwd);
        self.dir_mtime = mtime(&self.cwd);
        self.parent = self.cwd.parent().map(read_dir).unwrap_or_default();
        self.apply_filter();
        if let Some(name) = keep
            && let Some(i) = self.entries.iter().position(|e| e.name == name) {
                self.sel = i;
            }
        self.sel = self.sel.min(self.entries.len().saturating_sub(1));
        self.preview_for = None;
    }

    pub fn apply_filter(&mut self) {
        let q = self.filter.to_lowercase();
        self.entries = self
            .all
            .iter()
            .filter(|e| self.hidden || !e.name.starts_with('.'))
            .filter(|e| q.is_empty() || e.name.to_lowercase().contains(&q))
            .cloned()
            .collect();
        self.sel = self.sel.min(self.entries.len().saturating_sub(1));
        self.preview_for = None;
    }

    /// Shows every entry again, with the selection on the same one.
    pub fn clear_filter(&mut self) {
        let keep = self.selected().map(|e| e.name.clone());
        self.filter.clear();
        self.apply_filter();
        if let Some(name) = keep {
            self.select_name(&name);
        }
    }

    /// Reads the folder again when it changed on disk, e.g. a file was added.
    /// The git letters come from the check that runs beside the window.
    pub fn refresh(&mut self) {
        if mtime(&self.cwd) != self.dir_mtime {
            self.load_dir();
        }
    }

    /// Opens `dir` and records the folder left, for back.
    pub fn cd(&mut self, dir: PathBuf) {
        if dir == self.cwd {
            return;
        }
        self.back.push(self.cwd.clone());
        self.fwd.clear();
        self.open(dir);
    }

    pub fn back(&mut self) {
        if let Some(d) = self.back.pop() {
            self.fwd.push(self.cwd.clone());
            self.open(d);
        }
    }

    pub fn forward(&mut self) {
        if let Some(d) = self.fwd.pop() {
            self.back.push(self.cwd.clone());
            self.open(d);
        }
    }

    fn open(&mut self, dir: PathBuf) {
        if let Some(e) = self.selected() {
            self.remembered.insert(self.cwd.clone(), e.name.clone());
        }
        let from = std::mem::replace(&mut self.cwd, dir);
        self.filter.clear();
        self.sel = 0;
        self.scroll = 0;
        self.all.clear();
        self.entries.clear();
        // the letters are of the whole repository: another folder of it needs no new ones
        let root = |d: &Path| d.ancestors().find(|a| a.join(".git").exists()).map(Path::to_path_buf);
        if root(&from).is_some_and(|r| root(&self.cwd) == Some(r)) {
            self.load_dir();
        } else {
            self.load();
        }
        // going up selects the folder we came from
        if let Some(i) = self.entries.iter().position(|e| e.path == from) {
            self.sel = i;
        }
    }

    pub fn up(&mut self) {
        if let Some(p) = self.cwd.parent() {
            self.cd(p.to_path_buf());
        }
    }

    pub fn select_name(&mut self, name: &str) {
        if let Some(i) = self.entries.iter().position(|e| e.name == name) {
            self.sel = i;
            self.preview_for = None;
        }
    }

    pub fn move_sel(&mut self, delta: isize) {
        let last = self.entries.len().saturating_sub(1) as isize;
        self.sel = (self.sel as isize + delta).clamp(0, last.max(0)) as usize;
    }

    pub fn toggle_mark(&mut self) {
        if let Some(e) = self.selected() {
            let p = e.path.clone();
            if !self.marked.remove(&p) {
                self.marked.insert(p);
            }
        }
    }

    /// Loads the preview of the selected entry if it changed. Images decode
    /// on a thread; `poll_image` picks them up.
    pub fn update_preview(&mut self, hl: &Highlighter) {
        let Some(e) = self.selected().cloned() else {
            self.preview = Preview::None;
            self.preview_for = None;
            return;
        };
        if self.preview_for.as_ref() == Some(&e.path) {
            // colour the lines that scrolling brought into view, and some past them
            if let Preview::File { name, lines, colours, .. } = &mut self.preview {
                colours.update(hl, name, lines, self.preview_scroll + self.preview_area.height as usize + 40);
            }
            return;
        }
        self.preview_for = Some(e.path.clone());
        self.preview_scroll = 0;
        if e.dir {
            let mut v = read_dir(&e.path);
            if !self.hidden {
                v.retain(|x| !x.name.starts_with('.'));
            }
            self.preview = Preview::Dir(v);
            return;
        }
        let ext = e.path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
        let kind = crate::preview::kind(&ext);
        if kind == crate::preview::Kind::Text {
            self.preview = text_preview(&e, hl, self.git.contains_key(&e.path));
            if !matches!(self.preview, Preview::Info(_)) {
                return;
            }
        }
        // everything else converts on a thread: PDFs, video, documents, archives
        self.preview = Preview::Loading;
        let (tx, path) = (self.img_tx.clone(), e.path.clone());
        // a thumbnail no bigger than the preview, so drawing it is quick
        let fs = self.images.as_ref().map_or(ratatui_image::FontSize { width: 8, height: 16 }, |p| p.font_size());
        let (w, h) = (self.preview_area.width.max(1) as u32 * fs.width as u32, self.preview_area.height.max(1) as u32 * fs.height as u32);
        let size = e.size;
        std::thread::spawn(move || {
            let loaded = crate::preview::load(&path, kind, w, h, size);
            let _ = tx.send((path, loaded));
        });
    }

    /// Shows a decoded image if it is still the selected one.
    pub fn poll_image(&mut self) -> bool {
        let mut got = false;
        while let Ok((path, loaded)) = self.img_rx.try_recv() {
            if self.preview_for.as_ref() != Some(&path) {
                continue;
            }
            got = true;
            self.preview = match loaded {
                Loaded::Image(img, caption) => match &self.images {
                    Some(p) => Preview::Image(Box::new(p.new_resize_protocol(img)), caption),
                    None => Preview::Info(caption.unwrap_or_else(|| "Image".into())),
                },
                Loaded::Text(head, lines) => {
                    let mut v = vec![Line::styled(head, style::focus()), Line::default()];
                    v.extend(lines.into_iter().map(Line::raw));
                    Preview::Text(v)
                }
                Loaded::Info(t) => Preview::Info(t),
            };
        }
        got
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.preview, Preview::Loading)
    }

    fn icon(&self, e: &Entry) -> (String, Color) {
        if e.dir {
            return ("\u{f07b}".into(), style::dir());
        }
        let theme = Some(if self.dark { devicons::Theme::Dark } else { devicons::Theme::Light });
        let i = devicons::icon_for_file(devicons::File::new(&e.path), &theme);
        let c = u32::from_str_radix(i.color.trim_start_matches('#'), 16).map_or(Color::Reset, |v| {
            Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
        });
        (i.icon.to_string(), c)
    }

    /// One row of a folder list: mark, icon, name and git status.
    fn row(&self, buf: &mut Buffer, r: Rect, e: &Entry, sel: bool, current: bool) {
        let mut name_style = if e.dir {
            Style::new().fg(style::dir())
        } else if e.exec {
            Style::new().fg(style::add())
        } else {
            Style::new()
        };
        let cut = matches!(&self.clip, Some((paths, true)) if paths.contains(&e.path));
        if cut {
            name_style = style::chrome();
        }
        if sel {
            let st = if current { style::selected() } else { Style::new().bg(style::sel()) };
            buf.set_style(r, st);
            name_style = name_style.patch(st);
        }
        let marked = self.marked.contains(&e.path);
        let (icon, color) = self.icon(e);
        let mut spans = vec![
            Span::styled(if marked { "▌" } else { " " }, Style::new().fg(style::changed())),
            Span::styled(format!("{icon} "), Style::new().fg(color)),
        ];
        // the letters the filter matched are bold yellow, as in the palette
        match filter_match(&e.name, &self.filter).filter(|_| current) {
            Some((a, b)) => {
                let part = |from: usize, to: usize| e.name.chars().skip(from).take(to - from).collect::<String>();
                spans.push(Span::styled(part(0, a), name_style));
                spans.push(Span::styled(part(a, b), name_style.patch(style::focus()).fg(style::changed())));
                spans.push(Span::styled(part(b, usize::MAX), name_style));
            }
            None => spans.push(Span::styled(e.name.clone(), name_style)),
        }
        if e.link {
            spans.push(Span::styled(" →", style::chrome()));
        }
        let letter = self.git.get(&e.path);
        // a long name ends in … and leaves the letter its place
        let room = (r.width as usize).saturating_sub(if letter.is_some() { 3 } else { 0 });
        Line::from(style::fit(spans, room)).render(r, buf);
        if let Some(&c) = letter {
            // the style is on the span: a styled line would give its colour to the whole row
            Line::from(Span::styled(format!("{c} "), Style::new().fg(style::status(c)))).right_aligned().render(r, buf);
        }
    }

    fn list(&self, buf: &mut Buffer, area: Rect, entries: &[Entry], sel: Option<usize>, scroll: usize, current: bool) {
        // the last column is a scrollbar, except in the parent column, which follows the folder you are in
        let bar = area != self.parent_area;
        let rows = Rect { width: area.width.saturating_sub(u16::from(bar)), ..area };
        if bar && area.width > 1 {
            let col = Rect { x: area.x + area.width - 1, width: 1, ..area };
            let hot = self.mouse.is_some_and(|m| col.contains(m.into()));
            style::scrollbar(buf, (col.x, col.y), area.height as usize, entries.len(), scroll, &[], hot);
        }
        for (y, e) in entries.iter().skip(scroll).take(area.height as usize).enumerate() {
            let r = Rect { y: area.y + y as u16, height: 1, ..rows };
            self.row(buf, r, e, sel == Some(scroll + y), current);
            // a click on a row of any column selects or opens it
            if self.mouse.is_some_and(|m| r.contains(m.into())) {
                style::hover(buf, r);
            }
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        // yazi's widths to start: one eighth, half, three eighths
        let at = |b: u16| (area.width as u32 * b as u32 / 1000) as u16;
        // narrow windows drop the parent column, then the preview
        let pw = if area.width < 80 { 0 } else { at(self.borders[0]) };
        // with two columns the border right of the list moves too
        let lw = if area.width < 50 { area.width } else if area.width < 80 { at(self.borders[1]).clamp(10, area.width - 10) } else { at(self.borders[1]).saturating_sub(pw) };
        self.parent_area = Rect { width: pw, ..area };
        let gap = u16::from(pw > 0);
        self.list_area = Rect { x: area.x + pw + gap, width: lw.saturating_sub(gap), ..area };
        self.preview_area = Rect { x: area.x + pw + lw + 1, width: area.width.saturating_sub(pw + lw + 1), ..area };
        for (i, x) in [area.x + pw, area.x + pw + lw].into_iter().enumerate().filter(|&(_, x)| x > area.x && x < area.x + area.width) {
            let (bar, st) = style::bar(self.hot_border == Some(i));
            for y in area.y..area.y + area.height {
                buf[(x, y)].set_symbol(bar).set_style(st);
            }
        }
        let h = area.height as usize;
        let parent = self.parent_shown();
        let at = parent.iter().position(|e| e.path == self.cwd);
        let pscroll = at.map_or(0, |i| i.saturating_sub(h / 2)).min(parent.len().saturating_sub(h));
        self.list(buf, self.parent_area, &parent, at, pscroll, false);

        // keep a few rows around the selection, as yazi does
        let margin = (h / 4).min(5);
        if self.sel < self.scroll + margin {
            self.scroll = self.sel.saturating_sub(margin);
        } else if self.sel + margin >= self.scroll + h {
            self.scroll = (self.sel + margin + 1).saturating_sub(h);
        }
        self.scroll = self.scroll.min(self.entries.len().saturating_sub(h));
        let list_area = self.list_area;
        self.list(buf, list_area, &self.entries, Some(self.sel), self.scroll, true);
        if self.entries.is_empty() {
            let msg = if self.filter.is_empty() { " Empty folder" } else { " No matches" };
            Line::styled(msg, style::chrome()).render(list_area, buf);
        }

        let pa = Rect { x: self.preview_area.x + 1, width: self.preview_area.width.saturating_sub(1), ..self.preview_area };
        match &mut self.preview {
            Preview::None => {}
            Preview::Loading => Line::styled("Loading…", style::chrome()).render(pa, buf),
            Preview::Info(s) => Line::styled(s.clone(), style::chrome()).render(pa, buf),
            Preview::Text(lines) => {
                self.preview_scroll = self.preview_scroll.min(lines.len().saturating_sub(pa.height as usize));
                for (y, l) in lines.iter().skip(self.preview_scroll).take(pa.height as usize).enumerate() {
                    l.clone().render(Rect { y: pa.y + y as u16, width: pa.width.saturating_sub(1), height: 1, ..pa }, buf);
                }
                if pa.width > 2 {
                    let bar = Rect { x: pa.x + pa.width - 1, width: 1, ..pa };
                    let hot = self.mouse.is_some_and(|m| bar.contains(m.into()));
                    style::scrollbar(buf, (bar.x, bar.y), pa.height as usize, lines.len(), self.preview_scroll, &[], hot);
                }
            }
            Preview::File { lines, colours, marks, .. } => {
                let h = pa.height as usize;
                self.preview_scroll = self.preview_scroll.min(lines.len().saturating_sub(h));
                // the first two columns hold the marks of a line that differs from git, as in the editor
                for (y, l) in lines.iter().enumerate().skip(self.preview_scroll).take(h) {
                    let row = Rect { y: pa.y + (y - self.preview_scroll) as u16, height: 1, ..pa };
                    for (i, (sign, c)) in style::mark_cells(marks.get(y).copied().unwrap_or(0)).into_iter().enumerate() {
                        buf.set_string(row.x + i as u16, row.y, sign, Style::new().fg(c));
                    }
                    let line = match colours.colours.get(y) {
                        Some(spans) => Line::from(spans.clone()),
                        None => Line::raw(l.replace('\t', "    ")),
                    };
                    line.render(Rect { x: row.x + 2, width: row.width.saturating_sub(3), ..row }, buf);
                }
                // and the last column shows where in the file those lines are
                if pa.width > 2 {
                    let bar = Rect { x: pa.x + pa.width - 1, width: 1, ..pa };
                    let hot = self.mouse.is_some_and(|m| bar.contains(m.into()));
                    style::scrollbar(buf, (bar.x, bar.y), h, lines.len(), self.preview_scroll, marks, hot);
                }
            }
            Preview::Image(p, caption) => {
                let room = if caption.is_some() { Rect { height: pa.height.saturating_sub(2), ..pa } } else { pa };
                StatefulImage::default().render(room, buf, p.as_mut());
                if let Some(c) = caption {
                    Line::styled(c.clone(), style::chrome()).render(Rect { y: pa.y + pa.height.saturating_sub(1), height: 1, ..pa }, buf);
                }
            }
            Preview::Dir(v) => {
                let v = std::mem::take(v);
                self.preview_scroll = self.preview_scroll.min(v.len().saturating_sub(pa.height as usize));
                self.list(buf, self.preview_area, &v, None, self.preview_scroll, false);
                if v.is_empty() {
                    Line::styled("Empty folder", style::chrome()).render(pa, buf);
                }
                self.preview = Preview::Dir(v);
            }
        }
    }

    /// How many lines or entries the preview scrolls through; None when it does not scroll.
    pub fn preview_len(&self) -> Option<usize> {
        match &self.preview {
            Preview::File { lines, .. } => Some(lines.len()),
            Preview::Text(lines) => Some(lines.len()),
            Preview::Dir(v) => Some(v.len()),
            _ => None,
        }
    }

    /// The entry at a screen row of the current list.
    pub fn row_at(&self, y: u16) -> Option<usize> {
        let i = self.scroll + y.checked_sub(self.list_area.y)? as usize;
        (i < self.entries.len()).then_some(i)
    }

    pub fn parent_entry_at(&self, y: u16) -> Option<Entry> {
        let h = self.parent_area.height as usize;
        let parent = self.parent_shown();
        let at = parent.iter().position(|e| e.path == self.cwd);
        let pscroll = at.map_or(0, |i| i.saturating_sub(h / 2)).min(parent.len().saturating_sub(h));
        parent.get(pscroll + y.checked_sub(self.parent_area.y)? as usize).cloned()
    }

    pub fn preview_entry_at(&self, y: u16) -> Option<Entry> {
        let Preview::Dir(v) = &self.preview else { return None };
        v.get(self.preview_scroll + y.checked_sub(self.preview_area.y)? as usize).cloned()
    }

    pub fn status_line(&self) -> String {
        let Some(e) = self.selected() else { return String::new() };
        let when = e.modified.map(|m| {
            let secs = SystemTime::now().duration_since(m).map_or(0, |d| d.as_secs());
            match secs {
                0..60 => "just now".to_string(),
                60..3600 => format!("{}m ago", secs / 60),
                3600..86400 => format!("{}h ago", secs / 3600),
                _ => format!("{}d ago", secs / 86400),
            }
        });
        let size = if e.dir { String::new() } else { human_size(e.size) };
        let marked = match self.marked.len() {
            0 => String::new(),
            1 => "1 item selected  ".to_string(),
            n => format!("{n} items selected  "),
        };
        // a filter that was kept with enter stays named here while it hides files
        let filter = if self.filter.is_empty() { String::new() } else { format!("filter: {}  ", self.filter) };
        format!("{filter}{marked}{size}  {}  {} of {}", when.unwrap_or_default(), self.sel + 1, self.entries.len())
    }
}

/// Where the filter text is in `name`, in chars, whatever the case.
fn filter_match(name: &str, filter: &str) -> Option<(usize, usize)> {
    let lower = |s: &str| s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect::<Vec<char>>();
    let (name, q) = (lower(name), lower(filter));
    if q.is_empty() {
        return None;
    }
    let at = name.windows(q.len()).position(|w| w == q)?;
    Some((at, at + q.len()))
}

/// `changed`: git lists the file as changed, so its lines get marks.
fn text_preview(e: &Entry, hl: &Highlighter, changed: bool) -> Preview {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(&e.path) else { return Preview::Info("Can't open this file".into()) };
    let mut bytes = Vec::new();
    let _ = f.by_ref().take(128 * 1024).read_to_end(&mut bytes);
    let cut = bytes.len() >= 128 * 1024;
    if bytes.contains(&0) {
        return Preview::Info(format!("Binary file, {}", human_size(e.size)));
    }
    // the 128 KiB limit can cut a character in two: those bytes are left out
    if let Err(e) = std::str::from_utf8(&bytes)
        && e.error_len().is_none() {
            bytes.truncate(e.valid_up_to());
        }
    // as the editor reads it: Latin-1 when it is not UTF-8, and no byte-order mark
    let (text, _) = crate::edit::decode(&bytes);
    let lines: Vec<String> = text.strip_prefix('\u{feff}').unwrap_or(&text).lines().map(String::from).collect();
    let marks = match changed.then(|| crate::edit::git_base(&e.path)).flatten() {
        Some(mut base) => {
            // a file read in part: the rest of the old file is not "removed"
            if cut {
                base.truncate(lines.len());
            }
            crate::edit::change_marks(&base, &lines).0
        }
        None => vec![],
    };
    let mut colours = Box::<crate::syntax::Incremental>::default();
    let name = e.path.to_string_lossy().into_owned();
    colours.update(hl, &name, &lines, 100);
    Preview::File { name, lines, colours, marks }
}

// file operations, run on the selected or marked paths

/// A free name next to `want`: "a.txt", then "a copy.txt", "a copy 2.txt".
fn free_name(want: &Path) -> PathBuf {
    if !want.exists() {
        return want.to_path_buf();
    }
    let stem = want.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = want.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (1..)
        .map(|n| {
            let suffix = if n == 1 { " copy".to_string() } else { format!(" copy {n}") };
            want.with_file_name(format!("{stem}{suffix}{ext}"))
        })
        .find(|p| !p.exists())
        .unwrap()
}

fn copy_all(from: &Path, to: &Path) -> Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)?.flatten() {
            copy_all(&e.path(), &to.join(e.file_name()))?;
        }
    } else {
        std::fs::copy(from, to).with_context(|| format!("copying {}", from.display()))?;
    }
    Ok(())
}

/// Pastes the clipboard into `dir` and returns the new names. Cut files
/// move; copies get a free name.
pub fn paste(clip: &(Vec<PathBuf>, bool), dir: &Path) -> Result<Vec<String>> {
    let (paths, cut) = clip;
    // every item is checked before any moves, so a refused paste changes nothing
    let real = |p: &Path| p.canonicalize().unwrap_or(p.to_path_buf());
    for p in paths {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        if !p.exists() {
            bail!("{name} is gone, so it cannot be pasted");
        }
        // a copy into itself would copy its own copy without end
        if p.is_dir() && real(dir).starts_with(real(p)) {
            bail!("{name} cannot be pasted inside itself");
        }
        if *cut && p.parent().is_some_and(|d| real(d) == real(dir)) {
            bail!("{name} is already in this folder");
        }
        if *cut && dir.join(&*name).exists() {
            bail!("{name} already exists here");
        }
    }
    let mut names = vec![];
    for p in paths {
        let Some(name) = p.file_name() else { continue };
        if *cut {
            let to = dir.join(name);
            if std::fs::rename(p, &to).is_err() {
                // across file systems a move is a copy and a delete
                copy_all(p, &to)?;
                if p.is_dir() { std::fs::remove_dir_all(p)? } else { std::fs::remove_file(p)? }
            }
            names.push(name.to_string_lossy().into_owned());
        } else {
            let to = free_name(&dir.join(name));
            copy_all(p, &to)?;
            names.push(to.file_name().unwrap_or_default().to_string_lossy().into_owned());
        }
    }
    Ok(names)
}

/// Creates a file, or a folder when `name` ends with a slash. Returns it
/// and the topmost path made for it: the first new folder, or the file.
pub fn create(dir: &Path, name: &str) -> Result<(PathBuf, PathBuf)> {
    let path = dir.join(name.trim_end_matches('/'));
    if path.exists() {
        bail!("{name} already exists");
    }
    let top = path.ancestors().take_while(|a| !a.exists()).last().unwrap_or(&path).to_path_buf();
    if name.ends_with('/') {
        std::fs::create_dir_all(&path)?;
    } else {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::File::create(&path)?;
    }
    Ok((path, top))
}

/// Renames `from`. A name with folders in it ("old/a.txt") moves it there.
pub fn rename(from: &Path, name: &str) -> Result<PathBuf> {
    let to = from.with_file_name(name);
    // on a disk that ignores case, readme.md is there under the name README.md too
    let same = || {
        use std::os::unix::fs::MetadataExt;
        let id = |p: &Path| std::fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()));
        let lower = |p: &Path| p.to_string_lossy().to_lowercase();
        lower(from) == lower(&to) && from != to && id(from) == id(&to)
    };
    if to.exists() && !same() {
        bail!("{name} already exists");
    }
    if let Some(dir) = to.parent().filter(|d| !d.is_dir()) {
        let dir = dir.strip_prefix(from.parent().unwrap_or(dir)).unwrap_or(dir);
        bail!("There is no folder {} to move it into. a makes one (end the name with /)", dir.display());
    }
    std::fs::rename(from, &to)?;
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_refuses_a_folder_inside_itself_and_a_move_to_the_same_folder() {
        let dir = std::env::temp_dir().join(format!("kelp-paste-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        std::fs::create_dir_all(sub.join("inner")).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        // copy and cut of a folder into itself or a folder under it
        for cut in [false, true] {
            assert!(paste(&(vec![sub.clone()], cut), &sub).is_err());
            assert!(paste(&(vec![sub.clone()], cut), &sub.join("inner")).is_err());
        }
        assert_eq!(std::fs::read_dir(&sub).unwrap().count(), 1);
        // a cut file pasted where it already is
        assert!(paste(&(vec![dir.join("a.txt")], true), &dir).is_err());
        // a refused item stops the ones before it from moving
        assert!(paste(&(vec![dir.join("a.txt"), sub.clone()], true), &sub).is_err());
        assert!(dir.join("a.txt").exists());
        // the ordinary cases still work
        assert_eq!(paste(&(vec![dir.join("a.txt")], false), &dir).unwrap(), ["a copy.txt"]);
        assert_eq!(paste(&(vec![dir.join("a.txt")], true), &sub).unwrap(), ["a.txt"]);
        assert!(sub.join("a.txt").exists() && !dir.join("a.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
