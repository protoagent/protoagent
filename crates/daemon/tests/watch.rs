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

#[test]
fn watch_delta_streams_snapshot_deltas_and_revisions() {
    use protoagent_protocol::client::WatchEvent;
    use protoagent_protocol::WatchDeltaFrame;

    let home = common::temp_home("pa-watch-delta");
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

    // Raw delta stream to assert `changed` omits unchanged siblings.
    let mut raw = Connection::connect_to(&sock)
        .unwrap()
        .watch_delta()
        .unwrap();
    let mut client = Connection::connect_to(&sock).unwrap().watch_best().unwrap();
    assert!(client.is_delta());

    match raw.next_frame().unwrap() {
        WatchDeltaFrame::Snapshot {
            sessions,
            health_rev,
            machine_rev,
            ..
        } => {
            assert!(sessions.is_empty());
            assert!(health_rev >= 1 && machine_rev >= 1);
        }
        other => panic!("expected snapshot, got {other:?}"),
    }
    let init_health_rev = match client.next_event().unwrap() {
        WatchEvent::Update {
            sessions: Some(list),
            revisions,
        } => {
            assert!(list.is_empty());
            revisions.health_rev.expect("health_rev")
        }
        other => panic!("expected initial update, got {other:?}"),
    };

    manager
        .create(
            "a",
            "idle",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();
    let wait_raw = |raw: &mut protoagent_protocol::client::WatchDeltaStream,
                    pred: &dyn Fn(&WatchDeltaFrame) -> bool| {
        let t0 = std::time::Instant::now();
        loop {
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "timed out waiting for delta"
            );
            let f = raw.next_frame().unwrap();
            if pred(&f) {
                return f;
            }
        }
    };
    let _ = wait_raw(
        &mut raw,
        &|f| matches!(f, WatchDeltaFrame::Delta { changed, .. } if changed.iter().any(|s| s.name == "a")),
    );

    manager
        .create(
            "b",
            "idle",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();
    let added_b = wait_raw(
        &mut raw,
        &|f| matches!(f, WatchDeltaFrame::Delta { changed, .. } if changed.iter().any(|s| s.name == "b")),
    );
    if let WatchDeltaFrame::Delta {
        changed, removed, ..
    } = added_b
    {
        assert!(
            !changed.iter().any(|s| s.name == "a"),
            "unchanged sibling 'a' should not be resent in delta: {changed:?}"
        );
        assert!(removed.is_empty());
    }

    manager.delete("a").unwrap();
    let removed_a = wait_raw(
        &mut raw,
        &|f| matches!(f, WatchDeltaFrame::Delta { removed, .. } if removed.iter().any(|n| n == "a")),
    );
    if let WatchDeltaFrame::Delta {
        changed, removed, ..
    } = removed_a
    {
        assert!(removed.iter().any(|n| n == "a"));
        assert!(!changed.iter().any(|s| s.name == "b"));
    }

    // Drain WatchClient until it reflects {"b"} and check health_rev advanced on halt(true).
    manager.halt(true).unwrap();
    let t0 = std::time::Instant::now();
    let mut saw_b_only = false;
    let mut saw_health_bump = false;
    while t0.elapsed() < Duration::from_secs(5) && !(saw_b_only && saw_health_bump) {
        if let WatchEvent::Update {
            sessions,
            revisions,
        } = client.next_event().unwrap()
        {
            if let Some(list) = sessions {
                let names: Vec<&str> = list.iter().map(|s| s.name.as_str()).collect();
                if names == vec!["b"] {
                    saw_b_only = true;
                }
            }
            if revisions.health_rev.is_some_and(|r| r > init_health_rev) {
                saw_health_bump = true;
            }
        }
    }
    assert!(saw_b_only, "WatchClient did not converge to [\"b\"]");
    assert!(saw_health_bump, "halt(true) did not bump health_rev");
    let _ = manager.stop("b");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn watch_delta_idle_heartbeat_is_tiny_ping() {
    use protoagent_protocol::WatchDeltaFrame;

    let home = common::temp_home("pa-watch-delta-ping");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let mut watch = Connection::connect_to(&sock)
        .unwrap()
        .watch_delta()
        .unwrap();
    assert!(matches!(
        watch.next_frame().unwrap(),
        WatchDeltaFrame::Snapshot { .. }
    ));
    let (tx, rx) = crossbeam_channel::unbounded();
    std::thread::spawn(move || {
        let _ = tx.send(watch.next_frame().ok());
    });
    let frame = rx
        .recv_timeout(Duration::from_secs(8))
        .expect("no ping heartbeat within 8 s")
        .expect("stream closed");
    assert_eq!(frame, WatchDeltaFrame::Ping);
    assert_eq!(serde_json::to_vec(&frame).unwrap(), br#"{"type":"ping"}"#);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn watch_best_falls_back_to_legacy_watch_when_cap_absent() {
    use protoagent_protocol::client::WatchEvent;
    use protoagent_protocol::{
        read_frame, read_json, write_json, Hello, HelloAck, Request, SessionsUpdate, WireRequest,
        PROTO_VERSION,
    };
    use std::os::unix::net::UnixListener;

    let home = common::temp_home("pa-watch-fallback");
    let sock = home.join("old.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let srv = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _hello: Hello = read_json(&mut s).unwrap();
        write_json(
            &mut s,
            &HelloAck {
                proto: PROTO_VERSION,
                server: "old".into(),
                caps: Some(vec![]),
            },
        )
        .unwrap();
        let (_, payload) = read_frame(&mut s).unwrap();
        let wire = WireRequest::from_slice(&payload).unwrap();
        assert!(
            matches!(wire.action, Request::Watch),
            "expected legacy Watch when watch_delta cap absent, got {:?}",
            wire.action
        );
        write_json(&mut s, &serde_json::json!({"id": wire.id, "ok": true})).unwrap();
        let update = SessionsUpdate {
            sessions: vec![],
            projects_gen: Some(3),
        };
        write_json(&mut s, &update).unwrap();
        // Identical heartbeat frame should map to WatchEvent::Keepalive.
        write_json(&mut s, &update).unwrap();
    });

    let mut client = Connection::connect_to(&sock).unwrap().watch_best().unwrap();
    assert!(!client.is_delta());
    match client.next_event().unwrap() {
        WatchEvent::Update {
            sessions: Some(list),
            revisions,
        } => {
            assert!(list.is_empty());
            assert_eq!(revisions.projects_gen, Some(3));
            assert_eq!(revisions.health_rev, None);
        }
        other => panic!("expected initial legacy update, got {other:?}"),
    }
    assert!(matches!(
        client.next_event().unwrap(),
        WatchEvent::Keepalive
    ));
    srv.join().unwrap();
    let _ = std::fs::remove_dir_all(&home);
}
