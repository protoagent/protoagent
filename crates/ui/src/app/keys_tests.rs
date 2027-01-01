use super::*;

/// The Linux keys with Linux labels, whatever OS runs the tests.
fn app() -> App {
    App {
        keys: KeysUi {
            map: keys_table::Keymap::linux().with_glyphs(keys_table::Glyphs::Words),
            ..Default::default()
        },
        ..App::default()
    }
}

/// The app's keymap with Linux labels: a rebind rebuilds it with the labels of this OS.
fn words(app: &App) -> keys_table::Keymap {
    app.keys.map.clone().with_glyphs(keys_table::Glyphs::Words)
}

fn msg(app: &App, key: Key, m: keyboard::Modifiers) -> Option<String> {
    app.keys
        .map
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

/// A Russian layout: Ctrl T is still a new terminal, Ctrl+C still reaches the agent as ^C,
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
    // Ctrl+C goes to the agent with the C key's control byte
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
        keys: KeysUi {
            map: keys_table::Keymap::macos(),
            ..Default::default()
        },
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

/// The reference rows under the editable table are the keys that are not table actions.
#[test]
fn settings_reference_rows_are_not_actions() {
    let keys = app().keys.map;
    let list = hotkey_list(&keys);
    let whats: Vec<&str> = keys_table::ALL.iter().map(|a| a.what()).collect();
    assert!(list.iter().all(|r| !whats.contains(&r.1)));
    assert_eq!(list.len(), 1 + OTHER_KEYS.len());
    assert!(list.contains(&("Ctrl click".to_string(), "open link in terminal")));
}

/// The editor on the Settings Shortcuts workspace tab with the Linux preset.
fn editor() -> App {
    let mut a = app();
    a.prefs.keys.preset = "linux".into();
    let _ = a.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
    a
}

fn press(app: &mut App, s: &str) -> Task<Msg> {
    let c = keys_table::Chord::parse(s).expect("chord");
    let key = match c.key {
        KeyName::Char(ch) => Key::Character(ch.to_string().into()),
        KeyName::Named(n) => Key::Named(n),
        KeyName::Digit => Key::Character("5".into()),
    };
    app.handle_key(key.clone(), key, c.mods, None)
}

/// Ctrl N is the new-session dialog's; in it Tab and Esc walk the steps, and ←→ change a
/// setting only on the setup step (on the first they move the filter's cursor).
#[test]
fn new_session_keys() {
    let app = editor();
    let c = keys_table::Chord::parse("Ctrl+N").expect("chord");
    let n = Key::Character("n".into());
    assert_eq!(
        app.key_hit(&n, &n, c.mods, None).map(|h| h.action),
        Some(Action::NewSession)
    );
    let k = |n| Key::Named(n);
    let m = |key, on| format!("{:?}", new_session_key(&k(key), on));
    assert_eq!(m(Named::Tab, false), "Some(NewSetup(true))");
    assert_eq!(m(Named::Tab, true), "Some(NewSetup(false))");
    assert_eq!(m(Named::Escape, true), "Some(NewSetup(false))");
    assert_eq!(m(Named::ArrowRight, true), "Some(NewCycle(1))");
    assert_eq!(m(Named::ArrowLeft, false), "None");
}

#[test]
fn projects_dialog_keys() {
    let app = editor();
    let c = keys_table::Chord::parse("Ctrl+Shift+N").expect("chord");
    let n = Key::Character("n".into());
    assert_eq!(
        app.key_hit(&n, &n, c.mods, None).map(|h| h.action),
        Some(Action::Projects)
    );
    let k = |n| Key::Named(n);
    let m = |key, on| format!("{:?}", projects_key(&k(key), on));
    assert_eq!(m(Named::Tab, false), "Some(ProjectsCreateStep(true))");
    assert_eq!(m(Named::Tab, true), "None");
    assert_eq!(m(Named::Escape, true), "Some(ProjectsCreateStep(false))");
    assert_eq!(m(Named::ArrowDown, false), "Some(Move(1))");
    assert_eq!(m(Named::ArrowDown, true), "None");
    assert_eq!(m(Named::Enter, true), "Some(Enter)");
}

#[test]
fn a_taken_chord_is_refused() {
    let mut app = editor();
    let before = app.keys.map.clone();
    let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
    // Ctrl B is the rail's
    assert_eq!(press(&mut app, "Ctrl+B").units(), 0, "not executed");
    assert_eq!(app.keys.map, before);
    assert!(app.prefs.keys.bind.is_empty());
    let note = app.keys.note.clone().expect("refused");
    assert!(
        note.refused && note.text.contains("show / hide sessions rail"),
        "{note:?}"
    );
    assert!(app.keys.rebinding.is_some(), "still capturing");
}

#[test]
fn take_over_moves_a_taken_chord() {
    let mut app = editor();
    let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
    let _ = press(&mut app, "Ctrl+B");
    let _ = app.handle_keys(KeysMsg::TakeOver);
    let ctrl_b = keys_table::Chord::parse("Ctrl+B").expect("chord");
    assert_eq!(app.keys.map.chords(Action::NewTerminal), &[ctrl_b]);
    assert!(app.keys.map.chords(Action::ToggleRail).is_empty());
    assert_eq!(app.prefs.keys.bind.get("toggle_rail"), Some(&vec![]));
    assert!(app.keys.map.conflicts().is_empty());
    assert_eq!(app.keys.rebinding, None);
    let note = app.keys.note.clone().expect("note");
    assert!(
        !note.refused
            && note
                .text
                .contains("removed from «show / hide sessions rail»"),
        "{note:?}"
    );
    // an action with two chords loses only the taken one
    let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
    let _ = press(&mut app, "Ctrl+Tab");
    let _ = app.handle_keys(KeysMsg::TakeOver);
    assert_eq!(words(&app).labels(Action::TabNext), "Ctrl PgDn");
    assert!(app.keys.map.conflicts().is_empty());
}

#[test]
fn a_function_key_is_captured() {
    let mut app = editor();
    let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
    let _ = press(&mut app, "Ctrl+Shift+F5");
    assert_eq!(app.keys.rebinding, None);
    assert_eq!(
        app.prefs.keys.bind.get("search").and_then(|b| b.last()),
        Some(&"Ctrl+Shift+F5".to_string())
    );
}

#[test]
fn a_new_capture_drops_the_take_over() {
    let mut app = editor();
    let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
    let _ = press(&mut app, "Ctrl+B");
    assert!(app.keys.note.as_ref().is_some_and(|n| n.pending.is_some()));
    let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
    let before = app.keys.map.clone();
    let _ = app.handle_keys(KeysMsg::TakeOver);
    assert_eq!(app.keys.map, before);
    assert!(app.prefs.keys.bind.is_empty());
}

#[test]
fn bind_keeps_only_differences() {
    let mut app = editor();
    let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
    let _ = press(&mut app, "Ctrl+Shift+M");
    assert_eq!(app.keys.rebinding, None);
    assert_eq!(
        app.prefs.keys.bind.get("new_terminal"),
        Some(&vec!["Ctrl+Shift+M".to_string()])
    );
    assert_eq!(words(&app).label(Action::NewTerminal), "Ctrl ⇧ M");
    // the preset's chord again: no override left
    let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
    let _ = press(&mut app, "Ctrl+T");
    assert!(app.prefs.keys.bind.is_empty());
    // Reset, then Reset all
    let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, None));
    let _ = press(&mut app, "Ctrl+Shift+M");
    let _ = app.handle_keys(KeysMsg::Reset(Action::NewTerminal));
    assert!(app.prefs.keys.bind.is_empty());
    let _ = app.handle_keys(KeysMsg::Remove(Action::TabNext, 1));
    let _ = app.handle_keys(KeysMsg::Remove(Action::TabPrev, 1));
    assert_eq!(app.prefs.keys.bind.len(), 2);
    let _ = app.handle_keys(KeysMsg::ResetAll);
    assert!(app.prefs.keys.bind.is_empty());
    assert_eq!(words(&app).labels(Action::TabNext), "Ctrl Tab · Ctrl PgDn");
}

