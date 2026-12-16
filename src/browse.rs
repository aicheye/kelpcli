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
    git: HashMap<PathBuf, char>,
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
        let keep = self.selected().map(|e| e.name.clone()).or_else(|| self.remembered.get(&self.cwd).cloned());
        self.all = read_dir(&self.cwd);
        self.dir_mtime = mtime(&self.cwd);
        self.parent = self.cwd.parent().map(read_dir).unwrap_or_default();
        self.load_git();
        self.apply_filter();
        if let Some(name) = keep
            && let Some(i) = self.entries.iter().position(|e| e.name == name) {
                self.sel = i;
            }
        self.sel = self.sel.min(self.entries.len().saturating_sub(1));
        self.preview_for = None;
    }

    fn load_git(&mut self) {
        self.git.clear();
        let Ok(out) = std::process::Command::new("git")
            .args(["--no-optional-locks", "status", "--porcelain=v1", "-z"])
            .current_dir(&self.cwd)
            .output()
        else {
            return;
        };
        let Ok(root) = std::process::Command::new("git").args(["rev-parse", "--show-toplevel"]).current_dir(&self.cwd).output() else {
            return;
        };
        let root = PathBuf::from(String::from_utf8_lossy(&root.stdout).trim());
        for entry in String::from_utf8_lossy(&out.stdout).split('\0') {
            let (Some(xy), Some(rel)) = (entry.get(..2), entry.get(3..)) else { continue };
            let c = match xy {
                "??" => '?',
                x if x.contains('U') => 'U',
                x if x.contains('A') => 'A',
                x if x.contains('D') => 'D',
                _ => 'M',
            };
            let path = root.join(rel.trim_end_matches('/'));
            for a in path.ancestors().skip(1) {
                if a == root || !a.starts_with(&root) {
                    break;
                }
                self.git.entry(a.to_path_buf()).or_insert('M');
            }
            self.git.insert(path, c);
        }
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

    /// Reloads when the folder changed on disk, e.g. a file was added.
    pub fn refresh(&mut self) {
        if mtime(&self.cwd) != self.dir_mtime {
            self.load();
        } else {
            self.load_git();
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
        self.load();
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
            self.preview = text_preview(&e, hl);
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
            return ("\u{f07b}".into(), style::DIR);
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
            Style::new().fg(style::DIR)
        } else if e.exec {
            Style::new().fg(style::ADD)
        } else {
            Style::new()
        };
        let cut = matches!(&self.clip, Some((paths, true)) if paths.contains(&e.path));
        if cut {
            name_style = style::chrome();
        }
        if sel {
            let st = if current { style::selected() } else { Style::new().bg(style::SEL) };
            buf.set_style(r, st);
            name_style = name_style.patch(st);
        }
        let marked = self.marked.contains(&e.path);
        let (icon, color) = self.icon(e);
        let mut spans = vec![
            Span::styled(if marked { "▌" } else { " " }, Style::new().fg(style::MOD)),
            Span::styled(format!("{icon} "), Style::new().fg(color)),
            Span::styled(e.name.clone(), name_style),
        ];
        if e.link {
            spans.push(Span::styled(" →", style::chrome()));
        }
        Line::from(spans).render(r, buf);
        if let Some(&c) = self.git.get(&e.path) {
            Line::styled(format!("{c} "), Style::new().fg(style::status(c))).right_aligned().render(r, buf);
        }
    }

    fn list(&self, buf: &mut Buffer, area: Rect, entries: &[Entry], sel: Option<usize>, scroll: usize, current: bool) {
        for (y, e) in entries.iter().skip(scroll).take(area.height as usize).enumerate() {
            let r = Rect { y: area.y + y as u16, height: 1, ..area };
            self.row(buf, r, e, sel == Some(scroll + y), current);
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        // yazi's widths to start: one eighth, half, three eighths
        let at = |b: u16| (area.width as u32 * b as u32 / 1000) as u16;
        // narrow windows drop the parent column, then the preview
        let pw = if area.width < 80 { 0 } else { at(self.borders[0]) };
        let lw = if area.width < 50 { area.width } else if area.width < 80 { area.width * 3 / 5 } else { at(self.borders[1]).saturating_sub(pw) };
        self.parent_area = Rect { width: pw, ..area };
        let gap = u16::from(pw > 0);
        self.list_area = Rect { x: area.x + pw + gap, width: lw.saturating_sub(gap), ..area };
        self.preview_area = Rect { x: area.x + pw + lw + 1, width: area.width.saturating_sub(pw + lw + 1), ..area };
        for x in [area.x + pw, area.x + pw + lw].into_iter().filter(|&x| x > area.x && x < area.x + area.width) {
            for y in area.y..area.y + area.height {
                buf[(x, y)].set_symbol("│").set_style(style::chrome());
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
                for (y, l) in lines.iter().skip(self.preview_scroll).take(pa.height as usize).enumerate() {
                    l.clone().render(Rect { y: pa.y + y as u16, height: 1, ..pa }, buf);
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
                self.list(buf, self.preview_area, &v, None, self.preview_scroll, false);
                if v.is_empty() {
                    Line::styled("Empty folder", style::chrome()).render(pa, buf);
                }
                self.preview = Preview::Dir(v);
            }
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
        let marked = if self.marked.is_empty() { String::new() } else { format!("{} selected  ", self.marked.len()) };
        format!("{marked}{size}  {}  {}/{}", when.unwrap_or_default(), self.sel + 1, self.entries.len())
    }
}

fn text_preview(e: &Entry, hl: &Highlighter) -> Preview {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(&e.path) else { return Preview::Info("Can't open this file".into()) };
    let mut bytes = Vec::new();
    let _ = f.by_ref().take(128 * 1024).read_to_end(&mut bytes);
    if bytes.contains(&0) {
        return Preview::Info(format!("Binary file, {}", human_size(e.size)));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().take(400).collect();
    let name = e.path.to_string_lossy();
    Preview::Text(hl.lines(&name, &lines).into_iter().map(Line::from).collect())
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

/// Pastes the clipboard into `dir`. Cut files move; copies get a free name.
/// Pastes into `dir` and returns the new names.
pub fn paste(clip: &(Vec<PathBuf>, bool), dir: &Path) -> Result<Vec<String>> {
    let (paths, cut) = clip;
    let mut names = vec![];
    for p in paths {
        let Some(name) = p.file_name() else { continue };
        if *cut {
            let to = dir.join(name);
            if to.exists() && to != *p {
                bail!("{} already exists here", name.to_string_lossy());
            }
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

/// Creates a file, or a folder when `name` ends with a slash.
pub fn create(dir: &Path, name: &str) -> Result<PathBuf> {
    let path = dir.join(name.trim_end_matches('/'));
    if path.exists() {
        bail!("{name} already exists");
    }
    if name.ends_with('/') {
        std::fs::create_dir_all(&path)?;
    } else {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::File::create(&path)?;
    }
    Ok(path)
}

pub fn rename(from: &Path, name: &str) -> Result<PathBuf> {
    let to = from.with_file_name(name);
    if to.exists() {
        bail!("{name} already exists");
    }
    std::fs::rename(from, &to)?;
    Ok(to)
}
