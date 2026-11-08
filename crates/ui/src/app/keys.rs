//! Keyboard: `handle_key`. Every app key comes from the `Keymap` (`keys_table`); here are
//! the messages of its actions and the keys that are not the app's (terminal input).

use crate::keys_table::{Action, Ctx, Hit};
use crate::*;
use keyboard::key::Named;
use keyboard::Key;
use pane_grid::{Axis, Direction};

/// Shown in Settings after the link click; handled elsewhere (terminal widget, palette,
/// modal).
const OTHER_KEYS: &[(&str, &str)] = &[
    ("Shift drag", "select text while the TUI uses the mouse"),
    ("Esc", "close palette / dialog"),
];

/// Rows of the Settings shortcuts page: only what the `?` sheet (`Keymap::sheet`, the B4
/// groups) does not list — the window and pane actions, the link click and `OTHER_KEYS`.
pub(crate) fn hotkey_list(keys: &keys_table::Keymap) -> Vec<(String, &'static str)> {
    use keys_table::Group;
    let link = (
        format!("{} click", keys.mouse_label()),
        "open link in terminal",
    );
    keys_table::ALL
        .iter()
        .filter(|a| matches!(a.group(), Group::Window | Group::Panes))
        .map(|a| (keys.labels(*a), a.what()))
        .chain(std::iter::once(link))
        .chain(OTHER_KEYS.iter().map(|(k, w)| (k.to_string(), *w)))
        .collect()
}

impl App {
    /// The message for a table action; None — nothing to do (no such session number).
    fn action_msg(&self, h: Hit) -> Option<Msg> {
        match h.action {
            Action::SessionPrev | Action::SessionPrevGlobal => {
                Some(Msg::Session(SessionMsg::Step(-1)))
            }
            Action::SessionNext | Action::SessionNextGlobal => {
                Some(Msg::Session(SessionMsg::Step(1)))
            }
            Action::SessionByNumber => {
                let (project, session) = self.flat_sessions().into_iter().nth(h.n as usize - 1)?;
                Some(Msg::Session(SessionMsg::OpenTerminal { project, session }))
            }
            // Enter: the selected session's terminal; nothing selected — nothing to open
            Action::OpenTerminal => {
                let (project, session) = self.selected.clone()?;
                Some(Msg::Session(SessionMsg::OpenTerminal { project, session }))
            }
            Action::NextNeedsMe => Some(Msg::Queue(QueueMsg::Step(1))),
            Action::PrevNeedsMe => Some(Msg::Queue(QueueMsg::Step(-1))),
            Action::Queue => Some(Msg::Queue(QueueMsg::Toggle)),
            Action::SessionPrs => {
                let (p, a) = self.inspected()?;
                Some(Msg::Pr(PrMsg::Open {
                    project: p.key(),
                    session: p.key().session(&a.id),
                }))
            }
            Action::OpenPeek => {
                let (_, s) = self.selected.clone()?;
                Some(Msg::Queue(QueueMsg::Peek(s)))
            }
            Action::Close => {
                (self.queue.overlay != Overlay::Closed).then_some(Msg::Queue(QueueMsg::Close))
            }
            Action::PickAnswer => {
                let (key, _) = self.peek_options().into_iter().nth(h.n as usize - 1)?;
                Some(Msg::Queue(QueueMsg::Send(key)))
            }
            Action::SendReply => Some(Msg::Queue(QueueMsg::Submit)),
            Action::NewTerminal => Some(self.new_terminal_msg()),
            Action::ToggleInspector => Some(Msg::Layout(LayoutMsg::ToggleInspector)),
            Action::Search => Some(Msg::Palette(PaletteMsg::Open)),
            Action::KeySheet => Some(Msg::Modal(ModalMsg::ToggleKeys)),
            Action::Merge | Action::Review | Action::SendCiLog | Action::OpenPr => {
                self.pr_key(h.action)
            }
            Action::OpenSettings => Some(Msg::Modal(ModalMsg::OpenSettings)),
            Action::ToggleRail => Some(Msg::Layout(LayoutMsg::ToggleRail)),
            Action::SplitRight => Some(Msg::Pane(PaneMsg::Split(Axis::Vertical))),
            Action::SplitDown => Some(Msg::Pane(PaneMsg::Split(Axis::Horizontal))),
            Action::ClosePane => Some(Msg::Pane(PaneMsg::Close(None))),
            Action::TabNext => Some(Msg::Pane(PaneMsg::CycleTab(1))),
            Action::TabPrev => Some(Msg::Pane(PaneMsg::CycleTab(-1))),
            Action::FocusLeft => Some(Msg::Pane(PaneMsg::FocusAdjacent(Direction::Left))),
            Action::FocusRight => Some(Msg::Pane(PaneMsg::FocusAdjacent(Direction::Right))),
            Action::FocusUp => Some(Msg::Pane(PaneMsg::FocusAdjacent(Direction::Up))),
            Action::FocusDown => Some(Msg::Pane(PaneMsg::FocusAdjacent(Direction::Down))),
            Action::Copy => Some(Msg::Term(TermMsg::Copy)),
            Action::Paste => Some(Msg::Term(TermMsg::Paste)),
        }
    }

