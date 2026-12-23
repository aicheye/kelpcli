//! The user's settings, from $KELP_CONFIG or ~/.config/kelp/config.toml.
//! What the window remembers by itself (pane sizes, wrapping) is in
//! settings.rs. A file with a mistake is not used: the window and `kelp
//! config` say what is wrong, and the defaults count.
use anyhow::{bail, Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Color;
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

/// What `kelp config init` writes: every setting, with its default.
pub const TEMPLATE: &str = include_str!("../assets/config.toml");

#[derive(Deserialize, Default, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// key pressed = key it stands for
    #[serde(deserialize_with = "keys")]
    pub keys: Vec<(Key, Key)>,
    pub theme: Theme,
    pub hooks: Hooks,
    pub checkpoints: Checkpoints,
    pub ide: Ide,
    pub pr: Pr,
}

/// `kelp pr`
#[derive(Deserialize, Default, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Pr {
    /// logins outside the repository whose comments become notes too
    pub trusted: Vec<String>,
}

#[derive(Deserialize, Default, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Background {
    #[default]
    Auto,
    Dark,
    Light,
}

#[derive(Deserialize, Default, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    pub background: Background,
    #[serde(deserialize_with = "colour")]
    pub muted: Option<Color>,
    #[serde(deserialize_with = "colour")]
    pub selection: Option<Color>,
    #[serde(deserialize_with = "colour")]
    pub text_selection: Option<Color>,
    #[serde(deserialize_with = "colour")]
    pub scrollbar: Option<Color>,
    #[serde(deserialize_with = "colour")]
    pub added: Option<Color>,
    #[serde(deserialize_with = "colour")]
    pub removed: Option<Color>,
    #[serde(deserialize_with = "colour")]
    pub changed: Option<Color>,
    #[serde(deserialize_with = "colour")]
    pub folder: Option<Color>,
    #[serde(deserialize_with = "colour")]
    pub stash: Option<Color>,
    #[serde(deserialize_with = "colour")]
    pub remote: Option<Color>,
}

/// What the agent hooks do.
#[derive(Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Hooks {
    pub checkpoints: bool,
    pub notes: bool,
    pub selection: bool,
    /// ask once for a reply when the agent stops without one
    pub ask_for_replies: bool,
    /// most selected lines passed on, so a large selection does not fill the agent's context
    pub selection_lines: usize,
}

impl Default for Hooks {
    fn default() -> Self {
        Hooks { checkpoints: true, notes: true, selection: true, ask_for_replies: true, selection_lines: 200 }
    }
}

#[derive(Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Checkpoints {
    pub keep: usize,
    /// untracked files larger than this are left out, so a dataset or build
    /// output that is not gitignored does not fill `.git`
    pub max_file_mb: u64,
}

impl Default for Checkpoints {
    fn default() -> Self {
        // smaller in tests, which fill the list
        Checkpoints { keep: if cfg!(test) { 20 } else { 200 }, max_file_mb: 50 }
    }
}

#[derive(Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Ide {
    pub enabled: bool,
}

impl Default for Ide {
    fn default() -> Self {
        Ide { enabled: true }
    }
}

/// A key with its modifiers. A capital is its own character, without shift:
/// terminals differ in whether they report it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Key {
    code: KeyCode,
    mods: KeyModifiers,
}

