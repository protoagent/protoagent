//! The key table (`docs/ui/SYSTEM.md` §8, `docs/components/keys.md`): every app action, where
//! it listens and its chords. Hints, the `?` sheet and Settings print the chord labels; `hit`
//! matches a key press against the same chords. One chord does one thing; an action may have
//! several chords.
//! The letter O is never used: in a monospace font it reads as 0.

use iced::keyboard::key::{Code, Named, Physical};
use iced::keyboard::{Key, Modifiers};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Nav,
    Selected,
    Peek,
    Pr,
    App,
    Window,
    Panes,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Nav => "Navigate",
            Group::Selected => "Selected session",
            Group::Peek => "Peek",
            Group::Pr => "Pull requests",
            Group::App => "App",
            Group::Window => "Window",
            Group::Panes => "Panes and tabs",
        }
    }
}

/// Where the key was pressed: decides which actions listen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ctx {
    /// A terminal has the keys: a chord without Ctrl, Alt or Cmd is never the app's.
    Terminal,
    /// Any other screen.
    Screen,
    /// The queue overlay.
    Queue,
    /// The peek overlay.
    Peek,
    /// The PR screen: the keys act on its selected row.
    Pr,
}

use Ctx::{Peek as InPeek, Pr as InPr, Queue as InQueue, Screen as InScreen, Terminal as InTerm};

const EVERYWHERE: &[Ctx] = &[InTerm, InScreen, InQueue, InPeek, InPr];
/// Off in the terminal: the agent owns the key there.
const OFF_TERMINAL: &[Ctx] = &[InScreen, InQueue, InPeek, InPr];
/// Acts on the selected session: in peek and on a PR row the focused thing owns the key.
const ON_SCREEN: &[Ctx] = &[InScreen, InQueue];
/// Acts on what lies under an overlay (panes, tabs), so an overlay takes it.
const NO_OVERLAY: &[Ctx] = &[InTerm, InScreen, InPr];

/// Declares `Action`, `ALL` in table order and the config ids from one list, so an action
/// cannot be missing from `ALL` (it would never get chords) or lack an id.
macro_rules! actions {
    ($($variant:ident = $id:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Action {
            $($variant,)*
        }

        /// Table order: the `?` sheet and Settings list actions in it. `ALL[a as usize] == a`.
        pub const ALL: &[Action] = &[$(Action::$variant,)*];

        impl Action {
            /// The name in the config (`ui.json`, `keys.bind`): stable, never rename one.
            pub fn id(self) -> &'static str {
                match self {
                    $(Action::$variant => $id,)*
                }
            }

            pub fn from_id(id: &str) -> Option<Action> {
                ALL.iter().copied().find(|a| a.id() == id)
            }
        }
    };
}

actions! {
    SessionPrev = "session_prev",
    SessionNext = "session_next",
    SessionByNumber = "session_by_number",
    NextNeedsMe = "next_needs_me",
    PrevNeedsMe = "prev_needs_me",
    Queue = "queue",
    SessionPrs = "session_prs",
    OpenPeek = "open_peek",
    OpenTerminal = "open_terminal",
    ToggleInspector = "toggle_inspector",
    Close = "close",
    PickAnswer = "pick_answer",
    SendReply = "send_reply",
    Merge = "merge",
    Review = "review",
    SendCiLog = "send_ci_log",
    OpenPr = "open_pr",
    NewTerminal = "new_terminal",
    NewSession = "new_session",
    Projects = "projects",
    Search = "search",
    KeySheet = "key_sheet",
    OpenSettings = "open_settings",
    ToggleRail = "toggle_rail",
    ToggleFiles = "toggle_files",
    SplitRight = "split_right",
    SplitDown = "split_down",
    ClosePane = "close_pane",
    TabNext = "tab_next",
    TabPrev = "tab_prev",
    FocusLeft = "focus_left",
    FocusRight = "focus_right",
    FocusUp = "focus_up",
    FocusDown = "focus_down",
    SessionNextGlobal = "session_next_global",
    SessionPrevGlobal = "session_prev_global",
    Copy = "copy",
    Paste = "paste",
}

const COUNT: usize = ALL.len();

use Action::*;

