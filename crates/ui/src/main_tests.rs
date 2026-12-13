#[cfg(test)]
mod tests {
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

    /// An unfocused window runs one Tick in `BG_TICKS`; focus does not reset the timer (#224).
    #[test]
    fn unfocused_window_skips_most_ticks() {
        let mut app = App::default();
        let _ = app.update(Msg::View(ViewMsg::WindowFocused(false)));
        let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
        for _ in 1..BG_TICKS {
            let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
        }
        assert_ne!(
            app.saved,
            app.ui_state(),
            "skipped Ticks do not write ui.json"
        );
        let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
        assert_eq!(app.saved, app.ui_state(), "the BG_TICKS-th runs");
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
        let cases: [(PrefMsg, Change); 13] = [
            (PrefMsg::SetScale(1.3), |p| p.scale = 1.3),
            (PrefMsg::SetTermFont(font), |p| {
                p.term_font = persist::default_term_font() + 2.0
            }),
            (PrefMsg::SetCtrlScroll(50), |p| p.ctrl_scroll = 50),
            (PrefMsg::ToggleDensity, |p| p.density = p.density.toggle()),
            (PrefMsg::ToggleNotify, |p| p.notify = !p.notify),
            (PrefMsg::ToggleOptionMeta, |p| {
                p.option_as_meta = !p.option_as_meta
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
        let _ = app.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
        // opening again keeps the section and the screen to return to
        let _ = app.update(Msg::Modal(ModalMsg::OpenSettings));
        assert_eq!(app.screen, Screen::Settings(SettingsPage::Shortcuts));
        assert_eq!(
            app.ui_state().screen,
            SavedScreen::Project { path: "/p".into() },
            "ui.json keeps the screen under Settings"
        );
        let _ = app.update(Msg::Modal(ModalMsg::CloseSettings));
        assert_eq!(app.screen, Screen::Project(ProjectKey::local("/p")));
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
        assert_eq!(app.screen, Screen::Project(ProjectKey::local("/p")));
        // фоновое обновление не уводит с экрана
        let _ = app.update(Msg::Nav(NavMsg::Home));
        let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
            state("/p", vec![adhoc("a1")]),
            false,
        )));
        assert_eq!(app.screen, Screen::Home);
        let _ = app.update(Msg::Session(SessionMsg::OpenTerminal {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("a1"),
        }));
        assert_eq!(app.screen, Screen::Terminal);
        assert_eq!(app.current_project(), Some(ProjectKey::local("/p")));
        assert_eq!(app.inspected().map(|(_, a)| a.id.as_str()), Some("a1"));
        assert_eq!(
            app.ui_state().tabs.len(),
            1,
            "вкладка сохраняется в ui.json"
        );
        let _ = app.update(Msg::Nav(NavMsg::Home));
        assert!(!app.ws.is_empty(), "терминалы живут во вкладках");
        let _ = app.update(Msg::Pane(PaneMsg::Close(None)));
        assert!(app.ws.is_empty());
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
        // пустое имя — модалка остаётся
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
        // папка без .protoagent → модалка инициализации, имя из папки
        let dir = std::env::temp_dir().join(format!("pa-ui-init-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = app.update(Msg::Nav(NavMsg::OpenProject(ProjectKey::local(
            dir.to_string_lossy(),
        ))));
        assert!(matches!(app.modal, Some(modal::Kind::Init { .. })));
        assert!(app.fields.name.starts_with("pa-ui-init-"));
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
}

#[cfg(test)]
mod view_bench {
    use super::super::*;
    use crate::data::{HomeCard, UiArtifact};

    /// One project with `n` sessions and `per` PR artifacts each, its screen open.
    fn big(n: usize, per: usize) -> App {
        let ids: Vec<String> = (0..n).map(|i| format!("s{i}")).collect();
        let assignments: Vec<Assignment> = ids
            .iter()
            .map(|id| Assignment {
                id: id.clone(),
                name: id.clone(),
                agent: "claude".into(),
                branch: format!("b-{id}"),
                ..Default::default()
            })
            .collect();
        let artifacts = (ids.iter())
            .flat_map(|id| {
                (0..per).map(move |j| UiArtifact {
                    assign: id.clone(),
                    kind: if j % 2 == 0 { "pr" } else { "link" }.into(),
                    url: format!("https://github.com/o/r/pull/{j}"),
                    ..Default::default()
                })
            })
            .collect();
        let mut app = App::default();
        let key = ProjectKey::local("/p");
        app.local_node().home.cards = vec![HomeCard {
            path: "/p".into(),
            assignments: assignments.clone(),
            ..Default::default()
        }];
        let mut state = ProjectState {
            path: "/p".into(),
            assignments,
            ..Default::default()
        };
        state.set_artifacts(artifacts);
        app.states.insert(key.clone(), state);
        app.screen = Screen::Project(key);
        app
    }

    /// `cargo test --release -p protoagent-ui --bin protoagent-ui view_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "timing"]
    fn view_cost() {
        for (n, per) in [(20, 10), (60, 25), (150, 40)] {
            let app = big(n, per);
            let time = |what: &str, f: &dyn Fn()| {
                f();
                let t = std::time::Instant::now();
                for _ in 0..50 {
                    f();
                }
                eprintln!(
                    "{n:>4} sessions × {per:>2} artifacts  {what:<10} {:?}",
                    t.elapsed() / 50
                );
            };
            time("view", &|| drop(app.view()));
            time("rail", &|| drop(app.rail_cards()));
            let node = NodeId::local();
            let a = &app.states[&ProjectKey::local("/p")].assignments;
            time("own_pr×n", &|| {
                for x in a {
                    std::hint::black_box(app.own_pr(&node, x));
                }
            });
        }
    }
}

/// Golden screenshots of real screens: no daemon, no window. Renders on tiny-skia so the
/// image does not depend on the GPU. A changed screen fails; the fresh render is left in
/// `target/ui-snapshots/` to look at. To accept it, delete the baseline in
/// `tests/snapshots/` and rerun.
///
/// Data: `tests/fixtures/live.json`, a recording of a real daemon's answers, fed through the
/// same handlers the app uses. Re-record with
/// `cargo test -p protoagent-ui --bin protoagent-ui record_live -- --ignored`.
#[cfg(test)]
mod snapshots {
    use super::super::*;
    use protoagent_core::client::daemon as client;
    use protoagent_protocol::{GithubHead, Request};
    use std::path::{Path, PathBuf};

