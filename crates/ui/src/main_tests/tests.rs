use super::super::*;

fn state(path: &str, assignments: Vec<Assignment>) -> ProjectState {
    ProjectState {
        path: path.into(),
        assignments,
        ..Default::default()
    }
}

fn adhoc(id: &str) -> Assignment {
    Assignment {
        id: id.into(),
        name: format!("claude-{id}"),
        agent: "claude".into(),
        adhoc: true,
        ..Default::default()
    }
}

/// ui.json is written on Tick, not on every message (a drag or a keystroke each fsynced).
#[test]
fn ui_state_is_saved_on_tick_only() {
    let mut app = App::default();
    let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
    let before = app.saved.clone();
    let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
    assert_ne!(app.ui_state(), before, "the change is in memory");
    assert_eq!(app.saved, before, "not written yet");
    let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
    assert_eq!(app.saved, app.ui_state(), "the next Tick writes it");
}

#[test]
fn restore_sets_feed_view_before_first_render() {
    let mut app = App::default();
    let dir = std::env::temp_dir().join(format!("pa-restore-feed-view-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".protoagent")).unwrap();
    std::fs::write(dir.join(".protoagent").join("project.json"), "{}").unwrap();
    let p_path = dir.to_string_lossy().into_owned();
    let pty = Assignment {
        id: "pty-1".into(),
        name: "pty".into(),
        agent: "bash".into(),
        headless: false,
        ..Default::default()
    };
    let headless = Assignment {
        id: "hl-1".into(),
        name: "claude-hl".into(),
        agent: "claude".into(),
        headless: true,
        ..Default::default()
    };
    let pk = ProjectKey::local(&p_path);
    app.states
        .insert(pk.clone(), state(&p_path, vec![pty, headless]));

    let ui = UiState {
        tabs: vec![persist::SavedTab {
            layout: persist::SavedNode::Split {
                vertical: true,
                ratio: 0.5,
                a: Box::new(persist::SavedNode::Pane {
                    path: p_path.clone(),
                    id: "pty-1".into(),
                    node: String::new(),
                    toggled: Vec::new(),
                }),
                b: Box::new(persist::SavedNode::Pane {
                    path: p_path.clone(),
                    id: "hl-1".into(),
                    node: String::new(),
                    toggled: Vec::new(),
                }),
            },
            focus: "pty-1".into(),
            focus_node: String::new(),
            window: false,
        }],
        active_tab: 0,
        ..Default::default()
    };

    let _ = app.restore_ui(ui);
    let pty_key = pk.session("pty-1");
    let hl_key = pk.session("hl-1");
    assert_eq!(
        app.ws.terms[&pty_key].shared.lock().unwrap().feed_view,
        Some(false)
    );
    assert_eq!(
        app.ws.terms[&hl_key].shared.lock().unwrap().feed_view,
        Some(true)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unrelated_messages_do_not_clear_redraw_flag() {
    let mut app = App::default();
    termworker::queue_redraw_for_test();
    assert!(termworker::redraw_is_queued());

    let _ = app.update(Msg::View(ViewMsg::ModifiersChanged(
        keyboard::Modifiers::empty(),
    )));
    assert!(
        termworker::redraw_is_queued(),
        "unrelated message must not clear REDRAW"
    );

    let _ = app.update(Msg::Term(TermMsg::Output(SessionKey::local("s1"))));
    assert!(
        !termworker::redraw_is_queued(),
        "TermMsg::Output clears REDRAW"
    );
}

/// Another window on the daemon may have resized a shared session's PTY: focus sends this
/// window's grid size again, even though the grid itself did not change.
#[test]
fn focus_resends_pane_sizes() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    let t = workspace::TermScreen::new(ProjectKey::local("/p"), s.clone());
    let shared = std::sync::Arc::clone(&t.shared);
    app.ws.terms.insert(s, t);
    let _ = app.update(Msg::View(ViewMsg::WindowFocused(false)));
    assert_eq!(shared.lock().unwrap().pending_pty, None);
    let _ = app.update(Msg::View(ViewMsg::WindowFocused(true)));
    assert_eq!(shared.lock().unwrap().pending_pty, Some((80, 24)));
}

#[test]
fn window_focus_coordinates_deferred_ping_pong() {
    let mut app = App::default();
    let pk = ProjectKey::local("/p");
    let s = pk.session("s1");
    app.ws.open(&pk, &s, None);
    let shared = std::sync::Arc::clone(&app.ws.terms[&s].shared);

    // Matching PTY size: skip redundant pending_pty and let flush_pending_ping_pong consume it.
    shared.lock().unwrap().pending_ping_pong = true;
    let _ = app.update(Msg::View(ViewMsg::WindowFocused(true)));
    assert_eq!(shared.lock().unwrap().pending_pty, None);
    assert!(!shared.lock().unwrap().pending_ping_pong);

    // Mismatched PTY size: restoring want() delivers SIGWINCH, so clear pending_ping_pong.
    shared.lock().unwrap().set_pty(120, 40);
    shared.lock().unwrap().pending_ping_pong = true;
    let _ = app.update(Msg::View(ViewMsg::WindowFocused(true)));
    assert_eq!(shared.lock().unwrap().pending_pty, Some((80, 24)));
    assert!(!shared.lock().unwrap().pending_ping_pong);
}

/// A tool call opened by hand closes on the second click.
#[test]
fn a_tool_call_folds_from_the_feed() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    app.ws.terms.insert(
        s.clone(),
        workspace::TermScreen::new(ProjectKey::local("/p"), s.clone()),
    );
    let fold = || Msg::Term(TermMsg::FeedFold(s.clone(), "t1".into()));
    let _ = app.update(fold());
    assert!(app.ws.terms[&s].toggled.contains("t1"));
    let _ = app.update(fold());
    assert!(!app.ws.terms[&s].toggled.contains("t1"));
}

/// A question's proposed text opens for editing with its text and closes with the answer.
#[test]
fn an_edit_before_allow_lives_until_the_answer() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    app.ws.terms.insert(
        s.clone(),
        workspace::TermScreen::new(ProjectKey::local("/p"), s.clone()),
    );
    let _ = app.update(Msg::Term(TermMsg::FeedEdit(
        s.clone(),
        "r1".into(),
        Some("a\nb\n".into()),
    )));
    assert_eq!(
        app.ws.terms[&s].editing["r1"].text(),
        "a\nb\n",
        "text round-trips"
    );
    let _ = app.update(Msg::Term(TermMsg::FeedAnswer(
        s.clone(),
        "r1".into(),
        protoagent_core::feed::Answer::stop(),
    )));
    assert!(app.ws.terms[&s].editing.is_empty());
}

/// Stop goes out once until the daemon answers; the answer, even a refusal, re-arms it.
#[test]
fn stop_is_sent_once_until_answered() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    app.ws.terms.insert(
        s.clone(),
        workspace::TermScreen::new(ProjectKey::local("/p"), s.clone()),
    );
    let _ = app.update(Msg::Term(TermMsg::FeedStop(s.clone())));
    assert!(app.ws.terms[&s].stopping);
    let second = app.update(Msg::Term(TermMsg::FeedStop(s.clone())));
    assert_eq!(second.units(), 0, "a second press sends nothing");
    let _ = app.update(Msg::Term(TermMsg::FeedStopped(s.clone(), Err("x".into()))));
    assert!(!app.ws.terms[&s].stopping);
}

/// Undo files: the dry run's answer shows only for the message still asked about, and a
/// failure or Cancel closes it.
#[test]
fn undo_files_waits_for_its_dry_run() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    app.ws.terms.insert(
        s.clone(),
        workspace::TermScreen::new(ProjectKey::local("/p"), s.clone()),
    );
    let _ = app.update(Msg::Term(TermMsg::FeedRewind(s.clone(), "u1".into(), true)));
    assert_eq!(app.ws.terms[&s].rewind, Some(("u1".into(), None)));
    let dry = serde_json::json!({"canRewind": true, "filesChanged": ["/a"]});
    let _ = app.update(Msg::Term(TermMsg::FeedRewound(
        s.clone(),
        "u0".into(),
        true,
        Ok(dry.clone()),
    )));
    assert_eq!(
        app.ws.terms[&s].rewind,
        Some(("u1".into(), None)),
        "another message's answer"
    );
    let _ = app.update(Msg::Term(TermMsg::FeedRewound(
        s.clone(),
        "u1".into(),
        true,
        Ok(dry.clone()),
    )));
    assert_eq!(app.ws.terms[&s].rewind, Some(("u1".into(), Some(dry))));
    let _ = app.update(Msg::Term(TermMsg::FeedRewindCancel(s.clone())));
    assert!(app.ws.terms[&s].rewind.is_none());
}

