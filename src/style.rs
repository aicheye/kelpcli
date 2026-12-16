//! The design rules every cuvie screen uses: the terminal's own background,
//! palette 8 grey for chrome, palette 236 behind the selection, the text
//! colour in bold for focus, and colour only for meaning.
use ratatui::style::{Color, Modifier, Style};

pub const GREY: Color = Color::Indexed(8);
pub const SEL: Color = Color::Indexed(236);
pub const ADD: Color = Color::Indexed(2);
pub const DEL: Color = Color::Indexed(1);
pub const MOD: Color = Color::Indexed(11);
pub const DIR: Color = Color::Indexed(4);

/// Colour of a file status letter: green for new, red for deleted, yellow otherwise.
pub fn status(c: char) -> Color {
    match c {
        'A' | '?' => ADD,
        'D' => DEL,
        _ => MOD,
    }
}

pub fn chrome() -> Style {
    Style::new().fg(GREY)
}
pub fn focus() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}
pub fn selected() -> Style {
    Style::new().bg(SEL).add_modifier(Modifier::BOLD)
}

/// Row tints behind added and removed lines. These need RGB, so they mix
/// green or red into the background that the terminal reports.
#[derive(Clone, Copy)]
pub struct Tints {
    pub add: Color,
    pub del: Color,
    /// whether the terminal background is dark
    pub dark: bool,
}

impl Tints {
    /// Asks the terminal once; later calls reuse the answer.
    pub fn detect_cached() -> Self {
        static CELL: std::sync::OnceLock<Tints> = std::sync::OnceLock::new();
        *CELL.get_or_init(Self::detect)
    }

    fn detect() -> Self {
        use terminal_colorsaurus::{color_palette, QueryOptions};
        let (bg, dark) = match color_palette(QueryOptions::default()) {
            Ok(p) => {
                let (r, g, b) = p.background.scale_to_8bit();
                (
                    (r, g, b),
                    matches!(p.theme_mode(), terminal_colorsaurus::ThemeMode::Dark),
                )
            }
            Err(_) => ((0x0d, 0x11, 0x17), true),
        };
        // GitHub's diff green and red, at the strength hunk uses for rows
        let (green, red, a) = if dark {
            ((0x3f, 0xb9, 0x50), (0xf8, 0x51, 0x49), 0.15)
        } else {
            ((0x1a, 0x7f, 0x37), (0xcf, 0x22, 0x2e), 0.12)
        };
        Tints { add: mix(green, bg, a), del: mix(red, bg, a), dark }
    }
}

fn mix(c: (u8, u8, u8), bg: (u8, u8, u8), a: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 * a + y as f32 * (1.0 - a)).round() as u8;
    Color::Rgb(m(c.0, bg.0), m(c.1, bg.1), m(c.2, bg.2))
}
