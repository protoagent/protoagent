//! The B4 key table (`docs/ui/SYSTEM.md` §8): one row per action, one key per action.
//! Hints and the `?` sheet print the label; `hit` matches a key press against the same label.
//! The letter O is never used: in a monospace font it reads as 0.

use iced::keyboard::{key::Named, Key, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Nav,
    Selected,
    Peek,
    Pr,
    App,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Nav => "Navigate",
            Group::Selected => "Selected session",
            Group::Peek => "Peek",
            Group::Pr => "Pull requests",
            Group::App => "App",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    StepSession,
    SessionByNumber,
    NextNeedsMe,
    PrevNeedsMe,
    Queue,
    SessionPrs,
    OpenPeek,
    OpenTerminal,
    NewTerminal,
    ToggleInspector,
    Close,
    PickAnswer,
    SendReply,
    Merge,
    Review,
    SendCiLog,
    OpenPr,
    Search,
    KeySheet,
}

impl Action {
    pub fn what(self) -> &'static str {
        match self {
            Action::StepSession => "previous / next session",
            Action::SessionByNumber => "session by number",
            Action::NextNeedsMe => "next that needs you",
            Action::PrevNeedsMe => "previous that needs you",
            Action::Queue => "queue",
            Action::SessionPrs => "pull requests of the session",
            Action::OpenPeek => "peek",
            Action::OpenTerminal => "open its terminal",
            Action::NewTerminal => "new terminal in this project",
            Action::ToggleInspector => "show / hide inspector",
            Action::Close => "close",
            Action::PickAnswer => "pick an answer",
            Action::SendReply => "send the reply",
            Action::Merge => "merge",
            Action::Review => "review",
            Action::SendCiLog => "send CI log to agent",
            Action::OpenPr => "open",
            Action::Search => "search",
            Action::KeySheet => "this list",
        }
    }
}

use Action::*;
use Group::*;

pub const KEYS: &[(Group, &str, Action)] = &[
    (Nav, "Alt ↑↓", StepSession),
    (Nav, "Ctrl 1–0", SessionByNumber),
    (Nav, "Ctrl ⇧ J", NextNeedsMe),
    (Nav, "Ctrl ⇧ K", PrevNeedsMe),
    (Nav, "Ctrl ⇧ Q", Queue),
    (Nav, "Ctrl ⇧ P", SessionPrs),
    (Selected, "Space", OpenPeek),
    (Selected, "Enter", OpenTerminal),
    (Selected, "Ctrl I", ToggleInspector),
    (Selected, "Esc", Close),
    (Peek, "1 2 3", PickAnswer),
    (Peek, "Enter", SendReply),
    (Pr, "M", Merge),
    (Pr, "R", Review),
    (Pr, "L", SendCiLog),
    (Pr, "Enter", OpenPr),
    (App, "Ctrl T", NewTerminal),
    (App, "Ctrl P", Search),
    (App, "?", KeySheet),
];

/// The `?` sheet: every group in table order with its (key, what) rows.
pub fn sheet() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
    [Nav, Selected, Peek, Pr, App]
        .into_iter()
        .map(|g| {
            let rows = KEYS.iter().filter(|k| k.0 == g);
            (g.title(), rows.map(|k| (k.1, k.2.what())).collect())
        })
        .collect()
}

/// The label of an action's key, for hints.
pub fn key_of(a: Action) -> &'static str {
    KEYS.iter()
        .find(|k| k.2 == a)
        .map(|k| k.1)
        .expect("every Action has a row in KEYS (tested)")
}

/// Where the key was pressed: decides which groups listen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ctx {
    /// A terminal has the keys: only Ctrl bindings, the rest goes to the agent
    /// (Alt ↑↓ moves pane focus there).
    Terminal,
    /// Any other screen.
    Screen,
    /// The peek overlay.
    Peek,
    /// The PR screen: the keys act on its selected row.
    Pr,
}

/// A matched key: the action and its argument — the step (±1) for `StepSession`,
/// the number (1–10, Ctrl 0 is 10) for `SessionByNumber` and `PickAnswer`, else 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub action: Action,
    pub n: i32,
}

/// The table row for a key press. `typed` is the key with Shift applied (for `?`).
pub fn hit(key: &Key, typed: &Key, m: Modifiers, ctx: Ctx) -> Option<Hit> {
    hits(key, typed, m, ctx).next()
}