#[test]
fn capture_takes_the_keys() {
    let mut app = editor();
    let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
    // Esc ends the capture, not Settings
    let _ = press(&mut app, "Esc");
    assert_eq!(app.keys.rebinding, None);
    assert!(app.settings_shortcuts_active());
    // an app chord is captured, not run (Ctrl T is taken: refused, still capturing)
    let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
    assert_eq!(press(&mut app, "Ctrl+T").units(), 0);
    assert!(app.keys.rebinding.is_some());
    // a number action keeps its digits
    let _ = app.handle_keys(KeysMsg::Capture(Action::SessionByNumber, Some(0)));
    let _ = press(&mut app, "Alt+Shift+K");
    assert!(app
        .keys
        .note
        .as_ref()
        .is_some_and(|n| n.text.contains("digit")));
    let _ = press(&mut app, "Alt+Shift+5");
    assert_eq!(words(&app).label(Action::SessionByNumber), "Alt ⇧ 1–9");
    // leaving Settings ends a capture
    let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
    let _ = app.update(Msg::Modal(ModalMsg::CloseSettings));
    assert_eq!(app.keys.rebinding, None);
    // so does leaving it through the rail: the press is a normal key
    let _ = app.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
    let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
    let _ = app.update(Msg::Nav(NavMsg::Home));
    let _ = press(&mut app, "Ctrl+Shift+Y");
    assert_eq!(app.keys.rebinding, None);
    assert!(!app.prefs.keys.bind.contains_key("search"));
}

