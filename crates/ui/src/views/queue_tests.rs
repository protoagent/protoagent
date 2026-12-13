use super::*;
use crate::data::ProjectState;
use protoagent_protocol::SessionInfo;

fn line(s: &str) -> ScreenLine {
    vec![Segment {
        text: s.into(),
        ..Default::default()
    }]
}

#[test]
fn tail_drops_trailing_blanks_and_keeps_the_last_rows() {
    let rows = [
        line("a"),
        line("  "),
        line("b"),
        line("c"),
        line(" "),
        vec![],
    ];
    assert_eq!(tail(&rows, 2), &[line("b"), line("c")]);
    assert_eq!(tail(&rows, 10).len(), 4);
    assert!(tail(&[line(" ")], 3).is_empty());
}

#[test]
fn inverse_swaps_colours_with_defaults() {
    let plain = Segment::default();
    assert_eq!(seg_colors(&plain), (TERM_FG, None));
    let inv = Segment {
        inverse: true,
        ..Default::default()
    };
    assert_eq!(seg_colors(&inv), (TERM_BG, Some(TERM_FG)));
}

fn app(ready: &[&str]) -> App {
    let card = HomeCard {
        path: "/p".into(),
        assignments: ready
            .iter()
            .map(|id| Assignment {
                id: id.to_string(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let mut app = App::default();
    app.local_node().home.cards = vec![card];
    app.local_node().live = ProjectState {
        daemon_status: ready
            .iter()
            .map(|id| SessionInfo {
                name: id.to_string(),
                status: protoagent_protocol::Status::Running,
                idle: true,
                ..Default::default()
            })
            .collect::<Vec<_>>()
            .into(),
        review: ready.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    app
}

#[test]
fn stepping_keeps_order_and_marks_ready_seen_on_leaving() {
    let mut app = app(&["a", "b", "c"]);
    let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("a")));
    assert_eq!(app.needs_list().len(), 3, "still in the set while viewed");
    let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("b")));
    assert!(app.local_node().seen_ready.contains_key("a"));
    assert_eq!(
        app.selected,
        Some((ProjectKey::local("/p"), SessionKey::local("b")))
    );
    let _ = app.handle_queue(QueueMsg::Close);
    assert_eq!(app.queue.overlay, Overlay::Closed);
    assert_eq!(app.needs_list().len(), 1);
}

/// Session "a" waits on a two-option menu, peeked.
fn waiting() -> App {
    let mut app = app(&["a"]);
    std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0].idle = false;
    std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0].waiting_since =
        "2026-10-27T10:00:00Z".into();
    app.local_node().live.review.clear();
    let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("a")));
    let rows = vec![line("Proceed?"), line("❯ 1. Yes"), line("  2. No")];
    let _ = app.handle_queue(QueueMsg::Screen(SessionKey::local("a"), rows));
    app
}

#[test]
fn reply_takes_focus_once_per_question() {
    let mut app = waiting();
    let a = SessionKey::local("a");
    let screen = |app: &mut App, rows: Vec<ScreenLine>| {
        app.handle_queue(QueueMsg::Screen(a.clone(), rows)).units()
    };
    let free = || vec![line("What should the title be?")];
    assert_eq!(
        screen(&mut app, free()),
        1,
        "a free-text question focuses the reply"
    );
    assert_eq!(
        screen(&mut app, free()),
        0,
        "the next poll leaves focus alone"
    );
    let menu = vec![line("Proceed?"), line("❯ 1. Yes"), line("  2. No")];
    assert_eq!(screen(&mut app, menu), 0, "a menu keeps its digit keys");
    assert_eq!(
        screen(&mut app, free()),
        1,
        "a new question after the menu focuses again"
    );
    // answered: the agent works (the input is gone), then asks again
    let since = std::mem::take(
        &mut std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0].waiting_since,
    );
    assert_eq!(screen(&mut app, free()), 0, "working: no reply input");
    std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0].waiting_since = since;
    assert_eq!(
        screen(&mut app, free()),
        1,
        "a second free-text question in a row focuses again"
    );
    let _ = app.handle_queue(QueueMsg::Close);
    let _ = app.handle_queue(QueueMsg::Peek(a.clone()));
    assert_eq!(screen(&mut app, free()), 1, "a reopened peek focuses again");
}

#[test]
fn an_answer_goes_once_and_only_to_a_waiting_session() {
    let mut app = waiting();
    assert_eq!(app.peek_options().len(), 2);
    let screen = app.queue.screen.1.clone();
    let _ = app.handle_queue(QueueMsg::Send("1".into()));
    assert!(app.queue.sent && app.peek_options().is_empty());
    assert_eq!(app.queue.screen.1, screen, "the screen stays on view");
    let _ = app.handle_queue(QueueMsg::Screen(SessionKey::local("a"), screen));
    assert!(!app.queue.sent, "a fresh screen brings the options back");

    std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0]
        .waiting_since
        .clear();
    let _ = app.handle_queue(QueueMsg::Send("1".into()));
    assert!(!app.queue.sent, "not waiting: nothing sent");
}

#[test]
fn failed_reply_comes_back_unless_retyped() {
    let mut app = waiting();
    let failed = |s: &str| QueueMsg::ReplyFailed(SessionKey::local("a"), s.into(), "e".into());
    let _ = app.handle_queue(failed("hello"));
    assert_eq!(app.queue.reply, "hello");
    app.queue.reply = "newer".into();
    let _ = app.handle_queue(failed("hello"));
    assert_eq!(app.queue.reply, "newer");
}

