//! A list to choose from: the command palette (ctrl+p), the right-click
//! menu, and the branch, log and stash lists. Typing filters it, enter or a
//! click picks, esc or a click outside closes.
use crate::actions::Act;
use crate::style;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Widget};

pub struct Item {
    pub label: String,
    /// shown right-aligned in grey: a key, an author, a date
    pub hint: String,
    /// what enter or a click runs
    pub act: Act,
    /// what → or a right-click runs: usually a menu of more actions
    pub more: Option<Act>,
    /// shown only once something is typed, such as the files in the palette
    pub search_only: bool,
}

pub fn item(label: impl Into<String>, hint: impl Into<String>, act: Act) -> Item {
    Item { label: label.into(), hint: hint.into(), act, more: None, search_only: false }
}

impl Item {
    pub fn search_only(mut self) -> Self {
        self.search_only = true;
        self
    }

    pub fn more(mut self, act: Act) -> Self {
        self.more = Some(act);
        self
    }
}

pub enum Picked {
    Nothing,
    Close,
    Run(Act),
}

pub struct Picker {
    pub title: String,
    pub items: Vec<Item>,
    query: String,
    sel: usize,
    scroll: usize,
    /// a right-click menu opens at the mouse and has no filter line
    at: Option<(u16, u16)>,
    area: Rect,
    /// whether moving the selection shows the selected item behind the list
    preview: bool,
    /// set when the selection moves; `take_preview` clears it
    moved: bool,
    footer: String,
    /// matches for the last query: (query, items in rank order)
    cache: std::cell::RefCell<Option<(String, Vec<usize>)>>,
    placeholder: String,
}

impl Picker {
    pub fn new(title: impl Into<String>, items: Vec<Item>) -> Self {
        let mut p = Picker {
            title: title.into(),
            items,
            query: String::new(),
            sel: 0,
            scroll: 0,
            at: None,
            area: Rect::default(),
            preview: false,
            moved: false,
            footer: String::new(),
            cache: Default::default(),
            placeholder: String::new(),
        };
        p.footer = if p.items.iter().any(|i| i.more.is_some()) { "More: right".into() } else { String::new() };
        p
    }

    pub fn preview(mut self) -> Self {
        self.preview = true;
        self.moved = true;
        self
    }

    pub fn footer(mut self, text: &str) -> Self {
        self.footer = text.into();
        self
    }

    pub fn is_preview(&self) -> bool {
        self.preview
    }

    /// The action of a newly selected item, when this list previews.
    pub fn take_preview(&mut self) -> Option<Act> {
        if !self.preview || !std::mem::take(&mut self.moved) {
            return None;
        }
        self.shown().get(self.sel).map(|&k| self.items[k].act.clone())
    }

    fn select(&mut self, sel: usize) {
        let sel = sel.min(self.shown().len().saturating_sub(1));
        self.moved |= sel != self.sel;
        self.sel = sel;
    }

    pub fn menu(items: Vec<Item>, x: u16, y: u16) -> Self {
        Picker { at: Some((x, y)), ..Self::new("", items) }
    }

    /// Starts with row `sel` selected instead of the first.
    pub fn at_row(mut self, sel: usize) -> Self {
        self.sel = sel;
        self
    }

    pub fn placeholder(mut self, text: &str) -> Self {
        self.placeholder = text.into();
        self
    }

    pub fn titled(mut self, title: String) -> Self {
        self.title = title;
        self
    }