#[test]
fn tool_tab_keys_do_not_leak_to_pty() {
    let mut a = app();
    let p = ProjectKey::local("/proj");
    let settings = SessionKey::settings();
    let cfg = SessionKey::config(&p);
    assert!(settings.is_tool_tab());
    assert!(cfg.is_tool_tab());
    assert!(settings.is_settings());
    assert!(cfg.is_config());
    assert_eq!(cfg.config_project(), Some(p.clone()));

    // Both :settings and :config: are ephemeral on ui.json restore (same as :pr:).
    a.ws.open(&ProjectKey::local(""), &settings, None);
    a.ws.open(&p, &cfg, None);
    let saved = a.ws.save();
    let mut restored = crate::Workspace::default();
    restored.restore(&saved, 0, |_, _, _| false, || workspace::Win::Main);
    assert!(restored.locate(&settings).is_none());
    assert!(restored.locate(&cfg).is_none());

    // Plain keys and Esc on focused :config: never produce PTY input or close Settings.
    a.screen = Screen::Terminal;
    a.ws.open(&ProjectKey::local(""), &settings, None);
    assert_eq!(press(&mut a, "a").units(), 0);
    a.ws.open(&p, &cfg, None);
    assert_eq!(press(&mut a, "a").units(), 0);
    assert_eq!(press(&mut a, "Esc").units(), 0);
}

#[test]
fn settings_tab_shortcuts_and_close() {
    let mut a = app();
    let p = ProjectKey::local("/proj");
    a.screen = Screen::Project(p.clone());

    let _ = a.update(Msg::Modal(ModalMsg::OpenSettings));
    assert_eq!(a.screen, Screen::Terminal);
    assert_eq!(a.ws.focused_key(), Some(&SessionKey::settings()));
    assert_eq!(a.settings_page, SettingsPage::General);

    let _ = a.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
    assert!(a.settings_shortcuts_active());

    // Start capture, then switch to another tab: capture must be cleared.
    let _ = a.handle_keys(KeysMsg::Capture(Action::Search, None));
    assert!(a.keys.rebinding.is_some());
    let files = SessionKey::files();
    a.ws.open(&ProjectKey::local(""), &files, None);
    let _ = press(&mut a, "a");
    assert_eq!(a.keys.rebinding, None);

    // Re-open Settings from another workspace tab and close with Esc: Esc must emit CloseSettings
    // and stay in Terminal rather than jumping back to the stale Project origin.
    let _ = a.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
    assert_eq!(press(&mut a, "Esc").units(), 1);
    let _ = a.update(Msg::Modal(ModalMsg::CloseSettings));
    assert!(a.ws.locate(&SessionKey::settings()).is_none());
    assert_eq!(a.screen, Screen::Terminal);

    // Opened from Project and closed immediately via Esc: returns to Project.
    let mut b = app();
    b.screen = Screen::Project(p.clone());
    let _ = b.update(Msg::Modal(ModalMsg::OpenSettings));
    let _ = b.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
    assert_eq!(press(&mut b, "Esc").units(), 1);
    let _ = b.update(Msg::Modal(ModalMsg::CloseSettings));
    assert!(b.ws.locate(&SessionKey::settings()).is_none());
    assert_eq!(b.screen, Screen::Project(p));
}