impl Action {
    pub fn what(self) -> &'static str {
        match self {
            SessionPrev => "previous session",
            SessionNext => "next session",
            SessionByNumber => "session by number",
            NextNeedsMe => "next that needs you",
            PrevNeedsMe => "previous that needs you",
            Queue => "queue",
            SessionPrs => "pull requests of the session",
            OpenPeek => "peek",
            OpenTerminal => "open its terminal",
            ToggleInspector => "show / hide inspector",
            Close => "close",
            PickAnswer => "pick an answer",
            SendReply => "send the reply",
            Merge => "merge",
            Review => "review",
            SendCiLog => "send CI log to agent",
            OpenPr => "open",
            NewTerminal => "new terminal in this project",
            NewSession => "new session: agent and settings",
            Projects => "projects: open, browse or create",
            Search => "search",
            KeySheet => "this list",
            OpenSettings => "settings & shortcuts",
            ToggleRail => "show / hide sessions rail",
            ToggleFiles => "show / hide file browser",
            SplitRight => "split pane right",
            SplitDown => "split pane down",
            ClosePane => "close pane (agent keeps running)",
            TabNext => "next tab",
            TabPrev => "previous tab",
            FocusLeft => "focus pane on the left",
            FocusRight => "focus pane on the right",
            FocusUp => "focus pane above",
            FocusDown => "focus pane below",
            SessionNextGlobal => "next session (terminal: open panes)",
            SessionPrevGlobal => "previous session (terminal: open panes)",
            Copy => "copy terminal selection",
            Paste => "paste into terminal",
        }
    }

    pub fn group(self) -> Group {
        match self {
            SessionPrev | SessionNext | SessionByNumber | NextNeedsMe | PrevNeedsMe | Queue
            | SessionPrs => Group::Nav,
            OpenPeek | OpenTerminal | ToggleInspector | Close => Group::Selected,
            PickAnswer | SendReply => Group::Peek,
            Merge | Review | SendCiLog | OpenPr => Group::Pr,
            NewTerminal | NewSession | Projects | Search | KeySheet => Group::App,
            OpenSettings | ToggleRail | ToggleFiles => Group::Window,
            SplitRight | SplitDown | ClosePane | TabNext | TabPrev | FocusLeft | FocusRight
            | FocusUp | FocusDown | SessionNextGlobal | SessionPrevGlobal | Copy | Paste => {
                Group::Panes
            }
        }
    }

    /// Where the action listens.
    pub fn ctxs(self) -> &'static [Ctx] {
        match self {
            SessionByNumber | NextNeedsMe | PrevNeedsMe | Queue | SessionPrs | ToggleInspector
            | NewTerminal | NewSession | Projects | Search => EVERYWHERE,
            SessionPrev | SessionNext | Close | KeySheet => OFF_TERMINAL,
            OpenPeek | OpenTerminal => ON_SCREEN,
            PickAnswer | SendReply => &[InPeek],
            Merge | Review | SendCiLog | OpenPr => &[InPr],
            OpenSettings | ToggleRail | ToggleFiles | TabNext | TabPrev | SessionNextGlobal
            | SessionPrevGlobal => NO_OVERLAY,
            SplitRight | SplitDown | ClosePane | FocusLeft | FocusRight | FocusUp | FocusDown
            | Copy | Paste => &[InTerm],
        }
    }

    /// The action takes a number (`Digit` chords): the editor changes only its modifiers.
    pub fn takes_digit(self) -> bool {
        parse_preset(self.linux())
            .iter()
            .any(|c| c.key == KeyName::Digit)
    }

    /// The Linux chords, in the config form (`Chord::parse`).
    fn linux(self) -> &'static [&'static str] {
        match self {
            SessionPrev => &["Alt+Up"],
            SessionNext => &["Alt+Down"],
            SessionByNumber => &["Ctrl+Digit"],
            NextNeedsMe => &["Ctrl+Shift+J"],
            PrevNeedsMe => &["Ctrl+Shift+K"],
            Queue => &["Ctrl+Shift+Q"],
            SessionPrs => &["Ctrl+Shift+P"],
            OpenPeek => &["Space"],
            OpenTerminal => &["Enter"],
            ToggleInspector => &["Ctrl+I"],
            Close => &["Esc"],
            PickAnswer => &["Digit"],
            SendReply => &["Enter"],
            Merge => &["M"],
            Review => &["R"],
            SendCiLog => &["L"],
            OpenPr => &["Enter"],
            NewTerminal => &["Ctrl+T"],
            NewSession => &["Ctrl+N"],
            Projects => &["Ctrl+Shift+N"],
            Search => &["Ctrl+P"],
            KeySheet => &["?"],
            OpenSettings => &["Ctrl+,"],
            ToggleRail => &["Ctrl+B"],
            ToggleFiles => &["Ctrl+Shift+F"],
            // Warp layout (Linux): Ctrl+Shift+D/E split, W closes the pane
            SplitRight => &["Ctrl+Shift+D"],
            SplitDown => &["Ctrl+Shift+E"],
            ClosePane => &["Ctrl+Shift+W"],
            TabNext => &["Ctrl+Tab", "Ctrl+PageDown"],
            TabPrev => &["Ctrl+Shift+Tab", "Ctrl+PageUp"],
            FocusLeft => &["Alt+Left"],
            FocusRight => &["Alt+Right"],
            FocusUp => &["Alt+Up"],
            FocusDown => &["Alt+Down"],
            SessionNextGlobal => &["Alt+Shift+Down"],
            SessionPrevGlobal => &["Alt+Shift+Up"],
            Copy => &["Ctrl+Shift+C"],
            Paste => &["Ctrl+Shift+V"],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyName {
    /// A letter or a symbol; letters are stored lowercase and match either case.
    Char(char),
    /// Any digit: the action gets the number (1–10, 0 is 10).
    Digit,
    Named(Named),
}

/// Named keys of the config form, with their labels.
const NAMED: &[(&str, Named, &str)] = &[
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
const MODS: &[(&str, Modifiers)] = &[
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
fn parse_mods(part: &str, s: &str) -> Result<Modifiers, String> {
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
fn mods_label(mods: Modifiers, g: Glyphs) -> String {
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

    fn key_label(self, g: Glyphs) -> String {
        match self.key {
            KeyName::Char(c) => c.to_ascii_uppercase().to_string(),
            KeyName::Digit => "1–0".into(),
            KeyName::Named(Named::Delete) if g == Glyphs::Mac => "⌦".into(),
            KeyName::Named(n) => NAMED
                .iter()
                .find(|x| x.1 == n)
                .map_or("?", |x| x.2)
                .to_string(),
        }
    }

    /// The press is this chord: `Some(n)` with the digit's number for `Digit`, else 0.
    /// `typed` is the key with Shift applied: a symbol typed with Shift (`?`) does not name
    /// Shift in its chord.
    fn matches(self, key: &Key, typed: &Key, m: Modifiers) -> Option<i32> {
        let symbol = matches!(self.key, KeyName::Char(c) if !c.is_ascii_alphanumeric());
        let mask = if symbol {
            Modifiers::CTRL | Modifiers::ALT | Modifiers::LOGO
        } else {
            Modifiers::CTRL | Modifiers::ALT | Modifiers::LOGO | Modifiers::SHIFT
        };
        if m & mask != self.mods & mask {
            return None;
        }
        match self.key {
            KeyName::Digit => match key {
                Key::Character(c) if c.len() == 1 => {
                    c.parse::<i32>().ok().map(|d| if d == 0 { 10 } else { d })
                }
                _ => None,
            },
            KeyName::Named(n) => (*key == Key::Named(n)).then_some(0),
            KeyName::Char(want) => [key, typed]
                .iter()
                .any(|k| matches!(k, Key::Character(c) if c.to_lowercase() == want.to_string()))
                .then_some(0),
        }
    }

    /// Some press matches both chords (the same rules as `matches`). Shifted symbol pairs
    /// (`/` and `?`) depend on the layout and are not seen.
    pub fn overlaps(self, other: Chord) -> bool {
        let symbol = |c: Chord| matches!(c.key, KeyName::Char(ch) if !ch.is_ascii_alphanumeric());
        let mut mask = Modifiers::CTRL | Modifiers::ALT | Modifiers::LOGO;
        if !symbol(self) && !symbol(other) {
            mask |= Modifiers::SHIFT;
        }
        if self.mods & mask != other.mods & mask {
            return false;
        }
        match (self.key, other.key) {
            (KeyName::Digit, KeyName::Char(c)) | (KeyName::Char(c), KeyName::Digit) => {
                c.is_ascii_digit()
            }
            (x, y) => x == y,
        }
    }

    /// A terminal sends every key without Ctrl, Alt or Cmd to the agent.
    fn leaves_agent_keys(self) -> bool {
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

/// A matched key: the action and its argument — the number (1–10, 0 is 10) for `Digit`
/// chords (`SessionByNumber`, `PickAnswer`), else 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub action: Action,
    pub n: i32,
}

/// `ui.json` → `keys`: a preset and only what differs from it. Kept as written, so a hand
/// edit survives the UI saving its state; `Keymap::from_config` reads it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KeysConfig {
    /// `linux` or `macos`; empty — the preset of this OS
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preset: String,
    /// action id → its chords (`Chord::parse` form), replacing the preset's; `[]` unbinds
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bind: BTreeMap<String, Vec<String>>,
    /// modifiers held for a link click and the wheel step (`Ctrl`, `Ctrl+Shift`); empty — the preset's
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mouse: String,
}

/// Two actions that one press would trigger in a shared context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    pub a: Action,
    pub b: Action,
    pub chord: Chord,
    pub ctx: Ctx,
}

/// The effective chords of every action, indexed by `Action as usize`: every action has
/// exactly one entry, so an override can replace it but never duplicate or drop it.
#[derive(Debug, Clone, PartialEq)]
pub struct Keymap {
    chords: [Vec<Chord>; COUNT],
    glyphs: Glyphs,
    /// Held for a link click, its hover and the configured wheel step in the terminal.
    mouse: Modifiers,
    /// A terminal never passes a press holding one of these to the agent: the app's chords
    /// live there, bound or not (Cmd X must not type an x).
    reserved: &'static [Modifiers],
}

/// Ctrl alone is the agent's (Ctrl C); Ctrl Shift chords are the app's.
const LINUX_RESERVED: &[Modifiers] = &[Modifiers::CTRL.union(Modifiers::SHIFT), Modifiers::LOGO];

/// The preset of this OS.
impl Default for Keymap {
    fn default() -> Self {
        if crate::MAC {
            Keymap::macos()
        } else {
            Keymap::linux()
        }
    }
}

fn parse_preset(chords: &[&str]) -> Vec<Chord> {
    chords
        .iter()
        .map(|s| Chord::parse(s).expect("preset chords parse (every_preset_chord_parses)"))
        .collect()
}

/// Actions that take the Mac's own keys instead of Cmd in place of Ctrl.
fn mac_own(a: Action) -> Option<&'static [&'static str]> {
    Some(match a {
        // iTerm2 and Ghostty: Cmd D splits, Cmd Option arrows move between panes; plain
        // Option arrows stay the shell's word jumps
        SplitRight => &["Cmd+D"],
        SplitDown => &["Cmd+Shift+D"],
        FocusLeft => &["Cmd+Alt+Left"],
        FocusRight => &["Cmd+Alt+Right"],
        FocusUp => &["Cmd+Alt+Up"],
        FocusDown => &["Cmd+Alt+Down"],
        // Ctrl Tab cycles tabs in every Mac app; Cmd Shift ] / [ too
        TabNext => &["Cmd+Shift+]", "Ctrl+Tab"],
        TabPrev => &["Cmd+Shift+[", "Ctrl+Shift+Tab"],
        Copy => &["Cmd+C"],
        Paste => &["Cmd+V"],
        _ => return None,
    })
}

impl Keymap {
    pub fn linux() -> Keymap {
        Keymap {
            chords: std::array::from_fn(|i| parse_preset(ALL[i].linux())),
            glyphs: Glyphs::native(),
            mouse: Modifiers::CTRL,
            reserved: LINUX_RESERVED,
        }
    }

    /// The Linux keys with the app's Ctrl turned into Cmd, so Ctrl is left to the agent,
    /// except `mac_own`.
    pub fn macos() -> Keymap {
        let mut k = Keymap {
            mouse: Modifiers::LOGO,
            // every Ctrl press is the agent's
            reserved: &[Modifiers::LOGO],
            ..Keymap::linux()
        };
        for (a, chords) in ALL.iter().zip(&mut k.chords) {
            if let Some(own) = mac_own(*a) {
                *chords = parse_preset(own);
                continue;
            }
            for c in chords
                .iter_mut()
                .filter(|c| c.mods.contains(Modifiers::CTRL))
            {
                c.mods = c.mods.difference(Modifiers::CTRL) | Modifiers::LOGO;
            }
        }
        k
    }

    /// The preset of `cfg` with its overrides, and what was skipped (for Settings). A bad
    /// entry never fails the load: an unknown action or chord is skipped, and an override that
    /// clashes with another action falls back to the preset. Overrides are applied together
    /// first, so swapping two actions' keys works.
    pub fn from_config(cfg: &KeysConfig) -> (Keymap, Vec<String>) {
        let mut warnings = Vec::new();
        if !matches!(cfg.preset.as_str(), "" | "linux" | "macos") {
            warnings.push(format!("unknown preset {:?}: using this OS's", cfg.preset));
        }
        let preset = Keymap::preset_of(cfg);
        let mut k = preset.clone();
        let mut overridden = Vec::new();
        for (id, chords) in &cfg.bind {
            let Some(a) = Action::from_id(id) else {
                warnings.push(format!("unknown action {id:?}"));
                continue;
            };
            match chords.iter().map(|s| Chord::parse(s)).collect() {
                Ok(c) => {
                    k.set(a, c);
                    overridden.push(a);
                }
                Err(e) => warnings.push(format!("{id}: {e}")),
            }
        }
        // each round puts one override back, so this ends; the preset alone is clean (tested)
        while let Some(c) = k.conflicts().into_iter().next() {
            let Some(back) = [c.b, c.a].into_iter().find(|a| overridden.contains(a)) else {
                break;
            };
            let other = if back == c.a { c.b } else { c.a };
            warnings.push(format!(
                "{}: {} is taken by {}, kept the preset",
                back.id(),
                c.chord.label(k.glyphs),
                other.id()
            ));
            k.set(back, preset.chords(back).to_vec());
            overridden.retain(|a| *a != back);
        }
        if !cfg.mouse.is_empty() {
            match parse_mods(&cfg.mouse, &cfg.mouse) {
                Ok(m) if m.is_empty() => {
                    warnings.push("mouse: no modifier, kept the preset".into());
                }
                Ok(m) => {
                    if m.contains(Modifiers::SHIFT) {
                        warnings.push("mouse: Shift drag also selects text".into());
                    }
                    k.mouse = m;
                }
                Err(e) => warnings.push(format!("mouse: {e}, kept the preset")),
            }
        }
        (k, warnings)
    }

    /// The preset `cfg` names, without its overrides; an unknown one is this OS's.
    pub fn preset_of(cfg: &KeysConfig) -> Keymap {
        match cfg.preset.as_str() {
            "linux" => Keymap::linux(),
            "macos" => Keymap::macos(),
            _ => Keymap::default(),
        }
    }

    /// What the editor says about binding `c` to `a` (shown, not refused): the agent loses a
    /// key, the chord never fires in a terminal, or it holds the letter O.
    pub fn warnings(&self, a: Action, c: Chord) -> Vec<String> {
        let mut out = Vec::new();
        if a.ctxs().contains(&Ctx::Terminal) {
            if !c.leaves_agent_keys() {
                out.push("never fires in a terminal (it types there)".into());
            } else if c.mods.intersects(Modifiers::CTRL | Modifiers::ALT) && !self.reserved(c.mods)
            {
                // the keys agents and shells act on
                let control = c.mods == Modifiers::CTRL
                    && match c.key {
                        KeyName::Char(k) => "cdrzlaeuw".contains(k),
                        KeyName::Named(n) => matches!(
                            n,
                            Named::ArrowUp
                                | Named::ArrowDown
                                | Named::ArrowLeft
                                | Named::ArrowRight
                        ),
                        KeyName::Digit => false,
                    };
                let what = if control {
                    " (one of its control keys)"
                } else {
                    ""
                };
                out.push(format!(
                    "the agent will not get {}{what}",
                    c.label(self.glyphs)
                ));
            }
        }
        if c.key == KeyName::Char('o') {
            out.push("the letter O reads as 0 in a monospace font".into());
        }
        out
    }

    /// A chord's label in this map's style.
    pub fn chord_label(&self, c: Chord) -> String {
        c.label(self.glyphs)
    }

    /// The same keys with another label style.
    pub fn with_glyphs(self, glyphs: Glyphs) -> Keymap {
        Keymap { glyphs, ..self }
    }

    pub fn mouse_mods(&self) -> Modifiers {
        self.mouse
    }

    /// `Ctrl` / `⌘`: for "… click" and "… + wheel" in Settings.
    pub fn mouse_label(&self) -> String {
        mods_label(self.mouse, self.glyphs)
    }

    /// The press belongs to the app in a terminal even when no action takes it.
    pub fn reserved(&self, m: Modifiers) -> bool {
        self.reserved.iter().any(|r| m.contains(*r))
    }

    pub fn chords(&self, a: Action) -> &[Chord] {
        &self.chords[a as usize]
    }

    /// Replaces the action's chords (an override from the config or the editor).
    pub fn set(&mut self, a: Action, chords: Vec<Chord>) {
        self.chords[a as usize] = chords;
    }

    /// Every pair of chords one press would match in a shared context. The table tests keep
    /// the presets free of them; the editor refuses one and a config loader drops it.
    pub fn conflicts(&self) -> Vec<Conflict> {
        let bound: Vec<(Action, Chord)> = ALL
            .iter()
            .zip(&self.chords)
            .flat_map(|(a, cs)| cs.iter().map(move |c| (*a, *c)))
            .collect();
        let mut out = Vec::new();
        for (i, &(a, x)) in bound.iter().enumerate() {
            for &(b, y) in &bound[i + 1..] {
                if a == b || !x.overlaps(y) {
                    continue;
                }
                // overlapping chords agree on Ctrl, Alt and Cmd: both or neither fire in a terminal
                let shared = a.ctxs().iter().find(|c| {
                    b.ctxs().contains(c) && (**c != Ctx::Terminal || x.leaves_agent_keys())
                });
                if let Some(&ctx) = shared {
                    out.push(Conflict {
                        a,
                        b,
                        chord: x,
                        ctx,
                    });
                }
            }
        }
        out
    }

    /// The label of an action's first chord, for hints; "" when it has none.
    pub fn label(&self, a: Action) -> String {
        self.chords(a)
            .first()
            .map_or(String::new(), |c| c.label(self.glyphs))
    }

    /// One label for a pair like previous / next: `Alt ↑↓` when the modifiers agree.
    pub fn pair_label(&self, a: Action, b: Action) -> String {
        match (self.chords(a).first(), self.chords(b).first()) {
            (Some(x), Some(y)) if x.mods == y.mods => {
                format!("{}{}", x.label(self.glyphs), y.key_label(self.glyphs))
            }
            _ => [self.label(a), self.label(b)].join(" / "),
        }
    }

    /// Every chord of the action, for the Settings list: `Ctrl Tab · Ctrl PgDn`.
    pub fn labels(&self, a: Action) -> String {
        let all: Vec<String> = self
            .chords(a)
            .iter()
            .map(|c| c.label(self.glyphs))
            .collect();
        all.join(" · ")
    }

    /// The `?` sheet: the B4 groups in table order with their (key, what) rows.
    pub fn sheet(&self) -> Vec<(&'static str, Vec<(String, &'static str)>)> {
        use Group::*;
        [Nav, Selected, Peek, Pr, App]
            .into_iter()
            .map(|g| {
                let rows = ALL.iter().filter(|a| a.group() == g);
                (
                    g.title(),
                    rows.map(|a| (self.label(*a), a.what())).collect(),
                )
            })
            .collect()
    }

    /// The modifiers held for `SessionByNumber`: the rail shows the numbers.
    pub fn digit_mods(&self) -> Option<Modifiers> {
        self.chords(SessionByNumber).first().map(|c| c.mods)
    }

    /// True if the press is one of the action's chords, wherever it listens.
    pub fn is(&self, a: Action, key: &Key, typed: &Key, m: Modifiers) -> bool {
        self.chords(a)
            .iter()
            .any(|c| c.matches(key, typed, m).is_some())
    }

    /// The action for a key press.
    pub fn hit(&self, key: &Key, typed: &Key, m: Modifiers, ctx: Ctx) -> Option<Hit> {
        self.hits(key, typed, m, ctx).next()
    }

    /// Every action this key press matches; the table tests check there is at most one.
    fn hits<'a>(
        &'a self,
        key: &'a Key,
        typed: &'a Key,
        m: Modifiers,
        ctx: Ctx,
    ) -> impl Iterator<Item = Hit> + 'a {
        ALL.iter()
            .zip(&self.chords)
            .filter(move |(a, _)| a.ctxs().contains(&ctx))
            .flat_map(move |(a, chords)| {
                chords.iter().filter_map(move |c| {
                    if ctx == Ctx::Terminal && !c.leaves_agent_keys() {
                        return None;
                    }
                    let n = c.matches(key, typed, m)?;
                    Some(Hit { action: *a, n })
                })
            })
    }
}

#[cfg(test)]
#[path = "keys_table_tests.rs"]
mod tests;
