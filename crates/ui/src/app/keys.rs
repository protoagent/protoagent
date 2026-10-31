//! Keyboard: `handle_key`. B4 keys come from `keys_table::KEYS`; `HOTKEYS` holds the older
//! shortcuts that are not in B4's table (panes, tabs, copy / paste).

use crate::keys_table::{self, Action, Ctx, Hit, KEYS};
use crate::*;
use keyboard::key::Named;
use keyboard::Key;

/// Modifiers of a hotkey; they also set where it works.
#[derive(Clone, Copy)]
pub(crate) enum Mods {
    /// Ctrl without Shift, any screen; the character is matched as is.
    Ctrl,
    /// Ctrl+Shift, terminal screen only; the character is matched lowercased.
    CtrlShift,
    /// Alt without Ctrl/Shift, terminal screen only.
    Alt,
    /// Alt+Shift without Ctrl, any screen.
    AltShift,
}

#[derive(Clone, Copy)]
pub(crate) enum K {
    Char(&'static str),
    Named(Named),
}

pub(crate) struct Hotkey {
    /// Shown in the settings list; empty — covered by the previous shown row.
    pub keys: &'static str,
    pub what: &'static str,
    pub mods: Mods,
    pub key: K,
    pub msg: fn(&App) -> Msg,
}

const fn hk(
    keys: &'static str,
    what: &'static str,
    mods: Mods,
    key: K,
    msg: fn(&App) -> Msg,
) -> Hotkey {
    Hotkey {
        keys,
        what,
        mods,
        key,
        msg,
    }
}

use pane_grid::{Axis, Direction};
use Mods::{Alt, AltShift, Ctrl, CtrlShift};
use K::{Char, Named as N};

pub(crate) const HOTKEYS: &[Hotkey] = &[
    hk("Ctrl ,", "settings & shortcuts", Ctrl, Char(","), |_| {
        Msg::OpenSettings
    }),
    hk(
        "Ctrl B",
        "show / hide sessions rail",
        Ctrl,
        Char("b"),
        |_| Msg::ToggleRail,
    ),
    // Warp-раскладка (Linux): Ctrl+Shift+D/E — сплиты, W — закрыть панель
    hk(
        "Ctrl Shift D",
        "split pane right",
        CtrlShift,
        Char("d"),
        |_| Msg::SplitPane(Axis::Vertical),
    ),
    hk(
        "Ctrl Shift E",
        "split pane down",
        CtrlShift,
        Char("e"),
        |_| Msg::SplitPane(Axis::Horizontal),
    ),
    hk(
        "Ctrl Shift W",
        "close pane (agent keeps running)",
        CtrlShift,
        Char("w"),
        |_| Msg::ClosePane(None),
    ),
    hk(
        "Ctrl Tab · Ctrl PgUp/PgDn",
        "next / previous tab",
        Ctrl,
        N(Named::Tab),
        |_| Msg::CycleTab(1),
    ),
    hk("", "", Ctrl, N(Named::PageDown), |_| Msg::CycleTab(1)),
    hk("", "", Ctrl, N(Named::PageUp), |_| Msg::CycleTab(-1)),
    hk("", "", CtrlShift, N(Named::Tab), |_| Msg::CycleTab(-1)),
    hk(
        "Alt ← → ↑ ↓",
        "focus neighbour pane",
        Alt,
        N(Named::ArrowLeft),
        |_| Msg::FocusAdjacent(Direction::Left),
    ),
    hk("", "", Alt, N(Named::ArrowRight), |_| {
        Msg::FocusAdjacent(Direction::Right)
    }),
    hk("", "", Alt, N(Named::ArrowUp), |_| {
        Msg::FocusAdjacent(Direction::Up)
    }),
    hk("", "", Alt, N(Named::ArrowDown), |_| {
        Msg::FocusAdjacent(Direction::Down)
    }),
    hk(
        "Alt Shift ↑ ↓",
        "next / previous session (terminal: open panes)",
        AltShift,
        N(Named::ArrowDown),
        |_| Msg::StepSession(1),
    ),
    hk("", "", AltShift, N(Named::ArrowUp), |_| {
        Msg::StepSession(-1)
    }),
    hk(
        "Ctrl Shift C",
        "copy terminal selection",
        CtrlShift,
        Char("c"),
        |_| Msg::TermCopy,
    ),
    hk(
        "Ctrl Shift V",
        "paste into terminal",
        CtrlShift,
        Char("v"),
        |_| Msg::TermPaste,
    ),
];

/// Shown in the settings list after `HOTKEYS`; handled elsewhere (terminal widget, palette, modal).
const OTHER_KEYS: &[(&str, &str)] = &[
    ("Ctrl click", "open link in terminal"),
    ("Shift drag", "select text while the TUI uses the mouse"),
    ("Esc", "close palette / dialog"),
];

/// Rows of the "Keyboard shortcuts" list in the settings modal.
pub(crate) fn hotkey_list() -> impl Iterator<Item = (&'static str, &'static str)> {
    KEYS.iter()
        .map(|k| (k.1, k.2.what()))
        .chain(
            HOTKEYS
                .iter()
                .filter(|h| !h.keys.is_empty())
                .map(|h| (h.keys, h.what)),
        )
        .chain(OTHER_KEYS.iter().copied())
}

impl Hotkey {
    fn matches(&self, key: &Key, m: keyboard::Modifiers, screen: &Screen) -> bool {
        let ctrl = m.control();
        let term = *screen == Screen::Terminal;
        let (mods_ok, lower) = match self.mods {
            Ctrl => (ctrl && !m.shift(), false),
            CtrlShift => (term && ctrl && m.shift(), true),
            Alt => (term && m.alt() && !ctrl && !m.shift(), false),
            AltShift => (m.alt() && m.shift() && !ctrl, false),
        };
        mods_ok
            && match (self.key, key) {
                (Char(s), Key::Character(c)) if lower => c.to_lowercase() == s,
                (Char(s), Key::Character(c)) => c.as_str() == s,
                (N(n), Key::Named(k)) => n == *k,
                _ => false,
            }
    }
}

impl App {
    /// The `HOTKEYS` row for this key, if any. An overlay takes them all: they act on what
    /// lies under it (panes, tabs, the session step).
    pub(crate) fn hotkey(&self, key: &Key, m: keyboard::Modifiers) -> Option<Msg> {
        if self.overlay != Overlay::Closed {
            return None;
        }
        HOTKEYS
            .iter()
            .find(|h| h.matches(key, m, &self.screen))
            .map(|h| (h.msg)(self))
    }