/// Queued messages are dismissed idempotently by id and cleared on stop, rewind, or exit.
#[test]
fn queued_messages_dismiss_and_clear_on_lifecycle_events() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    let seed = |t: &mut workspace::TermScreen| {
        t.queued = vec![
            workspace::QueuedMessage {
                id: 1,
                text: "first".into(),
                at: 0,
            },
            workspace::QueuedMessage {
                id: 2,
                text: "second".into(),
                at: 1,
            },
        ];
    };
    let mut t = workspace::TermScreen::new(ProjectKey::local("/p"), s.clone());
    seed(&mut t);
    app.ws.terms.insert(s.clone(), t);

    // Dismissing id=1 twice must only remove id=1, leaving id=2 intact.
    let _ = app.update(Msg::Term(TermMsg::FeedDismissQueued(s.clone(), 1)));
    let _ = app.update(Msg::Term(TermMsg::FeedDismissQueued(s.clone(), 1)));
    assert_eq!(app.ws.terms[&s].queued.len(), 1);
    assert_eq!(app.ws.terms[&s].queued[0].id, 2);

    // Failed stop keeps queued messages; successful stop clears them.
    let _ = app.update(Msg::Term(TermMsg::FeedStopped(s.clone(), Err("x".into()))));
    assert_eq!(app.ws.terms[&s].queued.len(), 1);
    let _ = app.update(Msg::Term(TermMsg::FeedStopped(s.clone(), Ok(()))));
    assert!(app.ws.terms[&s].queued.is_empty());

    // Rewind (non-dry-run) clears queued messages.
    seed(app.ws.terms.get_mut(&s).unwrap());
    let _ = app.update(Msg::Term(TermMsg::FeedRewound(
        s.clone(),
        "u1".into(),
        false,
        Ok(serde_json::json!({})),
    )));
    assert!(app.ws.terms[&s].queued.is_empty());

    // Exited and Lost connections clear queued messages.
    seed(app.ws.terms.get_mut(&s).unwrap());
    let _ = app.update(Msg::Term(TermMsg::Conn(
        s.clone(),
        Conn::Exited {
            status: "exited".into(),
            code: 0,
        },
    )));
    assert!(app.ws.terms[&s].queued.is_empty());

    seed(app.ws.terms.get_mut(&s).unwrap());
    let _ = app.update(Msg::Term(TermMsg::Conn(s.clone(), Conn::Lost)));
    assert!(app.ws.terms[&s].queued.is_empty());
}

/// A permission answer goes out once: a second click on the same question sends nothing,
/// and a refused answer brings the buttons back.
#[test]
fn a_question_is_answered_once_from_the_feed() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    app.ws.terms.insert(
        s.clone(),
        workspace::TermScreen::new(ProjectKey::local("/p"), s.clone()),
    );
    let answer = || {
        Msg::Term(TermMsg::FeedAnswer(
            s.clone(),
            "r1".into(),
            protoagent_core::feed::Answer::stop(),
        ))
    };
    let _ = app.update(answer());
    assert!(app.ws.terms[&s].answered.contains("r1"));
    let second = app.update(answer());
    assert_eq!(second.units(), 0, "no second request");
    let _ = app.update(Msg::Term(TermMsg::FeedAnswered(
        s.clone(),
        "r1".into(),
        Err("x".into()),
    )));
    assert!(
        !app.ws.terms[&s].answered.contains("r1"),
        "refused: buttons back"
    );
}

/// AskUserQuestion picks: one replaces another, a multi-select click toggles.
#[test]
fn question_options_are_picked() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    app.ws.terms.insert(
        s.clone(),
        workspace::TermScreen::new(ProjectKey::local("/p"), s.clone()),
    );
    let pick = |q: &str, l: &str, multi| {
        Msg::Term(TermMsg::FeedPick(
            s.clone(),
            "r1".into(),
            q.into(),
            l.into(),
            multi,
        ))
    };
    let _ = app.update(pick("one", "a", false));
    let _ = app.update(pick("one", "b", false));
    let _ = app.update(pick("many", "a", true));
    let _ = app.update(pick("many", "b", true));
    let _ = app.update(pick("many", "a", true));
    let p = &app.ws.terms[&s].picks["r1"];
    assert_eq!(p["one"], ["b"]);
    assert_eq!(p["many"], ["b"]);
}

/// Deny with the message line's text: the text goes to Claude and leaves the line.
#[test]
fn deny_takes_the_message_line() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    let mut t = workspace::TermScreen::new(ProjectKey::local("/p"), s.clone());
    t.draft = "use rg instead".into();
    app.ws.terms.insert(s.clone(), t);
    let sent = app.update(Msg::Term(TermMsg::FeedDenyWith(s.clone(), "r1".into())));
    assert!(sent.units() > 0, "the answer goes out");
    assert!(app.ws.terms[&s].draft.is_empty());
    assert!(app.ws.terms[&s].answered.contains("r1"));
}

/// Between Ticks a change is written when the window closes or loses focus (#313).
/// RestartUi spawns the current executable and Shot needs a real screenshot: not here.
#[test]
fn ui_state_is_saved_on_close_and_focus_loss() {
    let mut app = App::default();
    let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
    let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
    assert_ne!(app.saved, app.ui_state());
    let _ = app.update(Msg::View(ViewMsg::WindowFocused(false)));
    assert_eq!(app.saved, app.ui_state(), "focus loss writes it");
    let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
    let _ = app.update(Msg::Window(WindowMsg::Close));
    assert_eq!(app.saved, app.ui_state(), "Close writes it");
}

/// Unfocused windows back off the Tick subscription timer to 30 s and execute each arriving
/// Tick without double-throttling; regaining focus restores the 2 s cadence without firing a
/// duplicate Tick.
#[test]
fn tick_handling_adapts_across_focus_transitions() {
    let mut app = App::default();
    let s = SessionKey::local("s1");
    let t = workspace::TermScreen::new(ProjectKey::local("/p"), s.clone());
    let shared = std::sync::Arc::clone(&t.shared);
    app.ws.terms.insert(s, t);

    // Focused: 2 s cadence and every tick runs.
    assert!(app.window_focused);
    assert_eq!(
        crate::app::tick_interval(app.window_focused),
        std::time::Duration::from_secs(2)
    );
    let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
    let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
    assert_eq!(app.ticks, 1);
    assert_eq!(app.saved, app.ui_state(), "focused Tick saves ui.json");

    // Losing focus backs off the timer to 30 s and flushes ui.json immediately.
    let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
    let _ = app.update(Msg::View(ViewMsg::WindowFocused(false)));
    assert!(!app.window_focused);
    assert_eq!(
        crate::app::tick_interval(app.window_focused),
        std::time::Duration::from_secs(30)
    );
    assert_eq!(app.saved, app.ui_state(), "focus loss flushes ui.json");

    // Each Tick that arrives while unfocused runs directly (no secondary BG_TICKS drop).
    let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
    let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
    assert_eq!(app.ticks, 2);
    assert_eq!(
        app.saved,
        app.ui_state(),
        "unfocused 30 s Tick runs directly and saves ui.json"
    );

    // Pushing daemon still skips safety reloads while unfocused.
    let local = NodeId::local();
    let _ = app.handle_daemon(DaemonMsg::Sessions(local.clone(), Some(Vec::new())));
    let _ = app.handle_daemon(DaemonMsg::ProjectsChanged(local.clone(), 1));
    app.ticks = crate::app::SAFETY_TICKS - 1;
    assert!(
        app.reload_due_nodes().is_empty(),
        "unfocused pushing daemon skips safety reload"
    );

    // Regaining focus restores the 2 s cadence and preserves PTY resize without a duplicate Tick.
    let ticks_before_focus = app.ticks;
    let _ = app.update(Msg::View(ViewMsg::WindowFocused(true)));
    assert!(app.window_focused);
    assert_eq!(
        crate::app::tick_interval(app.window_focused),
        std::time::Duration::from_secs(2)
    );
    assert_eq!(
        app.ticks, ticks_before_focus,
        "regaining focus does not trigger a duplicate Tick"
    );
    assert_eq!(shared.lock().unwrap().pending_pty, Some((80, 24)));

    // Focused cadence resumes safety reloads on SAFETY_TICKS.
    app.ticks = crate::app::SAFETY_TICKS - 1;
    assert_eq!(
        app.reload_due_nodes(),
        vec![local],
        "focused pushing daemon runs safety reload on SAFETY_TICKS"
    );
    assert_eq!(app.ticks, crate::app::SAFETY_TICKS);
}

