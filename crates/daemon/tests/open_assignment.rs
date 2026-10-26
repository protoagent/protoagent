//! core::daemon::open_assignment — the one "open an assignment" both clients use: the session
//! runs, and the assignment file gets the agent session id, status running, open time.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_core::store::{Assignment, Store};
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use std::os::unix::net::UnixListener;
use std::sync::Arc;

#[test]
fn open_assignment_starts_the_session_and_records_it() {
    let home = std::env::temp_dir().join(format!("pa-open-assignment-{}", std::process::id()));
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
    let proj = home.join("proj");
    let agents = proj.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    // like claude --session-id: the id is assigned before launch
    std::fs::write(
        agents.join("probe.toml"),
        "name = \"probe\"\nlaunch = \"echo id={session_id}; sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let store = Store::open(proj.to_str().unwrap()).unwrap();
    let a = Assignment {
        id: "c0ffee01".into(),
        name: "job".into(),
        agent: "probe".into(),
        workdir: store.workdir.to_string_lossy().to_string(),
        status: "created".into(),
        ..Default::default()
    };
    store.save(&a).unwrap();

    let mut conn = Connection::connect().unwrap();
    let opened = protoagent_core::daemon::open_assignment(&mut conn, &store, "job").unwrap();
    let saved = store.get("job").unwrap();
    assert_eq!(saved.status, "running");
    assert!(!saved.last_opened_at.is_empty());
    assert!(
        !saved.agent_session_id.is_empty(),
        "the preassigned id is recorded"
    );
    assert_eq!(saved.agent_session_id, opened.agent_session_id);
    assert_eq!(
        manager.reg.get("c0ffee01").unwrap().snapshot().status,
        protoagent_protocol::Status::Running
    );

    // opening again reuses the running session and keeps the id
    protoagent_core::daemon::open_assignment(&mut conn, &store, "job").unwrap();
    assert_eq!(
        store.get("job").unwrap().agent_session_id,
        saved.agent_session_id
    );
    let _ = manager.stop("c0ffee01");
}
