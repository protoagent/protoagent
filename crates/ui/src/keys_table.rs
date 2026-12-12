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
mod tests {
    use super::*;

    const CTXS: [Ctx; 5] = [InTerm, InScreen, InQueue, InPeek, InPr];

    /// The Linux keys with Linux labels, whatever OS runs the tests.
    fn linux() -> Keymap {
        Keymap::linux().with_glyphs(Glyphs::Words)
    }

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    fn at(key: Key, m: Modifiers, ctx: Ctx) -> Option<Hit> {
        linux().hit(&key, &key, m, ctx)
    }

    /// Every key and modifier combination worth probing.
    fn probes() -> Vec<(Key, Modifiers)> {
        let mut keys: Vec<Key> = "abcdefghijklmnopqrstuvwxyz0123456789?,./"
            .chars()
            .map(|c| ch(&c.to_string()))
            .collect();
        for n in NAMED {
            keys.push(Key::Named(n.1));
        }
        let mods = [
            Modifiers::empty(),
            Modifiers::CTRL,
            Modifiers::ALT,
            Modifiers::SHIFT,
            Modifiers::LOGO,
            Modifiers::CTRL | Modifiers::SHIFT,
            Modifiers::ALT | Modifiers::SHIFT,
        ];
        keys.into_iter()
            .flat_map(|k| mods.map(|m| (k.clone(), m)))
            .collect()
    }