/// A terminal's Output skips the update tail; the next message still runs it.
#[test]
fn term_output_skips_the_update_tail() {
    let mut app = App::default();
    let n = app.local_node();
    n.gh.review = ["a".to_string()].into();
    let _ = app.update(Msg::Term(TermMsg::Output(SessionKey::local("a"))));
    assert!(app.local_node().live.review.is_empty(), "no tail on Output");
    let changed = TermMsg::Widget(SessionKey::local("a"), TermWidgetMsg::Changed);
    let _ = app.update(Msg::Term(changed));
    assert!(
        app.local_node().live.review.is_empty(),
        "no tail on a widget redraw"
    );
    let _ = app.update(Msg::Noop);
    assert!(
        app.local_node().live.review.contains("a"),
        "the next message syncs"
    );
}

#[test]
fn suggest_budget_shapes() {
    let (high, max) = protoagent_core::store::suggest_budget(812);
    assert!(high.ends_with('M') || high.ends_with('G'));
    assert!(max.ends_with('M') || max.ends_with('G'));
}

#[test]
fn a_captured_esc_still_reaches_handle_key() {
    use iced::event::Status::{Captured, Ignored};
    use keyboard::key::{Code, Named, Physical};
    let press = |key: keyboard::Key| {
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: Physical::Code(Code::Escape),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::empty(),
            text: None,
            repeat: false,
        })
    };
    let esc = || press(keyboard::Key::Named(Named::Escape));
    let a = || press(keyboard::Key::Character("a".into()));
    assert!(key_msg(esc(), Captured).is_some());
    assert!(
        key_msg(a(), Captured).is_none(),
        "typing stays in the input"
    );
    assert!(key_msg(a(), Ignored).is_some());
}

/// wgpu falls back only from its Auto modes; a named mode panics where it is missing.
#[test]
fn default_present_mode_cannot_be_unsupported() {
    assert_eq!(PRESENT_MODE, "no_vsync");
}

#[test]
fn toggles_and_tabs() {
    let mut app = App::default();
    let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
    let _ = app.update(Msg::Layout(LayoutMsg::ToggleInspector));
    let _ = app.update(Msg::Pref(PrefMsg::ToggleDensity));
    let _ = app.update(Msg::View(ViewMsg::InspectorTab(InspectorTab::Activity)));
    assert!(!app.layout.rail_open && !app.layout.inspector_open);
    assert_eq!(app.prefs.density, theme::Density::Compact);
    assert_eq!(app.insp.tab, InspectorTab::Activity);
}

/// Each `PrefMsg` writes its own `Prefs` field and no other saved App state.
#[test]
fn pref_msgs_touch_only_their_field() {
    type Change = fn(&mut persist::Prefs);
    let font = persist::default_term_font() + 2.0;
    let cases: [(PrefMsg, Change); 15] = [
        (PrefMsg::SetScale(1.3), |p| p.scale = 1.3),
        (PrefMsg::SetTermFont(font), |p| {
            p.term_font = persist::default_term_font() + 2.0
        }),
        (PrefMsg::SetCtrlScroll(50), |p| p.ctrl_scroll = 50),
        (PrefMsg::SetScrollback(4_000), |p| p.scrollback = 4_000),
        (PrefMsg::ToggleDensity, |p| p.density = p.density.toggle()),
        (PrefMsg::ToggleNotify, |p| p.notify = !p.notify),
        (PrefMsg::ToggleOptionMeta, |p| {
            p.option_as_meta = !p.option_as_meta
        }),
        (PrefMsg::ToggleConfirmDelete, |p| {
            p.confirm_delete = !p.confirm_delete
        }),
        (PrefMsg::ToggleSummaries, |p| p.summaries = !p.summaries),
        (PrefMsg::ToggleHeadlessSteps, |p| {
            p.headless_steps = !p.headless_steps
        }),
        (PrefMsg::ToggleRailDetails, |p| {
            p.rail_details = !p.rail_details
        }),
        (PrefMsg::SetCpuWarn(50.0), |p| p.cpu_warn = 50.0),
        (PrefMsg::SetRamWarn(4.0), |p| p.ram_warn = 4.0),
        (PrefMsg::SetRemoteCacheDir("/c".into()), |p| {
            p.remote_cache_dir = "/c".into()
        }),
        (PrefMsg::SetRemoteCacheDays(7), |p| p.remote_cache_days = 7),
    ];
    for (msg, change) in cases {
        let mut app = App::default();
        let before = app.ui_state();
        let mut want = before.prefs.clone();
        change(&mut want);
        assert_ne!(want, before.prefs, "{msg:?} is a no-op");
        let _ = app.update(Msg::Pref(msg.clone()));
        let want = UiState {
            prefs: want,
            ..before
        };
        assert_eq!(app.ui_state(), want, "{msg:?}");
    }
    termw::set_font_size(termw::FONT_DEFAULT);
}

/// The App keys its rail state by `ProjectKey`; ui.json keeps the plain paths and ids it
/// had before: what `from_ui` reads, `ui_state` writes back unchanged.
#[test]
fn ui_json_keeps_its_format_through_the_keyed_app() {
    let json = serde_json::json!({
        "screen": {"kind": "project", "path": "/p"},
        "tabs": [{"layout": {"kind": "pane", "path": "/p", "id": "a1"}, "focus": "a1"}],
        "active_tab": 0,
        "order": {"/p": ["a2", "a1"]},
        "project_order": ["/q", "/p"],
        "pinned": ["/q"],
        "collapsed": ["/p"],
        "seen_ready": {"a1": "2026-10-27T10:00:00Z"},
    });
    let ui: UiState = serde_json::from_value(json.clone()).expect("ui.json");
    let app = App::from_ui(ui.clone());
    let (p, q) = (ProjectKey::local("/p"), ProjectKey::local("/q"));
    assert_eq!(app.rail.order[&p], ["a2", "a1"]);
    assert_eq!(app.rail.project_order, [q.clone(), p.clone()]);
    assert!(app.rail.pinned.contains(&q) && app.rail.collapsed.contains(&p));
    assert_eq!(app.ui_state(), ui);
    let back = serde_json::to_value(app.ui_state()).expect("serializes");
    for (k, v) in json.as_object().expect("an object") {
        assert_eq!(&back[k], v, "{k}");
    }
}

#[test]
fn settings_is_a_screen_over_the_last_one() {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(state("/p", vec![]), true)));
    let _ = app.update(Msg::Modal(ModalMsg::OpenSettings));
    let _ = app.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::About)));
    assert_eq!(app.screen, Screen::Terminal);
    assert_eq!(app.ws.focused_key(), Some(&SessionKey::settings()));
    assert_eq!(app.settings_page, SettingsPage::About);
    let _ = app.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
    // opening again keeps the section and the screen to return to
    let _ = app.update(Msg::Modal(ModalMsg::OpenSettings));
    assert_eq!(app.settings_page, SettingsPage::Shortcuts);
    assert_eq!(
        app.ui_state().screen,
        SavedScreen::Terminal {
            path: String::new(),
            id: String::new(),
        },
        "ui.json keeps the screen under Settings"
    );
    let _ = app.update(Msg::Modal(ModalMsg::CloseSettings));
    assert_eq!(app.screen, Screen::Terminal);
    assert_eq!(
        app.ws.focused_key(),
        Some(&SessionKey::project(&ProjectKey::local("/p")))
    );
}

#[test]
fn inspector_hidden_for_settings_config_only() {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    app.layout.inspector_open = true;
    let p = ProjectKey::local("/p");

    // Sole :settings pane -> inspector hidden.
    let _ = app.update(Msg::Modal(ModalMsg::OpenSettings));
    assert!(!views::show_inspector(&app));

    // Sole :config:<p> pane -> inspector hidden.
    let _ = app.update(Msg::Modal(ModalMsg::CloseSettings));
    let _ = app.handle_config(app::ConfigMsg::Open(p.clone()));
    assert!(!views::show_inspector(&app));

    // Split :config:<p> beside a session pane -> inspector stays visible.
    let sess = p.session("s1");
    let (pane, _) = app.ws.locate(&SessionKey::config(&p)).expect("config open");
    app.ws.place(&p, &sess, pane, crate::workspace::Zone::Right);
    assert!(views::show_inspector(&app));
}

#[test]
fn inspector_hidden_for_pr_only_and_shown_when_split() {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    app.layout.inspector_open = true;
    let p = ProjectKey::local("/p");
    let pr_key = crate::ids::PrKey {
        node: crate::NodeId::local(),
        owner: "o".into(),
        repo: "r".into(),
        number: 42,
    };
    let pr_tab = SessionKey::pr(&pr_key);
    app.ws.open(&p, &pr_tab, None);
    app.screen = Screen::Terminal;
    assert!(!views::show_inspector(&app));

    // Split :pr:* beside a session pane -> inspector stays visible.
    let sess = p.session("s1");
    let (pane, _) = app.ws.locate(&pr_tab).expect("pr tab open");
    app.ws.place(&p, &sess, pane, crate::workspace::Zone::Right);
    assert!(views::show_inspector(&app));
}

