//! E2E: full session lifecycle through Manager (real PTY).

mod common;

use protoagent_core::profiles::Profile;
use protoagent_daemon::hub::HubEvent;
use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use protoagent_daemon::log::RotatingLog;
use protoagent_protocol::client::{AttachEvent, AttachStream, Connection};

/// Collects output until an event matching `want` arrives (or 3s elapses).
fn pump_until(
    stream: &mut AttachStream,
    want: impl Fn(&AttachEvent) -> bool,
) -> (Vec<u8>, Option<AttachEvent>) {
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(Some(ev)) = stream.pump(&mut out) {
            if want(&ev) {
                return (out, Some(ev));
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    (out, None)
}

#[test]
fn log_tail_is_newest_after_rotation() {
    let dir = std::env::temp_dir().join(format!("pa-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut log = RotatingLog::new(dir.join("s"), dir.clone());
    log.max_size = 10;
    for chunk in [b"aaaaaaaa", b"bbbbbbbb", b"cccccccc"] {
        log.append(chunk);
    }
    assert_eq!(log.tail(12), b"bbbbcccccccc");
    assert_eq!(log.total_len(), 24);
    // a new RotatingLog on top of an existing file sees its size
    assert_eq!(RotatingLog::new(dir.join("s"), dir).total_len(), 24);
}

#[test]
fn session_lifecycle_echo_input_resume() {
    let home = common::temp_home("pa-daemon-e2e");
    let sock = home.join("daemon.sock");
    let daemon_pid = std::process::id() as i32;
    let manager = Arc::new(Manager::new(home.clone(), daemon_pid));
    manager.start_background_tasks();

    let workdir = home.join("work");
    std::fs::create_dir_all(&workdir).unwrap();

    // echo-agent profile: reads a line from stdin, replies
    let agents_dir = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("probe.toml"),
        r#"name = "probe"
launch = "while read -r l; do echo \"got:$l\"; done"

[detect]
kind = "none"
"#,
    )
    .unwrap();
    let profile = Profile {
        name: "probe".into(),
        launch: "while read -r l; do echo \"got:$l\"; done".into(),
        env: BTreeMap::new(),
        ..Profile::builtin("claude").unwrap()
    };

    // create
    let info = manager
        .create(
            "e2e",
            &profile.name,
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");
    assert_eq!(info.status, protoagent_protocol::Status::Running);
    assert!(info.pid > 0);

    let session = manager.reg.get("e2e").unwrap();

    // subscribe to output
    let (sub_id, rx) = session.hub.subscribe();

    // input → agent should reply "got:hello"
    session
        .child
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .write(b"hello\n")
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got = false;
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(HubEvent::Output(data)) => {
                if String::from_utf8_lossy(&data).contains("got:hello") {
                    got = true;
                    break;
                }
            }
            Ok(_) => {}
            Err(crossbeam_channel::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }
    session.hub.unsubscribe(sub_id);
    assert!(got, "echo from agent not received");

    // attach over a real socket: tail → tail_end with offset = log length
    common::listen(&manager, &sock);
    let conn = Connection::connect_to(&sock).unwrap();
    let mut stream = conn.attach_at("e2e", 0).unwrap();
    let (out, ev) = pump_until(&mut stream, |e| matches!(e, AttachEvent::TailEnd { .. }));
    assert!(String::from_utf8_lossy(&out).contains("got:hello"));
    let total = session.log.lock().unwrap().total_len();
    assert!(matches!(ev, Some(AttachEvent::TailEnd { offset }) if offset == total));
    assert_eq!(stream.cursor, total);

    // resize does not panic or error
    session
        .child
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .resize(100, 30)
        .unwrap();

    // stop → stopped, quickly (previously waited 5s+3s because the done flag was not set)
    let t = Instant::now();
    manager.stop("e2e").unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(3),
        "stop: {:?}",
        t.elapsed()
    );
    // attach client receives status (previously the event was not parsed)
    let (_, ev) = pump_until(&mut stream, |e| matches!(e, AttachEvent::Status { .. }));
    assert!(matches!(ev, Some(AttachEvent::Status { ref status, .. }) if status == "stopped"));
    let cursor = stream.cursor;
    drop(stream);
    assert_eq!(
        session.status(),
        protoagent_daemon::registry::Status::Stopped
    );

    // a finished session's pane shows its last screen
    let conn = Connection::connect_to(&sock).unwrap();
    let mut last = conn.attach_at("e2e", 0).unwrap();
    let (out, _) = pump_until(&mut last, |e| matches!(e, AttachEvent::TailEnd { .. }));
    assert!(String::from_utf8_lossy(&out).contains("got:hello"));
    drop(last);

    // zero zombies after stop
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !protoagent_sys::proc_info(info.pid).is_some_and(|p| p.zombie),
        "zombie process after stop"
    );

    // log was preserved
    let tail = session.log.lock().unwrap().tail(4096);
    assert!(String::from_utf8_lossy(&tail).contains("got:hello"));

    // ensure → restart without losing log
    manager
        .ensure(
            "e2e",
            &profile.name,
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();
    let s2 = manager.reg.get("e2e").unwrap();
    assert_eq!(s2.status(), protoagent_daemon::registry::Status::Running);
    let tail2 = s2.log.lock().unwrap().tail(8192);
    assert!(
        String::from_utf8_lossy(&tail2).contains("got:hello"),
        "history lost after restart"
    );

    // reconnect with cursor: old output is not repeated
    let conn = Connection::connect_to(&sock).unwrap();
    let mut stream = conn.attach_at("e2e", cursor).unwrap();
    let (out, ev) = pump_until(&mut stream, |e| matches!(e, AttachEvent::TailEnd { .. }));
    assert!(ev.is_some());
    assert!(
        !String::from_utf8_lossy(&out).contains("got:hello"),
        "duplicate history"
    );
    drop(stream);

    // delete
    manager.delete("e2e").unwrap();
    assert!(manager.reg.get("e2e").is_err());
    assert!(
        !home.join("logs/e2e.log").exists() && !home.join("logs/e2e.log.deleted").exists(),
        "log completely deleted"
    );

    // ── resume-on-start: daemon shutdown → new daemon brings up running sessions
    let wd = workdir.to_string_lossy().to_string();
    let store = protoagent_core::store::Store::open_in(&home, &wd).unwrap();
    for id in ["keep", "user-stopped"] {
        store
            .save(&protoagent_core::store::Assignment {
                id: id.into(),
                name: id.into(),
                agent: "probe".into(),
                workdir: wd.clone(),
                ..Default::default()
            })
            .unwrap();
        manager
            .create(id, "probe", &wd, None, BTreeMap::new())
            .unwrap();
    }
    manager
        .reg
        .get("keep")
        .unwrap()
        .child
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .write(b"before\n")
        .unwrap();
    let keep = manager.reg.get("keep").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !String::from_utf8_lossy(&keep.log.lock().unwrap().tail(4096)).contains("got:before") {
        assert!(Instant::now() < deadline, "no reply before shutdown");
        std::thread::sleep(Duration::from_millis(20));
    }
    // stopped by the user → do not resume on next start
    manager.stop("user-stopped").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    // daemon SIGTERM handler path
    manager.reg.persist_now();
    manager
        .shutdown
        .store(true, std::sync::atomic::Ordering::SeqCst);
    manager.stop("keep").unwrap();

    let manager2 = Manager::new(home.clone(), daemon_pid);
    let names = manager2.load_persisted();
    assert_eq!(
        names,
        vec!["keep".to_string()],
        "resume only previously running sessions"
    );
    manager2.resume_on_start(&names);
    let s = manager2.reg.get("keep").unwrap();
    assert_eq!(s.status(), protoagent_daemon::registry::Status::Running);
    assert!(
        String::from_utf8_lossy(&s.log.lock().unwrap().tail(4096)).contains("got:before"),
        "history after resume-on-start"
    );
    assert_ne!(
        manager2.reg.get("user-stopped").unwrap().status(),
        protoagent_daemon::registry::Status::Running
    );
    manager2.stop("keep").unwrap();

    // ── discovery in daemon: unassigned id is found in background and written to assignment
    let sessions_dir = home.join("agent-store");
    std::fs::write(
        agents_dir.join("disc.toml"),
        format!(
            "name = \"disc\"\nlaunch = \"cat\"\n[detect]\nkind = \"file-glob\"\ndir = \"{}\"\n",
            sessions_dir.display()
        ),
    )
    .unwrap();
    std::fs::create_dir_all(&sessions_dir).unwrap();
    store
        .save(&protoagent_core::store::Assignment {
            id: "disc1".into(),
            name: "disc1".into(),
            agent: "disc".into(),
            workdir: wd.clone(),
            ..Default::default()
        })
        .unwrap();
    manager2
        .create("disc1", "disc", &wd, None, BTreeMap::new())
        .unwrap();
    std::fs::write(sessions_dir.join("sess-42.jsonl"), b"{}").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && store.get("disc1").unwrap().agent_session_id.is_empty() {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(store.get("disc1").unwrap().agent_session_id, "sess-42");
    assert_eq!(
        manager2
            .reg
            .get("disc1")
            .unwrap()
            .snapshot()
            .agent_session_id,
        "sess-42"
    );
    manager2.stop("disc1").unwrap();

    // ── fork: launch from the `fork` template with the source conversation id
    std::fs::write(
        agents_dir.join("forky.toml"),
        "name = \"forky\"\nlaunch = \"cat\"\nfork = \"echo forked-from-{session_id}; cat\"\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    manager2
        .fork("f1", "forky", &wd, "orig-123", BTreeMap::new())
        .unwrap();
    let s = manager2.reg.get("f1").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline
        && !String::from_utf8_lossy(&s.log.lock().unwrap().tail(4096))
            .contains("forked-from-orig-123")
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        String::from_utf8_lossy(&s.log.lock().unwrap().tail(4096)).contains("forked-from-orig-123"),
        "fork template with source conversation id"
    );
    assert!(
        manager2
            .fork("f2", "probe", &wd, "x", BTreeMap::new())
            .is_err(),
        "profile without fork"
    );
    manager2.stop("f1").unwrap();
    let _ = home;
}