    /// What the UI got from the daemon, as the wire carried it.
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Live {
        /// unix seconds of the recording: the tests' "now", so ages do not drift
        now: i64,
        health: Option<protoagent_protocol::Health>,
        projects: Vec<protoagent_core::project::ProjectSummary>,
        snapshots: Vec<protoagent_core::project::ProjectSnapshot>,
        sessions: Vec<protoagent_protocol::SessionInfo>,
        github: protoagent_core::github::View,
        #[serde(default)]
        linear: protoagent_core::linear::View,
    }

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/live.json")
    }

    fn data<T: serde::de::DeserializeOwned>(
        c: &mut protoagent_protocol::client::Connection,
        r: &Request,
    ) -> Option<T> {
        (c.call(r).ok())
            .and_then(|r| r.data)
            .and_then(|d| serde_json::from_value(d).ok())
    }

    #[test]
    #[ignore = "records the live daemon into tests/fixtures/live.json"]
    fn record_live() {
        let mut c = Daemon::local().connect().expect("the local daemon is up");
        let health = data(&mut c, &Request::Health);
        let sessions = data(&mut c, &Request::List).unwrap_or_default();
        let projects = client::projects(&mut c).expect("projects");
        let snapshots: Vec<_> = (projects.iter())
            .map(|p| client::project(&mut c, &p.path, false, false).expect("project"))
            .collect();
        let heads: Vec<GithubHead> = (snapshots.iter())
            .flat_map(|s| &s.assignments)
            .filter(|a| !a.branch.is_empty())
            .map(|a| GithubHead {
                cwd: a.cwd().to_string(),
                branch: a.branch.clone(),
            })
            .collect();
        let urls: Vec<String> = (snapshots.iter())
            .flat_map(|s| &s.artifacts)
            .filter(|x| x.kind == "pr" || x.kind == "issue")
            .map(|x| x.url.clone())
            .collect();
        // the daemon fetches in the background: ask until the answer stops growing
        let mut github = protoagent_core::github::View::default();
        for _ in 0..10 {
            let v = client::github(&mut c, urls.clone(), heads.clone(), true).expect("github");
            let done = !github.entries.is_empty() && v.entries.len() == github.entries.len();
            github = v;
            if done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        let items: Vec<protoagent_protocol::LinearItem> = (snapshots.iter())
            .flat_map(|s| s.artifacts.iter().map(move |x| (&s.path, x)))
            .filter(|(_, x)| protoagent_core::linear::issue_id(&x.url).is_some())
            .map(|(dir, x)| protoagent_protocol::LinearItem {
                dir: dir.clone(),
                url: x.url.clone(),
            })
            .collect();
        // the node fetches what is due before it answers
        let linear = client::linear(&mut c, items).expect("linear");
        let live = Live {
            now: crate::data::now_secs(),
            health,
            projects,
            snapshots,
            sessions,
            github,
            linear,
        };
        let json = serde_json::to_string_pretty(&live).expect("fixture serializes");
        std::fs::create_dir_all(fixture().parent().expect("has a parent")).expect("mkdir");
        std::fs::write(fixture(), json).expect("fixture is written");
    }

    /// The app as it was when the fixture was recorded, on `screen`.
    fn live(screen: Screen) -> App {
        let text = std::fs::read_to_string(fixture()).expect("tests/fixtures/live.json exists");
        let live: Live = serde_json::from_str(&text).expect("fixture parses");
        data::NOW.with(|n| n.set(Some(live.now)));
        let node = NodeId::local();
        let mut app = App::default();
        let cards = (live.projects.into_iter())
            .map(|p| data::card(&node, p, &live.sessions))
            .collect();
        let home = data::HomeData {
            cards,
            daemon_ok: true,
            health: live.health,
            ..Default::default()
        };
        let _ = app.handle_daemon(app::DaemonMsg::HomeLoaded(node.clone(), home));
        for snap in live.snapshots {
            let st = data::state_from(&node, snap, false);
            app.states.insert(st.key(), st);
        }
        let _ = app.handle_daemon(app::DaemonMsg::Sessions(node.clone(), Some(live.sessions)));
        let _ = app.handle_gh(node.clone(), Ok(live.github));
        let _ = app.handle_linear(node, Ok(live.linear));
        app.screen = screen;
        app
    }

    fn check(name: &str, app: &App) {
        check_el(name, (1440.0, 900.0), app.view());
    }

    fn check_el(name: &str, size: (f32, f32), el: iced::Element<'_, Msg>) {
        std::env::set_var("ICED_TEST_BACKEND", "tiny-skia");
        let settings = iced::Settings {
            fonts: vec![
                theme::FONT_REGULAR.into(),
                theme::FONT_MONO_BOLD.into(),
                theme::FONT_ITALIC.into(),
                theme::FONTS_SANS[0].into(),
                theme::FONTS_SANS[1].into(),
            ],
            default_font: theme::SANS,
            ..Default::default()
        };
        let mut ui = iced_test::Simulator::with_size(settings, size, el);
        let shot = ui.snapshot(&iced::Theme::Dark).expect("snapshot renders");
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        // always write the current render for review; matches_image creates a missing file
        let fresh = root.join("../../target/ui-snapshots").join(name);
        let _ = std::fs::remove_file(fresh.with_file_name(format!("{name}-tiny-skia.png")));
        shot.matches_image(&fresh).expect("fresh render is written");
        let ok = shot
            .matches_image(root.join("tests/snapshots").join(name))
            .expect("baseline is readable");
        assert!(
            ok,
            "{name} changed: see target/ui-snapshots/{name}-tiny-skia.png"
        );
    }

    /// The recorded session with the most PR artifacts, and its project.
    fn busiest(app: &App) -> (ProjectKey, SessionKey) {
        let prs = |st: &ProjectState, id: &str| {
            (st.artifacts_by_assign.get(id).into_iter().flatten())
                .filter(|&&i| st.artifacts[i].kind == "pr")
                .count()
        };
        let (st, a) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .max_by_key(|(st, a)| (prs(st, &a.id), a.id.clone()))
            .expect("the fixture has a session");
        (st.key(), SessionKey::local(a.id.clone()))
    }

    /// The terminal pane's header alone: the grid is a wgpu shader the snapshots cannot draw.
    #[test]
    fn pane_head() {
        let mut app = live(Screen::Terminal);
        let (p, s) = busiest(&app);
        let mut t = workspace::TermScreen::new(p, s.clone());
        t.conn = termworker::Conn::Connected;
        app.ws.terms.insert(s.clone(), t);
        check_el(
            "pane-head",
            (1000.0, 44.0),
            views::terminal::pane_head(&app, &s),
        );
    }

    /// A headless Claude session's feed: the recorded sessions of `core`'s feed fixture, then
    /// a user message asked to undo its files, a Markdown reply, an Edit with its diff, a question still waiting for its answer, the
    /// reply being written and a queued message.
    #[test]
    fn feed_pane() {
        let t = workspace::TermScreen::new(ProjectKey::local("/p"), SessionKey::local("s1"));
        let edit = r###"{"type":"system","subtype":"init","model":"claude-sonnet-5-5","permissionMode":"default"}
{"type":"user","uuid":"u1","message":{"role":"user","content":"Show the last commit."}}
{"type":"result","subtype":"success","total_cost_usd":0.01,"usage":{"input_tokens":2,"cache_read_input_tokens":17000,"cache_creation_input_tokens":800},"modelUsage":{"claude-sonnet-5-5":{"contextWindow":1000000}}}
{"type":"assistant","message":{"content":[{"type":"text","text":"## Last commit\n\nThe version is bumped in `Cargo.toml`, see **36e772a**:\n\n```diff\n@@ -1,2 +1,2 @@\n [workspace.package]\n-version = \"0.5.4\"\n+version = \"0.5.5\"\n```\n\n- `Cargo.lock` changes the same way\n- nothing else is *touched*\n\n> Untracked files are not in `git diff`."}]}}
{"type":"user","uuid":"u2","message":{"role":"user","content":"Apply it."}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t9","name":"Edit","input":{"file_path":"/work/src/main.rs","old_string":"fn main() {}","new_string":"fn main() {\n    println!(\"hi\");\n}"}}]}}
{"type":"control_request","request_id":"r9","request":{"subtype":"can_use_tool","tool_name":"Edit","tool_use_id":"t9","input":{"file_path":"/work/src/main.rs","old_string":"fn main() {}","new_string":"fn main() {\n    println!(\"hi\");\n}"},"permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}]}}
{"type":"control_request","request_id":"r10","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"t10","input":{"questions":[{"question":"Which test runner?","header":"Runner","multiSelect":false,"options":[{"label":"cargo test","description":"std"},{"label":"nextest","description":"faster"}]}]}}}
"###;
        let fixture = include_str!("../../core/tests/fixtures/feed.jsonl");
        protoagent_ui_lib::termw::feed_chunks(&t.shared, fixture.as_bytes());
        protoagent_ui_lib::termw::feed_chunks(&t.shared, edit.as_bytes());
        let writing = r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Applying the edit once you"}}}
"#;
        protoagent_ui_lib::termw::feed_chunks(&t.shared, writing.as_bytes());
        let mut t = t;
        t.queued.push(("Then run the tests.".into(), usize::MAX));
        t.rewind = Some((
            "u1".into(),
            Some(
                serde_json::json!({"canRewind": true, "filesChanged": ["/work/Cargo.toml"],
                "insertions": 1, "deletions": 1}),
            ),
        ));
        t.editing.insert(
            "r9".into(),
            iced::widget::text_editor::Content::with_text(
                "fn main() {\n    println!(\"hello\");\n}",
            ),
        );
        t.picks.insert(
            "r10".into(),
            [(
                "Which test runner?".to_string(),
                vec!["nextest".to_string()],
            )]
            .into(),
        );
        check_el(
            "feed-pane",
            (900.0, 1400.0),
            views::feed::feed_pane(&t, true, protoagent_core::agent::AgentKind::Claude.caps()),
        );
    }

    /// The rail's session menu: Open to the right / below on top.
    #[test]
    fn rail_menu() {
        let mut app = live(Screen::Home);
        let (_, s) = busiest(&app);
        app.rail.row_menu = Some((s, app::MenuAt::Rail));
        check("rail-menu", &app);
    }

    /// Two sessions side by side: the second opened beside the first.
    #[test]
    fn terminal_split() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let others: Vec<SessionKey> = (app.states[&p].assignments.iter())
            .map(|a| p.session(&a.id))
            .filter(|k| *k != s)
            .take(3)
            .collect();
        assert_eq!(others.len(), 3, "the busiest project has four sessions");
        // left group: three tabs, the first shown; right group: one
        for k in [&s, &others[0], &others[1]] {
            let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
                project: p.clone(),
                session: k.clone(),
            }));
        }
        let (pane, _) = app.ws.locate(&s).expect("s is open");
        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 0)));
        let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
            project: p,
            session: others[2].clone(),
            axis: pane_grid::Axis::Vertical,
        }));
        for t in app.ws.terms.values_mut() {
            t.conn = termworker::Conn::Connected;
        }
        check("terminal-split", &app);
    }

    /// A tab dragged over the right group's bottom edge: the half it will take is shaded.
    #[test]
    fn terminal_drop() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let other = (app.states[&p].assignments.iter())
            .map(|a| p.session(&a.id))
            .find(|k| *k != s)
            .expect("the busiest project has two sessions");
        for k in [&s, &other] {
            let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
                project: p.clone(),
                session: k.clone(),
            }));
        }
        let (pane, _) = app.ws.locate(&s).expect("s is open");
        let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
            project: p,
            session: other.clone(),
            axis: pane_grid::Axis::Vertical,
        }));
        for t in app.ws.terms.values_mut() {
            t.conn = termworker::Conn::Connected;
        }
        let (right, _) = app.ws.locate(&other).expect("other is open");
        let bottom = workspace::Zone::Bottom;
        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 0)));
        let _ = app.handle(Msg::Pane(PaneMsg::DropHover(right, bottom)));
        // the ghost follows the cursor over the right group's lower half
        let main = iced::window::Id::unique();
        app.os.main = Some(main);
        let _ = app.handle(Msg::Pane(PaneMsg::Pointer(
            main,
            iced::Point::new(820.0, 600.0),
        )));
        check("terminal-drop", &app);
        // released there: s leaves the left group, which closes, and sits under other
        let _ = app.handle(Msg::Pane(PaneMsg::Drop(right, bottom)));
        assert_eq!(app.ws.focused_key(), Some(&s));
        assert_eq!(
            app.ws.area(workspace::Win::Main).map(|g| g.grid.len()),
            Some(2)
        );
        assert!(app.dragged().is_none() && app.tab_drag.over.is_none());
    }

    /// A rail session dropped on a group's centre opens there as a tab.
    #[test]
    fn rail_session_drops_into_a_group() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let other = (app.states[&p].assignments.iter())
            .map(|a| p.session(&a.id))
            .find(|k| *k != s)
            .expect("the busiest project has two sessions");
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p,
            session: s.clone(),
        }));
        let (pane, _) = app.ws.locate(&s).expect("s is open");
        let _ = app.handle(Msg::Drag(DragMsg::SessPress(other.clone())));
        let _ = app.handle(Msg::Pane(PaneMsg::Drop(pane, workspace::Zone::Center)));
        assert_eq!(app.ws.locate(&other), Some((pane, 1)));
        assert_eq!(app.ws.focused_key(), Some(&other));
        assert!(app.rail.drag.sess.is_none());
    }

    /// A rail click previews (dim name, replaced by the next click); the rail marks open
    /// sessions with their group's number; a tab's right-click menu.
    #[test]
    fn terminal_preview() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let others: Vec<SessionKey> = (app.states[&p].assignments.iter())
            .map(|a| p.session(&a.id))
            .filter(|k| *k != s)
            .take(3)
            .collect();
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: s.clone(),
        }));
        for k in [&others[0], &others[1]] {
            let _ = app.handle(Msg::Session(SessionMsg::Preview {
                project: p.clone(),
                session: k.clone(),
            }));
        }
        assert!(
            app.ws.locate(&others[0]).is_none(),
            "the second click replaced the first"
        );
        let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
            project: p,
            session: others[2].clone(),
            axis: pane_grid::Axis::Vertical,
        }));
        for t in app.ws.terms.values_mut() {
            t.conn = termworker::Conn::Connected;
        }
        let (pane, i) = app.ws.locate(&others[1]).expect("previewed");
        let _ = app.handle(Msg::Pane(PaneMsg::Clicked(pane)));
        let _ = app.handle(Msg::Pane(PaneMsg::TabMenu(Some((pane, i)))));
        check("terminal-preview", &app);
    }

    /// Many tabs in a narrow group: the names shrink to share the strip, the active tab stays in
    /// view; waiting tabs, shown or hidden, are marked.
    #[test]
    fn terminal_tabs_many() {
        let mut app = live(Screen::Home);
        let (p, _) = busiest(&app);
        let keys: Vec<SessionKey> = (app.states[&p].assignments.iter())
            .map(|a| p.session(&a.id))
            .take(6)
            .collect();
        for k in &keys[..5] {
            let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
                project: p.clone(),
                session: k.clone(),
            }));
        }
        let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
            project: p.clone(),
            session: keys[5].clone(),
            axis: pane_grid::Axis::Vertical,
        }));
        for t in app.ws.terms.values_mut() {
            t.conn = termworker::Conn::Connected;
        }
        // a hidden tab (0) and a shown inactive one (3) wait for the user
        if let Some(node) = app.nodes.get_mut(&NodeId::local()) {
            let ds = std::sync::Arc::make_mut(&mut node.live.daemon_status);
            for k in [&keys[0], &keys[3]] {
                ds.retain(|i| i.name != k.id);
                ds.push(protoagent_protocol::SessionInfo {
                    name: k.id.clone(),
                    assignment_id: Some(k.id.clone()),
                    status: protoagent_protocol::Status::Running,
                    waiting_since: "2026-11-28T11:55:00Z".into(),
                    idle: true,
                    ..Default::default()
                });
            }
            // the project's copy comes from the same daemon watch (`set_sessions`)
            let ds = node.live.daemon_status.clone();
            if let Some(st) = app.states.get_mut(&p) {
                st.daemon_status = ds;
            }
        }
        // folded, the project shows its groups' marks in the header
        let _ = app.handle(Msg::Session(SessionMsg::ToggleProject(p.clone())));
        check("terminal-tabs-many", &app);
    }

    /// A group moved to its own OS window: the window shows its groups only, the main window
    /// keeps the rest.
    #[test]
    fn group_window() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let other = (app.states[&p].assignments.iter())
            .map(|a| p.session(&a.id))
            .find(|k| *k != s)
            .expect("a second session");
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: s.clone(),
        }));
        let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
            project: p,
            session: other.clone(),
            axis: pane_grid::Axis::Vertical,
        }));
        for t in app.ws.terms.values_mut() {
            t.conn = termworker::Conn::Connected;
        }
        // what `WindowMsg::Opened` does once the OS window is there
        let id = iced::window::Id::unique();
        let (at, _) = app.ws.locate(&other).expect("other is open");
        let _ = app.handle(Msg::Pane(PaneMsg::ToNewWindow(at)));
        let _ = app.window_opened_for_test(id, at);
        let win = workspace::Win::Os(id);
        assert_eq!(app.ws.locate(&other).map(|(at, _)| at.win), Some(win));
        assert_eq!(app.ws.panes_in(workspace::Win::Main).len(), 1);
        check_el(
            "group-window",
            (900.0, 640.0),
            views::window_view(&app, win),
        );
    }

    #[test]
    fn home_screen() {
        check("home", &live(Screen::Home));
    }

    /// The new-session dialog (Ctrl N): the project step, then the setup step of agy, whose
    /// profile the fixture's machine lacks; codex is added the same way.
    #[test]
    fn new_session_dialog() {
        let mut app = live(Screen::Home);
        for st in app.states.values_mut() {
            for name in ["agy", "codex"] {
                st.profiles.push(data::ProfileInfo {
                    name: name.into(),
                    mem_max: None,
                    detects: true,
                    forks: false,
                    pickable: true,
                });
            }
        }
        let _ = app.update(Msg::Fleet(crate::FleetMsg::NewOpen));
        check("new-session", &app);
        app.launch.agent = "agy".into();
        let _ = app.update(Msg::Fleet(crate::FleetMsg::NewSetup(true)));
        let _ = app.update(Msg::Fleet(crate::FleetMsg::Move(2)));
        check("new-session-setup", &app);
    }

    /// The halt popover while sessions run.
    #[test]
    fn halt_menu() {
        let mut app = live(Screen::Home);
        app.halt_menu = true;
        check("halt-menu", &app);
    }

    /// All work halted: the project screen of the busiest session, everything stopped.
    #[test]
    fn halted() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        app.selected = Some((p.clone(), s));
        app.screen = Screen::Project(p);
        if let Some(h) = &mut app.local_node().home.health {
            h.halted = true;
        }
        let mut list = app.local().sessions.to_vec();
        for i in &mut list {
            i.status = protoagent_protocol::Status::Stopped;
        }
        let _ = app.handle_daemon(app::DaemonMsg::Sessions(NodeId::local(), Some(list)));
        check("halted", &app);
        app.halt_menu = true;
        check("halted-menu", &app);
        app.halt_menu = false;
        app.screen = Screen::Node(NodeId::local());
        check("halted-node", &app);
    }

    /// Remove… confirmed over Today, with the rail hiding projects without sessions.
    #[test]
    fn home_forget() {
        let mut app = live(Screen::Home);
        app.prefs.hide_empty = true;
        let c = (app.rail_cards().into_iter())
            .find(|c| !c.general)
            .expect("the fixture has a project");
        app.modal = Some(modal::Kind::Forget {
            project: c.key(),
            name: c.name.clone(),
        });
        check("home-forget", &app);
    }

    #[test]
    fn project_screen() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        app.selected = Some((p.clone(), s));
        app.screen = Screen::Project(p);
        check("project", &app);
    }

    /// History: a closed session and found conversations, idle ones with Delete…,
    /// a live one without it. The real tab reads local files, so its rows are set here.
    #[test]
    fn project_history() {
        use protoagent_core::detect::AgentSession;
        let mut app = live(Screen::Home);
        let (p, _) = busiest(&app);
        let st = app.states.get_mut(&p).expect("busiest project has a state");
        let mut a = st.assignments[0].clone();
        a.closed = true;
        st.closed = vec![a];
        let conv = |id: &str, title: &str, ago: i64, live: bool| AgentSession {
            id: id.into(),
            title: title.into(),
            updated: data::NOW.with(|n| n.get()).unwrap_or(0) - ago,
            busy: live,
            live_in: live.then(|| "Warp".into()),
        };
        st.history = vec![
            (
                "claude".into(),
                conv("c1", "Fix the pipeline graph", 120, true),
            ),
            (
                "claude".into(),
                conv("c2", "Rail tags review", 86_400, false),
            ),
            ("claude".into(), conv("c3", "", 3 * 86_400, false)),
        ];
        app.project_tab = ProjectTab::History;
        app.screen = Screen::Project(p);
        check("project-history", &app);
    }

    /// A 32 px PNG site icon: an opaque `rgb` disc on transparency.
    fn icon_png(rgb: [u8; 3]) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(32, 32, |x, y| {
            let (dx, dy) = (x as i32 - 16, y as i32 - 16);
            match dx * dx + dy * dy < 14 * 14 {
                true => image::Rgba([rgb[0], rgb[1], rgb[2], 255]),
                false => image::Rgba([0, 0, 0, 0]),
            }
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png)
            .expect("PNG encodes");
        out.into_inner()
    }

    /// Site icons without the network: a dark silhouette for `dark` hosts (a light tile), a
    /// bright one for the rest of the hosts in `hosts`.
    fn fake_favicons(app: &mut App, hosts: &[&str], dark: &[&str]) {
        for h in hosts {
            let rgb = if dark.contains(h) {
                [20, 20, 24]
            } else {
                [90, 160, 240]
            };
            let _ = app.handle_favicon(h.to_string(), app::favicon::decode(&icon_png(rgb)));
        }
    }

    /// Link and file artifacts: the session with the most of them, each kind's filter.
    #[test]
    fn inspector_links_files() {
        let mut app = live(Screen::Home);
        let n = |st: &ProjectState, id: &str| {
            (st.artifacts_of(id))
                .filter(|x| x.kind == "link" || x.kind == "file")
                .count()
        };
        let (p, id) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .max_by_key(|(st, a)| (n(st, &a.id), a.id.clone()))
            .map(|(st, a)| (st.key(), a.id.clone()))
            .expect("the fixture has a session");
        app.selected = Some((p.clone(), SessionKey::local(id)));
        app.screen = Screen::Project(p);
        app.insp.art_filter = Some("file".into());
        check("inspector-files", &app);
        // links: the session with the most different sites
        let hosts = |st: &ProjectState, id: &str| {
            let mut h: Vec<&str> = (st.artifacts_of(id))
                .filter(|x| x.kind == "link")
                .filter_map(|x| app::favicon_host(&x.url))
                .collect();
            h.sort();
            h.dedup();
            h.len()
        };
        let (p, id) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .max_by_key(|(st, a)| (hosts(st, &a.id), a.id.clone()))
            .map(|(st, a)| (st.key(), a.id.clone()))
            .expect("the fixture has a session");
        // a dark icon, a bright one, and a host without an icon (its initial)
        fake_favicons(&mut app, &["upd.dev", "aident.ai"], &["upd.dev"]);
        app.selected = Some((p.clone(), SessionKey::local(id)));
        app.screen = Screen::Project(p);
        app.insp.art_filter = Some("link".into());
        check("inspector-links", &app);
    }

    /// Linear issue links as rows with state and counters: the session with the most of them,
    /// its Links filter.
    #[test]
    fn inspector_linear() {
        let mut app = live(Screen::Home);
        let linear = |st: &ProjectState, id: &str| {
            (st.artifacts_of(id))
                .filter(|x| protoagent_core::linear::issue_id(&x.url).is_some())
                .count()
        };
        let (p, id) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .max_by_key(|(st, a)| (linear(st, &a.id), a.id.clone()))
            .map(|(st, a)| (st.key(), a.id.clone()))
            .expect("the fixture has a session");
        fake_favicons(&mut app, &["github.com"], &["github.com"]);
        app.selected = Some((p.clone(), SessionKey::local(id)));
        app.insp.art_filter = Some("link".into());
        app.screen = Screen::Project(p);
        check("inspector-linear", &app);
    }

    /// The inspector's Activity tab on a real transcript (`tests/fixtures/transcript.jsonl`).
    #[test]
    fn inspector_activity() {
        // turn times are local: render them in UTC on every machine
        std::env::set_var("TZ", "UTC");
        extern "C" {
            fn tzset();
        }
        // SAFETY: POSIX tzset takes no arguments and only re-reads TZ; no other snapshot test
        // formats a local time.
        unsafe { tzset() };
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let text = std::fs::read_to_string(fixture().with_file_name("transcript.jsonl"))
            .expect("tests/fixtures/transcript.jsonl exists");
        let mut feed = protoagent_core::activity::read(&text);
        // the subagents' transcripts sit beside it, as Claude keeps them
        let path = fixture().with_file_name("transcript.jsonl");
        feed.subagents = protoagent_core::activity::subagents(&path);
        app.activity
            .insert(s.clone(), ActivityFeed::Turns(Box::new(feed)));
        app.selected = Some((p.clone(), s));
        app.insp.tab = InspectorTab::Activity;
        app.screen = Screen::Project(p);
        check("inspector-activity", &app);
    }

    /// A session summary takes the inspector header's place (text a small model wrote for one of
    /// the owner's sessions).
    #[test]
    fn inspector_summary() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let text = "Сессия про перенос сессии между нодами: бэкенд и UI-пробы готовы, открыты два \
                    PR. Не проверено на настоящей удалённой ноде, только в тестах с двумя \
                    локальными демонами.";
        let summary = protoagent_core::summary::Summary {
            text: text.into(),
            ..Default::default()
        };
        let st = app
            .states
            .get_mut(&p)
            .expect("the busiest project is loaded");
        st.summaries.insert(s.id.clone(), summary);
        app.selected = Some((p.clone(), s));
        app.screen = Screen::Project(p);
        check("inspector-summary", &app);
    }

    /// Colour tags on neighbouring rail rows, the selected one among them: rows must stay
    /// apart and the selection must read on a tinted row.
    /// The rail's second line: an idle-between-turns session with running subagents reads
    /// running and shows them; a hot one shows its load.
    #[test]
    fn rail_details() {
        let mut app = live(Screen::Home);
        let live = &mut app
            .nodes
            .get_mut(&NodeId::local())
            .expect("local node")
            .live;
        let busy = (std::sync::Arc::make_mut(&mut live.daemon_status).iter_mut())
            .find(|i| i.idle && i.status == protoagent_protocol::Status::Running)
            .expect("an idle live session in the fixture");
        busy.subagents_active = 3;
        busy.subagents_total = 340;
        busy.rss_kb = 2_500_000;
        let id = busy
            .assignment_id
            .clone()
            .expect("the busy session has an assignment");
        check("rail-details", &app);
        // a selected two-line row: the frame spans the whole row, not just the name line
        let p = (app.rail_cards().into_iter())
            .find(|c| c.assignments.iter().any(|a| a.id == id))
            .map(|c| c.key())
            .expect("the busy session's rail card");
        app.selected = Some((p, SessionKey::local(id)));
        check("rail-details-select", &app);
    }

    #[test]
    fn rail_agents() {
        let mut app = live(Screen::Home);
        // the fixture is all Claude: give every rail row a mix of agents
        let agents = ["claude", "agy", "codex", "opencode", "shell"];
        let cards = app.nodes.values_mut().flat_map(|n| &mut n.home.cards);
        let rows = cards.flat_map(|c| c.assignments.iter_mut());
        for (i, a) in rows.enumerate() {
            a.agent = agents[i % agents.len()].into();
        }
        check("rail-agents", &app);
    }

    #[test]
    fn rail_tags() {
        let mut app = live(Screen::Home);
        let (p, _) = busiest(&app);
        let ids: Vec<String> = (app.states[&p].assignments.iter())
            .map(|a| a.id.clone())
            .collect();
        // rail order may differ from the snapshot's: tag the first four, select the second
        for (id, tag) in ids.iter().zip([0u8, 0, 1, 1]) {
            app.rail.tab_colors.insert(id.clone(), tag);
        }
        app.selected = Some((p.clone(), SessionKey::local(ids[1].clone())));
        app.screen = Screen::Project(p.clone());
        check("rail-tags", &app);
        // an untagged selected row sits on the project card
        app.selected = Some((p.clone(), SessionKey::local(ids[4].clone())));
        check("rail-select", &app);
        // a hovered project header shows its pin and add buttons
        app.rail.drag.proj_hover = Some(p);
        check("rail-hover", &app);
    }

    /// Two nodes with the recorded projects each: the rail overflows, so the scrollbar shows
    /// beside the project cards, and node headers sit above them.
    #[test]
    fn rail_fleet() {
        use protoagent_core::client::nodes::{Node, NodeState};
        let mut app = live(Screen::Home);
        let gpu = NodeId::new("gpu");
        app.fl.fleet.nodes.push(fleet::Remote {
            node: Node {
                id: "gpu".into(),
                host: "192.168.31.63".into(),
                socket: "/s".into(),
                ..Default::default()
            },
            state: NodeState::Connected,
            latency_ms: 0,
            machine: None,
            seen: 0,
            busy: false,
        });
        let mut cards = app.nodes[&NodeId::local()].home.cards.clone();
        for c in &mut cards {
            c.node = gpu.clone();
        }
        app.nodes.entry(gpu).or_default().home.cards = cards;
        check("rail-fleet", &app);
    }

    /// The halt popover with two nodes: a line per node, "gpu" halted, this one running.
    #[test]
    fn halt_menu_fleet() {
        use protoagent_core::client::nodes::{Node, NodeState};
        let mut app = live(Screen::Home);
        let gpu = NodeId::new("gpu");
        app.fl.fleet.nodes.push(fleet::Remote {
            node: Node {
                id: "gpu".into(),
                host: "192.168.31.63".into(),
                socket: "/s".into(),
                ..Default::default()
            },
            state: NodeState::Connected,
            latency_ms: 0,
            machine: None,
            seen: 0,
            busy: false,
        });
        let l = &app.nodes[&NodeId::local()];
        let (mut health, mut cards) = (l.home.health.clone(), l.home.cards.clone());
        if let Some(h) = &mut health {
            h.halted = true;
        }
        for c in &mut cards {
            // a halted daemon runs nothing
            (c.node, c.running) = (gpu.clone(), 0);
        }
        let n = app.nodes.entry(gpu).or_default();
        (n.ok, n.home.health, n.home.cards) = (true, health, cards);
        app.halt_menu = true;
        check("halt-menu-fleet", &app);
    }

    #[test]
    fn prs_screen() {
        let mut app = live(Screen::Home);
        let node = NodeId::local();
        let (st, a) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .find(|(_, a)| app.own_pr(&node, a).is_some())
            .expect("the fixture has a session with its own PR");
        let (p, s) = (st.key(), SessionKey::local(a.id.clone()));
        app.selected = Some((p.clone(), s.clone()));
        app.screen = Screen::Prs(p, s);
        check("prs", &app);
    }

    #[test]
    fn settings_screens() {
        check(
            "settings-general",
            &live(Screen::Settings(SettingsPage::General)),
        );
        check(
            "settings-shortcuts",
            &live(Screen::Settings(SettingsPage::Shortcuts)),
        );
    }

    #[test]
    fn node_screen() {
        check("node", &live(Screen::Node(NodeId::local())));
    }

    /// This machine with a name and an icon: its node screen, then its Name and icon dialog.
    #[test]
    fn local_look() {
        let mut app = live(Screen::Node(NodeId::local()));
        app.fl.fleet.local = protoagent_core::client::nodes::Look {
            label: "Workstation".into(),
            icon: "monitor".into(),
        };
        check("node-local-look", &app);
        let _ = app.handle(Msg::Fleet(crate::FleetMsg::LookOpen(NodeId::local())));
        check("node-local-look-dialog", &app);
    }

    #[test]
    fn queue_overlay() {
        let mut app = live(Screen::Home);
        app.queue.overlay = Overlay::Queue;
        check("queue", &app);
    }

    #[test]
    fn palette_overlay() {
        let mut app = live(Screen::Home);
        let items = app.palette_items();
        app.palette.open(&items);
        check("palette", &app);
    }

    /// The browser's tab in a group beside a session's: the rail's Files row shows its group.
    #[test]
    fn files_browser_split() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: s.clone(),
        }));
        for t in app.ws.terms.values_mut() {
            t.conn = termworker::Conn::Connected;
        }
        let (pane, _) = app.ws.locate(&s).expect("s is open");
        let _ = app.handle(Msg::Files(FilesMsg::OpenNode(NodeId::local())));
        let files = SessionKey::files();
        assert_eq!(app.screen, Screen::Terminal);
        assert!(
            !app.ws.terms.contains_key(&files),
            "the browser's tab has no terminal"
        );
        // into its own group on the right, like any tab
        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 1)));
        let _ = app.handle(Msg::Pane(PaneMsg::Drop(
            pane,
            crate::workspace::Zone::Right,
        )));
        assert_eq!(
            app.ws.all_panes().len(),
            2,
            "the browser has a group of its own"
        );
        files_listing(&mut app);
        check("files-browser-split", &app);
    }

    /// The browser's tab alone, with a fleet: a Files row under each node in the rail, the
    /// shown node's selected, and the node picker in the toolbar.
    #[test]
    fn files_screen() {
        use protoagent_core::client::nodes::{Node, NodeState};
        let mut app = live(Screen::Home);
        app.fl.fleet.nodes.push(fleet::Remote {
            node: Node {
                id: "gpu".into(),
                host: "192.168.31.63".into(),
                socket: "/s".into(),
                ..Default::default()
            },
            state: NodeState::Connected,
            latency_ms: 0,
            machine: None,
            seen: 0,
            busy: false,
        });
        app.nodes.entry(NodeId::new("gpu")).or_default();
        let _ = app.handle(Msg::Files(FilesMsg::OpenNode(NodeId::local())));
        files_listing(&mut app);
        check("files-screen", &app);
    }

    /// Closing the browser's tab leaves the workspace; it is saved and restored like a tab.
    #[test]
    fn files_tab_closes_and_restores() {
        let mut app = live(Screen::Home);
        let _ = app.handle(Msg::Files(FilesMsg::Toggle));
        let files = SessionKey::files();
        assert!(app.ws.locate(&files).is_some());
        let saved = app.ws.save();
        let mut again = crate::Workspace::default();
        again.restore(&saved, 0, |_, _, _| false, || workspace::Win::Main);
        assert!(
            again.locate(&files).is_some(),
            "restored without a valid session"
        );
        let _ = app.handle(Msg::Files(FilesMsg::Toggle));
        assert!(app.ws.locate(&files).is_none());
        assert_ne!(app.screen, Screen::Terminal);
    }

    /// A loaded listing of `/work/protoagent` with `Cargo.toml` selected.
    fn files_listing(app: &mut App) {
        use protoagent_protocol::{FileEntry, FileKind, FileListing};
        app.files.model = protoagent_ui_lib::files_model::FileBrowserModel::new("/work/protoagent");
        let g = app.files.model.begin_load("/work/protoagent", true);
        app.files.model.apply_listing(
            "/work/protoagent",
            g,
            false,
            FileListing {
                path: "/work/protoagent".into(),
                parent: Some("/work".into()),
                total: 5,
                truncated: false,
                entries: vec![
                    FileEntry {
                        name: "crates".into(),
                        path: "/work/protoagent/crates".into(),
                        kind: FileKind::Dir,
                        size: 0,
                        mode: 0o040755,
                        mtime_ms: 1_765_400_000_000,
                        ext: String::new(),
                        hidden: false,
                        symlink_target: None,
                        symlink_broken: None,
                        symlink_is_dir: None,
                    },
                    FileEntry {
                        name: "Cargo.toml".into(),
                        path: "/work/protoagent/Cargo.toml".into(),
                        kind: FileKind::File,
                        size: 916,
                        mode: 0o100644,
                        mtime_ms: 1_765_410_000_000,
                        ext: "toml".into(),
                        hidden: false,
                        symlink_target: None,
                        symlink_broken: None,
                        symlink_is_dir: None,
                    },
                    FileEntry {
                        name: "README.md".into(),
                        path: "/work/protoagent/README.md".into(),
                        kind: FileKind::File,
                        size: 12_905,
                        mode: 0o100644,
                        mtime_ms: 1_765_420_000_000,
                        ext: "md".into(),
                        hidden: false,
                        symlink_target: None,
                        symlink_broken: None,
                        symlink_is_dir: None,
                    },
                    FileEntry {
                        name: "logo.png".into(),
                        path: "/work/protoagent/logo.png".into(),
                        kind: FileKind::File,
                        size: 48_128,
                        mode: 0o100644,
                        mtime_ms: 1_765_430_000_000,
                        ext: "png".into(),
                        hidden: false,
                        symlink_target: None,
                        symlink_broken: None,
                        symlink_is_dir: None,
                    },
                    FileEntry {
                        name: "current".into(),
                        path: "/work/protoagent/current".into(),
                        kind: FileKind::Symlink,
                        size: 12,
                        mode: 0o120777,
                        mtime_ms: 1_765_440_000_000,
                        ext: String::new(),
                        hidden: false,
                        symlink_target: Some("crates/ui".into()),
                        symlink_broken: Some(false),
                        symlink_is_dir: Some(true),
                    },
                ],
            },
        );
        app.files
            .model
            .selection
            .insert("/work/protoagent/Cargo.toml".into());
    }

    /// Opening code and Markdown files inside the Files tab: edit tracking, dirty-close guard,
    /// live Markdown split preview, and visual snapshot.
    #[test]
    fn files_editor_tabs_dirty_guard_and_markdown_split() {
        use crate::app::{EditorMsg, TabBody};
        use protoagent_ui_lib::files_model::MdMode;

        let mut app = live(Screen::Home);
        let _ = app.handle(Msg::Files(FilesMsg::OpenNode(NodeId::local())));
        files_listing(&mut app);

        let _ = app.handle(Msg::Files(FilesMsg::OpenEntry(
            "/work/protoagent/Cargo.toml".into(),
        )));
        assert_eq!(app.files.editor.tabs.len(), 1);
        let key = app.files.editor.tabs[0].key.clone();
        let gen = app.files.editor.tabs[0].gen;
        let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::Loaded {
            key,
            gen,
            edit: false,
            res: Ok(crate::app::LoadedFile::Text {
                text: "[workspace]\nmembers = [\"crates/*\"]\n".into(),
                mtime_ms: Some(1_765_400_000_000),
                size: 33,
                can_write: true,
            }),
        })));
        assert!(!app.files.editor.tabs[0].is_dirty());

        let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::Event(
            iced_code_editor::Message::Paste("# comment\n".into()),
        ))));
        assert!(app.files.editor.tabs[0].is_dirty());
        let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::CloseTab(0))));
        assert_eq!(app.files.editor.confirm_close, Some(0));
        let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::CancelClose)));

        let _ = app.handle(Msg::Files(FilesMsg::OpenEntry(
            "/work/protoagent/README.md".into(),
        )));
        let md_key = app.files.editor.tabs[1].key.clone();
        let md_gen = app.files.editor.tabs[1].gen;
        let md_src = "# protoagent\n\nBuilt-in **editor** and `Markdown` preview.\n\n- [x] Syntax highlighting\n- [ ] Ship release\n\n| Feature | Status |\n| --- | --- |\n| Syntax | Ready |\n| Tables | Ready |\n\n```toml\n[package]\nname = \"protoagent\"\n```\n";
        let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::Loaded {
            key: md_key,
            gen: md_gen,
            edit: true,
            res: Ok(crate::app::LoadedFile::Text {
                text: md_src.into(),
                mtime_ms: Some(1_765_400_000_000),
                size: md_src.len() as u64,
                can_write: true,
            }),
        })));
        if let TabBody::Text(doc) = &app.files.editor.tabs[1].body {
            assert!(doc.is_markdown);
            assert_eq!(doc.md_mode, MdMode::Split);
            assert!(doc.md_doc.is_some());
        } else {
            panic!("expected Text tab body for README.md");
        }

        let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::Event(
            iced_code_editor::Message::Paste("## Live\n\n".into()),
        ))));
        if let TabBody::Text(doc) = &app.files.editor.tabs[1].body {
            let md = doc.md_doc.as_ref().expect("md_doc populated");
            assert!(matches!(
                md.blocks.first(),
                Some(protoagent_ui_lib::components::markdown::MdBlock::Heading { level: 2, .. })
            ));
        }

        check("files-editor-markdown-split", &app);

        let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::ConfirmDiscard(1))));
        let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::ConfirmDiscard(0))));
        assert!(!app.files.editor.has_tabs());
    }

    /// The busiest project's sessions as if they ran on node gpu: a session with a branch.
    fn on_gpu(app: &mut App) -> (ProjectKey, SessionKey) {
        let (lp, _) = busiest(app);
        let text = std::fs::read_to_string(fixture()).expect("fixture");
        let rec: Live = serde_json::from_str(&text).expect("fixture parses");
        let snap = (rec.snapshots.into_iter())
            .find(|s| s.path == lp.path)
            .expect("the busiest project has a snapshot");
        let st = data::state_from(&NodeId::new("gpu"), snap, false);
        let gp = st.key();
        let a = (st.assignments.iter())
            .find(|a| !a.branch.is_empty())
            .or(st.assignments.first())
            .expect("the project has a session");
        let s = gp.session(&a.id);
        app.states.insert(gp.clone(), st);
        (gp, s)
    }

    /// A session on node gpu: its tab shows the node's icon, Runs on its name, Resources its latency.
    #[test]
    fn remote_session() {
        use protoagent_core::client::nodes::{Node, NodeState};
        let mut app = live(Screen::Home);
        let (p, s) = on_gpu(&mut app);
        app.fl.fleet.nodes.push(fleet::Remote {
            node: Node {
                id: "gpu".into(),
                host: "192.168.31.63".into(),
                socket: "/s".into(),
                label: "GPU box".into(),
                icon: "server".into(),
            },
            state: NodeState::Connected,
            latency_ms: 4,
            machine: None,
            seen: 0,
            busy: false,
        });
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: s.clone(),
        }));
        for t in app.ws.terms.values_mut() {
            t.conn = termworker::Conn::Connected;
        }
        app.selected = Some((p.clone(), s));
        app.insp.tab = InspectorTab::Resources;
        check("remote-session", &app);
        // Artifacts: "Runs on GPU box" leads, with the server icon, without the latency
        app.insp.tab = InspectorTab::Artifacts;
        check("remote-session-artifacts", &app);
        // the node's Name and icon dialog, filled from nodes.json
        let _ = app.handle(Msg::Fleet(crate::FleetMsg::LookOpen(NodeId::new("gpu"))));
        check("node-look", &app);
    }

    /// Move to…: a gpu session to this machine, the dialog with a matched clone, then its progress.
    #[test]
    fn move_dialog() {
        let mut app = live(Screen::Home);
        let (p, s) = on_gpu(&mut app);
        app.selected = Some((p.clone(), s.clone()));
        app.screen = Screen::Project(p.clone());
        let _ = app.update(Msg::Modal(ModalMsg::Move {
            project: p.clone(),
            session: s.clone(),
        }));
        let plan = protoagent_protocol::MovePlan {
            agent_session_id: "sid".into(),
            remote: "git@github.com:mikeshukshin/cancore-meta.git".into(),
            branch: "pa/pr-review-loop".into(),
            dirty: true,
            bytes: 0,
        };
        let dest = Some("/home/mike/projects/cancore/meta".to_string());
        let _ = app.update(Msg::Session(SessionMsg::MovePlanned(
            s.clone(),
            Ok((plan, dest)),
        )));
        check("move-dialog", &app);
        let phase = protoagent_core::client::moves::MovePhase::Copying {
            done: 12 << 20,
            total: 40 << 20,
        };
        let _ = app.update(Msg::Session(SessionMsg::MoveStep(s, phase)));
        check("move-progress", &app);
    }

    /// All six SessionStates and all agent families (claude, agy, opencode, shell, generic)
    /// visible together in the rail, header, and project table.
    #[test]
    fn icons_showcase() {
        use protoagent_protocol::{SessionInfo, Status};
        let mut app = live(Screen::Home);
        let (p, _) = busiest(&app);
        let ids: Vec<String> = (app.states[&p].assignments.iter())
            .take(6)
            .map(|a| a.id.clone())
            .collect();
        assert!(ids.len() >= 6, "busiest project has at least 6 sessions");
        let agents = ["claude", "agy", "opencode", "shell", "codex", "claude"];
        if let Some(st) = app.states.get_mut(&p) {
            for (a, ag) in st.assignments.iter_mut().zip(agents) {
                a.agent = ag.into();
            }
            st.review.clear();
            st.review.insert(ids[2].clone());
        }
        // Mirror agent names onto the rail card too.
        if let Some(node) = app.nodes.get_mut(&NodeId::local()) {
            if let Some(card) = node.home.cards.iter_mut().find(|c| c.path == p.path) {
                for (a, ag) in card.assignments.iter_mut().zip(agents) {
                    a.agent = ag.into();
                }
            }
            let ds = std::sync::Arc::make_mut(&mut node.live.daemon_status);
            ds.retain(|i| !ids.contains(&i.name));
            let mk = |id: &str, status: Status| SessionInfo {
                name: id.into(),
                assignment_id: Some(id.into()),
                status,
                rss_kb: 310_000,
                ..Default::default()
            };
            // 0: Waiting (claude)
            let mut s0 = mk(&ids[0], Status::Running);
            s0.waiting_since = "2026-11-28T11:55:00Z".into();
            s0.idle = true;
            // 1: Running (agy)
            let mut s1 = mk(&ids[1], Status::Running);
            s1.idle = false;
            s1.cpu_pct = 420;
            // 2: Ready (opencode) — in st.review
            let mut s2 = mk(&ids[2], Status::Running);
            s2.idle = true;
            s2.idle_since = "2026-11-28T11:40:00Z".into();
            // 3: Error (shell)
            let mut s3 = mk(&ids[3], Status::Failed);
            s3.exit_code = 1;
            s3.finished_at = "2026-11-28T11:30:00Z".into();
            // 4: Done (codex / generic)
            let mut s4 = mk(&ids[4], Status::Running);
            s4.idle = true;
            // 5: Stopped (claude) — omitted from daemon_status
            ds.extend([s0, s1, s2, s3, s4]);
            let synced = std::sync::Arc::clone(&node.live.daemon_status);
            if let Some(st) = app.states.get_mut(&p) {
                st.daemon_status = synced;
            }
        }
        app.selected = Some((p.clone(), SessionKey::local(ids[1].clone())));
        app.screen = Screen::Project(p);
        check("icons-showcase", &app);
    }

    /// The project's Roles tab on the fixture's real roles.
    #[test]
    fn project_roles() {
        let mut app = live(Screen::Home);
        let (p, _) = busiest(&app);
        app.project_tab = ProjectTab::Roles;
        app.screen = Screen::Project(p);
        check("project-roles", &app);
    }

    /// The project's Pipelines tab using the real pipeline run fixture.
    #[test]
    fn project_pipelines() {
        let mut app = live(Screen::Home);
        let (p, _) = busiest(&app);
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../core/tests/fixtures/pipeline/run-running.json");
        let text = std::fs::read_to_string(&path).expect("run-running.json fixture exists");
        let run: protoagent_core::pipeline::Run =
            serde_json::from_str(&text).expect("run-running.json parses");
        let name = run.pipeline.name.clone();
        if let Some(st) = app.states.get_mut(&p) {
            st.pipelines = vec![(name, Ok(run.pipeline.clone()))];
            st.runs = vec![run];
        }
        app.project_tab = ProjectTab::Pipelines;
        app.screen = Screen::Project(p);
        check("project-pipelines", &app);
    }

    /// The two-step Projects dialog (Ctrl Shift N): list step, then create-new step.
    #[test]
    fn projects_dialog() {
        let mut app = live(Screen::Home);
        let _ = app.update(Msg::Fleet(crate::FleetMsg::ProjectsOpen));
        check("projects", &app);
        let _ = app.update(Msg::Fleet(crate::FleetMsg::ProjectsCreateStep(true)));
        let _ = app.update(Msg::Fleet(crate::FleetMsg::ProjectMode(true)));
        let _ = app.update(Msg::Fleet(crate::FleetMsg::ProjectParent(
            "/home/mike/projects/mike".into(),
        )));
        let _ = app.update(Msg::Fleet(crate::FleetMsg::ProjectName(
            "billing-service".into(),
        )));
        check("projects-create", &app);
    }
}