#[test]
fn role_search_stays_in_its_project() {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(state("/a", vec![]), true)));
    let _ = app.update(Msg::Role(RoleMsg::Query("test".into())));
    assert_eq!(app.role_query_of(&ProjectKey::local("/a")), "test");
    let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(state("/b", vec![]), true)));
    assert_eq!(app.role_query_of(&ProjectKey::local("/b")), "");
}

#[test]
fn navigation_home_project_terminal() {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
        state("/p", vec![adhoc("a1")]),
        true,
    )));
    let p = ProjectKey::local("/p");
    assert_eq!(app.screen, Screen::Terminal);
    assert_eq!(app.ws.focused_key(), Some(&SessionKey::project(&p)));
    assert_eq!(app.current_project(), Some(p.clone()));
    // background refresh does not leave the current screen
    let _ = app.update(Msg::Nav(NavMsg::Home));
    let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
        state("/p", vec![adhoc("a1")]),
        false,
    )));
    assert_eq!(app.screen, Screen::Home);
    let _ = app.update(Msg::Session(SessionMsg::OpenTerminal {
        project: p.clone(),
        session: SessionKey::local("a1"),
    }));
    assert_eq!(app.screen, Screen::Terminal);
    assert_eq!(app.current_project(), Some(p));
    assert_eq!(app.inspected().map(|(_, a)| a.id.as_str()), Some("a1"));
    assert_eq!(app.ui_state().tabs.len(), 1, "tab is persisted in ui.json");
    let _ = app.update(Msg::Nav(NavMsg::Home));
    assert!(!app.ws.is_empty(), "terminals live in tabs");
    let _ = app.update(Msg::Pane(PaneMsg::Close(None)));
    assert!(!app.ws.is_empty(), "project tab remains open");
    let _ = app.update(Msg::Pane(PaneMsg::Close(None)));
    assert!(app.ws.is_empty());
}

#[test]
fn project_and_run_open_as_workspace_tabs() {
    let p = ProjectKey::local("/proj");
    let proj_tab = SessionKey::project(&p);
    let run_tab = SessionKey::run(&p, "ddce93d4");

    assert!(proj_tab.is_tool_tab());
    assert!(proj_tab.is_project());
    assert_eq!(proj_tab.project_key(), Some(p.clone()));
    assert!(run_tab.is_tool_tab());
    assert!(run_tab.is_run());
    assert_eq!(run_tab.run_key(), Some((p.clone(), "ddce93d4".into())));

    let mut app = App {
        restore: None,
        ..App::default()
    };
    app.layout.inspector_open = true;

    let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
        state("/proj", vec![]),
        true,
    )));
    assert_eq!(app.screen, Screen::Terminal);
    assert_eq!(app.ws.focused_key(), Some(&proj_tab));
    assert_eq!(app.current_project(), Some(p.clone()));
    // Project tab on Sessions keeps inspector visible.
    assert!(views::show_inspector(&app));
    app.set_project_tab(p.clone(), ProjectTab::Pipelines);
    assert!(!views::show_inspector(&app));

    let _ = app.update(Msg::View(ViewMsg::OpenRun(p.clone(), "ddce93d4".into())));
    assert_eq!(app.screen, Screen::Terminal);
    assert_eq!(app.ws.focused_key(), Some(&proj_tab));
    assert_eq!(app.project_tab_of(&p), ProjectTab::Pipelines);
    assert_eq!(app.runs.open_run_of(&p), Some("ddce93d4"));
    assert_eq!(app.current_project(), Some(p.clone()));
    assert!(!views::show_inspector(&app));

    // Background refresh keeps the inline run open inside the project tab.
    let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
        state("/proj", vec![]),
        false,
    )));
    assert_eq!(app.ws.focused_key(), Some(&proj_tab));
    assert_eq!(app.runs.open_run_of(&p), Some("ddce93d4"));

    // Explicit Back clears the inline run and returns to the Pipelines list.
    let _ = app.update(Msg::Run(RunMsg::Back {
        project: p.clone(),
        pipeline: "parallel-audit".into(),
    }));
    assert_eq!(app.ws.focused_key(), Some(&proj_tab));
    assert_eq!(app.runs.open_run_of(&p), None);

    // Switching project tabs also clears the inline run.
    let _ = app.update(Msg::View(ViewMsg::OpenRun(p.clone(), "ddce93d4".into())));
    assert_eq!(app.runs.open_run_of(&p), Some("ddce93d4"));
    let _ = app.update(Msg::View(ViewMsg::ProjectTab(ProjectTab::Pipelines)));
    assert_eq!(app.runs.open_run_of(&p), None);
}

#[test]
fn session_filter_switches_between_all_active_and_history() {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    assert_eq!(app.session_filter, SessionFilter::All);
    let _ = app.update(Msg::View(ViewMsg::SessionFilter(SessionFilter::Active)));
    assert_eq!(app.session_filter, SessionFilter::Active);
    let _ = app.update(Msg::View(ViewMsg::SessionFilter(SessionFilter::History)));
    assert_eq!(app.session_filter, SessionFilter::History);
    let _ = app.update(Msg::View(ViewMsg::SessionFilter(SessionFilter::All)));
    assert_eq!(app.session_filter, SessionFilter::All);
}

/// A push reloads only the open projects, so a tab of another project reads its own again.
#[test]
fn switching_to_a_tab_of_another_project_reloads_it() {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    for (path, id) in [("/a", "a1"), ("/b", "b1")] {
        let loaded = NavMsg::ProjectLoaded(state(path, vec![adhoc(id)]), false);
        let _ = app.update(Msg::Nav(loaded));
        let _ = app.update(Msg::Session(SessionMsg::OpenTerminal {
            project: ProjectKey::local(path),
            session: SessionKey::local(id),
        }));
    }
    assert_eq!(app.current_project(), Some(ProjectKey::local("/b")));
    let (pane, _) = app.ws.locate(&SessionKey::local("a1")).expect("a1 is open");
    let mut press = |i| app.update(Msg::Pane(PaneMsg::TabPress(pane, i))).units();
    let back = press(0);
    let same = press(0);
    assert_eq!(back, same + 1, "only the switch reloads the project");
}

#[test]
fn modals_open_and_close() {
    let mut app = App::default();
    let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
        state("/p", vec![adhoc("a1")]),
        true,
    )));
    let _ = app.update(Msg::Modal(ModalMsg::Pin {
        project: ProjectKey::local("/p"),
        session: SessionKey::local("a1"),
    }));
    assert!(matches!(app.modal, Some(modal::Kind::Pin { .. })));
    assert_eq!(
        app.fields.name, "a1",
        "the name is prefilled without the agent prefix"
    );
    // blank name keeps the modal open
    let _ = app.update(Msg::Session(SessionMsg::Pin {
        project: ProjectKey::local("/p"),
        session: SessionKey::local("a1"),
        name: "  ".into(),
    }));
    assert!(app.modal.is_some());
    let _ = app.update(Msg::Modal(ModalMsg::Delete {
        project: ProjectKey::local("/p"),
        session: SessionKey::local("a1"),
        name: "x".into(),
    }));
    assert!(matches!(app.modal, Some(modal::Kind::Delete { .. })));
    let _ = app.update(Msg::Modal(ModalMsg::Close));
    assert!(app.modal.is_none());
    // directory without .protoagent → init modal, name derived from folder
    let dir = std::env::temp_dir().join(format!("pa-ui-init-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let _ = app.update(Msg::Nav(NavMsg::OpenProject(ProjectKey::local(
        dir.to_string_lossy(),
    ))));
    assert!(matches!(app.modal, Some(modal::Kind::Init { .. })));
    assert!(app.fields.name.starts_with("pa-ui-init-"));
}

#[test]
fn delete_without_confirmation_skips_modal() {
    let project = ProjectKey::local("/p");
    let session = project.session("s1");

    // default (confirm_delete = true) opens the confirmation modal and closes row_menu
    let mut app = App::default();
    app.rail.row_menu = Some((session.clone(), app::MenuAt::Row));
    let _ = app.update(Msg::Modal(ModalMsg::Delete {
        project: project.clone(),
        session: session.clone(),
        name: "s1".into(),
    }));
    assert!(matches!(app.modal, Some(modal::Kind::Delete { .. })));
    assert!(app.rail.row_menu.is_none());

    // with confirm_delete = false, ModalMsg::Delete deletes directly without a modal
    let mut app = App::default();
    app.prefs.confirm_delete = false;
    app.rail.row_menu = Some((session.clone(), app::MenuAt::Row));
    app.selected = Some((project.clone(), session.clone()));
    app.ws.open(&project, &session, None);
    let _ = app.update(Msg::Modal(ModalMsg::Delete {
        project: project.clone(),
        session,
        name: "s1".into(),
    }));
    assert!(app.modal.is_none());
    assert!(app.rail.row_menu.is_none());
    assert!(app.selected.is_none());
    assert!(app.ws.is_empty());

    // DeleteConversation is unaffected by confirm_delete and still opens its confirmation modal
    let _ = app.update(Msg::Modal(ModalMsg::DeleteConversation {
        project,
        agent: "claude".into(),
        conversation: "c1".into(),
        title: "chat".into(),
    }));
    assert!(matches!(
        app.modal,
        Some(modal::Kind::DeleteConversation { .. })
    ));
}

