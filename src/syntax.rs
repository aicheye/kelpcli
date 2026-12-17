//! Syntax colours from the bat theme in assets/, which names terminal palette
//! slots: #RR000000 is palette slot RR, #00000001 is the default colour.
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use std::io::Cursor;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, HighlightState, Theme, ThemeSet};
use syntect::parsing::{ParseState, SyntaxSet};

pub struct Highlighter {
    syntaxes: SyntaxSet,
    theme: Theme,
}

fn color(c: syntect::highlighting::Color) -> Option<Color> {
    match c.a {
        0 => Some(Color::Indexed(c.r)),
        1 => None,
        _ => Some(Color::Rgb(c.r, c.g, c.b)),
    }
}

impl Highlighter {
    pub fn new() -> Self {
        let theme = include_bytes!("../assets/github-terminal.tmTheme");
        Highlighter {
            // bat's syntaxes: TOML, TypeScript, shell configs and more than syntect's own
            syntaxes: two_face::syntax::extra_newlines(),
            theme: ThemeSet::load_from_reader(&mut Cursor::new(&theme[..])).expect("bundled theme"),
        }
    }

    /// The language of a file: by extension, then by name (.zshrc,
    /// Makefile), then by its first line (#!/bin/bash).
    fn syntax_for(&self, path: &str, first: Option<&str>) -> &syntect::parsing::SyntaxReference {
        let name = path.rsplit('/').next().unwrap_or(path);
        std::path::Path::new(path)
            .extension()
            .and_then(|e| self.syntaxes.find_syntax_by_extension(&e.to_string_lossy()))
            .or_else(|| self.syntaxes.find_syntax_by_extension(name))
            .or_else(|| self.syntaxes.find_syntax_by_extension(name.trim_start_matches('.')))
            .or_else(|| first.and_then(|l| self.syntaxes.find_syntax_by_first_line(l)))
            .unwrap_or_else(|| self.syntaxes.find_syntax_plain_text())
    }

    fn line(&self, h: &mut HighlightLines, l: &str) -> Vec<Span<'static>> {
        // a line this long is minified code or data: colouring 370 KB of it took 330 ms
        if l.len() > LONG_LINE {
            return vec![Span::raw(l.replace('\t', "    "))];
        }
        let text = format!("{}\n", l.replace('\t', "    "));
        match h.highlight_line(&text, &self.syntaxes) {
            Ok(ranges) => ranges
                .into_iter()
                .map(|(s, t)| {
                    let mut st = Style::new();
                    if let Some(c) = color(s.foreground) {
                        st = st.fg(c);
                    }
                    if s.font_style.contains(FontStyle::BOLD) {
                        st = st.add_modifier(Modifier::BOLD);
                    }
                    Span::styled(t.trim_end_matches('\n').to_string(), st)
                })
                .collect(),
            Err(_) => vec![Span::raw(l.to_string())],
        }
    }

    /// Highlights `lines` in order, as one stretch of the file at `path`.
    pub fn lines(&self, path: &str, lines: &[&str]) -> Vec<Vec<Span<'static>>> {
        let mut h = HighlightLines::new(self.syntax_for(path, lines.first().copied()), &self.theme);
        lines.iter().map(|l| self.line(&mut h, l)).collect()
    }
}

/// Lines over this many bytes are shown without syntax colours.
const LONG_LINE: usize = 5000;

/// Colours of a file being edited. It keeps the parser state every 64
/// lines, so an edit colours again from the nearest saved state, not the top.
#[derive(Default)]
pub struct Incremental {
    source: Vec<String>,
    pub colours: Vec<Vec<Span<'static>>>,
    /// state before line k * 64
    states: Vec<(HighlightState, ParseState)>,
}

const EVERY: usize = 64;

impl Incremental {
    pub fn update(&mut self, hl: &Highlighter, path: &str, lines: &[String], upto: usize) {
        let upto = upto.min(lines.len());
        let same = self.source.iter().zip(lines).take_while(|(a, b)| a == b).count();
        self.source.truncate(same);
        self.colours.truncate(same);
        let k = (same / EVERY).min(self.states.len().saturating_sub(1));
        if self.colours.len() >= upto {
            return;
        }
        let from = if self.states.is_empty() { 0 } else { k * EVERY };
        self.states.truncate(k + 1);
        self.colours.truncate(from);
        self.source.truncate(from);
        let mut h = match self.states.get(k).filter(|_| from > 0) {
            Some((hs, ps)) => HighlightLines::from_state(&hl.theme, hs.clone(), ps.clone()),
            None => {
                self.states.clear();
                HighlightLines::new(hl.syntax_for(path, lines.first().map(String::as_str)), &hl.theme)
            }
        };
        for (i, l) in lines.iter().enumerate().take(upto).skip(from) {
            if i % EVERY == 0 && self.states.len() == i / EVERY {
                let (hs, ps) = h.state();
                self.states.push((hs.clone(), ps.clone()));
                h = HighlightLines::from_state(&hl.theme, hs, ps);
            }
            self.colours.push(hl.line(&mut h, l));
            self.source.push(l.clone());
        }
    }
}