    /// Items that match the query, best first: letters in order, as in
    /// the quick open of desktop editors ("mnrs" finds main.rs).
    fn shown(&self) -> Vec<usize> {
        if let Some((q, v)) = &*self.cache.borrow()
            && *q == self.query {
                return v.clone();
            }
        let v: Vec<usize> = if self.query.is_empty() {
            (0..self.items.len()).filter(|&i| !self.items[i].search_only).collect()
        } else {
            use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
            let mut m = nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT.match_paths());
            let pat = Pattern::parse(&self.query, CaseMatching::Ignore, Normalization::Smart);
            let mut buf = Vec::new();
            let mut scored: Vec<(u32, usize)> = (0..self.items.len())
                .filter_map(|i| {
                    let it = &self.items[i];
                    let text = if it.search_only { it.label.clone() } else { format!("{} {}", it.label, it.hint) };
                    pat.score(nucleo_matcher::Utf32Str::new(&text, &mut buf), &mut m).map(|s| (s, i))
                })
                .collect();
            scored.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), i));
            scored.into_iter().take(300).map(|(_, i)| i).collect()
        };
        *self.cache.borrow_mut() = Some((self.query.clone(), v.clone()));
        v
    }

    /// Positions of the query's letters in `label`, to show them bold.
    fn hits(&self, label: &str) -> Vec<u32> {
        use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
        if self.query.is_empty() {
            return vec![];
        }
        let mut m = nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT.match_paths());
        let pat = Pattern::parse(&self.query, CaseMatching::Ignore, Normalization::Smart);
        let (mut buf, mut idx) = (Vec::new(), Vec::new());
        pat.indices(nucleo_matcher::Utf32Str::new(label, &mut buf), &mut m, &mut idx);
        idx
    }

    fn pick(&mut self, i: usize, more: bool) -> Picked {
        let Some(&k) = self.shown().get(i) else { return Picked::Nothing };
        let it = &self.items[k];
        match (more, &it.more) {
            (true, Some(m)) => Picked::Run(m.clone()),
            (true, None) => Picked::Nothing,
            (false, _) => Picked::Run(it.act.clone()),
        }
    }

    pub fn key(&mut self, k: KeyEvent) -> Picked {
        let page = (self.area.height as usize).saturating_sub(3).max(1);
        let ctrl = k.modifiers.contains(crossterm::event::KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(crossterm::event::KeyModifiers::ALT);
        match k.code {
            KeyCode::Esc => return Picked::Close,
            KeyCode::Enter => return self.pick(self.sel, false),
            KeyCode::Right => return self.pick(self.sel, true),
            KeyCode::Left if self.at.is_some() => return Picked::Close,
            KeyCode::Down => self.select(self.sel + 1),
            KeyCode::Up => self.select(self.sel.saturating_sub(1)),
            KeyCode::PageDown => self.select(self.sel + page),
            KeyCode::PageUp => self.select(self.sel.saturating_sub(page)),
            KeyCode::Home if self.query.is_empty() => self.select(0),
            KeyCode::End if self.query.is_empty() => self.select(usize::MAX),
            // ctrl+backspace deletes a word; terminals send it as that, as ctrl+w or as ctrl+h
            KeyCode::Backspace | KeyCode::Char('w' | 'h') if ctrl || (alt && k.code == KeyCode::Backspace) => {
                let kept = self.query.trim_end();
                let cut = kept.rfind(' ').map_or(0, |i| i + 1);
                self.query.truncate(cut);
                self.select(0);
                self.moved = true;
            }
            KeyCode::Char('u') if ctrl => {
                self.query.clear();
                self.select(0);
                self.moved = true;
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.select(0);
                self.moved = true;
            }
            // a letter with ctrl or alt held is a command, not text
            KeyCode::Char(c) if self.at.is_none() && (ctrl == alt) => {
                self.query.push(c);
                self.sel = usize::MAX;
                self.select(0);
            }
            _ => {}
        }
        Picked::Nothing
    }

    pub fn mouse(&mut self, m: MouseEvent) -> Picked {
        let a = self.area;
        let inside = m.column >= a.x && m.column < a.x + a.width && m.row >= a.y && m.row < a.y + a.height;
        let first = a.y + 1 + u16::from(self.at.is_none());
        let row = (m.row >= first).then(|| self.scroll + (m.row - first) as usize);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left | MouseButton::Right) if !inside => Picked::Close,
            // the scrollbar on the right border moves the selection, which the list follows
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left)
                if m.column + 1 == a.x + a.width && m.row >= first && self.shown().len() + 1 > (a.y + a.height).saturating_sub(first) as usize =>
            {
                let (n, h) = (self.shown().len(), (a.y + a.height).saturating_sub(first + 1).max(1) as usize);
                self.select(((m.row - first) as usize).min(h - 1) * n / h);
                Picked::Nothing
            }
            MouseEventKind::Down(MouseButton::Left) => row.map_or(Picked::Nothing, |r| self.pick(r, false)),
            // a right-click menu runs the item the button is let go on
            MouseEventKind::Up(MouseButton::Right) if self.at.is_some() => row.map_or(Picked::Nothing, |r| self.pick(r, false)),
            MouseEventKind::Down(MouseButton::Right) => row.map_or(Picked::Nothing, |r| self.pick(r, true)),
            MouseEventKind::Moved | MouseEventKind::Drag(_) if inside => {
                if let Some(r) = row.filter(|&r| r < self.shown().len()) {
                    self.select(r);
                }
                Picked::Nothing
            }
            MouseEventKind::ScrollDown => {
                self.select(self.sel + 3);
                Picked::Nothing
            }
            MouseEventKind::ScrollUp => {
                self.select(self.sel.saturating_sub(3));
                Picked::Nothing
            }
            _ => Picked::Nothing,
        }
    }

    pub fn render(&mut self, screen: Rect, buf: &mut Buffer) {
        let shown = self.shown();
        let filter = u16::from(self.at.is_none());
        let widest = self.items.iter().filter(|i| !i.search_only).map(|i| i.label.chars().count() + i.hint.chars().count() + 4).max().unwrap_or(10);
        let w = match self.at {
            Some(_) => (widest.max(self.title.chars().count() + 2) as u16 + 2).min(screen.width),
            None => (widest as u16 + 2).clamp(64, 96).min(screen.width.saturating_sub(4)),
        };
        let max_h = screen.height.saturating_sub(4).max(3);
        let h = (shown.len().max(1) as u16 + 2 + filter).min(max_h);
        let (x, y) = match self.at {
            Some((x, y)) => (x.min(screen.width.saturating_sub(w)), y.min(screen.height.saturating_sub(h))),
            None => ((screen.width.saturating_sub(w)) / 2, 2.min(screen.height.saturating_sub(h))),
        };
        let area = Rect { x, y, width: w, height: h };
        self.area = area;
        Clear.render(area, buf);
        let mut block = Block::bordered()
            .border_style(style::chrome())
            .title(Span::styled(self.title.clone(), style::focus()));
        if !self.footer.is_empty() {
            block = block.title_bottom(Line::styled(self.footer.clone(), style::chrome()).right_aligned());
        }
        let inner = block.inner(area);
        block.render(area, buf);
        if filter == 1 {
            let q = Rect { height: 1, ..inner };
            let text = if self.query.is_empty() { Span::styled(self.placeholder.clone(), style::chrome()) } else { Span::raw(self.query.clone()) };
            Line::from(vec![Span::styled("› ", style::chrome()), text]).render(q, buf);
        }
        let list = Rect { y: inner.y + filter, height: inner.height.saturating_sub(filter), ..inner };
        let rows = list.height as usize;
        if shown.is_empty() {
            Line::styled(" No matches", style::chrome()).render(list, buf);
        }
        self.sel = self.sel.min(shown.len().saturating_sub(1));
        if self.sel < self.scroll {
            self.scroll = self.sel;
        } else if self.sel >= self.scroll + rows {
            self.scroll = self.sel + 1 - rows;
        }
        // a list longer than the box has its scrollbar on the right border
        if shown.len() > rows {
            style::scrollbar(buf, (area.x + area.width - 1, list.y), rows, shown.len(), self.scroll, &[], false);
        }
        for (y, &i) in shown.iter().skip(self.scroll).take(rows).enumerate() {
            let r = Rect { y: list.y + y as u16, height: 1, ..list };
            let it = &self.items[i];
            let st = if self.scroll + y == self.sel { style::selected() } else { ratatui::style::Style::new() };
            buf.set_style(r, st);
            let hits = self.hits(&it.label);
            let mut spans = vec![Span::raw(" ")];
            // a long label stops two columns short of the hint
            let room = (r.width as usize).saturating_sub(it.hint.chars().count() + 4);
            let n = it.label.chars().count();
            let keep = if n > room { room.saturating_sub(1) } else { n };
            for (ci, ch) in it.label.chars().take(keep).enumerate() {
                let hs = if hits.contains(&(ci as u32)) { st.patch(style::focus()).fg(style::changed()) } else { st };
                spans.push(Span::styled(ch.to_string(), hs));
            }
            if keep < n {
                spans.push(Span::styled("…", st));
            }
            Line::from(spans).render(r, buf);
            Line::from(Span::styled(format!("{} ", it.hint), style::chrome())).right_aligned().render(r, buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn ctrl_backspace_deletes_a_word_in_the_filter() {
        let mut p = super::Picker::new("", vec![]);
        let press = |p: &mut super::Picker, code, mods| drop(p.key(KeyEvent::new(code, mods)));
        // the three forms terminals send for ctrl+backspace
        for word_delete in [(KeyCode::Char('w'), KeyModifiers::CONTROL), (KeyCode::Char('h'), KeyModifiers::CONTROL), (KeyCode::Backspace, KeyModifiers::CONTROL)] {
            p.query = "new branch".into();
            press(&mut p, word_delete.0, word_delete.1);
            assert_eq!(p.query, "new ");
        }
        // a letter with ctrl held types nothing
        press(&mut p, KeyCode::Char('p'), KeyModifiers::CONTROL);
        press(&mut p, KeyCode::Char('w'), KeyModifiers::NONE);
        assert_eq!(p.query, "new w");
    }
}
