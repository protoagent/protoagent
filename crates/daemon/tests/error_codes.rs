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

/// Until the engine (T6) every pipeline request answers `not_implemented`, by code.
#[test]
fn pipeline_requests_are_not_implemented_yet() {
    use protoagent_protocol::{DaemonError, RunVerb, ERR_NOT_IMPLEMENTED};
    let home = common::temp_home("pa-err-pipe");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);
    let mut c = Connection::connect_to(&sock).unwrap();
    let wd = home.to_string_lossy().to_string();
    let errs = [
        c.pipelines(&wd).err(),
        c.run_start(&wd, "p", "t", false).err(),
        c.runs(&wd).err(),
        c.run_action(&wd, "r", RunVerb::Approve, "").err(),
        c.run_delete(&wd, "r").err(),
        c.handoff("s", Some("why".into())).err(),
    ];
    for e in errs {
        let e = e.expect("not implemented yet");
        let d = e.downcast_ref::<DaemonError>().expect("a daemon answer");
        assert_eq!(d.code.as_deref(), Some(ERR_NOT_IMPLEMENTED), "{e:#}");
        assert_eq!(d.message, "pipelines are not implemented in this daemon");
        assert!(!is_not_found(&e));
    }
}