#[test]
fn budget_apply_closes_modal() {
    let mut app = App {
        modal: Some(modal::Kind::Budget {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("s1"),
            agent: "claude".into(),
            peak_mb: 512,
            limit: None,
            high: "1024M".into(),
            max: "1280M".into(),
        }),
        ..Default::default()
    };
    let _ = app.update(Msg::Session(SessionMsg::BudgetApply {
        project: ProjectKey::local("/p"),
        agent: "claude".into(),
        high: "1024M".into(),
        max: "1280M".into(),
    }));
    assert!(app.modal.is_none());
}

#[test]
fn mouse_press_in_split_pane_switches_focus() {
    let mut app = App::default();
    let p = ProjectKey::local("/p");
    let s1 = SessionKey::local("a1");
    let s2 = SessionKey::local("a2");
    let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
        state("/p", vec![adhoc("a1"), adhoc("a2")]),
        false,
    )));
    let _ = app.update(Msg::Session(SessionMsg::OpenTerminal {
        project: p.clone(),
        session: s1.clone(),
    }));
    let left_pane = app.ws.focus_at().expect("left pane");
    let _ = app.ws.place(&p, &s2, left_pane, workspace::Zone::Right);
    assert_eq!(app.ws.focused_key(), Some(&s2));

    // Focus back on s1, then simulate a TUI mouse press on s2
    let _ = app.update(Msg::Term(TermMsg::Widget(s1.clone(), TermWidgetMsg::Focus)));
    assert_eq!(app.ws.focused_key(), Some(&s1));

    let _ = app.update(Msg::Term(TermMsg::Widget(
        s2.clone(),
        TermWidgetMsg::MousePress(b"\x1b[<0;1;1M".to_vec()),
    )));
    assert_eq!(app.ws.focused_key(), Some(&s2));
}

#[test]
fn auxiliary_window_stays_visible_and_ticks_files_when_main_is_home() {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    let main_id = iced::window::Id::unique();
    let aux_id = iced::window::Id::unique();
    app.os.main = Some(main_id);

    let p = ProjectKey::local("/p");
    let main_term = SessionKey::local("main-term");
    let aux_hidden = SessionKey::local("aux-hidden");
    let aux_term = SessionKey::local("aux-term");

    app.ws.open(&p, &main_term, None);
    app.ws
        .open(&p, &aux_hidden, Some(pane_grid::Axis::Vertical));
    app.ws.open(&p, &aux_term, None);

    let (aux_at, _) = app.ws.locate(&aux_term).expect("aux term open");
    let _ = app.window_opened_for_test(aux_id, aux_at);
    app.ws.adopt(
        workspace::Win::Os(aux_id),
        workspace::Group::new(SessionKey::files()),
    );

    app.screen = Screen::Home;
    app.sync_visible();

    assert!(
        app.ws.terms[&aux_term].shared.lock().unwrap().visible,
        "active terminal in auxiliary window stays visible when main is on Home"
    );
    assert!(
        !app.ws.terms[&main_term].shared.lock().unwrap().visible,
        "main window terminal is hidden when main is on Home"
    );
    assert!(
        !app.ws.terms[&aux_hidden].shared.lock().unwrap().visible,
        "inactive tab in auxiliary window is hidden"
    );
    assert!(app.files_shown());

    let _ = app.handle_daemon(DaemonMsg::Tick);
    assert_eq!(app.files.git_status_tick, 1);

    app.window_focused(aux_id);
    assert!(app.terminal_focused());
    assert_eq!(app.key_ctx(), crate::keys_table::Ctx::Terminal);

    app.window_focused(main_id);
    assert!(!app.terminal_focused());
    assert_eq!(app.key_ctx(), crate::keys_table::Ctx::Screen);

    let _ = app.window_close(aux_id);
    app.screen = Screen::Home;
    app.sync_visible();

    assert!(!app.ws.terms[&aux_term].shared.lock().unwrap().visible);
    assert!(!app.ws.terms[&main_term].shared.lock().unwrap().visible);
    assert!(!app.files_shown());

    let _ = app.handle_daemon(DaemonMsg::Tick);
    assert_eq!(app.files.git_status_tick, 1);
}

#[test]
fn close_others_and_close_group_prune_pr_viewer_open() {
    let mut app = App::default();
    let pk = ProjectKey::local("/p");
    let make_pr = |n: u64| {
        let key = crate::PrKey {
            node: NodeId::local(),
            owner: "o".into(),
            repo: "r".into(),
            number: n,
        };
        let url = format!("https://github.com/o/r/pull/{n}");
        (key.clone(), SessionKey::pr(&key), url)
    };
    let (k1, s1, u1) = make_pr(1);
    let (k2, s2, u2) = make_pr(2);
    let (k3, s3, u3) = make_pr(3);
    for (k, s, u) in [(&k1, &s1, &u1), (&k2, &s2, &u2), (&k3, &s3, &u3)] {
        app.pr_viewer.open.insert(
            k.clone(),
            app::PrTabState::new(k.clone(), u.clone(), None, String::new()),
        );
        app.ws.open(&pk, s, None);
    }
    let at = app.ws.locate(&s1).unwrap().0;
    let _ = app.handle_panes(PaneMsg::CloseOthers(at, 1));
    assert!(!app.pr_viewer.open.contains_key(&k1));
    assert!(app.pr_viewer.open.contains_key(&k2));
    assert!(!app.pr_viewer.open.contains_key(&k3));

    let at = app.ws.locate(&s2).unwrap().0;
    let _ = app.handle_panes(PaneMsg::CloseGroup(at));
    assert!(app.pr_viewer.open.is_empty());
}

#[test]
fn forget_removes_project_state_and_activity() {
    let mut app = App::default();
    let pk = ProjectKey::local("/forget-me");
    let sk = pk.session("a1");
    let cfg_key = SessionKey::config(&pk);
    app.states
        .insert(pk.clone(), state("/forget-me", vec![adhoc("a1")]));
    app.states_lru.push_back(pk.clone());
    app.config_of_mut(&pk).section = app::ConfigSection::Hooks;
    app.ws.open(&pk, &cfg_key, None);
    app.activity.insert(sk.clone(), ActivityFeed::OldDaemon);
    app.activity_lru.push_back(sk.clone());

    let _ = app.handle_nav(NavMsg::Forget(pk.clone()));
    assert!(!app.states.contains_key(&pk));
    assert!(!app.states_lru.contains(&pk));
    assert!(!app.configs.contains_key(&pk));
    assert!(app.ws.locate(&cfg_key).is_none());
    assert!(!app.activity.contains_key(&sk));
    assert!(!app.activity_lru.contains(&sk));
}

#[test]
fn config_tab_pins_project_state_against_lru_eviction() {
    let mut app = App::default();
    let p0 = ProjectKey::local("/pinned-config");
    app.states
        .insert(p0.clone(), state("/pinned-config", vec![]));
    app.states_lru.push_back(p0.clone());
    app.ws.open(&p0, &SessionKey::config(&p0), None);
    app.screen = Screen::Home;

    for i in 0..(app::STATES_MAX + 3) {
        let path = format!("/other-{i}");
        let _ = app.handle_nav(NavMsg::ProjectLoaded(state(&path, vec![]), false));
    }
    assert!(
        app.states.contains_key(&p0),
        "open :config: tab must pin its ProjectState against states_lru eviction"
    );
}