/// Every row this key press matches; the table tests check there is at most one.
fn hits<'a>(
    key: &'a Key,
    typed: &'a Key,
    m: Modifiers,
    ctx: Ctx,
) -> impl Iterator<Item = Hit> + 'a {
    KEYS.iter().filter_map(move |&(g, label, action)| {
        let on = match g {
            Peek => ctx == Ctx::Peek,
            Pr => ctx == Ctx::Pr,
            // Space and Enter act on the selected session only on a screen: in peek and on a
            // PR row the focused thing owns them
            Selected if !label.starts_with("Ctrl") && label != "Esc" => ctx == Ctx::Screen,
            Nav | Selected | App => ctx != Ctx::Terminal || label.starts_with("Ctrl"),
        };
        let n = matches(label, key, typed, m).filter(|_| on)?;
        Some(Hit { action, n })
    })
}

/// `Some(arg)` if the press is the label's key with exactly the label's modifiers.
fn matches(label: &str, key: &Key, typed: &Key, m: Modifiers) -> Option<i32> {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut rest = label;
    loop {
        let (tok, tail) = rest.split_once(' ').unwrap_or((rest, ""));
        match tok {
            "Ctrl" => ctrl = true,
            "Alt" => alt = true,
            "⇧" => shift = true,
            _ => break,
        }
        rest = tail;
    }
    // a symbol typed with Shift (`?`) does not name Shift in its label
    let symbol = rest.len() == 1 && !rest.as_bytes()[0].is_ascii_alphanumeric();
    if m.control() != ctrl || m.alt() != alt || (!symbol && m.shift() != shift) {
        return None;
    }
    let digit = |k: &Key| match k {
        Key::Character(c) => c.parse::<i32>().ok().filter(|_| c.len() == 1),
        _ => None,
    };
    match rest {
        "↑↓" => match key {
            Key::Named(Named::ArrowUp) => Some(-1),
            Key::Named(Named::ArrowDown) => Some(1),
            _ => None,
        },
        "1–0" => digit(key).map(|d| if d == 0 { 10 } else { d }),
        "Space" => (*key == Key::Named(Named::Space)).then_some(0),
        "Esc" => (*key == Key::Named(Named::Escape)).then_some(0),
        "Enter" => (*key == Key::Named(Named::Enter)).then_some(0),
        _ if rest.contains(' ') => {
            digit(key).filter(|d| rest.split(' ').any(|t| t == d.to_string()))
        }
        _ => [key, typed]
            .iter()
            .any(|k| matches!(k, Key::Character(c) if c.eq_ignore_ascii_case(rest)))
            .then_some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Action; 19] = [
        StepSession,
        SessionByNumber,
        NextNeedsMe,
        PrevNeedsMe,
        Queue,
        SessionPrs,
        OpenPeek,
        OpenTerminal,
        NewTerminal,
        ToggleInspector,
        Close,
        PickAnswer,
        SendReply,
        Merge,
        Review,
        SendCiLog,
        OpenPr,
        Search,
        KeySheet,
    ];

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    fn at(key: Key, m: Modifiers, ctx: Ctx) -> Option<Hit> {
        hit(&key, &key, m, ctx)
    }

    /// Every key and modifier combination worth probing.
    fn probes() -> Vec<(Key, Modifiers)> {
        let mut keys: Vec<Key> = "abcdefghijklmnopqrstuvwxyz0123456789?,./"
            .chars()
            .map(|c| ch(&c.to_string()))
            .collect();
        for n in [
            Named::ArrowUp,
            Named::ArrowDown,
            Named::Space,
            Named::Escape,
            Named::Enter,
            Named::Tab,
        ] {
            keys.push(Key::Named(n));
        }
        let mods = [
            Modifiers::empty(),
            Modifiers::CTRL,
            Modifiers::ALT,
            Modifiers::SHIFT,
            Modifiers::CTRL | Modifiers::SHIFT,
            Modifiers::ALT | Modifiers::SHIFT,
        ];
        keys.into_iter()
            .flat_map(|k| mods.map(|m| (k.clone(), m)))
            .collect()
    }

    #[test]
    fn every_action_has_exactly_one_key() {
        assert_eq!(KEYS.len(), ALL.len());
        for a in ALL {
            assert_eq!(KEYS.iter().filter(|k| k.2 == a).count(), 1, "{a:?}");
        }
    }

    #[test]
    fn every_row_matches_some_key() {
        for &(g, label, a) in KEYS {
            let ctx = match g {
                Peek => Ctx::Peek,
                Pr => Ctx::Pr,
                _ => Ctx::Screen,
            };
            let found = probes()
                .into_iter()
                .any(|(k, m)| at(k, m, ctx).map(|h| h.action) == Some(a));
            assert!(found, "{label}");
        }
    }

    #[test]
    fn no_key_does_two_things_in_one_context() {
        for ctx in [Ctx::Terminal, Ctx::Screen, Ctx::Peek, Ctx::Pr] {
            for (k, m) in probes() {
                let rows = hits(&k, &k, m, ctx).count();
                assert!(rows <= 1, "{k:?} {m:?} in {ctx:?}");
            }
        }
    }

    #[test]
    fn letter_o_is_never_bound() {
        for (k, m) in probes() {
            if k == ch("o") {
                for ctx in [Ctx::Terminal, Ctx::Screen, Ctx::Peek, Ctx::Pr] {
                    assert_eq!(at(k.clone(), m, ctx), None);
                }
            }
        }
        assert!(KEYS.iter().all(|k| !k.1.contains(['O', 'o'])));
    }

    #[test]
    fn sheet_lists_every_key_once_by_group() {
        let s = sheet();
        assert_eq!(s.len(), 5);
        assert!(s.iter().all(|(_, rows)| !rows.is_empty()));
        assert_eq!(s.iter().map(|(_, r)| r.len()).sum::<usize>(), KEYS.len());
        assert_eq!(s[0].0, "Navigate");
        assert_eq!(s[4].1.last(), Some(&("?", "this list")));
    }

    #[test]
    fn remapped_keys() {
        let h = |action, n| Some(Hit { action, n });
        let c = Modifiers::CTRL;
        let cs = Modifiers::CTRL | Modifiers::SHIFT;
        assert_eq!(at(ch("t"), c, Ctx::Screen), h(NewTerminal, 0));
        assert_eq!(at(ch("t"), c, Ctx::Terminal), h(NewTerminal, 0));
        assert_eq!(at(ch("i"), c, Ctx::Terminal), h(ToggleInspector, 0));
        assert_eq!(at(ch("p"), c, Ctx::Screen), h(Search, 0));
        assert_eq!(at(ch("0"), c, Ctx::Screen), h(SessionByNumber, 10));
        assert_eq!(at(ch("J"), cs, Ctx::Terminal), h(NextNeedsMe, 0));
        for ctx in [Ctx::Terminal, Ctx::Screen, Ctx::Peek, Ctx::Pr] {
            assert_eq!(at(ch("Q"), cs, ctx), h(Queue, 0));
            assert_eq!(at(ch("P"), cs, ctx), h(SessionPrs, 0));
        }
        // a focused PR row or peek owns Enter
        assert_eq!(
            at(Key::Named(Named::Enter), Modifiers::empty(), Ctx::Pr),
            h(OpenPr, 0)
        );
        assert_eq!(
            at(Key::Named(Named::Enter), Modifiers::empty(), Ctx::Peek),
            h(SendReply, 0)
        );
        // elsewhere Enter opens the selected session's terminal; in the terminal it is the agent's
        assert_eq!(
            at(Key::Named(Named::Enter), Modifiers::empty(), Ctx::Screen),
            h(OpenTerminal, 0)
        );
        assert_eq!(
            at(Key::Named(Named::Enter), Modifiers::empty(), Ctx::Terminal),
            None
        );
        // Esc still closes peek
        assert_eq!(
            at(Key::Named(Named::Escape), Modifiers::empty(), Ctx::Peek),
            h(Close, 0)
        );
        assert_eq!(at(ch("2"), Modifiers::empty(), Ctx::Peek), h(PickAnswer, 2));
        assert_eq!(at(ch("4"), Modifiers::empty(), Ctx::Peek), None);
        // `?` comes with Shift
        assert_eq!(
            hit(&ch("/"), &ch("?"), Modifiers::SHIFT, Ctx::Screen),
            h(KeySheet, 0)
        );
    }

    #[test]
    fn terminal_keeps_agent_keys() {
        let alt = Modifiers::ALT;
        // Alt ↑↓ moves pane focus in the terminal, steps sessions elsewhere
        assert_eq!(at(Key::Named(Named::ArrowUp), alt, Ctx::Terminal), None);
        assert_eq!(
            at(Key::Named(Named::ArrowUp), alt, Ctx::Screen),
            Some(Hit {
                action: StepSession,
                n: -1
            })
        );
        for k in [ch("c"), ch("j")] {
            assert_eq!(at(k, Modifiers::CTRL, Ctx::Terminal), None);
        }
        for k in [Key::Named(Named::Space), Key::Named(Named::Escape), ch("?")] {
            assert_eq!(at(k, Modifiers::empty(), Ctx::Terminal), None);
        }
    }
}