#[test]
fn gone_session_closes_the_peek() {
    let mut app = app(&["a"]);
    let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("a")));
    app.sync_overlay();
    assert_eq!(app.queue.overlay, Overlay::Peek(SessionKey::local("a")));
    app.local_node().home.cards.clear();
    app.sync_overlay();
    assert_eq!(app.queue.overlay, Overlay::Closed);
}

/// A run at a gate: in the set before a ready session, Ctrl ⇧ J reaches its card, Enter
/// leaves the card for the run screen; a deleted run closes its card.
#[test]
fn a_gate_run_is_a_card_of_the_queue() {
    let mut app = app(&["a"]);
    let p = ProjectKey::local("/p");
    let mut run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
        "../../../core/tests/fixtures/pipeline/run-step-gate.json"
    ))
    .expect("fixture");
    run.id = "r1".into();
    let mut state = ProjectState {
        path: "/p".into(),
        ..Default::default()
    };
    state.runs.push(run);
    app.states.insert(p.clone(), state);
    let card = Overlay::Run(p.clone(), "r1".into());
    assert_eq!(app.needs_list()[0].2, SessionState::Waiting);
    let _ = app.handle_queue(QueueMsg::Step(1));
    assert_eq!(app.queue.overlay, card);
    let _ = app.handle_queue(QueueMsg::Step(1));
    assert_eq!(app.queue.overlay, Overlay::Peek(SessionKey::local("a")));
    let _ = app.handle_queue(QueueMsg::Step(-1));
    assert_eq!(app.queue.overlay, card);
    let _ = app.handle_queue(QueueMsg::Submit);
    assert_eq!(app.queue.overlay, Overlay::Closed);
    let _ = app.handle_queue(QueueMsg::PeekRun(p.clone(), "r1".into()));
    app.states.get_mut(&p).expect("loaded").runs.clear();
    app.sync_overlay();
    assert_eq!(app.queue.overlay, Overlay::Closed);
}

/// The step session of a shown run is gone: its empty tail is asked `TAIL_TRIES` times,
/// not on every tick (#374).
#[test]
fn a_gone_step_session_tail_is_asked_a_few_times() {
    let mut app = app(&["a"]);
    let p = ProjectKey::local("/p");
    let mut run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
        "../../../core/tests/fixtures/pipeline/run-step-failed.json"
    ))
    .expect("fixture");
    run.id = "r1".into();
    let mut state = ProjectState {
        path: "/p".into(),
        ..Default::default()
    };
    state.runs.push(run);
    app.states.insert(p.clone(), state);
    app.queue.overlay = Overlay::Run(p, "r1".into());
    for _ in 0..10 {
        let _ = app.run_tail_poll();
    }
    assert_eq!(
        app.runs.tail_tries,
        crate::views::inspector::error::TAIL_TRIES
    );
}

#[test]
fn queue_filter_resets_with_its_chip_and_on_close() {
    let mut app = app(&["a"]);
    let _ = app.handle_queue(QueueMsg::Toggle);
    let _ = app.handle_queue(QueueMsg::Filter(Some(SessionState::Ready)));
    app.sync_overlay();
    assert_eq!(app.queue.filter, Some(SessionState::Ready));
    let _ = app.handle_queue(QueueMsg::Filter(Some(SessionState::Error)));
    app.sync_overlay();
    assert_eq!(app.queue.filter, None, "no chip for Error");
    let _ = app.handle_queue(QueueMsg::Filter(Some(SessionState::Ready)));
    let _ = app.handle_queue(QueueMsg::Close);
    assert_eq!(app.queue.filter, None);
}

#[test]
fn stale_screen_is_dropped_and_options_come_from_the_screen() {
    let mut app = app(&["a"]);
    let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("a")));
    let _ = app.handle_queue(QueueMsg::Screen(
        SessionKey::local("gone"),
        vec![line("1. Yes")],
    ));
    assert!(app.peek_options().is_empty());
    let rows = vec![line("Proceed?"), line("❯ 1. Yes"), line("  2. No")];
    let _ = app.handle_queue(QueueMsg::Screen(SessionKey::local("a"), rows));
    assert_eq!(app.peek_options().len(), 2);
}

/// The queue's own messages change `App::queue` alone: not the selection, the screen or
/// ui.json. (Peek also selects the session and marks the last one seen, by design.)
#[test]
fn queue_msgs_touch_only_the_queue_state() {
    use QueueMsg::*;
    type Change = fn(&mut QueueUi);
    let ready = || Filter(Some(SessionState::Ready));
    let cases: [(Vec<QueueMsg>, Change); 5] = [
        (vec![Toggle], |q| q.overlay = Overlay::Queue),
        (vec![Toggle, Toggle], |_| {}),
        (vec![Toggle, ready()], |q| {
            q.overlay = Overlay::Queue;
            q.filter = Some(SessionState::Ready)
        }),
        (vec![Toggle, ready(), Close], |_| {}),
        (vec![Reply("hi".into())], |q| q.reply = "hi".into()),
    ];
    for (msgs, change) in cases {
        let mut app = app(&["a"]);
        // `update` copies the GitHub review set into `live`: keep "a" ready
        let n = app.local_node();
        n.gh.review = n.live.review.clone();
        let (before, screen) = (app.ui_state(), app.screen.clone());
        let mut want = app.queue.clone();
        change(&mut want);
        for m in &msgs {
            let _ = app.update(Msg::Queue(m.clone()));
        }
        assert_eq!(app.queue, want, "{msgs:?}");
        assert_eq!(app.selected, None, "{msgs:?}");
        assert_eq!(app.screen, screen, "{msgs:?}");
        assert_eq!(app.ui_state(), before, "{msgs:?}");
    }
}