#[test]
fn node_removal_cleans_activity_and_pr_viewer() {
    let mut app = App::default();
    let node = NodeId::new("gone-box");
    app.nodes.insert(node.clone(), app::NodeView::default());
    let sk = SessionKey {
        node: node.clone(),
        id: "s1".into(),
    };
    let remote_proj = ProjectKey {
        node: node.clone(),
        path: "/remote/app".into(),
    };
    let remote_cfg = SessionKey::config(&remote_proj);
    let pr_key = crate::PrKey {
        node: node.clone(),
        owner: "o".into(),
        repo: "r".into(),
        number: 9,
    };
    app.config_of_mut(&remote_proj).section = app::ConfigSection::Hooks;
    app.ws.open(&remote_proj, &remote_cfg, None);
    app.activity.insert(sk.clone(), ActivityFeed::OldDaemon);
    app.activity_lru.push_back(sk.clone());
    app.pr_viewer.open.insert(
        pr_key.clone(),
        app::PrTabState::new(
            pr_key.clone(),
            "https://github.com/o/r/pull/9".into(),
            None,
            String::new(),
        ),
    );

    app.apply_fleet_sync(fleet::Sync {
        removed: vec![node],
        ..Default::default()
    });
    assert!(!app.activity.contains_key(&sk));
    assert!(app.activity_lru.is_empty());
    assert!(!app.pr_viewer.open.contains_key(&pr_key));
    assert!(!app.configs.contains_key(&remote_proj));
    assert!(app.ws.locate(&remote_cfg).is_none());
}

#[test]
fn fleet_tick_skips_recently_polled_remote_off_node_screen() {
    let mut app = App::default();
    let id = NodeId::new("remote-a");
    let node = protoagent_core::client::nodes::Node {
        id: id.to_string(),
        host: "example.invalid".into(),
        socket: "/s".into(),
        label: String::new(),
        icon: String::new(),
    };
    app.fl.fleet.nodes.push(fleet::Remote {
        node,
        state: protoagent_core::client::nodes::NodeState::Connected,
        latency_ms: 0,
        machine: None,
        seen: 0,
        busy: false,
        last_polled: Some(std::time::Instant::now()),
        last_machine_rev: None,
    });
    app.screen = Screen::Home;
    let t0 = app.fl.fleet.nodes[0].last_polled.unwrap();
    let _ = app.fleet_tick();
    assert_eq!(app.fl.fleet.nodes[0].last_polled.unwrap(), t0);

    app.screen = Screen::Node(id);
    let _ = app.fleet_tick();
    assert!(app.fl.fleet.nodes[0].busy);
}

#[test]
fn idle_remote_node_produces_no_steady_state_rpcs_on_ticks() {
    let mut app = App::default();
    let id = NodeId::new("remote-delta");
    let node = protoagent_core::client::nodes::Node {
        id: id.to_string(),
        host: "example.invalid".into(),
        socket: "/s".into(),
        label: String::new(),
        icon: String::new(),
    };
    app.fl.fleet.nodes.push(fleet::Remote {
        node,
        state: protoagent_core::client::nodes::NodeState::Connected,
        latency_ms: 0,
        machine: None,
        seen: 0,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    app.nodes.entry(id.clone()).or_default().ok = true;
    app.screen = Screen::Home;
    app.window_focused = true;

    let initial_revs = protoagent_protocol::WatchRevisions {
        projects_gen: Some(1),
        health_rev: Some(1),
        machine_rev: Some(1),
        github_rev: Some(1),
        linear_rev: Some(1),
    };
    let _ = app.handle_daemon(DaemonMsg::Revisions(id.clone(), initial_revs));
    let _ = app.fleet_tick();
    let _ = app.gh_poll();
    // Simulate initial responses finishing without keeping requests in flight.
    app.fl.fleet.nodes[0].busy = false;
    let _ = app.handle_gh(
        id.clone(),
        Ok(protoagent_core::github::View {
            problem: Some(protoagent_core::github::Problem::NoToken),
            ..Default::default()
        }),
    );
    let _ = app.handle_linear(id.clone(), Err("offline test".into()));

    // Across 30 ticks (2x SAFETY_TICKS = 60 simulated seconds), an idle remote node with
    // watch_delta revisions emits zero reload, fleet::poll, Github, or Linear RPCs.
    for _ in 0..(crate::app::SAFETY_TICKS * 2) {
        let _ = app.fleet_tick();
        let _ = app.gh_poll();
        assert!(!app.reload_due_nodes().contains(&id));
        assert!(!app.fl.fleet.nodes[0].busy, "unexpected fleet::poll RPC");
        assert!(!app.gh(&id).busy_for_test(), "unexpected Github RPC");
        assert!(
            !app.node(&id).linear.busy_for_test(),
            "unexpected Linear RPC"
        );
    }

    // Bumping revisions immediately re-triggers the corresponding polls.
    let bumped = protoagent_protocol::WatchRevisions {
        machine_rev: Some(2),
        github_rev: Some(2),
        ..initial_revs
    };
    let _ = app.handle_daemon(DaemonMsg::Revisions(id.clone(), bumped));
    assert!(
        app.gh(&id).busy_for_test(),
        "github_rev bump must trigger Github poll"
    );
    let _ = app.fleet_tick();
    assert!(
        app.fl.fleet.nodes[0].busy,
        "machine_rev bump must trigger fleet::poll"
    );
}

#[test]
fn sync_feed_views_propagates_resolved_agent_kind_to_stream() {
    let mut app = App::default();
    let pk = ProjectKey::local("/proj");
    let sk = pk.session("s-custom-agy");
    let mut state = ProjectState::default();
    state.set_sessions(&std::sync::Arc::new(vec![
        protoagent_protocol::SessionInfo {
            id: "s-custom-agy".into(),
            name: "s-custom-agy".into(),
            agent_kind: Some(protoagent_core::agent::AgentKind::Agy),
            ..Default::default()
        },
    ]));
    state.assignments = vec![Assignment {
        id: "s-custom-agy".into(),
        name: "work-1".into(),
        agent: "work".into(),
        workdir: "/proj".into(),
        headless: true,
        ..Default::default()
    }];
    app.states.insert(pk.clone(), state);
    app.ws.open(&pk, &sk, None);
    app.sync_feed_views();

    let feed = {
        let s = app.ws.terms[&sk].shared.lock().unwrap();
        assert_eq!(s.feed_view, Some(true));
        std::sync::Arc::clone(&s.feed)
    };
    assert_eq!(
        feed.lock().unwrap().kind(),
        Some(protoagent_core::agent::AgentKind::Agy)
    );
}

#[test]
fn palette_and_session_step_use_terminal_focused_for_aux_window() {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    let main_id = iced::window::Id::unique();
    let aux_id = iced::window::Id::unique();
    app.os.main = Some(main_id);

    let pk = ProjectKey::local("/p");
    let main_term = pk.session("main-t");
    let aux_term = pk.session("aux-t");
    app.ws.open(&pk, &main_term, None);
    app.ws.open(&pk, &aux_term, Some(pane_grid::Axis::Vertical));
    let (aux_at, _) = app.ws.locate(&aux_term).expect("aux term open");
    let _ = app.window_opened_for_test(aux_id, aux_at);

    app.screen = Screen::Home;
    app.window_focused(aux_id);
    assert!(app.terminal_focused());

    let palette_items = app.palette_items();
    assert!(
        palette_items
            .iter()
            .any(|it| it.label == "Split pane right"),
        "focused auxiliary terminal window exposes pane actions even when main is on Home"
    );

    let card = crate::data::HomeCard {
        path: "/p".into(),
        name: "p".into(),
        assignments: vec![
            Assignment {
                id: "main-t".into(),
                name: "Main".into(),
                agent: "shell".into(),
                workdir: "/p".into(),
                ..Default::default()
            },
            Assignment {
                id: "aux-t".into(),
                name: "Aux".into(),
                agent: "shell".into(),
                workdir: "/p".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    app.nodes.get_mut(&NodeId::local()).unwrap().home.cards = vec![card];
    app.selected = None;
    let _ = app.handle(Msg::Session(SessionMsg::Step(1)));
    assert_eq!(
        app.selected.as_ref().map(|(_, s)| s),
        Some(&main_term),
        "SessionMsg::Step cycles open panes in auxiliary window mode without selecting main Screen"
    );
    assert_eq!(app.screen, Screen::Home);
}

#[test]
fn set_color_closes_tab_menu() {
    let mut app = App::default();
    let p = ProjectKey::local("/p");
    let s = p.session("s1");
    app.ws.open(&p, &s, None);
    let (at, _) = app.ws.locate(&s).expect("session is open");
    let _ = app.handle(Msg::Pane(PaneMsg::TabMenu(Some((at, 0)))));
    assert_eq!(app.tab_drag.menu, Some((at, 0)));
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(s.clone(), Some(4))));
    assert_eq!(app.tab_color(&s), Some(4));
    assert!(app.tab_drag.menu.is_none());
    let _ = app.handle(Msg::Pane(PaneMsg::TabMenu(Some((at, 0)))));
    assert_eq!(app.tab_drag.menu, Some((at, 0)));
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(s.clone(), None)));
    assert_eq!(app.tab_color(&s), None);
    assert!(app.tab_drag.menu.is_none());
}

#[test]
fn tab_color_handles_tool_tabs_and_daemon_clear() {
    let mut app = App::default();
    let files = SessionKey::files();
    let pr = SessionKey::pr(&crate::ids::PrKey {
        node: NodeId::local(),
        owner: "o".into(),
        repo: "r".into(),
        number: 1,
    });
    for tool in [&files, &pr] {
        app.rail.tab_colors.insert(tool.clone(), 2);
        assert_eq!(app.tab_color(tool), None);
        app.rail.tab_colors.remove(tool);

        app.rail.row_menu = Some((tool.clone(), app::MenuAt::Rail));
        app.tab_drag.menu = Some((
            workspace::At {
                win: workspace::Win::Main,
                pane: iced::widget::pane_grid::State::new(()).1,
            },
            0,
        ));
        let _ = app.handle(Msg::Session(SessionMsg::SetColor(tool.clone(), Some(2))));
        assert!(!app.rail.tab_colors.contains_key(tool));
        assert!(app.rail.row_menu.is_none());
        assert!(app.tab_drag.menu.is_none());
    }

    let s1 = SessionKey::local("s1");
    let _ = app.handle_daemon(DaemonMsg::Sessions(
        NodeId::local(),
        Some(vec![protoagent_protocol::SessionInfo {
            name: "s1".into(),
            assignment_id: Some("s1".into()),
            color: Some(3),
            ..Default::default()
        }]),
    ));
    assert_eq!(app.tab_color(&s1), Some(3));

    // clearing hides daemon's stale colour immediately until watch confirms color: None
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(s1.clone(), None)));
    assert_eq!(app.tab_color(&s1), None);
    assert!(app.rail.tab_colors_cleared.contains_key(&s1));

    // re-picking clears the tombstone and overrides immediately
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(s1.clone(), Some(5))));
    assert_eq!(app.tab_color(&s1), Some(5));
    assert!(!app.rail.tab_colors_cleared.contains_key(&s1));

    // clear again and verify daemon watch confirmation removes the tombstone
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(s1.clone(), None)));
    assert_eq!(app.tab_color(&s1), None);
    assert!(app.rail.tab_colors_cleared.contains_key(&s1));
    let _ = app.handle_daemon(DaemonMsg::Sessions(
        NodeId::local(),
        Some(vec![protoagent_protocol::SessionInfo {
            name: "s1".into(),
            assignment_id: Some("s1".into()),
            color: None,
            ..Default::default()
        }]),
    ));
    assert_eq!(app.tab_color(&s1), None);
    assert!(app.rail.tab_colors_cleared.is_empty());
}

