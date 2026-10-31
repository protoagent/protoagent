//! Assignment requests — the daemon is the only writer of assignment files. Open: the session
//! runs, the file gets the agent session id, status running, open time. New/update/delete,
//! and parallel writers do not lose each other's changes.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_core::daemon::{
    delete_assignment, new_assignment, open_assignment, update_assignment,
};
use protoagent_core::store::{AssignmentStatus, Store};
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{AssignmentPatch, NewAssignment};
use std::os::unix::net::UnixListener;
use std::sync::Arc;

#[test]
fn assignments_are_written_by_the_daemon() {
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
    let wd = proj.to_str().unwrap().to_string();
    let store = Store::open(&wd).unwrap();
    let mut conn = Connection::connect().unwrap();
    let spec = |name: &str, unique_name| NewAssignment {
        name: name.into(),
        unique_name,
        agent: "probe".into(),
        ..Default::default()
    };

    // new: written as created, unknown agent and a taken name are refused
    let a = new_assignment(&mut conn, &wd, spec("job", false), false, None).unwrap();
    assert_eq!(store.get("job").unwrap().id, a.id);
    assert_eq!(a.status, AssignmentStatus::Created);
    let mut bad = spec("other", false);
    bad.agent = "nope".into();
    assert!(new_assignment(&mut conn, &wd, bad, false, None).is_err());
    assert!(
        store.get("other").is_err(),
        "nothing written for an unknown agent"
    );
    assert!(new_assignment(&mut conn, &wd, spec("job", false), false, None).is_err());
    for mem_max in ["lots", "0G"] {
        let mut bad = spec("other", false);
        bad.mem_max = mem_max.into();
        assert!(new_assignment(&mut conn, &wd, bad, false, None).is_err());
        assert!(store.get("other").is_err(), "nothing written for {mem_max}");
    }
    let mut limited = spec("limited", false);
    limited.mem_max = " 2G ".into();
    new_assignment(&mut conn, &wd, limited, false, None).unwrap();
    assert_eq!(store.get("limited").unwrap().mem_max, "2G");

    // a role's session carries its link and its memory limit to the running session
    let mut limited = spec("from-role", false);
    limited.role = "r1".into();
    limited.mem_max = "2G".into();
    let r = new_assignment(&mut conn, &wd, limited, true, None).unwrap();
    assert_eq!(store.get(&r.id).unwrap().role, "r1");
    let info = conn.list().unwrap().into_iter().find(|i| i.name == r.id);
    assert_eq!(info.unwrap().mem_limit, "2G");
    conn.call_stop(&r.id).unwrap();

    let opened = open_assignment(&mut conn, &wd, "job").unwrap();
    let saved = store.get("job").unwrap();
    assert_eq!(saved.status, AssignmentStatus::Running);
    assert!(!saved.last_opened_at.is_empty());
    assert!(
        !saved.agent_session_id.is_empty(),
        "the preassigned id is recorded"
    );
    assert_eq!(saved.agent_session_id, opened.agent_session_id);
    assert_eq!(
        manager.reg.get(&a.id).unwrap().snapshot().status,
        protoagent_protocol::Status::Running
    );

    // opening again reuses the running session and keeps the id
    open_assignment(&mut conn, &wd, "job").unwrap();
    assert_eq!(
        store.get("job").unwrap().agent_session_id,
        saved.agent_session_id
    );

    // update (pin): rename + role; a taken name is refused
    let pin = |name: &str| AssignmentPatch {
        name: Some(name.into()),
        adhoc: Some(false),
        ..Default::default()
    };
    new_assignment(&mut conn, &wd, spec("taken", false), false, None).unwrap();
    assert!(update_assignment(&mut conn, &wd, "job", pin("taken")).is_err());
    let pinned = update_assignment(&mut conn, &wd, "job", pin("lead")).unwrap();
    assert_eq!((pinned.name.as_str(), pinned.adhoc), ("lead", false));
    assert_eq!(
        store.get(&a.id).unwrap().agent_session_id,
        saved.agent_session_id
    );

    // parallel writers: each unique name is decided under the lock, none lost or doubled
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let wd = wd.clone();
            std::thread::spawn(move || {
                let mut c = Connection::connect().unwrap();
                new_assignment(&mut c, &wd, spec("quick", true), false, None)
                    .unwrap()
                    .name
            })
        })
        .collect();
    let mut names: Vec<String> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 8, "{names:?}");
    let quick = store
        .list()
        .unwrap()
        .into_iter()
        .filter(|x| x.name.starts_with("quick"))
        .count();
    assert_eq!(quick, 8);

    // delete: the session, its logs and the file
    delete_assignment(&mut conn, &wd, "lead").unwrap();
    assert!(store.get(&a.id).is_err());
    assert!(manager.reg.get(&a.id).is_err());
}
