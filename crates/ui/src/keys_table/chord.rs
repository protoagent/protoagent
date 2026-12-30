//! One chord: parsing the config form, labels, matching a key press; `latin_key`.

use iced::keyboard::key::{Code, Named, Physical};
use iced::keyboard::{Key, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyName {
    /// A letter or a symbol; letters are stored lowercase and match either case.
    Char(char),
    /// Any digit: the action gets the number (1–10, 0 is 10).
    Digit,
    Named(Named),
}

/// Named keys of the config form, with their labels.
pub(super) const NAMED: &[(&str, Named, &str)] = &[
    ("Up", Named::ArrowUp, "↑"),
    ("Down", Named::ArrowDown, "↓"),
    ("Left", Named::ArrowLeft, "←"),
    ("Right", Named::ArrowRight, "→"),
    ("Space", Named::Space, "Space"),
    ("Enter", Named::Enter, "Enter"),
    ("Esc", Named::Escape, "Esc"),
    ("Tab", Named::Tab, "Tab"),
    ("PageUp", Named::PageUp, "PgUp"),
    ("PageDown", Named::PageDown, "PgDn"),
    ("Home", Named::Home, "Home"),
    ("End", Named::End, "End"),
    ("Delete", Named::Delete, "Del"),
    ("Insert", Named::Insert, "Ins"),
    ("F1", Named::F1, "F1"),
    ("F2", Named::F2, "F2"),
    ("F3", Named::F3, "F3"),
    ("F4", Named::F4, "F4"),
    ("F5", Named::F5, "F5"),
    ("F6", Named::F6, "F6"),
    ("F7", Named::F7, "F7"),
    ("F8", Named::F8, "F8"),
    ("F9", Named::F9, "F9"),
    ("F10", Named::F10, "F10"),
    ("F11", Named::F11, "F11"),
    ("F12", Named::F12, "F12"),
];

/// Modifiers of the config form, in label order; `Cmd` is the Logo key (Super on Linux).
pub(super) const MODS: &[(&str, Modifiers)] = &[
    ("Ctrl", Modifiers::CTRL),
    ("Alt", Modifiers::ALT),
    ("Shift", Modifiers::SHIFT),
    ("Cmd", Modifiers::LOGO),
];

/// How labels name the modifiers: words on Linux (`Ctrl ⇧ J`), symbols on a Mac (`⌃⇧J`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyphs {
    Words,
    Mac,
}

impl Glyphs {
    /// The style of this OS: it follows the keyboard, not the preset (a Mac shows Ctrl as ⌃).
    pub fn native() -> Glyphs {
        if crate::MAC {
            Glyphs::Mac
        } else {
            Glyphs::Words
        }
    }
}

/// Modifiers of the config form joined by `+` (`Ctrl+Shift`); `s` names the whole entry in errors.
pub(super) fn parse_mods(part: &str, s: &str) -> Result<Modifiers, String> {
    let mut mods = Modifiers::empty();
    for tok in part.split('+').filter(|t| !t.is_empty()) {
        let m = MODS
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(tok))
            .map(|m| m.1)
            .ok_or_else(|| format!("unknown modifier {tok:?} in {s:?}"))?;
        mods |= m;
    }
    Ok(mods)
}

/// The modifiers alone, in `MODS` order (the Mac's ⌃⌥⇧⌘ too).
pub(super) fn mods_label(mods: Modifiers, g: Glyphs) -> String {
    let names = MODS
        .iter()
        .filter(|(_, m)| mods.contains(*m))
        .map(|(name, _)| match (g, *name) {
            (_, "Shift") => "⇧",
            (Glyphs::Words, "Cmd") => "Super",
            (Glyphs::Mac, "Ctrl") => "⌃",
            (Glyphs::Mac, "Alt") => "⌥",
            (Glyphs::Mac, "Cmd") => "⌘",
            (_, n) => n,
        });
    let sep = match g {
        Glyphs::Words => " ",
        Glyphs::Mac => "",
    };
    names.collect::<Vec<_>>().join(sep)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub mods: Modifiers,
    pub key: KeyName,
}