#[test]
fn tab_colors_are_scoped_per_node_and_color_saved_does_not_flicker() {
    let mut app = App::default();
    let remote = NodeId::new("box");
    app.nodes.insert(remote.clone(), app::NodeView::default());
    let local_s = SessionKey::local("s1");
    let remote_s = SessionKey {
        node: remote.clone(),
        id: "s1".into(),
    };

    // Equal session ids on distinct nodes stay isolated.
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(local_s.clone(), Some(1))));
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(
        remote_s.clone(),
        Some(4),
    )));
    assert_eq!(app.tab_color(&local_s), Some(1));
    assert_eq!(app.tab_color(&remote_s), Some(4));

    // Seed daemon state with the old colour on `local_s`.
    let _ = app.handle_daemon(DaemonMsg::Sessions(
        NodeId::local(),
        Some(vec![protoagent_protocol::SessionInfo {
            name: "s1".into(),
            assignment_id: Some("s1".into()),
            color: Some(2),
            ..Default::default()
        }]),
    ));
    // Re-pick 1 -> 5: ColorSaved(5) arriving before the watch update must NOT flicker back to 2.
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(local_s.clone(), Some(5))));
    let _ = app.handle(Msg::Session(SessionMsg::ColorSaved(
        local_s.clone(),
        Some(5),
    )));
    assert_eq!(app.tab_color(&local_s), Some(5));
    assert_eq!(app.rail.tab_colors.get(&local_s).copied(), Some(5));

    // Stale watch update with old colour 2 does not clear the newer pick 5.
    let _ = app.handle_daemon(DaemonMsg::Sessions(
        NodeId::local(),
        Some(vec![protoagent_protocol::SessionInfo {
            name: "s1".into(),
            assignment_id: Some("s1".into()),
            color: Some(2),
            ..Default::default()
        }]),
    ));
    assert_eq!(app.tab_color(&local_s), Some(5));
    assert_eq!(app.rail.tab_colors.get(&local_s).copied(), Some(5));

    // Confirmed watch update drops the local override seamlessly.
    let _ = app.handle_daemon(DaemonMsg::Sessions(
        NodeId::local(),
        Some(vec![protoagent_protocol::SessionInfo {
            name: "s1".into(),
            assignment_id: Some("s1".into()),
            color: Some(5),
            ..Default::default()
        }]),
    ));
    assert_eq!(app.tab_color(&local_s), Some(5));
    assert!(!app.rail.tab_colors.contains_key(&local_s));
    assert_eq!(app.tab_color(&remote_s), Some(4));

    // Persisting ui.json keeps only local entries keyed by bare id.
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(local_s.clone(), Some(3))));
    let saved = app.ui_state();
    assert_eq!(saved.tab_colors.get("s1").copied(), Some(3));
    assert_eq!(saved.tab_colors.len(), 1);
    let restored = App::from_ui(saved);
    assert_eq!(restored.tab_color(&local_s), Some(3));
    assert_eq!(restored.tab_color(&remote_s), None);

    // Rapid None -> Some(5) -> None: clearing an in-flight pick tombstones it so a delayed
    // watch delivering Some(5) does not resurrect it.
    let s2 = SessionKey::local("s2");
    let _ = app.handle_daemon(DaemonMsg::Sessions(
        NodeId::local(),
        Some(vec![protoagent_protocol::SessionInfo {
            name: "s2".into(),
            assignment_id: Some("s2".into()),
            color: None,
            ..Default::default()
        }]),
    ));
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(s2.clone(), Some(5))));
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(s2.clone(), None)));
    assert_eq!(app.rail.tab_colors_cleared.get(&s2), Some(&false));
    // Pre-RPC watch still reporting None must NOT clear the tombstone early.
    let _ = app.handle_daemon(DaemonMsg::Sessions(
        NodeId::local(),
        Some(vec![protoagent_protocol::SessionInfo {
            name: "s2".into(),
            assignment_id: Some("s2".into()),
            color: None,
            ..Default::default()
        }]),
    ));
    assert_eq!(app.rail.tab_colors_cleared.get(&s2), Some(&false));
    // Delayed watch from the first RPC (Some(5)) stays masked.
    let _ = app.handle_daemon(DaemonMsg::Sessions(
        NodeId::local(),
        Some(vec![protoagent_protocol::SessionInfo {
            name: "s2".into(),
            assignment_id: Some("s2".into()),
            color: Some(5),
            ..Default::default()
        }]),
    ));
    assert_eq!(app.tab_color(&s2), None);
    assert_eq!(app.rail.tab_colors_cleared.get(&s2), Some(&false));
    // Clear RPC finishes while watch still shows Some(5): arms tombstone for cleanup.
    let _ = app.handle(Msg::Session(SessionMsg::ColorSaved(s2.clone(), None)));
    assert_eq!(app.rail.tab_colors_cleared.get(&s2), Some(&true));
    let _ = app.handle_daemon(DaemonMsg::Sessions(
        NodeId::local(),
        Some(vec![protoagent_protocol::SessionInfo {
            name: "s2".into(),
            assignment_id: Some("s2".into()),
            color: None,
            ..Default::default()
        }]),
    ));
    assert_eq!(app.tab_color(&s2), None);
    assert!(!app.rail.tab_colors_cleared.contains_key(&s2));

    // Delete prunes colour state for the deleted session.
    let _ = app.handle(Msg::Session(SessionMsg::SetColor(s2.clone(), Some(2))));
    assert!(app.rail.tab_colors.contains_key(&s2));
    let _ = app.handle(Msg::Session(SessionMsg::Delete {
        project: ProjectKey::local("/p"),
        session: s2.clone(),
    }));
    assert!(!app.rail.tab_colors.contains_key(&s2));
    assert!(!app.rail.tab_colors_cleared.contains_key(&s2));
}

