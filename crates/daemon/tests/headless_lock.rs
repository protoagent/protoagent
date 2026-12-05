//! Its own test binary: each daemon reaps any child of the process (waitpid), so two
//! Managers in one binary take each other's exit codes.

mod common;

use protoagent_core::client::daemon::new_assignment;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::NewAssignment;
use std::sync::Arc;
use std::time::Duration;

/// Two sessions never run one agent conversation (the CLI would silently fork its
/// transcript), and a headless agent's stderr lands in its own `<name>.stderr`.
#[test]
fn one_conversation_runs_once_and_stderr_has_its_file() {
    let home = common::temp_home("pa-headless-lock");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    let agents = proj.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("claude-echo.toml"),
        "name = \"claude-echo\"\nlaunch = \"sh -c 'echo oops >&2; exec cat' --\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let wd = proj.to_str().unwrap().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();
    let spec = |name: &str| NewAssignment {
        name: name.into(),
        agent: "claude-echo".into(),
        agent_session_id: "same-sid".into(),
        headless: true,
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec("first"), true, None).unwrap();
    let err = new_assignment(&mut conn, &wd, spec("second"), true, None)
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(err.contains("already running"), "second start: {err:?}");
    let stderr = protoagent_core::paths::logs_dir(&home).join(format!("{}.stderr", a.id));
    common::wait_for("stderr in its file", Duration::from_secs(10), || {
        std::fs::read_to_string(&stderr).is_ok_and(|t| t.contains("oops"))
    });
    conn.call_stop(&a.id).unwrap();
    let _ = std::fs::remove_dir_all(&home);
}