#[test]
fn settings_close_others_group_and_stale_return_cleanup() {
    let mut a = app();
    let p = ProjectKey::local("/proj");
    a.screen = Screen::Home;

    // 1. Open Settings from Home, switch to terminal tab, re-open Settings -> stale return cleared.
    let _ = a.update(Msg::Modal(ModalMsg::OpenSettings));
    assert_eq!(a.settings_return, Some(Screen::Home));
    let sess = p.session("s1");
    a.ws.open(&p, &sess, None);
    assert_eq!(a.screen, Screen::Terminal);
    let _ = a.update(Msg::Modal(ModalMsg::OpenSettings));
    assert_eq!(a.settings_return, None);
    let _ = a.update(Msg::Modal(ModalMsg::CloseSettings));
    assert_eq!(a.screen, Screen::Terminal);

    // 2. OpenSettings while :settings is in Win::Os(_) leaves Win::Main's screen untouched.
    let win_id = iced::window::Id::unique();
    let _ = a.open_tab_window_for_test(win_id, SessionKey::settings());
    a.screen = Screen::Home;
    let _ = a.update(Msg::Modal(ModalMsg::OpenSettings));
    assert_eq!(a.screen, Screen::Home);
    a.ws.merge_into_main(workspace::Win::Os(win_id));

    // 3. CloseOthers clears shortcut capture/note and stale settings_return.
    a.screen = Screen::Project(p.clone());
    let _ = a.update(Msg::Modal(ModalMsg::OpenSettings));
    let _ = a.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
    let _ = a.handle_keys(KeysMsg::Capture(Action::Search, None));
    a.keys.note = Some(crate::app::keys::RebindNote {
        action: Action::Search,
        text: "capturing".into(),
        refused: false,
        pending: None,
    });
    let (at, _) = a.ws.locate(&SessionKey::settings()).unwrap();
    let sess_idx = a.ws.locate(&sess).unwrap().1;
    let _ = a.handle_panes(PaneMsg::CloseOthers(at, sess_idx));
    assert!(a.ws.locate(&SessionKey::settings()).is_none());
    assert!(a.keys.rebinding.is_none());
    assert!(a.keys.note.is_none());
    assert!(a.settings_return.is_none());

    // 4. CloseGroup on sole :settings tab restores originating non-terminal screen.
    a.screen = Screen::Project(p.clone());
    let _ = a.handle_panes(PaneMsg::Close(Some(sess)));
    let _ = a.update(Msg::Modal(ModalMsg::OpenSettings));
    let _ = a.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
    let _ = a.handle_keys(KeysMsg::Capture(Action::Search, None));
    let (at, _) = a.ws.locate(&SessionKey::settings()).unwrap();
    let _ = a.handle_panes(PaneMsg::CloseGroup(at));
    assert!(a.ws.locate(&SessionKey::settings()).is_none());
    assert!(a.keys.rebinding.is_none());
    assert_eq!(a.screen, Screen::Project(p));
}

#[test]
fn a_binding_survives_ui_json() {
    let mut app = editor();
    let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
    let _ = press(&mut app, "Ctrl+Shift+N");
    let back = App::from_ui(app.ui_state());
    assert_eq!(back.prefs.keys, app.prefs.keys);
    assert_eq!(
        back.keys.map.chords(Action::NewTerminal),
        app.keys.map.chords(Action::NewTerminal)
    );
}

#[test]
fn ctrl_w_and_cmd_w_close_pane_without_closing_session() {
    use iced::keyboard::key::{Code, Physical};
    use keyboard::Modifiers as M;

    let ch = |s: &str| Key::Character(s.into());
    let expected = Some(format!("{:?}", Msg::Pane(PaneMsg::Close(None))));

    let linux_term = App {
        screen: Screen::Terminal,
        ..app()
    };
    assert_eq!(msg(&linux_term, ch("w"), M::CTRL), expected);
    // Russian layout (`ц` on physical W) also closes the pane
    let ru = keys_table::latin_key(&ch("ц"), Physical::Code(Code::KeyW));
    assert_eq!(
        linux_term
            .key_hit(&ch("ц"), &ch("ц"), M::CTRL, ru.as_ref())
            .map(|h| h.action),
        Some(Action::ClosePane)
    );

    let mac_term = App {
        screen: Screen::Terminal,
        keys: KeysUi {
            map: keys_table::Keymap::macos(),
            ..Default::default()
        },
        ..App::default()
    };
    assert_eq!(msg(&mac_term, ch("w"), M::LOGO), expected);
}