impl Key {
    fn parse(s: &str) -> Result<Key> {
        let mut mods = KeyModifiers::NONE;
        let mut rest = s;
        while let Some((m, r)) = rest.split_once('+').filter(|(m, r)| !m.is_empty() && !r.is_empty()) {
            mods |= match m {
                "ctrl" => KeyModifiers::CONTROL,
                "alt" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                _ => bail!("\"{s}\" is not a key: {m} is not ctrl, alt or shift"),
            };
            rest = r;
        }
        let mut chars = rest.chars();
        let code = match (chars.next(), chars.next()) {
            (Some(c), None) => {
                if mods.contains(KeyModifiers::SHIFT) {
                    bail!("\"{s}\" is not a key: write the character that shift gives, such as \"A\"");
                }
                KeyCode::Char(c)
            }
            _ => match rest {
                "enter" => KeyCode::Enter,
                "esc" => KeyCode::Esc,
                "tab" if mods.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
                "tab" => KeyCode::Tab,
                "space" => KeyCode::Char(' '),
                "backspace" => KeyCode::Backspace,
                "delete" => KeyCode::Delete,
                "insert" => KeyCode::Insert,
                "up" => KeyCode::Up,
                "down" => KeyCode::Down,
                "left" => KeyCode::Left,
                "right" => KeyCode::Right,
                "home" => KeyCode::Home,
                "end" => KeyCode::End,
                "pageup" => KeyCode::PageUp,
                "pagedown" => KeyCode::PageDown,
                f => match f.strip_prefix('f').and_then(|n| n.parse().ok()) {
                    Some(n @ 1..=24) => KeyCode::F(n),
                    _ => bail!("\"{s}\" is not a key"),
                },
            },
        };
        Ok(Key { code, mods })
    }

    fn of(k: &KeyEvent) -> Key {
        let mut mods = k.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
        if matches!(k.code, KeyCode::Char(_)) {
            mods -= KeyModifiers::SHIFT;
        }
        Key { code: k.code, mods }
    }

    /// Whether pressing it types a character.
    fn types(&self) -> bool {
        matches!(self.code, KeyCode::Char(_)) && (self.mods & (KeyModifiers::CONTROL | KeyModifiers::ALT)).is_empty()
    }
}

fn keys<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Vec<(Key, Key)>, D::Error> {
    let one = |s: &str| Key::parse(s).map_err(serde::de::Error::custom);
    BTreeMap::<String, String>::deserialize(d)?.iter().map(|(a, b)| Ok((one(a)?, one(b)?))).collect()
}

/// A colour as a palette number (2), a name ("green") or "#3fb950".
fn colour<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<Color>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged, expecting = "a colour is a palette number from 0 to 255, a name or \"#rrggbb\"")]
    enum Written {
        Slot(u8),
        Name(String),
    }
    match Written::deserialize(d)? {
        Written::Slot(n) => Ok(Some(Color::Indexed(n))),
        Written::Name(s) => s.parse().map(Some).map_err(|_| serde::de::Error::custom(format!("\"{s}\" is not a colour"))),
    }
}

pub fn path() -> Option<PathBuf> {
    crate::disk::env_path("KELP_CONFIG").or_else(|| Some(crate::disk::config_home()?.join("kelp/config.toml")))
}

fn parse(text: &str) -> Result<Config> {
    let c: Config = toml::from_str(text)?;
    if c.checkpoints.keep == 0 {
        bail!("checkpoints.keep must be 1 or more; to save none, set hooks.checkpoints = false");
    }
    // git reads it as an int
    if c.checkpoints.keep > i32::MAX as usize {
        bail!("checkpoints.keep must be {} or less", i32::MAX);
    }
    Ok(c)
}

fn read() -> (Config, Option<String>) {
    // tests do not depend on the settings of whoever runs them
    let Some(p) = path().filter(|_| !cfg!(test)) else { return Default::default() };
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Default::default(),
        Err(e) => return (Config::default(), Some(format!("{}: {e}", p.display()))),
    };
    match parse(&text) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(format!("{}: {}", p.display(), e.to_string().trim_end()))),
    }
}

fn loaded() -> &'static (Config, Option<String>) {
    static CELL: OnceLock<(Config, Option<String>)> = OnceLock::new();
    CELL.get_or_init(read)
}

/// Read once: a change counts from the next start.
pub fn get() -> &'static Config {
    &loaded().0
}

/// What is wrong with the file, when it could not be used.
pub fn error() -> Option<&'static str> {
    loaded().1.as_deref()
}

/// The key that `k` stands for. While text is typed (`typing`), a key that
/// types a character is left alone.
pub fn remap(keys: &[(Key, Key)], k: KeyEvent, typing: bool) -> KeyEvent {
    let pressed = Key::of(&k);
    if typing && pressed.types() {
        return k;
    }
    match keys.iter().find(|(from, _)| *from == pressed) {
        Some((_, to)) => KeyEvent { code: to.code, modifiers: to.mods, ..k },
        None => k,
    }
}