    fn presets() -> [(&'static str, Keymap); 2] {
        [("linux", linux()), ("macos", Keymap::macos())]
    }

    #[test]
    fn all_follows_the_enum_and_ids_are_unique() {
        for (i, a) in ALL.iter().enumerate() {
            assert_eq!(*a as usize, i, "{a:?}");
            let id = a.id();
            assert!(
                id.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{id}"
            );
            assert_eq!(ALL.iter().filter(|b| b.id() == id).count(), 1, "{id}");
        }
    }

    #[test]
    fn presets_have_no_conflicts() {
        for (name, k) in presets() {
            assert_eq!(k.conflicts(), [], "{name}");
        }
    }

    #[test]
    fn conflicts_are_found() {
        let one = |a: Action, s: &str| {
            let mut k = linux();
            k.set(a, vec![Chord::parse(s).unwrap()]);
            k.conflicts()
        };
        let c = one(NewTerminal, "Ctrl+P");
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].a, c[0].b), (NewTerminal, Search));
        // a digit chord covers every digit
        let c = one(NewTerminal, "Ctrl+5");
        assert_eq!((c[0].a, c[0].b), (SessionByNumber, NewTerminal));
        // Shift does not tell symbols apart
        let c = one(NewTerminal, "Shift+?");
        assert_eq!(
            (c[0].a, c[0].b, c[0].ctx),
            (NewTerminal, KeySheet, InScreen)
        );
        // Alt Up is a session step on screens and a pane move in the terminal: no overlap
        assert_eq!(one(SessionPrev, "Alt+Up"), []);
        // a plain chord never fires in the terminal, so it cannot clash there
        let c = one(Copy, "M");
        assert_eq!(c, []);
    }

    /// The structural check agrees with the presses it stands for.
    #[test]
    fn a_found_conflict_is_two_hits() {
        let mut k = linux();
        k.set(NewTerminal, vec![Chord::parse("Ctrl+P").unwrap()]);
        let p = ch("p");
        assert_eq!(k.hits(&p, &p, Modifiers::CTRL, InScreen).count(), 2);
    }

    #[test]
    fn macos_moves_the_app_to_cmd() {
        let k = Keymap::macos();
        let cmd = |s: &str| Chord::parse(s).unwrap();
        assert_eq!(k.chords(NewTerminal), [cmd("Cmd+T")]);
        assert_eq!(k.chords(SessionByNumber), [cmd("Cmd+Digit")]);
        assert_eq!(k.chords(Copy), [cmd("Cmd+C")]);
        assert_eq!(k.chords(FocusUp), [cmd("Cmd+Alt+Up")]);
        // Ctrl stays the agent's, but for the tab keys every Mac app shares
        for a in ALL {
            let ctrl = k
                .chords(*a)
                .iter()
                .any(|c| c.mods.contains(Modifiers::CTRL));
            assert_eq!(ctrl, matches!(a, TabNext | TabPrev), "{a:?}");
        }
    }

    #[test]
    fn every_preset_chord_parses_and_roundtrips() {
        for a in ALL {
            for s in a.linux() {
                let c = Chord::parse(s).unwrap();
                assert_eq!(Chord::parse(&c.to_config()), Ok(c), "{s}");
            }
        }
    }

    /// Every `NAMED` key parses, round-trips its config form and comes back from a press.
    #[test]
    fn every_named_key_roundtrips() {
        for (name, n, _) in NAMED {
            let c = Chord::parse(&format!("Ctrl+{name}")).unwrap();
            assert_eq!(Chord::parse(&c.to_config()), Ok(c), "{name}");
            let key = Key::Named(*n);
            assert_eq!(
                Chord::from_press(&key, &key, None, Modifiers::CTRL),
                Ok(Some(c)),
                "{name}"
            );
        }
        let del = Chord::parse("Ctrl+Delete").unwrap();
        assert_eq!(del.label(Glyphs::Words), "Ctrl Del");
        assert_eq!(del.label(Glyphs::Mac), "⌃⌦");
    }

    /// A function key fires in the terminal only with Ctrl, Alt or Cmd; plain, it is the
    /// agent's and the editor warns.
    #[test]
    fn function_keys_in_the_terminal() {
        let mut k = Keymap::linux();
        let f5 = Key::Named(Named::F5);
        k.set(NewTerminal, vec![Chord::parse("Ctrl+F5").unwrap()]);
        let hit = k.hit(&f5, &f5, Modifiers::CTRL, Ctx::Terminal);
        assert_eq!(hit.map(|h| h.action), Some(NewTerminal));
        let plain = Chord::parse("F5").unwrap();
        k.set(NewTerminal, vec![plain]);
        assert_eq!(k.hit(&f5, &f5, Modifiers::empty(), Ctx::Terminal), None);
        assert!(k
            .warnings(NewTerminal, plain)
            .iter()
            .any(|w| w.contains("never fires in a terminal")));
    }

    /// Every preset chord of both presets comes back from a press of its keys.
    #[test]
    fn from_press_rebuilds_every_preset_chord() {
        for (name, k) in presets() {
            for a in ALL {
                for &c in k.chords(*a) {
                    let key = match c.key {
                        KeyName::Char(c) => ch(&c.to_string()),
                        KeyName::Named(n) => Key::Named(n),
                        KeyName::Digit => ch("5"),
                    };
                    let got = Chord::from_press(&key, &key, None, c.mods)
                        .unwrap()
                        .unwrap();
                    let want = match c.key {
                        KeyName::Digit => Chord {
                            key: KeyName::Char('5'),
                            ..c
                        },
                        _ => c,
                    };
                    assert_eq!(got, want, "{name} {a:?}");
                    assert_eq!(Chord::parse(&got.to_config()), Ok(got));
                }
            }
        }
    }

    #[test]
    fn from_press_forms() {
        let ctrl = Modifiers::CTRL;
        // a Russian layout: the T key's US letter
        let t = Key::Character("т".into());
        let latin = latin_key(&t, Physical::Code(Code::KeyT));
        assert_eq!(
            Chord::from_press(&t, &t, latin.as_ref(), ctrl),
            Ok(Some(Chord::parse("Ctrl+T").unwrap()))
        );
        // a modifier alone keeps the capture waiting; a key outside NAMED is refused
        assert_eq!(
            Chord::from_press(
                &Key::Named(Named::Control),
                &Key::Named(Named::Control),
                None,
                ctrl
            ),
            Ok(None)
        );
        let f13 = Key::Named(Named::F13);
        assert!(Chord::from_press(&f13, &f13, None, Modifiers::empty()).is_err());
        // Shift / gives ? without Shift, as the preset writes it
        let got = Chord::from_press(&ch("/"), &ch("?"), None, Modifiers::SHIFT);
        assert_eq!(got, Ok(Some(Chord::parse("?").unwrap())));
        assert!(SessionByNumber.takes_digit() && PickAnswer.takes_digit());
        assert!(!NewTerminal.takes_digit());
    }

    #[test]
    fn editor_warnings() {
        let k = linux();
        let c = |s: &str| Chord::parse(s).unwrap();
        let has =
            |a: Action, s: &str, what: &str| k.warnings(a, c(s)).iter().any(|w| w.contains(what));
        // K4: a Ctrl chord in the terminal takes the key from the agent; Ctrl Shift is the app's
        assert!(has(
            NewTerminal,
            "Ctrl+R",
            "the agent will not get Ctrl R (one of its"
        ));
        assert!(k.warnings(NewTerminal, c("Ctrl+Shift+R")).is_empty());
        assert!(has(Copy, "M", "never fires in a terminal"));
        assert!(has(Search, "Ctrl+Shift+O", "the letter O"));
        // an action off the terminal: no K4
        assert!(k.warnings(Merge, c("Ctrl+R")).is_empty());
    }

    #[test]
    fn parse_forms() {
        let c = |m, key| Ok(Chord { mods: m, key });
        let cs = Modifiers::CTRL | Modifiers::SHIFT;
        assert_eq!(Chord::parse("Ctrl+Shift+J"), c(cs, KeyName::Char('j')));
        assert_eq!(Chord::parse("ctrl+shift+j"), c(cs, KeyName::Char('j')));
        assert_eq!(
            Chord::parse("Cmd+T"),
            c(Modifiers::LOGO, KeyName::Char('t'))
        );
        assert_eq!(
            Chord::parse("Ctrl++"),
            c(Modifiers::CTRL, KeyName::Char('+'))
        );
        assert_eq!(
            Chord::parse("Alt+PageUp"),
            c(Modifiers::ALT, KeyName::Named(Named::PageUp))
        );
        assert_eq!(Chord::parse("?"), c(Modifiers::empty(), KeyName::Char('?')));
        assert!(Chord::parse("Hyper+T").is_err());
        assert!(Chord::parse("Ctrl+Banana").is_err());
        assert!(Chord::parse("").is_err());
    }

    #[test]
    fn labels_keep_the_b4_look() {
        let k = linux();
        assert_eq!(k.label(NextNeedsMe), "Ctrl ⇧ J");
        assert_eq!(k.label(SessionByNumber), "Ctrl 1–0");
        assert_eq!(k.label(KeySheet), "?");
        assert_eq!(k.label(OpenSettings), "Ctrl ,");
        assert_eq!(k.pair_label(SessionPrev, SessionNext), "Alt ↑↓");
        assert_eq!(k.labels(TabNext), "Ctrl Tab · Ctrl PgDn");
    }

    fn cfg(preset: &str, bind: &[(&str, &[&str])]) -> KeysConfig {
        KeysConfig {
            preset: preset.into(),
            bind: bind
                .iter()
                .map(|(id, c)| (id.to_string(), c.iter().map(|s| s.to_string()).collect()))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn config_overrides_the_preset() {
        let (k, w) = Keymap::from_config(&KeysConfig::default());
        assert_eq!((k, w), (Keymap::default(), vec![]));
        let (k, w) = Keymap::from_config(&cfg(
            "linux",
            &[
                ("new_terminal", &["Ctrl+G", "Ctrl+Shift+T"]),
                ("key_sheet", &[]),
            ],
        ));
        assert_eq!(w, Vec::<String>::new());
        let p = |s| Chord::parse(s).unwrap();
        assert_eq!(k.chords(NewTerminal), [p("Ctrl+G"), p("Ctrl+Shift+T")]);
        assert_eq!(k.chords(KeySheet), []);
        assert_eq!(k.chords(Search), Keymap::linux().chords(Search));
        let (k, _) = Keymap::from_config(&cfg("macos", &[]));
        assert_eq!(k.chords(NewTerminal), [p("Cmd+T")]);
    }

    #[test]
    fn a_bad_entry_is_skipped_with_a_warning() {
        let (k, w) = Keymap::from_config(&cfg(
            "beos",
            &[
                ("teleport", &["Ctrl+X"]),
                ("search", &["Ctrl+Banana"]),
                ("toggle_rail", &["Ctrl+Shift+B"]),
            ],
        ));
        assert_eq!(w.len(), 3, "{w:?}");
        assert!(w[0].contains("beos") && w[1].contains("Banana") && w[2].contains("teleport"));
        // the good entry still applies, the bad one keeps the preset
        let p = |s| Chord::parse(s).unwrap();
        assert_eq!(k.chords(ToggleRail), [p("Ctrl+Shift+B")]);
        assert_eq!(k.chords(Search), Keymap::default().chords(Search));
    }

    #[test]
    fn a_clashing_override_keeps_the_preset() {
        let (k, w) = Keymap::from_config(&cfg("linux", &[("new_terminal", &["Ctrl+P"])]));
        assert_eq!(k.chords(NewTerminal), Keymap::linux().chords(NewTerminal));
        assert_eq!(w.len(), 1);
        assert!(
            w[0].starts_with("new_terminal:") && w[0].contains("search"),
            "{w:?}"
        );
        // two overrides on one chord: the later in the table gives way
        let (k, w) = Keymap::from_config(&cfg(
            "linux",
            &[("new_terminal", &["Ctrl+G"]), ("toggle_rail", &["Ctrl+G"])],
        ));
        assert_eq!(k.chords(NewTerminal), [Chord::parse("Ctrl+G").unwrap()]);
        assert_eq!(k.chords(ToggleRail), Keymap::linux().chords(ToggleRail));
        assert_eq!(w.len(), 1);
        assert_eq!(k.conflicts(), []);
    }

    #[test]
    fn swapping_two_keys_works() {
        let (k, w) = Keymap::from_config(&cfg(
            "linux",
            &[("new_terminal", &["Ctrl+P"]), ("search", &["Ctrl+T"])],
        ));
        assert_eq!(w, Vec::<String>::new());
        assert_eq!(k.chords(NewTerminal), [Chord::parse("Ctrl+P").unwrap()]);
        assert_eq!(k.chords(Search), [Chord::parse("Ctrl+T").unwrap()]);
    }

    #[test]
    fn config_json_shape() {
        let c = cfg("macos", &[("new_terminal", &["Cmd+N"])]);
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(
            json,
            r#"{"preset":"macos","bind":{"new_terminal":["Cmd+N"]}}"#
        );
        assert_eq!(serde_json::from_str::<KeysConfig>(&json).unwrap(), c);
        assert_eq!(serde_json::to_string(&KeysConfig::default()).unwrap(), "{}");
    }

    #[test]
    fn mouse_modifier_from_config() {
        let mouse = |m: &str| {
            let c = KeysConfig {
                mouse: m.into(),
                ..cfg("linux", &[])
            };
            Keymap::from_config(&c)
        };
        let (k, w) = mouse("Alt");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(k.mouse_mods(), Modifiers::ALT);
        assert_eq!(k.clone().with_glyphs(Glyphs::Words).mouse_label(), "Alt");
        assert_eq!(k.with_glyphs(Glyphs::Mac).mouse_label(), "⌥");
        let (k, w) = mouse("");
        assert!(w.is_empty());
        assert_eq!(k.mouse_mods(), Modifiers::CTRL);
        for bad in ["Hyper", "+"] {
            let (k, w) = mouse(bad);
            assert_eq!(k.mouse_mods(), Modifiers::CTRL, "{bad}");
            assert_eq!(w.len(), 1, "{bad}: {w:?}");
        }
        let (k, w) = mouse("Ctrl+Shift");
        assert_eq!(k.mouse_mods(), Modifiers::CTRL | Modifiers::SHIFT);
        assert!(w[0].contains("Shift drag"), "{w:?}");
    }

    #[test]
    fn mac_labels_use_symbols() {
        let k = Keymap::macos().with_glyphs(Glyphs::Mac);
        assert_eq!(k.label(NewTerminal), "⌘T");
        assert_eq!(k.label(NextNeedsMe), "⇧⌘J");
        assert_eq!(k.label(FocusUp), "⌥⌘↑");
        assert_eq!(k.labels(TabNext), "⇧⌘] · ⌃Tab");
        assert_eq!(k.pair_label(SessionPrev, SessionNext), "⌥↑↓");
        assert_eq!(k.label(KeySheet), "?");
        assert_eq!(k.mouse_label(), "⌘");
        assert_eq!(linux().mouse_label(), "Ctrl");
    }

    /// The agent keeps Ctrl on a Mac; on Linux Ctrl Shift is the app's. Cmd / Super never
    /// reaches the agent.
    #[test]
    fn reserved_modifiers() {
        let (l, m) = (linux(), Keymap::macos());
        let cs = Modifiers::CTRL | Modifiers::SHIFT;
        assert!(l.reserved(cs) && !m.reserved(cs));
        assert!(!l.reserved(Modifiers::CTRL) && !m.reserved(Modifiers::CTRL));
        assert!(l.reserved(Modifiers::LOGO) && m.reserved(Modifiers::LOGO | Modifiers::SHIFT));
    }

    #[test]
    fn every_action_has_a_chord_and_a_context() {
        for a in ALL {
            assert!(!a.linux().is_empty(), "{a:?}");
            assert!(!a.ctxs().is_empty(), "{a:?}");
        }
    }

    #[test]
    fn every_chord_matches_some_key() {
        let k = linux();
        for a in ALL {
            for &ctx in a.ctxs() {
                let found = probes()
                    .into_iter()
                    .any(|(key, m)| k.hit(&key, &key, m, ctx).map(|h| h.action) == Some(*a));
                assert!(found, "{a:?} in {ctx:?}");
            }
        }
    }

    #[test]
    fn no_key_does_two_things_in_one_context() {
        for (name, k) in presets() {
            for ctx in CTXS {
                for (key, m) in probes() {
                    let rows: Vec<_> = k.hits(&key, &key, m, ctx).collect();
                    assert!(
                        rows.len() <= 1,
                        "{name}: {key:?} {m:?} in {ctx:?}: {rows:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn letter_o_is_never_bound() {
        for (k, m) in probes() {
            if k == ch("o") {
                for ctx in CTXS {
                    assert_eq!(at(k.clone(), m, ctx), None);
                }
            }
        }
    }

    #[test]
    fn sheet_lists_the_b4_groups() {
        let s = linux().sheet();
        assert_eq!(s.len(), 5);
        assert!(s.iter().all(|(_, rows)| !rows.is_empty()));
        assert_eq!(s[0].0, "Navigate");
        assert_eq!(s[4].1.last(), Some(&("?".to_string(), "this list")));
    }

    #[test]
    fn remapped_keys() {
        let h = |action, n| Some(Hit { action, n });
        let c = Modifiers::CTRL;
        let cs = Modifiers::CTRL | Modifiers::SHIFT;
        assert_eq!(at(ch("t"), c, InScreen), h(NewTerminal, 0));
        assert_eq!(at(ch("t"), c, InTerm), h(NewTerminal, 0));
        assert_eq!(at(ch("i"), c, InTerm), h(ToggleInspector, 0));
        assert_eq!(at(ch("p"), c, InScreen), h(Search, 0));
        assert_eq!(at(ch("0"), c, InScreen), h(SessionByNumber, 10));
        assert_eq!(at(ch("J"), cs, InTerm), h(NextNeedsMe, 0));
        for ctx in CTXS {
            assert_eq!(at(ch("Q"), cs, ctx), h(Queue, 0));
            assert_eq!(at(ch("P"), cs, ctx), h(SessionPrs, 0));
        }
        // a focused PR row or peek owns Enter
        let enter = || Key::Named(Named::Enter);
        assert_eq!(at(enter(), Modifiers::empty(), InPr), h(OpenPr, 0));
        assert_eq!(at(enter(), Modifiers::empty(), InPeek), h(SendReply, 0));
        // elsewhere Enter opens the selected session's terminal; in the terminal it is the agent's
        assert_eq!(
            at(enter(), Modifiers::empty(), InScreen),
            h(OpenTerminal, 0)
        );
        assert_eq!(at(enter(), Modifiers::empty(), InQueue), h(OpenTerminal, 0));
        assert_eq!(at(enter(), Modifiers::empty(), InTerm), None);
        // Esc still closes peek
        let esc = Key::Named(Named::Escape);
        assert_eq!(at(esc, Modifiers::empty(), InPeek), h(Close, 0));
        assert_eq!(at(ch("2"), Modifiers::empty(), InPeek), h(PickAnswer, 2));
        // `?` comes with Shift
        let k = linux();
        assert_eq!(
            k.hit(&ch("/"), &ch("?"), Modifiers::SHIFT, InScreen),
            h(KeySheet, 0)
        );
        // the old hotkeys: panes and tabs
        assert_eq!(at(ch("D"), cs, InTerm), h(SplitRight, 0));
        assert_eq!(at(ch("D"), cs, InScreen), None);
        let tab = || Key::Named(Named::Tab);
        assert_eq!(at(tab(), c, InScreen), h(TabNext, 0));
        assert_eq!(at(tab(), cs, InTerm), h(TabPrev, 0));
        assert_eq!(at(tab(), c, InPeek), None);
        assert_eq!(at(ch(","), c, InPr), h(OpenSettings, 0));
    }

    #[test]
    fn terminal_keeps_agent_keys() {
        let alt = Modifiers::ALT;
        let up = || Key::Named(Named::ArrowUp);
        // Alt ↑↓ moves pane focus in the terminal, steps sessions elsewhere
        assert_eq!(
            at(up(), alt, InTerm),
            Some(Hit {
                action: FocusUp,
                n: 0
            })
        );
        assert_eq!(
            at(up(), alt, InScreen),
            Some(Hit {
                action: SessionPrev,
                n: 0
            })
        );
        for k in [ch("c"), ch("j")] {
            assert_eq!(at(k, Modifiers::CTRL, InTerm), None);
        }
        for k in [Key::Named(Named::Space), Key::Named(Named::Escape), ch("?")] {
            assert_eq!(at(k, Modifiers::empty(), InTerm), None);
        }
    }

    /// A rebound action without Ctrl, Alt or Cmd never takes a key from the agent.
    #[test]
    fn a_plain_chord_never_fires_in_the_terminal() {
        let mut k = linux();
        k.set(NewTerminal, vec![Chord::parse("T").unwrap()]);
        assert_eq!(k.hit(&ch("t"), &ch("t"), Modifiers::empty(), InTerm), None);
        assert_eq!(
            k.hit(&ch("t"), &ch("t"), Modifiers::empty(), InScreen),
            Some(Hit {
                action: NewTerminal,
                n: 0
            })
        );
    }

    #[test]
    fn latin_key_only_for_non_latin_presses() {
        let t = Physical::Code(Code::KeyT);
        assert_eq!(latin_key(&ch("т"), t), Some(ch("t")));
        assert_eq!(latin_key(&ch("Т"), t), Some(ch("t")));
        assert_eq!(
            latin_key(&ch("б"), Physical::Code(Code::Comma)),
            Some(ch(","))
        );
        // a Latin layout keeps its letters: Dvorak's T key is not ours to rename
        assert_eq!(latin_key(&ch("y"), t), None);
        assert_eq!(
            latin_key(&Key::Named(Named::Enter), Physical::Code(Code::Enter)),
            None
        );
        assert_eq!(latin_key(&ch("ё"), Physical::Code(Code::F1)), None);
    }

    /// Super is a modifier like the others: Super T is not Ctrl T.
    #[test]
    fn modifiers_match_exactly() {
        let ct = Modifiers::CTRL | Modifiers::LOGO;
        assert_eq!(at(ch("t"), ct, InScreen), None);
        assert_eq!(
            at(ch("t"), Modifiers::CTRL | Modifiers::ALT, InScreen),
            None
        );
    }
}