impl Chord {
    /// The chord of a key press in the editor: `key` without Shift, `typed` with it, `latin`
    /// the US-layout key of a non-Latin press (`latin_key`). `Ok(None)`: a modifier alone,
    /// keep waiting. A symbol Shift turned into another one is stored as typed and without
    /// Shift (`?`, as `matches` reads it); anything else keeps its modifiers.
    pub fn from_press(
        key: &Key,
        typed: &Key,
        latin: Option<&Key>,
        m: Modifiers,
    ) -> Result<Option<Chord>, String> {
        let mods = m & (Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT | Modifiers::LOGO);
        let one = |k: &Key| match k {
            Key::Character(c) => {
                let mut cs = c.chars();
                match (cs.next(), cs.next()) {
                    (Some(ch), None) => Some(ch.to_ascii_lowercase()),
                    _ => None,
                }
            }
            _ => None,
        };
        match key {
            Key::Named(
                Named::Shift
                | Named::Control
                | Named::Alt
                | Named::AltGraph
                | Named::Super
                | Named::Meta
                | Named::Hyper,
            ) => Ok(None),
            Key::Named(n) => NAMED
                .iter()
                .find(|x| x.1 == *n)
                .map(|x| {
                    Some(Chord {
                        mods,
                        key: KeyName::Named(x.1),
                    })
                })
                .ok_or_else(|| format!("{n:?} is not supported")),
            _ => {
                let base = latin.unwrap_or(key);
                let ch = one(base).ok_or_else(|| "this key is not supported".to_string())?;
                if ch.is_ascii_alphanumeric() {
                    return Ok(Some(Chord {
                        mods,
                        key: KeyName::Char(ch),
                    }));
                }
                // Shift that made another symbol (`/` → `?`) is in the symbol, not the chord
                match (latin, one(typed)) {
                    (None, Some(t)) if t != ch && !t.is_ascii_alphanumeric() => Ok(Some(Chord {
                        mods: mods.difference(Modifiers::SHIFT),
                        key: KeyName::Char(t),
                    })),
                    _ => Ok(Some(Chord {
                        mods,
                        key: KeyName::Char(ch),
                    })),
                }
            }
        }
    }

    /// The config form: modifiers then the key, joined by `+` (`Ctrl+Shift+J`, `Alt+Up`, `?`).
    pub fn parse(s: &str) -> Result<Chord, String> {
        let (mods_part, key) = match s.rsplit_once('+') {
            // `Ctrl++`: the key is `+`
            Some((m, "")) => (m.strip_suffix('+').unwrap_or(m), "+"),
            Some((m, k)) => (m, k),
            None => ("", s),
        };
        let mods = parse_mods(mods_part, s)?;
        let mut chars = key.chars();
        let key = match (chars.next(), chars.next()) {
            (Some(c), None) if !c.is_whitespace() => KeyName::Char(c.to_ascii_lowercase()),
            _ if key.eq_ignore_ascii_case("digit") => KeyName::Digit,
            _ => NAMED
                .iter()
                .find(|(name, ..)| name.eq_ignore_ascii_case(key))
                .map(|n| KeyName::Named(n.1))
                .ok_or_else(|| format!("unknown key {key:?} in {s:?}"))?,
        };
        Ok(Chord { mods, key })
    }

    /// The config form back; `parse(c.to_config()) == c`.
    pub fn to_config(self) -> String {
        let mut parts: Vec<String> = MODS
            .iter()
            .filter(|(_, m)| self.mods.contains(*m))
            .map(|(name, _)| name.to_string())
            .collect();
        parts.push(match self.key {
            KeyName::Char(c) => c.to_ascii_uppercase().to_string(),
            KeyName::Digit => "Digit".into(),
            KeyName::Named(n) => NAMED
                .iter()
                .find(|x| x.1 == n)
                .map_or("?", |x| x.0)
                .to_string(),
        });
        parts.join("+")
    }

    /// What hints show: `Ctrl ⇧ J`, `Alt ↑`, `Ctrl 1–0`; on a Mac `⌘⇧J`.
    pub fn label(self, g: Glyphs) -> String {
        let mods = mods_label(self.mods, g);
        match g {
            _ if mods.is_empty() => self.key_label(g),
            Glyphs::Words => format!("{mods} {}", self.key_label(g)),
            Glyphs::Mac => format!("{mods}{}", self.key_label(g)),
        }
    }

    pub(super) fn key_label(self, g: Glyphs) -> String {
        match self.key {
            KeyName::Char(c) => c.to_ascii_uppercase().to_string(),
            KeyName::Digit => "1–9".into(),
            KeyName::Named(Named::Delete) if g == Glyphs::Mac => "⌦".into(),
            KeyName::Named(n) => NAMED
                .iter()
                .find(|x| x.1 == n)
                .map_or("?", |x| x.2)
                .to_string(),
        }
    }

    /// Whether Shift participates in matching/overlap for this chord.
    /// Symbols like `?` are stored as the shifted character without `SHIFT`, whereas
    /// zoom keys (`=`, `-`, `+`, `_`) distinguish shifted (`Ctrl+Shift+=`) from unshifted (`Ctrl+=`).
    fn shift_matters(self) -> bool {
        match self.key {
            KeyName::Char(c) => c.is_ascii_alphanumeric() || matches!(c, '=' | '-' | '+' | '_'),
            _ => true,
        }
    }