#[test]
fn quick_launch_toggles_and_clears() {
    let mut a = app();
    let p1 = ProjectKey::local("/proj-1");
    let p2 = ProjectKey::local("/proj-2");

    let _ = a.update(Msg::Session(SessionMsg::ToggleQuickLaunch(p1.clone())));
    assert_eq!(a.rail.quick_launch, Some(p1.clone()));

    // Switching directly to another project replaces the open strip.
    let _ = a.update(Msg::Session(SessionMsg::ToggleQuickLaunch(p2.clone())));
    assert_eq!(a.rail.quick_launch, Some(p2.clone()));

    // Pressing `+` on the same project closes it.
    let _ = a.update(Msg::Session(SessionMsg::ToggleQuickLaunch(p2)));
    assert_eq!(a.rail.quick_launch, None);

    // Esc closes an open quick-launch strip when no overlay owns focus.
    let _ = a.update(Msg::Session(SessionMsg::ToggleQuickLaunch(p1.clone())));
    let _ = press(&mut a, "Esc");
    assert_eq!(a.rail.quick_launch, None);

    // Esc closes an active modal instead of consuming quick_launch first.
    let _ = a.update(Msg::Session(SessionMsg::ToggleQuickLaunch(p1.clone())));
    a.modal = Some(modal::Kind::Launch {
        agent: "claude".into(),
    });
    let _ = press(&mut a, "Esc");
    assert_eq!(a.rail.quick_launch, Some(p1.clone()));
    a.modal = None;

    // Opening Launch settings clears quick_launch.
    let _ = a.update(Msg::View(ViewMsg::OpenLaunch));
    assert_eq!(a.rail.quick_launch, None);

    // Launching a session via NewAdhoc also clears quick_launch.
    let _ = a.update(Msg::Session(SessionMsg::ToggleQuickLaunch(p1.clone())));
    let _ = a.update(Msg::Session(SessionMsg::NewAdhoc {
        project: p1,
        agent: "claude".into(),
    }));
    assert_eq!(a.rail.quick_launch, None);
}

#[test]
fn close_session_dispatches_for_real_session_and_ignores_tool_tabs_and_overlays() {
    use iced::keyboard::key::{Code, Physical};
    use keyboard::Modifiers as M;

    let ch = |s: &str| Key::Character(s.into());
    let p = ProjectKey::local("/p");
    let s = p.session("s1");
    let want = Some(format!(
        "{:?}",
        Msg::Session(SessionMsg::Close {
            project: p.clone(),
            session: s.clone(),
        })
    ));

    // Linux: Ctrl+Alt+W closes the focused real session
    let mut linux_term = App {
        screen: Screen::Terminal,
        ..app()
    };
    linux_term.ws.open(&p, &s, None);
    assert_eq!(msg(&linux_term, ch("w"), M::CTRL | M::ALT), want);

    // Overlays suppress CloseSession
    linux_term.queue.overlay = Overlay::Peek(s.clone());
    assert_eq!(msg(&linux_term, ch("w"), M::CTRL | M::ALT), None);
    linux_term.queue.overlay = Overlay::Queue;
    assert_eq!(msg(&linux_term, ch("w"), M::CTRL | M::ALT), None);
    linux_term.queue.overlay = Overlay::Closed;

    // Tool tabs (Settings, Files) are no-ops
    let settings = SessionKey::settings();
    linux_term.ws.open(&p, &settings, None);
    assert_eq!(msg(&linux_term, ch("w"), M::CTRL | M::ALT), None);
    let files = SessionKey::files();
    linux_term.ws.open(&p, &files, None);
    assert_eq!(msg(&linux_term, ch("w"), M::CTRL | M::ALT), None);

    // macOS: Cmd+Shift+W (including Russian layout physical W) dispatches CloseSession
    let mut mac_term = App {
        screen: Screen::Terminal,
        keys: KeysUi {
            map: keys_table::Keymap::macos(),
            ..Default::default()
        },
        ..App::default()
    };
    mac_term.ws.open(&p, &s, None);
    assert_eq!(msg(&mac_term, ch("W"), M::LOGO | M::SHIFT), want);
    let ru = keys_table::latin_key(&ch("Ц"), Physical::Code(Code::KeyW));
    assert_eq!(
        mac_term
            .key_hit(&ch("Ц"), &ch("Ц"), M::LOGO | M::SHIFT, ru.as_ref())
            .map(|h| h.action),
        Some(Action::CloseSession)
    );

    // Rebinding via Settings capture persists under keys.bind["close_session"] and resets cleanly
    let mut ed = editor();
    let _ = ed.handle_keys(KeysMsg::Capture(Action::CloseSession, Some(0)));
    let _ = press(&mut ed, "Ctrl+Shift+Y");
    assert_eq!(ed.keys.rebinding, None);
    assert_eq!(
        ed.prefs.keys.bind.get("close_session"),
        Some(&vec!["Ctrl+Shift+Y".to_string()])
    );
    let _ = ed.handle_keys(KeysMsg::Reset(Action::CloseSession));
    assert!(!ed.prefs.keys.bind.contains_key("close_session"));
}

