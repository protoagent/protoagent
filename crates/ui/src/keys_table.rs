//! The key table (`docs/ui/SYSTEM.md` §8, `docs/components/keys.md`): every app action, where
//! it listens and its chords. Hints, the `?` sheet and Settings print the chord labels; `hit`
//! matches a key press against the same chords. One chord does one thing; an action may have
//! several chords.
//! The letter O is never used: in a monospace font it reads as 0.

use iced::keyboard::key::{Code, Named, Physical};
use iced::keyboard::{Key, Modifiers};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    SessionPrev,
    SessionNext,
    SessionByNumber,
    NextNeedsMe,
    PrevNeedsMe,
    Queue,
    SessionPrs,
    OpenPeek,
    OpenTerminal,
    ToggleInspector,
    Close,
    PickAnswer,
    SendReply,
    Merge,
    Review,
    SendCiLog,
    OpenPr,
    NewTerminal,
    Search,
    KeySheet,
    OpenSettings,
    ToggleRail,
    SplitRight,
    SplitDown,
    ClosePane,
    TabNext,
    TabPrev,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    SessionNextGlobal,
    SessionPrevGlobal,
    Copy,
    Paste,
}

use Action::*;

/// Table order: the `?` sheet and Settings list actions in it.
pub const ALL: [Action; 35] = [
    SessionPrev,
    SessionNext,
    SessionByNumber,
    NextNeedsMe,
    PrevNeedsMe,
    Queue,
    SessionPrs,
    OpenPeek,
    OpenTerminal,
    ToggleInspector,
    Close,
    PickAnswer,
    SendReply,
    Merge,
    Review,
    SendCiLog,
    OpenPr,
    NewTerminal,
    Search,
    KeySheet,
    OpenSettings,
    ToggleRail,
    SplitRight,
    SplitDown,
    ClosePane,
    TabNext,
    TabPrev,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    SessionNextGlobal,
    SessionPrevGlobal,
    Copy,
    Paste,
];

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
            Search => "search",
            KeySheet => "this list",
            OpenSettings => "settings & shortcuts",
            ToggleRail => "show / hide sessions rail",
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
            NewTerminal | Search | KeySheet => Group::App,
            OpenSettings | ToggleRail => Group::Window,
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
            | NewTerminal | Search => EVERYWHERE,
            SessionPrev | SessionNext | Close | KeySheet => OFF_TERMINAL,
            OpenPeek | OpenTerminal => ON_SCREEN,
            PickAnswer | SendReply => &[InPeek],
            Merge | Review | SendCiLog | OpenPr => &[InPr],
            OpenSettings | ToggleRail | TabNext | TabPrev | SessionNextGlobal
            | SessionPrevGlobal => NO_OVERLAY,
            SplitRight | SplitDown | ClosePane | FocusLeft | FocusRight | FocusUp | FocusDown
            | Copy | Paste => &[InTerm],
        }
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
            Search => &["Ctrl+P"],
            KeySheet => &["?"],
            OpenSettings => &["Ctrl+,"],
            ToggleRail => &["Ctrl+B"],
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
];

/// Modifiers of the config form, in label order; `Cmd` is the Logo key (Super on Linux).
const MODS: &[(&str, Modifiers)] = &[
    ("Ctrl", Modifiers::CTRL),
    ("Alt", Modifiers::ALT),
    ("Shift", Modifiers::SHIFT),
    ("Cmd", Modifiers::LOGO),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub mods: Modifiers,
    pub key: KeyName,
}

impl Chord {
    /// The config form: modifiers then the key, joined by `+` (`Ctrl+Shift+J`, `Alt+Up`, `?`).
    pub fn parse(s: &str) -> Result<Chord, String> {
        let (mods_part, key) = match s.rsplit_once('+') {
            // `Ctrl++`: the key is `+`
            Some((m, "")) => (m.strip_suffix('+').unwrap_or(m), "+"),
            Some((m, k)) => (m, k),
            None => ("", s),
        };
        let mut mods = Modifiers::empty();
        for tok in mods_part.split('+').filter(|t| !t.is_empty()) {
            let m = MODS
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(tok))
                .map(|m| m.1)
                .ok_or_else(|| format!("unknown modifier {tok:?} in {s:?}"))?;
            mods |= m;
        }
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
    #[cfg_attr(not(test), allow(dead_code))] // the config writer comes with the editor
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