    /// The press is this chord: `Some(n)` with the digit's number for `Digit`, else 0.
    /// `typed` is the key with Shift applied: a symbol typed with Shift (`?`) does not name
    /// Shift in its chord.
    pub(super) fn matches(self, key: &Key, typed: &Key, m: Modifiers) -> Option<i32> {
        let mask = if self.shift_matters() {
            Modifiers::CTRL | Modifiers::ALT | Modifiers::LOGO | Modifiers::SHIFT
        } else {
            Modifiers::CTRL | Modifiers::ALT | Modifiers::LOGO
        };
        if m & mask != self.mods & mask {
            return None;
        }
        match self.key {
            KeyName::Digit => match key {
                Key::Character(c) if c.len() == 1 => {
                    let ch = c.chars().next()?;
                    ('1'..='9').contains(&ch).then(|| (ch as u8 - b'0') as i32)
                }
                _ => None,
            },
            KeyName::Named(n) => (*key == Key::Named(n)).then_some(0),
            KeyName::Char(want) => {
                let s = want.to_string();
                let keys: &[&Key] = if self.mods.contains(Modifiers::SHIFT) && self.shift_matters()
                {
                    // match unmodified base key (`=`, `-`, `0`) when Shift is explicit so
                    // `Ctrl+Shift+=` (typed `+`) does not fall through or misread Shift
                    &[key]
                } else {
                    &[key, typed]
                };
                keys.iter()
                    .any(|k| matches!(k, Key::Character(c) if c.to_lowercase() == s))
                    .then_some(0)
            }
        }
    }

    /// Some press matches both chords (the same rules as `matches`). Shifted symbol pairs
    /// (`/` and `?`) depend on the layout and are not seen.
    pub fn overlaps(self, other: Chord) -> bool {
        let mut mask = Modifiers::CTRL | Modifiers::ALT | Modifiers::LOGO;
        if self.shift_matters() && other.shift_matters() {
            mask |= Modifiers::SHIFT;
        }
        if self.mods & mask != other.mods & mask {
            return false;
        }
        match (self.key, other.key) {
            (KeyName::Digit, KeyName::Char(c)) | (KeyName::Char(c), KeyName::Digit) => {
                ('1'..='9').contains(&c)
            }
            (x, y) => x == y,
        }
    }

    /// A terminal sends every key without Ctrl, Alt or Cmd to the agent.
    pub(super) fn leaves_agent_keys(self) -> bool {
        self.mods
            .intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::LOGO)
    }
}

/// The US-layout key at the place of a press that typed a non-Latin character (a Russian
/// layout gives `т` for the T key). Chords are written in Latin letters and must work in any
/// layout; a Latin layout (Dvorak too) keeps its own letters.
pub fn latin_key(key: &Key, physical: Physical) -> Option<Key> {
    let Key::Character(c) = key else {
        return None;
    };
    let Physical::Code(code) = physical else {
        return None;
    };
    if c.is_ascii() {
        return None;
    }
    let ch = match code {
        Code::KeyA => 'a',
        Code::KeyB => 'b',
        Code::KeyC => 'c',
        Code::KeyD => 'd',
        Code::KeyE => 'e',
        Code::KeyF => 'f',
        Code::KeyG => 'g',
        Code::KeyH => 'h',
        Code::KeyI => 'i',
        Code::KeyJ => 'j',
        Code::KeyK => 'k',
        Code::KeyL => 'l',
        Code::KeyM => 'm',
        Code::KeyN => 'n',
        Code::KeyO => 'o',
        Code::KeyP => 'p',
        Code::KeyQ => 'q',
        Code::KeyR => 'r',
        Code::KeyS => 's',
        Code::KeyT => 't',
        Code::KeyU => 'u',
        Code::KeyV => 'v',
        Code::KeyW => 'w',
        Code::KeyX => 'x',
        Code::KeyY => 'y',
        Code::KeyZ => 'z',
        Code::Backquote => '`',
        Code::Minus => '-',
        Code::Equal => '=',
        Code::BracketLeft => '[',
        Code::BracketRight => ']',
        Code::Backslash => '\\',
        Code::Semicolon => ';',
        Code::Quote => '\'',
        Code::Comma => ',',
        Code::Period => '.',
        Code::Slash => '/',
        _ => return None,
    };
    Some(Key::Character(ch.to_string().into()))
}
