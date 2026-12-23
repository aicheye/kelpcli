//! The design rules every kelp screen uses: the terminal's own background,
//! palette 8 grey for chrome, palette 236 behind the selection, the text
//! colour in bold for focus, and colour only for meaning: green for added,
//! red for removed, yellow for changed and not yet pushed, magenta for
//! stashed, cyan for what comes from the remote. Staged has no colour: a ✓.
use ratatui::style::{Color, Modifier, Style};

/// The colours of config.toml, or the ones above.
macro_rules! colours {
    ($($(#[$doc:meta])* $name:ident = $set:ident, $default:expr;)*) => {
        $($(#[$doc])* pub fn $name() -> Color {
            crate::config::get().theme.$set.unwrap_or_else(|| Color::Indexed($default))
        })*
    };
}

/// A palette slot for a dark background, or the one that reads as well on a light one.
fn shade(dark: u8, light: u8) -> u8 {
    if Tints::detect_cached().dark { dark } else { light }
}

colours! {
    grey = muted, 8;
    sel = selection, shade(236, 254);
    /// behind selected text in the editor
    text_sel = text_selection, shade(239, 252);
    add = added, 2;
    del = removed, 1;
    changed = changed, 11;
    dir = folder, 4;
    stash = stash, 5;
    /// behind the part of a scrollbar that stands for the lines on screen
    thumb = scrollbar, shade(240, 250);
    /// commits to pull, and the "scope:" a commit subject starts with
    remote = remote, 6;
}

/// Colour of a file status letter: green for new, red for deleted, yellow otherwise.
pub fn status(c: char) -> Color {
    match c {
        'A' | '?' => add(),
        'D' => del(),
        _ => changed(),
    }
}

/// A control character as its picture (␛ for escape), so that text from a
/// file cannot send commands to the terminal.
pub fn visible(ch: char) -> char {
    match ch as u32 {
        c @ 0..=0x1f => char::from_u32(0x2400 + c).unwrap_or(' '),
        0x7f => '\u{2421}',
        0x80..=0x9f => '\u{fffd}',
        _ => ch,
    }
}

pub fn chrome() -> Style {
    Style::new().fg(grey())
}
pub fn focus() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}
pub fn selected() -> Style {
    Style::new().bg(sel()).add_modifier(Modifier::BOLD)
}

/// The two cells beside a line that differs from git: a green bar for an
/// added line, a yellow one for a changed line, and a red foot where lines
/// were removed below it (3, or 4 for a changed line with such a foot).
pub fn mark_cells(mark: u8) -> [(&'static str, Color); 2] {
    let (none, foot) = ((" ", grey()), ("▂", del()));
    match mark {
        1 => [("▎", add()), none],
        2 => [("▎", changed()), none],
        3 => [foot, foot],
        4 => [("▎", changed()), foot],
        _ => [none, none],
    }
}

/// A scrollbar one cell wide, `h` rows down from (`x`, `y`), for `n` lines
/// of which those from `top` are on screen: a lighter part for those lines,
/// and a mark in each row that stands for lines that differ from git.
/// Nothing is drawn when all the lines fit: there is nothing to scroll.
/// `hot`: the mouse is on it.
pub fn scrollbar(buf: &mut ratatui::buffer::Buffer, (x, y): (u16, u16), h: usize, n: usize, top: usize, marks: &[u8], hot: bool) {
    // in a tiny window the bar can be past the edge
    if n <= h || h == 0 || !buf.area.contains((x, y).into()) || !buf.area.contains((x, y + h as u16 - 1).into()) {
        return;
    }
    // the lighter part keeps one length while it moves, and reaches both ends
    let len = (h * h).div_ceil(n).max(1);
    let start = (top * h / n).min(h - len);
    let lit = start..start + len;
    for row in 0..h {
        let (a, b) = (row * n / h, ((row + 1) * n).div_ceil(h).min(n));
        let here = marks.get(a..b.max(a)).unwrap_or(&[]);
        // changed over added, when a row stands for several lines. Removed lines show where
        // nothing else changed, as the thin red foot of the gutter: they take no room in the file
        let bar = [2u8, 4, 1].into_iter().find(|k| here.contains(k)).map(|k| mark_cells(k)[0].1);
        let removed = here.iter().any(|k| matches!(k, 3 | 4));
        let on_thumb = lit.contains(&row);
        let (sign, colour) = match bar {
            Some(c) => ("▐", c),
            None if removed => ("▂", del()),
            // outside the lighter part, what is under the bar stays: the border of a list's box
            None if !on_thumb => continue,
            None => (" ", grey()),
        };
        let st = Style::new().fg(colour);
        buf[(x, y + row as u16)].set_symbol(sign).set_style(if on_thumb { st.bg(thumb()) } else { st });
    }
    if hot {
        hover(buf, ratatui::layout::Rect { x, y, width: 1, height: h as u16 });
    }
}

/// The first line to show after a press on row `row` of that scrollbar:
/// the part of the file the row stands for goes to the middle of the view.
pub fn scrollbar_top(row: usize, h: usize, n: usize) -> usize {
    let h = h.max(1);
    (row.min(h - 1) * n.max(h) / h).saturating_sub(h / 2).min(n.saturating_sub(h))
}

/// Shows that a click on `r` does something: a lighter background under the
/// mouse, for rows, boxes and labels. A selected row keeps its own.
pub fn hover(buf: &mut ratatui::buffer::Buffer, r: ratatui::layout::Rect) {
    let bg = Tints::detect_cached().hover;
    let r = r.intersection(buf.area);
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            if buf[(x, y)].bg == Color::Reset {
                buf[(x, y)].set_bg(bg);
            }
        }
    }
}