#[test]
fn close_session_handles_splits_and_auxiliary_windows() {
    use keyboard::Modifiers as M;

    let ch = |s: &str| Key::Character(s.into());
    let p = ProjectKey::local("/p");
    let s1 = p.session("s1");
    let s2 = p.session("s2");
    let aux_s = p.session("aux");

    // 1. Auxiliary OS window: CloseSession dispatches even when main window is on Home
    let mut a = App {
        screen: Screen::Home,
        ..app()
    };
    a.ws.open(&p, &aux_s, None);
    let (aux_at, _) = a.ws.locate(&aux_s).expect("aux session placed");
    let aux_id = iced::window::Id::unique();
    let _ = a.window_opened_for_test(aux_id, aux_at);
    assert_eq!(a.os.focused, workspace::Win::Os(aux_id));
    assert_eq!(a.key_ctx(), Ctx::Terminal);
    assert_eq!(
        msg(&a, ch("w"), M::CTRL | M::ALT),
        Some(format!(
            "{:?}",
            Msg::Session(SessionMsg::Close {
                project: p.clone(),
                session: aux_s.clone(),
            })
        ))
    );
    // macOS preset in auxiliary window too
    a.keys.map = keys_table::Keymap::macos();
    assert_eq!(
        msg(&a, ch("W"), M::LOGO | M::SHIFT),
        Some(format!(
            "{:?}",
            Msg::Session(SessionMsg::Close {
                project: p.clone(),
                session: aux_s.clone(),
            })
        ))
    );

    // 2. Two split panes in Win::Main: closing s1 removes its pane/term, clears tab menu, focuses s2
    a.os.focused = workspace::Win::Main;
    a.ws.win = workspace::Win::Main;
    a.screen = Screen::Terminal;
    a.ws.open(&p, &s1, None);
    a.ws.open(&p, &s2, Some(Axis::Vertical));
    let (s1_at, _) = a.ws.locate(&s1).expect("s1 placed");
    a.tab_drag.menu = Some((s1_at, 0));
    let _ = a.handle_sessions(SessionMsg::Close {
        project: p.clone(),
        session: s1.clone(),
    });
    assert!(a.tab_drag.menu.is_none());
    assert!(!a.ws.terms.contains_key(&s1));
    assert_eq!(a.ws.locate(&s1), None);
    assert_eq!(a.ws.focused_key(), Some(&s2));
    assert_eq!(a.screen, Screen::Terminal);

    // 3. Closing last pane in Win::Main while aux_s stays open in Win::Os switches main screen
    let _ = a.handle_sessions(SessionMsg::Close {
        project: p.clone(),
        session: s2,
    });
    assert!(a.ws.area(workspace::Win::Main).is_none());
    assert_eq!(a.screen, Screen::Project(p));
    assert!(a.ws.locate(&aux_s).is_some());
}