    /// The table action for a press; a non-Latin press also tries its US-layout key.
    fn key_hit(
        &self,
        key: &Key,
        typed: &Key,
        m: keyboard::Modifiers,
        latin: Option<&Key>,
    ) -> Option<Hit> {
        let ctx = self.key_ctx();
        self.keys
            .hit(key, typed, m, ctx)
            .or_else(|| self.keys.hit(latin?, latin?, m, ctx))
    }

    /// An overlay takes the keys from a terminal under it.
    fn key_ctx(&self) -> Ctx {
        match &self.queue.overlay {
            Overlay::Peek(_) | Overlay::Run(..) => Ctx::Peek,
            Overlay::Queue => Ctx::Queue,
            Overlay::Closed => match self.screen {
                Screen::Terminal => Ctx::Terminal,
                Screen::Prs(..) => Ctx::Pr,
                _ => Ctx::Screen,
            },
        }
    }

    /// `latin` is the US-layout key of a non-Latin press (`keys_table::latin_key`): the app's
    /// chords and Ctrl to the agent work in a Russian layout too.
    pub(crate) fn handle_key(
        &mut self,
        key: Key,
        typed: Key,
        m: keyboard::Modifiers,
        latin: Option<Key>,
    ) -> Task<Msg> {
        debug(|| {
            format!(
                "key {key:?} {m:?} screen={:?} focused={:?}",
                self.screen,
                self.ws.focused_key()
            )
        });
        let ctrl = m.control();

        if self.palette.open {
            return match key {
                Key::Named(Named::Escape) => Task::done(Msg::Palette(PaletteMsg::Close)),
                Key::Named(Named::ArrowDown) => Task::done(Msg::Palette(PaletteMsg::Move(1))),
                Key::Named(Named::ArrowUp) => Task::done(Msg::Palette(PaletteMsg::Move(-1))),
                _ if [Some(&key), latin.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|k| self.keys.is(Action::Search, k, k, m)) =>
                {
                    Task::done(Msg::Palette(PaletteMsg::Close))
                }
                _ => Task::none(),
            };
        }
        if self.fl.dialog.is_some() {
            let m = match key {
                Key::Named(Named::Escape) => FleetMsg::DialogClose,
                Key::Named(Named::ArrowDown) => FleetMsg::Move(1),
                Key::Named(Named::ArrowUp) => FleetMsg::Move(-1),
                Key::Named(Named::Enter) => FleetMsg::Enter,
                _ => return Task::none(),
            };
            return Task::done(Msg::Fleet(m));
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
        if let (Ctx::Screen, Screen::Settings(_), Key::Named(Named::Escape)) =
            (ctx, &self.screen, &key)
        {
            return Task::done(Msg::Modal(ModalMsg::CloseSettings));
        }
        if let (Ctx::Pr, Screen::Prs(path, _)) = (ctx, &self.screen) {
            match key {
                Key::Named(Named::ArrowDown) if m.is_empty() => {
                    return Task::done(Msg::Pr(PrMsg::Move(1)))
                }
                Key::Named(Named::ArrowUp) if m.is_empty() => {
                    return Task::done(Msg::Pr(PrMsg::Move(-1)))
                }
                Key::Named(Named::Escape) => {
                    return Task::done(Msg::Nav(NavMsg::OpenProject(path.clone())));
                }
                _ => {}
            }
        }
        // the run screen: Enter is its panel's primary action, Esc goes back to the project
        if let (Ctx::Screen, Screen::Run(path, _)) = (ctx, &self.screen) {
            match key {
                Key::Named(Named::Escape) => {
                    return Task::done(Msg::Nav(NavMsg::OpenProject(path.clone())));
                }
                Key::Named(Named::Enter) if m.is_empty() => {
                    return self.run_primary().map_or(Task::none(), Task::done);
                }
                _ => {}
            }
        }
        if let Some(h) = self.key_hit(&key, &typed, m, latin.as_ref()) {
            return self.action_msg(h).map_or(Task::none(), Task::done);
        }
        if ctx == Ctx::Terminal {
            // the app's modifiers (Ctrl Shift on Linux, Cmd): unbound chords are not typed either
            if self.keys.reserved(m) {
                return Task::none();
            }
            let mode = self
                .ws
                .focused()
                .map(|t| t.shared.lock().unwrap().key_mode())
                .unwrap_or_default();
            // Ctrl+С in a Russian layout is ^C, as in xterm and VTE; plain keys keep their text
            let key = match latin {
                Some(l) if ctrl => l,
                _ => key,
            };
            let (typed, m) = if cfg!(target_os = "macos") {
                option_key(&key, typed, m, self.prefs.option_as_meta)
            } else {
                (typed, m)
            };
            // the agent on a remote node reads that node's clipboard (and `wl-paste` there can
            // hang), so Ctrl+V brings this machine's image itself
            let remote = self
                .ws
                .focused()
                .is_some_and(|t| !t.session.node.is_local());
            if remote && m == keyboard::Modifiers::CTRL && key == Key::Character("v".into()) {
                return Task::done(Msg::Term(TermMsg::CtrlV));
            }
            if let Some(bytes) = key_to_input(&key, &typed, m, mode) {
                return Task::done(Msg::Term(TermMsg::Key(bytes)));
            }
        }
        Task::none()
    }
}

/// The Option key on a Mac, for the terminal. As Meta (`on`): Option B is Meta B, the key
/// itself with Shift applied (`key_to_input` adds the ESC for Alt), not the `∫` it types.
/// Off: Option only composes a character (`€`, `–`), which goes as typed, without the ESC.
fn option_key(
    key: &Key,
    typed: Key,
    m: keyboard::Modifiers,
    on: bool,
) -> (Key, keyboard::Modifiers) {
    match key {
        Key::Character(c) if m.alt() && on => {
            let c = if m.shift() {
                c.to_uppercase()
            } else {
                c.to_string()
            };
            (Key::Character(c.into()), m)
        }
        Key::Character(_) if m.alt() => (typed, m.difference(keyboard::Modifiers::ALT)),
        _ => (typed, m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Linux keys with Linux labels, whatever OS runs the tests.
    fn app() -> App {
        App {
            keys: keys_table::Keymap::linux().with_glyphs(keys_table::Glyphs::Words),
            ..App::default()
        }
    }

    fn msg(app: &App, key: Key, m: keyboard::Modifiers) -> Option<String> {
        app.keys
            .hit(&key, &key, m, app.key_ctx())
            .and_then(|h| app.action_msg(h))
            .map(|m| format!("{m:?}"))
    }

    /// The keys that were `HOTKEYS` before the one table still send their messages.
    #[test]
    fn pane_and_tab_keys_reach_their_msgs() {
        use keyboard::Modifiers as M;
        let term = App {
            screen: Screen::Terminal,
            ..app()
        };
        let ch = |s: &str| Key::Character(s.into());
        let cases = [
            (ch(","), M::CTRL, Msg::Modal(ModalMsg::OpenSettings)),
            (ch("b"), M::CTRL, Msg::Layout(LayoutMsg::ToggleRail)),
            (
                ch("D"),
                M::CTRL | M::SHIFT,
                Msg::Pane(PaneMsg::Split(Axis::Vertical)),
            ),
            (
                ch("E"),
                M::CTRL | M::SHIFT,
                Msg::Pane(PaneMsg::Split(Axis::Horizontal)),
            ),
            (ch("W"), M::CTRL | M::SHIFT, Msg::Pane(PaneMsg::Close(None))),
            (
                Key::Named(Named::Tab),
                M::CTRL,
                Msg::Pane(PaneMsg::CycleTab(1)),
            ),
            (
                Key::Named(Named::PageDown),
                M::CTRL,
                Msg::Pane(PaneMsg::CycleTab(1)),
            ),
            (
                Key::Named(Named::PageUp),
                M::CTRL,
                Msg::Pane(PaneMsg::CycleTab(-1)),
            ),
            (
                Key::Named(Named::Tab),
                M::CTRL | M::SHIFT,
                Msg::Pane(PaneMsg::CycleTab(-1)),
            ),
            (
                Key::Named(Named::ArrowLeft),
                M::ALT,
                Msg::Pane(PaneMsg::FocusAdjacent(Direction::Left)),
            ),
            (
                Key::Named(Named::ArrowDown),
                M::ALT,
                Msg::Pane(PaneMsg::FocusAdjacent(Direction::Down)),
            ),
            (
                Key::Named(Named::ArrowDown),
                M::ALT | M::SHIFT,
                Msg::Session(SessionMsg::Step(1)),
            ),
            (
                Key::Named(Named::ArrowUp),
                M::ALT | M::SHIFT,
                Msg::Session(SessionMsg::Step(-1)),
            ),
            (ch("C"), M::CTRL | M::SHIFT, Msg::Term(TermMsg::Copy)),
            (ch("V"), M::CTRL | M::SHIFT, Msg::Term(TermMsg::Paste)),
        ];
        for (key, m, want) in cases {
            let label = format!("{key:?} {m:?}");
            assert_eq!(msg(&term, key, m), Some(format!("{want:?}")), "{label}");
        }
    }

    /// One key — one action: Ctrl T always makes a new terminal, Enter opens the selected one.
    #[test]
    fn ctrl_t_is_new_terminal_enter_opens_selected() {
        let ctrl_t = |app: &App| msg(app, Key::Character("t".into()), keyboard::Modifiers::CTRL);
        let enter = |app: &App| msg(app, Key::Named(Named::Enter), keyboard::Modifiers::empty());
        let sel = App {
            selected: Some((ProjectKey::local("/p"), SessionKey::local("s1"))),
            ..app()
        };
        let new = Some(format!("{:?}", sel.new_terminal_msg()));
        assert_eq!(ctrl_t(&sel), new);
        assert_eq!(
            enter(&sel),
            Some(format!(
                "{:?}",
                Msg::Session(SessionMsg::OpenTerminal {
                    project: ProjectKey::local("/p"),
                    session: SessionKey::local("s1")
                })
            ))
        );
        assert_eq!(enter(&app()), None);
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
            ..app()
        };
        let cs = keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT;
        assert_eq!(
            msg(&app, Key::Character("Q".into()), cs),
            Some(format!("{:?}", Msg::Queue(QueueMsg::Toggle)))
        );
    }

    #[test]
    fn overlay_takes_keys_from_the_terminal() {
        let mut app = App {
            screen: Screen::Terminal,
            ..app()
        };
        assert_eq!(app.key_ctx(), Ctx::Terminal);
        app.queue.overlay = Overlay::Queue;
        assert_eq!(app.key_ctx(), Ctx::Queue);
        app.queue.overlay = Overlay::Peek(SessionKey::local("s"));
        assert_eq!(app.key_ctx(), Ctx::Peek);
    }

    /// Pane keys act on what lies under an overlay, so an overlay takes them.
    #[test]
    fn overlay_takes_pane_keys_from_the_terminal() {
        let close = || Key::Character("W".into());
        let mods = keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT;
        let mut app = App {
            screen: Screen::Terminal,
            ..app()
        };
        assert!(msg(&app, close(), mods).is_some());
        app.queue.overlay = Overlay::Peek(SessionKey::local("s"));
        assert!(msg(&app, close(), mods).is_none());
        app.queue.overlay = Overlay::Queue;
        assert!(msg(&app, close(), mods).is_none());
    }

    #[test]
    fn pr_screen_keys_yield_to_an_overlay() {
        let mut app = App {
            screen: Screen::Prs(ProjectKey::local("/p"), SessionKey::local("s")),
            ..app()
        };
        assert_eq!(app.key_ctx(), Ctx::Pr);
        app.queue.overlay = Overlay::Queue;
        assert_eq!(app.key_ctx(), Ctx::Queue);
    }

    #[test]
    fn question_mark_toggles_the_key_sheet() {
        let mut app = app();
        let q = || Key::Character("?".into());
        let press = |app: &mut App| {
            let _ = app.handle_key(q(), q(), keyboard::Modifiers::SHIFT, None);
        };
        let _ = app.update(Msg::Modal(ModalMsg::ToggleKeys));
        assert!(matches!(app.modal, Some(modal::Kind::Keys)));
        press(&mut app);
        assert!(app.modal.is_none());
    }

    #[test]
    fn search_key_closes_the_palette() {
        let mut app = app();
        app.palette.open = true;
        let p = || Key::Character("p".into());
        let task = app.handle_key(p(), p(), keyboard::Modifiers::CTRL, None);
        assert!(task.units() > 0);
    }

    /// A Russian layout: Ctrl T is still a new terminal, Ctrl+С still reaches the agent as ^C,
    /// and plain Cyrillic is typed as is.
    #[test]
    fn a_russian_layout_keeps_the_keys() {
        use keyboard::key::{Code, Physical};
        let app = App {
            screen: Screen::Terminal,
            ..app()
        };
        let ch = |s: &str| Key::Character(s.into());
        let hit = |s: &str, code: Code, m: keyboard::Modifiers| {
            let latin = keys_table::latin_key(&ch(s), Physical::Code(code));
            app.key_hit(&ch(s), &ch(s), m, latin.as_ref())
                .map(|h| h.action)
        };
        let ctrl = keyboard::Modifiers::CTRL;
        let cs = ctrl | keyboard::Modifiers::SHIFT;
        assert_eq!(hit("е", Code::KeyT, ctrl), Some(Action::NewTerminal));
        assert_eq!(hit("В", Code::KeyD, cs), Some(Action::SplitRight));
        assert_eq!(hit("с", Code::KeyC, ctrl), None);
        // Ctrl+С goes to the agent with the C key's control byte
        let mode = Default::default();
        let latin = keys_table::latin_key(&ch("с"), Physical::Code(Code::KeyC));
        let c = latin.expect("Cyrillic с is on the C key");
        assert_eq!(key_to_input(&c, &ch("с"), ctrl, mode), Some(vec![0x03]));
        // plain Cyrillic stays text: the terminal path swaps the key only under Ctrl
        assert_eq!(
            key_to_input(&ch("т"), &ch("т"), keyboard::Modifiers::empty(), mode),
            Some("т".as_bytes().to_vec())
        );
    }

    /// On a Mac an unbound Cmd chord is swallowed, Ctrl goes to the agent.
    #[test]
    fn mac_terminal_keeps_cmd_and_gives_ctrl_away() {
        let mut app = App {
            screen: Screen::Terminal,
            keys: keys_table::Keymap::macos(),
            ..App::default()
        };
        let x = || Key::Character("x".into());
        let cmd = keyboard::Modifiers::LOGO;
        assert_eq!(app.handle_key(x(), x(), cmd, None).units(), 0);
        let ctrl = keyboard::Modifiers::CTRL;
        assert_eq!(app.handle_key(x(), x(), ctrl, None).units(), 1);
        let cs = ctrl | keyboard::Modifiers::SHIFT;
        assert_eq!(app.handle_key(x(), x(), cs, None).units(), 1);
        // and Cmd T is the app's
        assert_eq!(
            msg(&app, Key::Character("t".into()), cmd),
            Some(format!("{:?}", app.new_terminal_msg()))
        );
    }

    #[test]
    fn option_as_meta_sends_the_key_not_its_symbol() {
        let ch = |s: &str| Key::Character(s.into());
        let alt = keyboard::Modifiers::ALT;
        let mode = Default::default();
        let meta = |typed: &str, m, on| {
            let (t, m) = option_key(&ch("b"), ch(typed), m, on);
            key_to_input(&ch("b"), &t, m, mode)
        };
        assert_eq!(meta("∫", alt, true), Some(b"\x1bb".to_vec()));
        assert_eq!(
            meta("ı", alt | keyboard::Modifiers::SHIFT, true),
            Some(b"\x1bB".to_vec())
        );
        // off: Option types its character (€, – …), without the ESC
        assert_eq!(meta("∫", alt, false), Some("∫".as_bytes().to_vec()));
        // no Option: nothing changes
        assert_eq!(
            meta("b", keyboard::Modifiers::empty(), true),
            Some(b"b".to_vec())
        );
    }

    /// Settings lists only what the `?` sheet does not (#341): together they hold every
    /// action exactly once, plus the link click and the other keys.
    #[test]
    fn settings_list_adds_only_what_the_sheet_lacks() {
        let keys = app().keys;
        let list = hotkey_list(&keys);
        let sheet: Vec<&str> = (keys.sheet().iter())
            .flat_map(|(_, r)| r.iter().map(|x| x.1))
            .collect();
        assert!(list.iter().all(|r| !sheet.contains(&r.1)), "no row twice");
        let actions = list.len() - 1 - OTHER_KEYS.len();
        assert_eq!(
            sheet.len() + actions,
            keys_table::ALL.len(),
            "every action once"
        );
        assert!(list.contains(&("Ctrl click".to_string(), "open link in terminal")));
        let tabs = list.iter().find(|r| r.1 == "next tab");
        assert_eq!(tabs.map(|r| r.0.as_str()), Some("Ctrl Tab · Ctrl PgDn"));
        assert_eq!(
            list.last(),
            Some(&("Esc".to_string(), "close palette / dialog"))
        );
    }
}
