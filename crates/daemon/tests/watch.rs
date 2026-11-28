//! `Watch` pushes the session list: right away, when a session starts, ends and is deleted —
//! the window does not poll.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{SessionInfo, Status};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn watch_pushes_session_changes() {
    let home = common::temp_home("pa-watch");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("short.toml"),
        "name = \"short\"\nlaunch = \"sleep 1\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();

    let (tx, rx) = crossbeam_channel::unbounded::<Vec<SessionInfo>>();
    let mut watch = Connection::connect_to(&sock).unwrap().watch().unwrap();
    std::thread::spawn(move || {
        while let Ok(list) = watch.next_update() {
            if tx.send(list).is_err() {
                return;
            }
        }
    });
    // wait for an update that satisfies `ok`; the timeout is far below any polling interval
    let wait = |what: &str, ok: &dyn Fn(&[SessionInfo]) -> bool| loop {
        let list = rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|_| panic!("no update: {what}"));
        if ok(&list) {
            return;
        }
    };
    let status = |l: &[SessionInfo]| l.iter().find(|s| s.name == "w").map(|s| s.status);

    wait("initial list", &|l| l.is_empty());
    manager
        .create(
            "w",
            "short",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();
    wait("started", &|l| status(l) == Some(Status::Running));
    wait(
        "exited",
        &|l| matches!(status(l), Some(s) if s != Status::Running),
    );
    manager.delete("w").unwrap();
    wait("deleted", &|l| status(l).is_none());
}

/// Every assignment write moves `projects_gen` on the watch within a second, so the window
/// reloads a project when it changed instead of polling.
#[test]
fn watch_pushes_project_generation() {
    use protoagent_core::client::daemon::{delete_assignment, new_assignment, update_assignment};
    let home = common::temp_home("pa-watch-gen");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("idle.toml"),
        "name = \"idle\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let wd = workdir.to_string_lossy().to_string();

    let (tx, rx) = crossbeam_channel::unbounded::<Option<u64>>();
    let mut watch = Connection::connect_to(&sock).unwrap().watch().unwrap();
    std::thread::spawn(move || {
        while let Ok(u) = watch.next_full() {
            if tx.send(u.projects_gen).is_err() {
                return;
            }
        }
    });
    let first = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let mut gen = first.expect("a new daemon sends projects_gen");
    let mut moved = |what: &str| loop {
        let g = rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap_or_else(|_| panic!("gen did not move within 1 s: {what}"))
            .unwrap();
        if g != gen {
            gen = g;
            return;
        }
    };

    let mut conn = Connection::connect_to(&sock).unwrap();
    let spec = protoagent_protocol::NewAssignment {
        name: "job".into(),
        agent: "idle".into(),
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, false, None).unwrap();
    moved("new");
    let patch = protoagent_protocol::AssignmentPatch {
        name: Some("job2".into()),
        ..Default::default()
    };
    update_assignment(&mut conn, &wd, &a.id, patch).unwrap();
    moved("update");
    delete_assignment(&mut conn, &wd, &a.id).unwrap();
    moved("delete");
    let _ = std::fs::remove_dir_all(&home);
}

/// An idle daemon still writes to a watch client every 5 s, though the watchdog wakes the
/// stream every second with an unchanged list: a failed write is how a gone client is found (#364).
#[test]
fn watch_heartbeat_on_an_idle_daemon() {
    let home = common::temp_home("pa-watch-beat");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let mut watch = Connection::connect_to(&sock).unwrap().watch().unwrap();
    assert!(watch.next_update().unwrap().is_empty());
    let (tx, rx) = crossbeam_channel::unbounded();
    std::thread::spawn(move || {
        let _ = tx.send(watch.next_update().map(|l| l.len()).ok());
    });
    let beat = rx.recv_timeout(Duration::from_secs(8));
    assert_eq!(beat, Ok(Some(0)), "no heartbeat within 8 s");
}

/// An idle daemon's watchdog does not bump the registry generation every second.
#[test]
fn idle_daemon_does_not_churn_registry_generation() {
    let home = common::temp_home("pa-watch-idle-gen");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let gen0 = manager.reg.generation();
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(
        manager.reg.generation(),
        gen0,
        "idle watchdog must not wake watchers every second"
    );
    let _ = std::fs::remove_dir_all(&home);
}
