//! A headless session runs over pipes: its first message goes to stdin as one stream-json
//! line, what it prints is the session output, input reaches it, and Stop ends it by closing
//! stdin (no signal needed). Its stderr lines join the output as notice lines.

mod common;

use protoagent_core::client::daemon::new_assignment;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{NewAssignment, Status};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn a_headless_session_talks_over_pipes() {
    let home = common::temp_home("pa-headless");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    let agents = proj.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    // a "claude" agent (headless is for those only) that echoes its stdin; the stream-json
    // flags land in `sh -c`'s positional parameters and are ignored. It ignores SIGTERM (the
    // disposition survives exec), so only end of input ends it before the 5 s SIGKILL. It
    // warns on stderr first
    std::fs::write(
        agents.join("claude-echo.toml"),
        "name = \"claude-echo\"\nlaunch = \"sh -c 'trap \\\"\\\" TERM; echo careful >&2; exec cat' --\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let wd = proj.to_str().unwrap().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();
    let spec = NewAssignment {
        name: "feed".into(),
        agent: "claude-echo".into(),
        prompt: "hello".into(),
        headless: true,
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, true, None).unwrap();
    let screen = |conn: &mut Connection| -> String {
        let lines = conn.screen(&a.id, 50).unwrap_or_default();
        serde_json::to_string(&lines).unwrap()
    };
    common::wait_for("the first message echoed", Duration::from_secs(10), || {
        screen(&mut conn).contains(r#"\"content\":\"hello\""#)
    });
    conn.input(&a.id, b"{\"type\":\"ping\"}\n").unwrap();
    common::wait_for("input echoed", Duration::from_secs(10), || {
        screen(&mut conn).contains(r#"\"type\":\"ping\""#)
    });
    // added at a line boundary, by the time the agent's next line comes at the latest
    assert!(
        screen(&mut conn).contains(r#"{\"text\":\"careful\",\"type\":\"protoagent_stderr\"}"#),
        "{}",
        screen(&mut conn)
    );

    conn.call_stop(&a.id).unwrap();
    let info = conn
        .list()
        .unwrap()
        .into_iter()
        .find(|i| i.name == a.id)
        .unwrap();
    assert_ne!(info.status, Status::Running);
    // a signal would leave a non-zero code: SIGTERM is ignored, SIGKILL comes after it
    assert_eq!(info.exit_code, 0, "stopped by end of input");
    let _ = std::fs::remove_dir_all(&home);
}

/// The real CLI: a headless claude answers its first message with stream-json events ending
/// in `result`, and Stop ends it cleanly. Needs a logged-in `claude` on PATH and costs about
/// a cent: `cargo test -p protoagent-daemon --test headless -- --ignored`.
#[test]
#[ignore]
fn a_real_headless_claude_answers() {
    let home = common::temp_home("pa-headless-live");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let wd = proj.to_str().unwrap().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();
    let spec = NewAssignment {
        name: "live".into(),
        agent: "claude".into(),
        args: vec!["--model".into(), "haiku".into()],
        prompt: "Reply with the single word: pong".into(),
        headless: true,
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, true, None).unwrap();
    let log = protoagent_core::paths::logs_dir(&home).join(format!("{}.log", a.id));
    let text = || std::fs::read_to_string(&log).unwrap_or_default();
    common::wait_for("a result event", Duration::from_secs(120), || {
        text().contains(r#""type":"result""#)
    });
    let out = text();
    for line in out.lines() {
        serde_json::from_str::<serde_json::Value>(line)
            .unwrap_or_else(|e| panic!("not one JSON object per line ({e}): {line:.200}"));
    }
    assert!(out.contains(r#""subtype":"init""#), "no system/init");
    assert!(out.to_lowercase().contains("pong"), "no answer");
    conn.call_stop(&a.id).unwrap();
    let info = conn
        .list()
        .unwrap()
        .into_iter()
        .find(|i| i.name == a.id)
        .unwrap();
    assert_eq!(info.exit_code, 0, "stopped by end of input");
    let _ = std::fs::remove_dir_all(&home);
}

/// The real agy CLI: its feed shows the first message (agy does not echo it: the daemon does),
/// the streamed answer and the turn's end. Needs a logged-in `agy` on PATH:
/// `cargo test -p protoagent-daemon --test headless -- --ignored real_headless_agy`.
#[test]
#[ignore]
fn a_real_headless_agy_answers() {
    let home = common::temp_home("pa-headless-agy");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let wd = proj.to_str().unwrap().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();
    let spec = NewAssignment {
        name: "live".into(),
        agent: "agy".into(),
        prompt: "Reply with the single word: pong".into(),
        headless: true,
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, true, None).unwrap();
    let log = protoagent_core::paths::logs_dir(&home).join(format!("{}.log", a.id));
    let text = || std::fs::read_to_string(&log).unwrap_or_default();
    common::wait_for("a result event", Duration::from_secs(120), || {
        text().contains(r#""event":"result""#) || text().contains(r#""event": "result""#)
    });
    let feed = protoagent_core::feed::Feed::from_lines(text().lines());
    use protoagent_core::feed::Item;
    assert!(
        matches!(feed.items.first(), Some(Item::User { text, .. }) if text.contains("pong")),
        "the first message leads the feed: {:?}",
        feed.items
    );
    assert!(
        feed.items
            .iter()
            .any(|i| matches!(i, Item::Text { text, .. } if text.to_lowercase().contains("pong"))),
        "no answer: {:?}",
        feed.items
    );
    assert!(matches!(
        feed.items.last(),
        Some(Item::TurnEnd { error: None, .. })
    ));
    conn.call_stop(&a.id).unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

/// Stub `agy-stub` headless session: verifies turn state transitions across initial idle launch,
/// user prompts, `step_update` output, closing-question `result`, follow-up turn, and fresh
/// launch with an initial prompt.
#[test]
fn headless_agy_turn_state_tracks_prompts_step_updates_and_results() {
    let home = common::temp_home("pa-headless-agy-turn");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    let agents = proj.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("agy-stub.toml"),
        r#"name = "agy-stub"
launch = '''sh -c 'while IFS= read -r line; do case "$line" in *"__ASK__"*) printf "{\"event\":\"step_update\",\"step_update\":{\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"tool\",\"tool_name\":\"read_file\"}}\n" ;; *"__QUESTION__"*) printf "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"Proceed?\"}}\n" ;; *"__DONE__"*) printf "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"All done.\"}}\n" ;; esac; done' --'''

[detect]
kind = "none"
"#,
    )
    .unwrap();

    let wd = proj.to_str().unwrap().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();
    let info_of = |conn: &mut Connection, id: &str| {
        conn.list()
            .unwrap()
            .into_iter()
            .find(|i| i.name == id)
            .expect("session info")
    };
    let wait_state = |conn: &mut Connection,
                      id: &str,
                      what: &str,
                      ok: &dyn Fn(&protoagent_protocol::SessionInfo) -> bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let s = info_of(conn, id);
            if ok(&s) {
                return s;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}: {s:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    // 1. Launched without a prompt -> starts idle.
    let spec = NewAssignment {
        name: "agy-no-prompt".into(),
        agent: "agy-stub".into(),
        headless: true,
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, true, None).unwrap();
    wait_state(&mut conn, &a.id, "initial idle", &|s| {
        s.status == Status::Running && s.idle && s.waiting_since.is_empty()
    });

    // 2. User prompt + step_update -> busy (Running).
    let msg = protoagent_core::agent::AgentKind::Agy.headless_user_message("__ASK__");
    conn.input(&a.id, msg.as_bytes()).unwrap();
    wait_state(&mut conn, &a.id, "running after prompt", &|s| {
        !s.idle && s.waiting_since.is_empty()
    });

    // 3. Result ending in a question -> idle + waiting_since set.
    let q = protoagent_core::agent::AgentKind::Agy.headless_user_message("__QUESTION__");
    conn.input(&a.id, q.as_bytes()).unwrap();
    wait_state(&mut conn, &a.id, "waiting on closing question", &|s| {
        s.idle && !s.waiting_since.is_empty()
    });

    // 4. Follow-up user message + step_update -> busy (Running), waiting cleared.
    let msg2 = protoagent_core::agent::AgentKind::Agy.headless_user_message("__ASK__");
    conn.input(&a.id, msg2.as_bytes()).unwrap();
    wait_state(&mut conn, &a.id, "running after follow-up prompt", &|s| {
        !s.idle && s.waiting_since.is_empty()
    });

    // 5. Plain result -> idle, waiting empty.
    let done = protoagent_core::agent::AgentKind::Agy.headless_user_message("__DONE__");
    conn.input(&a.id, done.as_bytes()).unwrap();
    wait_state(&mut conn, &a.id, "idle after plain result", &|s| {
        s.idle && s.waiting_since.is_empty()
    });

    // 5b. Non-TurnStart trigger -> stub emits step_update alone, flipping idle to false.
    conn.input(&a.id, b"{\"event\":\"ping\",\"tag\":\"__ASK__\"}\n")
        .unwrap();
    wait_state(&mut conn, &a.id, "running from step_update alone", &|s| {
        !s.idle && s.waiting_since.is_empty()
    });
    conn.input(&a.id, b"{\"event\":\"ping\",\"tag\":\"__DONE__\"}\n")
        .unwrap();
    wait_state(&mut conn, &a.id, "idle after second plain result", &|s| {
        s.idle && s.waiting_since.is_empty()
    });

    conn.call_stop(&a.id).unwrap();

    // 6. Fresh launch with an initial prompt -> immediately busy (idle == false).
    let spec_with_prompt = NewAssignment {
        name: "agy-with-prompt".into(),
        agent: "agy-stub".into(),
        prompt: "start working".into(),
        headless: true,
        ..Default::default()
    };
    let b = new_assignment(&mut conn, &wd, spec_with_prompt, true, None).unwrap();
    let s = info_of(&mut conn, &b.id);
    assert!(
        !s.idle,
        "fresh headless agy launch with prompt must start busy: {s:?}"
    );
    assert!(s.waiting_since.is_empty());

    conn.call_stop(&b.id).unwrap();
    let _ = std::fs::remove_dir_all(&home);
}
