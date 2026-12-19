//! A headless agent's `can_use_tool` question makes the session wait; the answer reaches its
//! stdin as one `control_response`, once. Its own test binary: each daemon reaps any child of
//! the process (waitpid), so two Managers in one binary take each other's exit codes.

mod common;

use protoagent_core::client::daemon::new_assignment;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::NewAssignment;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn a_question_waits_and_is_answered_once() {
    let home = common::temp_home("pa-headless-perm");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    let agents = proj.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    // asks the way the CLI does, then echoes its stdin (the answers) back to stdout and
    // replies to an interrupt as the CLI does
    let ask = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Write","input":{}}}"#;
    let ask_file = home.join("ask.jsonl");
    std::fs::write(&ask_file, format!("{ask}\n")).unwrap();
    let reply_file = home.join("reply.sed");
    std::fs::write(
        &reply_file,
        r#"s/.*"subtype":"interrupt"},"request_id":"\([^"]*\)".*/{"type":"control_response","response":{"subtype":"success","request_id":"\1","response":{}}}/"#,
    )
    .unwrap();
    std::fs::write(
        agents.join("claude-ask.toml"),
        format!(
            "name = \"claude-ask\"\nlaunch = \"sh -c 'cat {}; exec sed -u -f {}' --\"\n\n[detect]\nkind = \"none\"\n",
            ask_file.display(),
            reply_file.display()
        ),
    )
    .unwrap();
    let wd = proj.to_str().unwrap().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();
    let spec = NewAssignment {
        name: "perm".into(),
        agent: "claude-ask".into(),
        headless: true,
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, true, None).unwrap();
    let info = |conn: &mut Connection| {
        conn.list()
            .unwrap()
            .into_iter()
            .find(|i| i.name == a.id)
            .unwrap()
    };
    common::wait_for("waiting on the question", Duration::from_secs(10), || {
        info(&mut conn).waiting_msg == "Allow Write?"
    });

    let deny = protoagent_protocol::PermissionDecision::Deny {
        message: "no".into(),
        interrupt: false,
    };
    assert!(
        conn.answer_permission(&a.id, "r1", serde_json::json!({}))
            .is_err(),
        "no behavior"
    );
    conn.session_permission(&a.id, "r1", deny.clone()).unwrap();
    assert!(
        info(&mut conn).waiting_since.is_empty(),
        "the answer ends the wait"
    );
    let again = conn
        .answer_permission(&a.id, "r1", deny.to_legacy_claude())
        .unwrap_err()
        .to_string();
    assert!(again.contains("no pending question"), "{again}");

    let log = protoagent_core::paths::logs_dir(&home).join(format!("{}.log", a.id));
    common::wait_for("the answer on stdin", Duration::from_secs(10), || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .any(|l| {
                serde_json::from_str::<serde_json::Value>(l).is_ok_and(|v| {
                    v["type"] == "control_response"
                        && v["response"]["request_id"] == "r1"
                        && v["response"]["response"]["behavior"] == "deny"
                })
            })
    });

    // a client that asks for the feed gets it as one snapshot line, the question in it
    let att = Connection::connect_to(&sock).unwrap();
    let mut stream = att.attach_with(&a.id, 0, true).unwrap();
    let mut got = Vec::new();
    let t0 = std::time::Instant::now();
    loop {
        assert!(t0.elapsed() < Duration::from_secs(5), "tail_end");
        if let Ok(Some(protoagent_protocol::AttachEvent::TailEnd { .. })) = stream.pump(&mut got) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        got.starts_with(br#"{"type":"protoagent_feed""#),
        "{}",
        String::from_utf8_lossy(&got)
    );
    let mut feed = protoagent_core::feed::Stream::default();
    assert!(feed.push(&got));
    assert!(feed.feed.items.iter().any(|i| matches!(
        i,
        protoagent_core::feed::Item::Permission { request_id, .. } if request_id == "r1"
    )));
    drop(stream);

    // the CLI's reply comes back as the call's result
    conn.interrupt(&a.id).unwrap();
    let other = conn
        .control(&a.id, serde_json::json!({"subtype": "no_such_request"}))
        .unwrap_err()
        .to_string();
    assert!(other.contains("not supported"), "{other}");
    conn.call_stop(&a.id).unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

/// The real CLI asks before a Write (`--permission-prompt-tool stdio`), and an allow lets the
/// tool run. Needs a logged-in `claude` on PATH, about a cent:
/// `cargo test -p protoagent-daemon --test headless_permission -- --ignored`.
#[test]
#[ignore]
fn a_real_claude_asks_and_an_allow_runs_the_tool() {
    let home = common::temp_home("pa-headless-perm-live");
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
        prompt: "Create the file t.txt containing ok using the Write tool, then reply done.".into(),
        headless: true,
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, true, None).unwrap();
    let log = protoagent_core::paths::logs_dir(&home).join(format!("{}.log", a.id));
    let ask = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find(|v| v["request"]["subtype"] == "can_use_tool")
    };
    common::wait_for("a can_use_tool question", Duration::from_secs(120), || {
        ask().is_some()
    });
    let q = ask().unwrap();
    let allow = serde_json::json!({"behavior": "allow", "updatedInput": q["request"]["input"]});
    conn.answer_permission(&a.id, q["request_id"].as_str().unwrap(), allow)
        .unwrap();
    common::wait_for("the tool ran", Duration::from_secs(120), || {
        std::fs::read_to_string(proj.join("t.txt")).is_ok_and(|t| t.contains("ok"))
    });
    conn.call_stop(&a.id).unwrap();
    let _ = std::fs::remove_dir_all(&home);
}