/// The same for a button of one or two signs, such as + and ▾: its colours swap.
pub fn lit(buf: &mut ratatui::buffer::Buffer, r: ratatui::layout::Rect) {
    buf.set_style(r.intersection(buf.area), Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD));
}

/// The line between two columns. It is bold while the mouse is on it or drags it.
pub fn bar(hot: bool) -> (&'static str, Style) {
    if hot { ("┃", focus()) } else { ("│", chrome()) }
}

/// `spans` cut to `room` columns, with … where text was left out.
pub fn fit<'a>(spans: Vec<ratatui::text::Span<'a>>, room: usize) -> Vec<ratatui::text::Span<'a>> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let total: usize = spans.iter().map(|s| s.content.width()).sum();
    if total <= room {
        return spans;
    }
    let (mut out, mut used) = (Vec::new(), 0);
    for s in spans {
        let mut kept = String::new();
        for ch in s.content.chars() {
            let w = ch.width().unwrap_or(0);
            if used + w + 1 > room {
                out.push(ratatui::text::Span::styled(format!("{kept}…"), s.style));
                return out;
            }
            used += w;
            kept.push(ch);
        }
        out.push(ratatui::text::Span::styled(kept, s.style));
    }
    out
}

/// Row tints behind added and removed lines. These need RGB, so they mix
/// green or red into the background that the terminal reports.
#[derive(Clone, Copy)]
pub struct Tints {
    pub add: Color,
    pub del: Color,
    /// behind the words that changed inside a changed line
    pub add_strong: Color,
    pub del_strong: Color,
    /// whether the terminal background is dark
    pub dark: bool,
    /// behind what the mouse is on and a click would act on: weaker than the selection
    pub hover: Color,
}

impl Tints {
    /// Asks the terminal once; later calls reuse the answer.
    pub fn detect_cached() -> Self {
        static CELL: std::sync::OnceLock<Tints> = std::sync::OnceLock::new();
        *CELL.get_or_init(Self::detect)
    }

    fn detect() -> Self {
        use terminal_colorsaurus::{color_palette, QueryOptions};
        use crate::config::Background;
        let set = crate::config::get().theme.background;
        // tests do not ask the terminal they run in
        let asked = if cfg!(test) { None } else { color_palette(QueryOptions::default()).ok() };
        let (bg, dark) = match asked {
            Some(p) => {
                let (r, g, b) = p.background.scale_to_8bit();
                (
                    (r, g, b),
                    match set {
                        Background::Auto => matches!(p.theme_mode(), terminal_colorsaurus::ThemeMode::Dark),
                        _ => set == Background::Dark,
                    },
                )
            }
            None if set == Background::Light => ((0xff, 0xff, 0xff), false),
            None => ((0x0d, 0x11, 0x17), true),
        };
        // GitHub's diff green and red, at the strength hunk uses for rows
        let (green, red, a) = if dark {
            ((0x3f, 0xb9, 0x50), (0xf8, 0x51, 0x49), 0.15)
        } else {
            ((0x1a, 0x7f, 0x37), (0xcf, 0x22, 0x2e), 0.12)
        };
        let hover = mix(if dark { (255, 255, 255) } else { (0, 0, 0) }, bg, 0.06);
        Tints { add: mix(green, bg, a), del: mix(red, bg, a), add_strong: mix(green, bg, a * 2.6), del_strong: mix(red, bg, a * 2.6), dark, hover }
    }
}

fn mix(c: (u8, u8, u8), bg: (u8, u8, u8), a: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 * a + y as f32 * (1.0 - a)).round() as u8;
    Color::Rgb(m(c.0, bg.0), m(c.1, bg.1), m(c.2, bg.2))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_scrollbar_keeps_one_length_and_reaches_both_ends() {
        use ratatui::{buffer::Buffer, layout::Rect};
        let (h, n) = (30usize, 100usize);
        // the rows drawn lighter with the view's first line at `top`
        let lit = |top: usize| -> Vec<usize> {
            let mut buf = Buffer::empty(Rect::new(0, 0, 1, h as u16));
            super::scrollbar(&mut buf, (0, 0), h, n, top, &[], false);
            (0..h).filter(|&y| buf[(0, y as u16)].bg == super::thumb()).collect()
        };
        let lengths: std::collections::HashSet<usize> = (0..=n - h).map(|top| lit(top).len()).collect();
        assert_eq!(lengths.len(), 1);
        assert_eq!((lit(0)[0], *lit(n - h).last().unwrap()), (0, h - 1));
    }
}