    /// What hints show: `Ctrl ⇧ J`, `Alt ↑`, `Ctrl 1–0`.
    pub fn label(self) -> String {
        let mut parts: Vec<String> = MODS
            .iter()
            .filter(|(_, m)| self.mods.contains(*m))
            .map(|(name, _)| match *name {
                "Shift" => "⇧".to_string(),
                "Cmd" => "Super".to_string(),
                n => n.to_string(),
            })
            .collect();
        parts.push(self.key_label());
        parts.join(" ")
    }

    fn key_label(self) -> String {
        match self.key {
            KeyName::Char(c) => c.to_ascii_uppercase().to_string(),
            KeyName::Digit => "1–0".into(),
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

/// The effective chords of every action.
#[derive(Debug, Clone, PartialEq)]
pub struct Keymap {
    chords: Vec<(Action, Vec<Chord>)>,
}

impl Default for Keymap {
    fn default() -> Self {
        Keymap::linux()
    }
}

impl Keymap {
    pub fn linux() -> Keymap {
        let chords = ALL
            .iter()
            .map(|&a| {
                let c = a.linux().iter().map(|s| {
                    Chord::parse(s).expect("preset chords parse (every_preset_chord_parses)")
                });
                (a, c.collect())
            })
            .collect();
        Keymap { chords }
    }

    pub fn chords(&self, a: Action) -> &[Chord] {
        self.chords
            .iter()
            .find(|c| c.0 == a)
            .map_or(&[], |c| c.1.as_slice())
    }

    /// The label of an action's first chord, for hints; "" when it has none.
    pub fn label(&self, a: Action) -> String {
        self.chords(a).first().map_or(String::new(), |c| c.label())
    }

    /// One label for a pair like previous / next: `Alt ↑↓` when the modifiers agree.
    pub fn pair_label(&self, a: Action, b: Action) -> String {
        match (self.chords(a).first(), self.chords(b).first()) {
            (Some(x), Some(y)) if x.mods == y.mods => format!("{}{}", x.label(), y.key_label()),
            _ => [self.label(a), self.label(b)].join(" / "),
        }
    }

    /// Every chord of the action, for the Settings list: `Ctrl Tab · Ctrl PgDn`.
    pub fn labels(&self, a: Action) -> String {
        let all: Vec<String> = self.chords(a).iter().map(|c| c.label()).collect();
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
        self.chords
            .iter()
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

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    fn at(key: Key, m: Modifiers, ctx: Ctx) -> Option<Hit> {
        Keymap::default().hit(&key, &key, m, ctx)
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

    #[test]
    fn every_preset_chord_parses_and_roundtrips() {
        for a in ALL {
            for s in a.linux() {
                let c = Chord::parse(s).unwrap();
                assert_eq!(Chord::parse(&c.to_config()), Ok(c), "{s}");
            }
        }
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
        let k = Keymap::default();
        assert_eq!(k.label(NextNeedsMe), "Ctrl ⇧ J");
        assert_eq!(k.label(SessionByNumber), "Ctrl 1–0");
        assert_eq!(k.label(KeySheet), "?");
        assert_eq!(k.label(OpenSettings), "Ctrl ,");
        assert_eq!(k.pair_label(SessionPrev, SessionNext), "Alt ↑↓");
        assert_eq!(k.labels(TabNext), "Ctrl Tab · Ctrl PgDn");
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
        let k = Keymap::default();
        for a in ALL {
            for &ctx in a.ctxs() {
                let found = probes()
                    .into_iter()
                    .any(|(key, m)| k.hit(&key, &key, m, ctx).map(|h| h.action) == Some(a));
                assert!(found, "{a:?} in {ctx:?}");
            }
        }
    }

    #[test]
    fn no_key_does_two_things_in_one_context() {
        let k = Keymap::default();
        for ctx in CTXS {
            for (key, m) in probes() {
                let rows: Vec<_> = k.hits(&key, &key, m, ctx).collect();
                assert!(rows.len() <= 1, "{key:?} {m:?} in {ctx:?}: {rows:?}");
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
        let s = Keymap::default().sheet();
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
        let k = Keymap::default();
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
        let mut k = Keymap::default();
        for (a, c) in &mut k.chords {
            if *a == NewTerminal {
                *c = vec![Chord::parse("T").unwrap()];
            }
        }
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