    /// The message for a table action; None — nothing to do (no such session number).
    fn action_msg(&self, h: Hit) -> Option<Msg> {
        match h.action {
            Action::StepSession => Some(Msg::StepSession(h.n)),
            Action::SessionByNumber => {
                let (path, id) = self.flat_sessions().into_iter().nth(h.n as usize - 1)?;
                Some(Msg::OpenTerminal { path, id })
            }
            // Enter: the selected session's terminal; nothing selected — nothing to open
            Action::OpenTerminal => {
                let (path, id) = self.selected.clone()?;
                Some(Msg::OpenTerminal { path, id })
            }
            Action::NextNeedsMe => Some(Msg::PeekStep(1)),
            Action::PrevNeedsMe => Some(Msg::PeekStep(-1)),
            Action::Queue => Some(Msg::ToggleQueue),
            Action::SessionPrs => {
                let (p, a) = self.inspected()?;
                Some(Msg::OpenPrs {
                    path: p.path.clone(),
                    id: a.id.clone(),
                })
            }
            Action::OpenPeek => {
                let (_, id) = self.selected.clone()?;
                Some(Msg::PeekAt(id))
            }
            Action::Close => (self.overlay != Overlay::Closed).then_some(Msg::OverlayClose),
            Action::PickAnswer => {
                let (key, _) = self.peek_options().into_iter().nth(h.n as usize - 1)?;
                Some(Msg::PeekSend(key))
            }
            Action::SendReply => Some(Msg::PeekSubmit),
            Action::NewTerminal => Some(self.new_terminal_msg()),
            Action::ToggleInspector => Some(Msg::ToggleInspector),
            Action::Search => Some(Msg::PaletteOpen),
            Action::KeySheet => Some(Msg::ToggleKeys),
            Action::Merge | Action::Review | Action::SendCiLog | Action::OpenPr => {
                self.pr_key(h.action)
            }
        }
    }

