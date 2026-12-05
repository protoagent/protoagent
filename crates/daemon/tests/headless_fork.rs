//! A headless Claude session forked at one of its messages keeps the conversation up to it.
//! Its own test binary: each daemon reaps any child of the process (waitpid).

mod common;

use protoagent_core::client::daemon::new_assignment;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::NewAssignment;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn events(log: &Path) -> Vec<Value> {
    (std::fs::read_to_string(log).unwrap_or_default().lines())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn results(log: &Path) -> usize {
    events(log).iter().filter(|v| v["type"] == "result").count()
}

fn say(conn: &mut Connection, id: &str, text: &str) {
    let line = protoagent_core::agent::AgentKind::Claude.headless_user_message(text);
    conn.input(id, line.as_bytes()).unwrap();
}

/// Needs a logged-in `claude` on PATH, a few cents:
/// `cargo test -p protoagent-daemon --test headless_fork -- --ignored`.
#[test]
#[ignore]
fn a_real_claude_forks_at_a_message() {
    let home = common::temp_home("pa-headless-fork");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let wd = proj.to_str().unwrap().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();
    let spec = |prompt: &str| NewAssignment {
        name: "src".into(),
        unique_name: true,
        agent: "claude".into(),
        args: vec!["--model".into(), "haiku".into()],
        prompt: prompt.into(),
        headless: true,
        ..Default::default()
    };
    let a = new_assignment(
        &mut conn,
        &wd,
        spec("Remember the word ALPHA. Reply ok."),
        true,
        None,
    )
    .unwrap();
    let logs = protoagent_core::paths::logs_dir(&home);
    let log = logs.join(format!("{}.log", a.id));
    common::wait_for("the first turn", Duration::from_secs(120), || {
        results(&log) >= 1
    });
    say(&mut conn, &a.id, "Remember the word BETA. Reply ok.");
    common::wait_for("the second turn", Duration::from_secs(120), || {
        results(&log) >= 2
    });
    let ev = events(&log);
    let sid = ev.iter().find(|v| v["subtype"] == "init").unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let first = ev
        .iter()
        .find(|v| v["type"] == "user" && v["message"]["content"].is_string())
        .unwrap()["uuid"]
        .as_str()
        .unwrap()
        .to_string();

    let fork = NewAssignment {
        fork_at: first,
        ..spec("")
    };
    let f = new_assignment(&mut conn, &wd, fork, false, Some(sid)).unwrap();
    let flog = logs.join(format!("{}.log", f.id));
    say(
        &mut conn,
        &f.id,
        "List every word I asked you to remember, nothing else.",
    );
    common::wait_for("the fork's turn", Duration::from_secs(120), || {
        results(&flog) >= 1
    });
    let reply: String = (events(&flog).iter())
        .filter(|v| v["type"] == "assistant")
        .flat_map(|v| {
            v["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|b| b["text"].as_str().map(str::to_string))
        .collect();
    assert!(
        reply.contains("ALPHA") && !reply.contains("BETA"),
        "{reply}"
    );
    let _ = conn.call_stop(&a.id);
    let _ = conn.call_stop(&f.id);
    let _ = std::fs::remove_dir_all(&home);
}