#[test]
fn per_window_and_per_tab_zoom_clamp_and_reset() {
    let mut app = App::default();
    let base_scale = app.prefs.scale;
    let main_win = workspace::Win::Main;
    let aux_win = workspace::Win::Os(iced::window::Id::unique());

    // Per-window scale is independent, clamped to 0.8..=2.0, and cleared at prefs.scale.
    app.zoom_window(main_win, 2);
    assert!((app.window_scale(main_win) - (base_scale + 0.20)).abs() < 1e-6);
    assert!((app.window_scale(aux_win) - base_scale).abs() < 1e-6);
    app.zoom_window(main_win, 50);
    assert!((app.window_scale(main_win) - 2.0).abs() < 1e-6);
    app.zoom_window(aux_win, -50);
    assert!((app.window_scale(aux_win) - 0.8).abs() < 1e-6);
    app.reset_window_zoom(main_win);
    assert!(!app.window_scales.contains_key(&main_win));
    assert!((app.window_scale(main_win) - base_scale).abs() < 1e-6);

    // Per-tab feed font is independent, clamped to 11..=22, and cleared at prefs.feed_font.
    let s1 = SessionKey::local("s1");
    let s2 = SessionKey::local("s2");
    let base_feed = app.prefs.feed_font;
    app.zoom_feed(&s1, 2);
    assert_eq!(app.tab_feed_font(&s1), (base_feed + 2.0).clamp(11.0, 22.0));
    assert_eq!(app.tab_feed_font(&s2), base_feed);
    app.zoom_feed(&s1, 50);
    assert_eq!(app.tab_feed_font(&s1), 22.0);
    app.zoom_feed(&s1, -50);
    assert_eq!(app.tab_feed_font(&s1), 11.0);
    app.reset_feed_zoom(&s1);
    assert!(!app.tab_feed_fonts.contains_key(&s1));
    assert_eq!(app.tab_feed_font(&s1), base_feed);

    // Per-tab terminal font is independent and clears back to the global default.
    let t1 = workspace::TermScreen::new(ProjectKey::local("/p"), s1.clone());
    let t2 = workspace::TermScreen::new(ProjectKey::local("/p"), s2.clone());
    let base_term = app.prefs.term_font;
    // Pin t1 so parallel tests updating global `FONT_BITS` cannot shift its starting size.
    t1.shared.lock().unwrap().set_font_override(Some(base_term));
    app.ws.terms.insert(s1.clone(), t1);
    app.ws.terms.insert(s2.clone(), t2);
    app.zoom_term(&s1, 2);
    assert_eq!(
        app.ws.terms[&s1].shared.lock().unwrap().font_size(),
        termw::font_clamp(base_term + 2.0)
    );
    assert_eq!(
        app.ws.terms[&s2].shared.lock().unwrap().font_size(),
        termw::font_size()
    );
    app.reset_term_zoom(&s1);
    let s1_after = app.ws.terms[&s1].shared.lock().unwrap().font_size();
    let s2_after = app.ws.terms[&s2].shared.lock().unwrap().font_size();
    assert_eq!(s1_after, s2_after);
}

#[test]
fn pr_viewer_tab_zoom_scales_only_focused_pr_tab() {
    let mut app = App {
        screen: Screen::Terminal,
        ..Default::default()
    };
    let base_scale = app.prefs.scale;
    let pr1 = PrKey {
        node: NodeId::local(),
        owner: "o".into(),
        repo: "r".into(),
        number: 1,
    };
    let pr2 = PrKey {
        node: NodeId::local(),
        owner: "o".into(),
        repo: "r".into(),
        number: 2,
    };
    app.ws.adopt(
        workspace::Win::Main,
        workspace::Group::new(SessionKey::pr(&pr1)),
    );

    // Zooming while focused on PR #1 zooms only PR #1, not PR #2 or the OS window.
    app.zoom_in_window(workspace::Win::Main, 2);
    assert!((app.tab_pr_zoom(&pr1) - 1.2).abs() < 1e-6);
    assert!((app.tab_pr_zoom(&pr2) - 1.0).abs() < 1e-6);
    assert!((app.window_scale(workspace::Win::Main) - base_scale).abs() < 1e-6);

    // Clamps to 0.8..=1.8 so stepping back by 0.10 always lands cleanly on 1.0.
    app.zoom_in_window(workspace::Win::Main, 50);
    assert!((app.tab_pr_zoom(&pr1) - 1.8).abs() < 1e-6);
    app.zoom_in_window(workspace::Win::Main, -50);
    assert!((app.tab_pr_zoom(&pr1) - 0.8).abs() < 1e-6);
    app.zoom_in_window(workspace::Win::Main, 2);
    assert!(!app.tab_pr_zooms.contains_key(&pr1));
    assert!((app.tab_pr_zoom(&pr1) - 1.0).abs() < 1e-6);

    // Resetting clears the override cleanly.
    app.zoom_in_window(workspace::Win::Main, 3);
    app.reset_zoom_in_window(workspace::Win::Main);
    assert!(!app.tab_pr_zooms.contains_key(&pr1));
    assert!((app.tab_pr_zoom(&pr1) - 1.0).abs() < 1e-6);
}

#[test]
fn zoom_wheel_accumulates_trackpad_pixels_and_resets_on_mod_release() {
    let mut app = App::default();
    let win_id = iced::window::Id::unique();
    app.os.main = Some(win_id);
    let base_scale = app.window_scale(workspace::Win::Main);

    let zoom_mod = app.keys.map.mouse_mods();
    let _ = app.handle_view(ViewMsg::ModifiersChanged(zoom_mod));
    assert!(app.keys.zoom_mod_held);

    // 4 × 10 px = 40 px (< ZOOM_WHEEL_PX = 48 px): no zoom yet.
    for _ in 0..4 {
        let _ = app.handle_window(WindowMsg::ZoomWheel(
            win_id,
            iced::mouse::ScrollDelta::Pixels { x: 0.0, y: 10.0 },
        ));
    }
    assert!((app.window_scale(workspace::Win::Main) - base_scale).abs() < 1e-6);

    // 5th 10 px event reaches 50 px: zooms exactly one step.
    let _ = app.handle_window(WindowMsg::ZoomWheel(
        win_id,
        iced::mouse::ScrollDelta::Pixels { x: 0.0, y: 10.0 },
    ));
    let zoomed = app.window_scale(workspace::Win::Main);
    assert!(zoomed > base_scale, "expected zoom in, got {zoomed}");
    let one_step = zoomed - base_scale;

    // Partial pixels (30 px) are discarded when releasing the zoom modifier.
    let _ = app.handle_window(WindowMsg::ZoomWheel(
        win_id,
        iced::mouse::ScrollDelta::Pixels { x: 0.0, y: 30.0 },
    ));
    let _ = app.handle_view(ViewMsg::ModifiersChanged(keyboard::Modifiers::empty()));
    assert!(!app.keys.zoom_mod_held);
    let _ = app.handle_view(ViewMsg::ModifiersChanged(zoom_mod));
    let _ = app.handle_window(WindowMsg::ZoomWheel(
        win_id,
        iced::mouse::ScrollDelta::Pixels { x: 0.0, y: 20.0 },
    ));
    assert!(
        (app.window_scale(workspace::Win::Main) - zoomed).abs() < 1e-6,
        "stale partial pixel delta should have been cleared on mod release"
    );

    // Discrete wheel notch (even gentle 0.1) zooms immediately by 1 step.
    let _ = app.handle_window(WindowMsg::ZoomWheel(
        win_id,
        iced::mouse::ScrollDelta::Lines { x: 0.0, y: 0.1 },
    ));
    let after_line = app.window_scale(workspace::Win::Main);
    assert!((after_line - (zoomed + one_step)).abs() < 1e-5);

    // Losing window focus discards partial pixel accumulation.
    let _ = app.handle_window(WindowMsg::ZoomWheel(
        win_id,
        iced::mouse::ScrollDelta::Pixels { x: 0.0, y: 30.0 },
    ));
    let _ = app.handle_view(ViewMsg::WindowFocused(false));
    let _ = app.handle_window(WindowMsg::ZoomWheel(
        win_id,
        iced::mouse::ScrollDelta::Pixels { x: 0.0, y: 20.0 },
    ));
    assert!(
        (app.window_scale(workspace::Win::Main) - after_line).abs() < 1e-6,
        "stale partial pixel delta should have been cleared on focus loss"
    );

    // Switching target OS windows discards partial pixel accumulation.
    let other_win_id = iced::window::Id::unique();
    let other_base = app.window_scale(workspace::Win::Os(other_win_id));
    let _ = app.handle_window(WindowMsg::ZoomWheel(
        win_id,
        iced::mouse::ScrollDelta::Pixels { x: 0.0, y: 30.0 },
    ));
    let _ = app.handle_window(WindowMsg::ZoomWheel(
        other_win_id,
        iced::mouse::ScrollDelta::Pixels { x: 0.0, y: 20.0 },
    ));
    assert!(
        (app.window_scale(workspace::Win::Os(other_win_id)) - other_base).abs() < 1e-6,
        "stale partial pixel delta from another window should have been cleared"
    );
}