/// `kelp config [path|init]`
pub fn run(args: &[String]) -> Result<()> {
    let p = path().context("HOME is not set, so there is no place for a config file")?;
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => {
            if let Some(e) = error() {
                bail!("{e}");
            }
            println!("{}", if p.exists() { format!("{} is valid", p.display()) } else { format!("No {}, so the defaults count. To make one: kelp config init", p.display()) });
        }
        ["path"] => println!("{}", p.display()),
        ["init"] => {
            if p.exists() {
                bail!("{} already exists", p.display());
            }
            crate::disk::write(&p, TEMPLATE)?;
            println!("Wrote {}", p.display());
        }
        _ => bail!("usage: kelp config [path|init]"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The template with its settings switched on.
    fn uncommented() -> String {
        TEMPLATE.lines().map(|l| l.strip_prefix("#: ").unwrap_or(l)).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn the_template_is_valid_and_states_the_defaults() {
        assert!(parse(TEMPLATE).is_ok());
        let all = parse(&uncommented()).unwrap();
        let own = Config::default();
        assert_eq!((all.checkpoints.keep, all.checkpoints.max_file_mb), (200, own.checkpoints.max_file_mb));
        assert_eq!(format!("{:?}", all.hooks), format!("{:?}", own.hooks));
        assert_eq!(all.ide.enabled, own.ide.enabled);
        assert_eq!(all.theme.background, own.theme.background);
        for (c, slot) in [(all.theme.muted, 8), (all.theme.added, 2), (all.theme.removed, 1), (all.theme.changed, 11), (all.theme.folder, 4), (all.theme.stash, 5), (all.theme.remote, 6)] {
            assert_eq!(c, Some(Color::Indexed(slot)));
        }
        assert_eq!((all.theme.selection, all.theme.text_selection, all.theme.scrollbar), (Some(Color::Indexed(236)), Some(Color::Indexed(239)), Some(Color::Indexed(240))));
        assert_eq!(all.keys.len(), 1);
    }

    #[test]
    fn mistakes_are_named() {
        let said = |t: &str| parse(t).unwrap_err().to_string();
        assert!(said("[hooks]\nnote = true").contains("unknown field `note`"));
        assert!(said("[theme]\nadded = \"greeen\"").contains("\"greeen\" is not a colour"));
        assert!(said("[theme]\nadded = 300").contains("palette number"));
        assert!(said("[keys]\n\"cmd+x\" = \"d\"").contains("cmd is not ctrl, alt or shift"));
        assert!(said("[checkpoints]\nkeep = 0").contains("hooks.checkpoints"));
    }

    #[test]
    fn keys_stand_for_others_but_typing_goes_through() {
        let c = parse("[keys]\n\"ctrl+t\" = \"ctrl+p\"\nx = \"D\"\nf2 = \"shift+tab\"\n\"ctrl++\" = \"+\"").unwrap();
        let k = |code, m| KeyEvent::new(code, m);
        let to = |e: KeyEvent, typing| (remap(&c.keys, e, typing).code, remap(&c.keys, e, typing).modifiers);
        let (none, ctrl) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        assert_eq!(to(k(KeyCode::Char('t'), ctrl), true), (KeyCode::Char('p'), ctrl));
        assert_eq!(to(k(KeyCode::Char('x'), none), false), (KeyCode::Char('D'), none));
        assert_eq!(to(k(KeyCode::Char('x'), none), true), (KeyCode::Char('x'), none));
        assert_eq!(to(k(KeyCode::F(2), none), true).0, KeyCode::BackTab);
        assert_eq!(to(k(KeyCode::Char('+'), ctrl), false), (KeyCode::Char('+'), none));
        // not chained: a key that another one stands for keeps its own meaning
        assert_eq!(to(k(KeyCode::Char('D'), KeyModifiers::SHIFT), false).0, KeyCode::Char('D'));
    }
}
