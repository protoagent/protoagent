//! Errors over the socket carry a code: the window closes the pane of a deleted session by
//! `not_found`, not by matching the message text.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::is_not_found;
use std::collections::BTreeMap;
use std::sync::Arc;

#[test]
fn missing_session_is_reported_by_code() {
    let home = common::temp_home("pa-error-codes");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("quick.toml"),
        "name = \"quick\"\nlaunch = \"true\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();

    // attach (the window's terminal worker) and a control request, to a session that is gone
    let e = Connection::connect_to(&sock)
        .unwrap()
        .attach_at("gone", 0)
        .err()
        .expect("attach fails");
    assert!(is_not_found(&e), "attach: {e:#}");
    let e = Connection::connect_to(&sock)
        .unwrap()
        .call_stop("gone")
        .unwrap_err();
    assert!(is_not_found(&e), "stop: {e:#}");

    // another error is not mistaken for "not found"
    manager
        .create(
            "q",
            "quick",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();
    let t0 = std::time::Instant::now();
    while manager.reg.get("q").unwrap().status() == protoagent_protocol::Status::Running {
        assert!(t0.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let e = Connection::connect_to(&sock)
        .unwrap()
        .call_stop("q")
        .unwrap_err();
    assert!(!is_not_found(&e), "not running is a different error: {e:#}");
}

#[test]
fn oversized_response_returns_too_large_and_preserves_connection() {
    use protoagent_daemon::registry::Session;
    use protoagent_protocol::{is_too_large, DaemonError, SessionInfo, Status, ERR_TOO_LARGE};

    let home = common::temp_home("pa-error-too-large");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);

    let big_cmd = "x".repeat(10_000);
    for i in 0..500 {
        let name = format!("s-{i:04}");
        let info = SessionInfo {
            name: name.clone(),
            cmd: big_cmd.clone(),
            workdir: home.display().to_string(),
            status: Status::Stopped,
            ..Default::default()
        };
        let session = Arc::new(Session::new(
            &name,
            "claude",
            "claude",
            info,
            None,
            &home.join("logs"),
        ));
        manager.reg.sessions.write().unwrap().insert(name, session);
    }

    let mut conn = Connection::connect_to(&sock).unwrap();
    let err = conn.list().unwrap_err();
    assert!(is_too_large(&err), "expected too_large: {err:#}");
    assert_eq!(
        err.downcast_ref::<DaemonError>()
            .and_then(|d| d.code.as_deref()),
        Some(ERR_TOO_LARGE)
    );
    // Connection remains open and usable for subsequent requests.
    assert!(conn.call(&protoagent_protocol::Request::Health).is_ok());
    let _ = std::fs::remove_dir_all(&home);
}