    /// An overlay takes the keys from a terminal under it.
    fn key_ctx(&self) -> Ctx {
        match &self.overlay {
            Overlay::Peek(_) => Ctx::Peek,
            Overlay::Queue => Ctx::Screen,
            Overlay::Closed => match self.screen {
                Screen::Terminal => Ctx::Terminal,
                Screen::Prs(..) => Ctx::Pr,
                _ => Ctx::Screen,
            },
        }
    }

    pub(crate) fn handle_key(&mut self, key: Key, typed: Key, m: keyboard::Modifiers) -> Task<Msg> {
        debug(&format!(
            "key {key:?} {m:?} screen={:?} focused={:?}",
            self.screen,
            self.ws.focused_id()
        ));
        let ctrl = m.control();

        if self.palette.open {
            return match key {
                Key::Named(Named::Escape) => Task::done(Msg::PaletteClose),
                Key::Named(Named::ArrowDown) => Task::done(Msg::PaletteMove(1)),
                Key::Named(Named::ArrowUp) => Task::done(Msg::PaletteMove(-1)),
                Key::Character(c) if ctrl && c.as_str() == "p" => Task::done(Msg::PaletteClose),
                _ => Task::none(),
            };
        }
        if self.modal.is_some() {
            let sheet_key = matches!(self.modal, Some(modal::Kind::Keys))
                && typed == Key::Character("?".into());
            if key == Key::Named(Named::Escape) || sheet_key {
                self.modal = None;
            }
            return Task::none();
        }
        let ctx = self.key_ctx();
        if let (Ctx::Pr, Screen::Prs(path, _)) = (ctx, &self.screen) {
            match key {
                Key::Named(Named::ArrowDown) if m.is_empty() => return Task::done(Msg::PrMove(1)),
                Key::Named(Named::ArrowUp) if m.is_empty() => return Task::done(Msg::PrMove(-1)),
                Key::Named(Named::Escape) => {
                    return Task::done(Msg::OpenProject(path.clone()));
                }
                _ => {}
            }
        }
        if let Some(h) = keys_table::hit(&key, &typed, m, ctx) {
            return self.action_msg(h).map_or(Task::none(), Task::done);
        }
        if let Some(msg) = self.hotkey(&key, m) {
            return Task::done(msg);
        }
        if ctx == Ctx::Terminal {
            if ctrl && m.shift() {
                return Task::none(); // прочие Ctrl+Shift — сочетания приложения
            }
            let mode = self
                .ws
                .focused()
                .map(|t| t.shared.lock().unwrap().key_mode())
                .unwrap_or_default();
            if let Some(bytes) = key_to_input(&key, &typed, m, mode) {
                return Task::done(Msg::TermKey(bytes));
            }
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mods(m: Mods) -> keyboard::Modifiers {
        use keyboard::Modifiers as M;
        match m {
            Ctrl => M::CTRL,
            CtrlShift => M::CTRL | M::SHIFT,
            Alt => M::ALT,
            AltShift => M::ALT | M::SHIFT,
        }
    }

    fn key(h: &Hotkey) -> Key {
        match (h.key, h.mods) {
            // Shift gives an uppercase letter; the handler lowercases it
            (Char(s), CtrlShift) => Key::Character(s.to_uppercase().into()),
            (Char(s), _) => Key::Character(s.into()),
            (N(n), _) => Key::Named(n),
        }
    }

    #[test]
    fn every_hotkey_maps_to_its_msg() {
        let term = App {
            screen: Screen::Terminal,
            ..App::default()
        };
        for h in HOTKEYS {
            let got = term.hotkey(&key(h), mods(h.mods));
            assert_eq!(
                format!("{got:?}"),
                format!("{:?}", Some((h.msg)(&term))),
                "{} / {}",
                h.keys,
                h.what
            );
        }
    }

    #[test]
    fn terminal_only_hotkeys_are_off_elsewhere() {
        let app = App::default();
        assert_ne!(app.screen, Screen::Terminal);
        for h in HOTKEYS {
            // off the terminal, Alt ↑↓ is the session step (keys_table), not a pane move
            let got = app.hotkey(&key(h), mods(h.mods)).map(|m| format!("{m:?}"));
            let own = Some(format!("{:?}", (h.msg)(&app)));
            assert_eq!(got == own, matches!(h.mods, Ctrl | AltShift), "{}", h.keys);
        }
    }

    /// One key — one action: Ctrl T always makes a new terminal, Enter opens the selected one.
    #[test]
    fn ctrl_t_is_new_terminal_enter_opens_selected() {
        let msg = |app: &App, key: Key, m: keyboard::Modifiers| {
            let ctx = if app.screen == Screen::Terminal {
                Ctx::Terminal
            } else {
                Ctx::Screen
            };
            keys_table::hit(&key, &key, m, ctx)
                .and_then(|h| app.action_msg(h))
                .map(|m| format!("{m:?}"))
        };
        let ctrl_t = |app: &App| msg(app, Key::Character("t".into()), keyboard::Modifiers::CTRL);
        let enter = |app: &App| msg(app, Key::Named(Named::Enter), keyboard::Modifiers::empty());
        let sel = App {
            selected: Some(("/p".into(), "s1".into())),
            ..App::default()
        };
        let new = Some(format!("{:?}", sel.new_terminal_msg()));
        assert_eq!(ctrl_t(&sel), new);
        assert_eq!(
            enter(&sel),
            Some(format!(
                "{:?}",
                Msg::OpenTerminal {
                    path: "/p".into(),
                    id: "s1".into()
                }
            ))
        );
        assert_eq!(enter(&App::default()), None);
        let term = App {
            screen: Screen::Terminal,
            ..sel
        };
        assert_eq!(
            ctrl_t(&term),
            Some(format!("{:?}", term.new_terminal_msg()))
        );
        // Enter in the terminal goes to the agent
        assert_eq!(enter(&term), None);
    }

    #[test]
    fn queue_key_reaches_its_msg_from_the_terminal() {
        let app = App {
            screen: Screen::Terminal,
            ..App::default()
        };
        let q = Key::Character("Q".into());
        let cs = keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT;
        let hit = keys_table::hit(&q, &q, cs, app.key_ctx());
        assert!(matches!(
            hit.and_then(|h| app.action_msg(h)),
            Some(Msg::ToggleQueue)
        ));
    }

    #[test]
    fn overlay_takes_keys_from_the_terminal() {
        let mut app = App {
            screen: Screen::Terminal,
            ..App::default()
        };
        assert_eq!(app.key_ctx(), Ctx::Terminal);
        app.overlay = Overlay::Queue;
        assert_eq!(app.key_ctx(), Ctx::Screen);
        app.overlay = Overlay::Peek("s".into());
        assert_eq!(app.key_ctx(), Ctx::Peek);
    }

    #[test]
    fn overlay_takes_hotkeys_from_the_terminal() {
        let close = Key::Character("W".into());
        let mods = keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT;
        let mut app = App {
            screen: Screen::Terminal,
            ..App::default()
        };
        assert!(app.hotkey(&close, mods).is_some());
        app.overlay = Overlay::Peek("s".into());
        assert!(app.hotkey(&close, mods).is_none());
        app.overlay = Overlay::Queue;
        assert!(app.hotkey(&close, mods).is_none());
    }

    #[test]
    fn pr_screen_keys_yield_to_an_overlay() {
        let mut app = App {
            screen: Screen::Prs("/p".into(), "s".into()),
            ..App::default()
        };
        assert_eq!(app.key_ctx(), Ctx::Pr);
        app.overlay = Overlay::Queue;
        assert_eq!(app.key_ctx(), Ctx::Screen);
    }

    #[test]
    fn question_mark_toggles_the_key_sheet() {
        let mut app = App::default();
        let q = || Key::Character("?".into());
        let press = |app: &mut App| {
            let _ = app.handle_key(q(), q(), keyboard::Modifiers::SHIFT);
        };
        let _ = app.update(Msg::ToggleKeys);
        assert!(matches!(app.modal, Some(modal::Kind::Keys)));
        press(&mut app);
        assert!(app.modal.is_none());
    }

    #[test]
    fn settings_list_shape() {
        let list: Vec<_> = hotkey_list().collect();
        assert_eq!(list.len(), 32);
        assert_eq!(list[0], ("Alt ↑↓", "previous / next session"));
        assert_eq!(list[31], ("Esc", "close palette / dialog"));
    }
}
