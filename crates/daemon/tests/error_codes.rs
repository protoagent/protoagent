//! Errors over the socket carry a code: the window closes the pane of a deleted session by
//! `not_found`, not by matching the message text. Separate file: PROTOAGENT_HOME is global.

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::is_not_found;
use std::collections::BTreeMap;
use std::os::unix::net::UnixListener;
use std::sync::Arc;

#[test]
fn missing_session_is_reported_by_code() {
    let home = std::env::temp_dir().join(format!("pa-error-codes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let listener = UnixListener::bind(home.join("daemon.sock")).unwrap();
    {
        let manager = Arc::clone(&manager);
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let m = Arc::clone(&manager);
                std::thread::spawn(move || protoagent_daemon::server::serve(m, s));
            }
        });
    }
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("quick.toml"),
        "name = \"quick\"\nlaunch = \"true\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();

    // attach (the window's terminal worker) and a control request, to a session that is gone
    let e = Connection::connect()
        .unwrap()
        .attach_at("gone", 0)
        .err()
        .expect("attach fails");
    assert!(is_not_found(&e), "attach: {e:#}");
    let e = Connection::connect()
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
    let e = Connection::connect().unwrap().call_stop("q").unwrap_err();
    assert!(!is_not_found(&e), "not running is a different error: {e:#}");
}
