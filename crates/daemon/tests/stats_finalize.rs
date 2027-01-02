//! Regression test for issue #750: `stats.json` must be written before `PtyChild::set_done`
//! wakes `stop()` / shutdown, with zero leftover `.tmp.*` files.

mod common;

use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn stats_json_is_written_before_wait_done_returns() {
    let home = common::temp_home("pa-stats-before-done");
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("sleeper.toml"),
        "name = \"sleeper\"\nlaunch = \"sleep 30\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    manager
        .create(
            "s1",
            "sleeper",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");
    let session = manager.reg.get("s1").unwrap();
    let child = session
        .child
        .lock()
        .unwrap()
        .clone()
        .expect("running child");

    manager.stop("s1").expect("stop");
    assert!(child.wait_done(Duration::from_secs(1)));
    assert!(
        session.stats_path.exists(),
        "stats.json must exist immediately when wait_done returns"
    );
    let stats: protoagent_core::stats::Stats =
        serde_json::from_slice(&std::fs::read(&session.stats_path).unwrap()).unwrap();
    assert_eq!(stats.runs.len(), 1);
    let leftovers: Vec<_> = std::fs::read_dir(session.stats_path.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn shutdown_gracefully_flushes_buffered_logs_wire_jobs_and_persisted_state() {
    let home = common::temp_home("pa-shutdown-flush");
    let sock = home.join("daemon.sock");
    std::fs::write(&sock, b"").unwrap();
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    let workdir = home.join("work");
    std::fs::create_dir_all(&workdir).unwrap();

    let info = protoagent_protocol::SessionInfo {
        name: "s1".into(),
        workdir: workdir.display().to_string(),
        status: protoagent_protocol::Status::Stopped,
        ..Default::default()
    };
    let session = Arc::new(protoagent_daemon::registry::Session::new(
        "s1",
        "claude",
        "claude",
        info,
        None,
        &manager.reg.logs_dir,
    ));
    {
        let mut rec = session.turn_recovery.lock().unwrap();
        rec.base_turn_idx = 2;
        rec.in_progress_turn = false;
    }
    manager
        .reg
        .sessions
        .write()
        .unwrap()
        .insert("s1".into(), Arc::clone(&session));

    // First append flushes immediately; the second stays inside RotatingLog's BufWriter (< 100ms).
    let log_path = manager.reg.logs_dir.join("s1.log");
    {
        let mut log = session.log.lock().unwrap();
        log.append(b"first-line\n");
        log.append(b"buffered-tail\n");
    }
    let before_disk = std::fs::read_to_string(&log_path).unwrap();
    assert!(before_disk.contains("first-line"));
    assert!(
        !before_disk.contains("buffered-tail"),
        "expected second small write to remain buffered before shutdown"
    );

    // Queue a wire-ring write job on blob-io without waiting for it explicitly.
    let wire_path = manager.reg.logs_dir.join("s1.wire.jsonl");
    manager
        .fs_workers
        .blob_io
        .try_submit_wire_flush(protoagent_daemon::fs_workers::WireFlushJob {
            path: wire_path.clone(),
            chunk: br#"{"ts_ms":1,"dir":"in","frame":"queued-frame"}"#.to_vec(),
            disk_max_bytes: 1024 * 1024,
            done: Vec::new(),
        })
        .unwrap();

    manager.shutdown_gracefully(Some(&sock));

    let after_disk = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        after_disk.contains("buffered-tail"),
        "shutdown_gracefully must flush RotatingLog BufWriter"
    );
    let wire_disk = std::fs::read_to_string(&wire_path).unwrap();
    assert!(
        wire_disk.contains("queued-frame"),
        "shutdown_gracefully must drain blob-io wire flush jobs"
    );
    assert!(!sock.exists(), "shutdown_gracefully must remove socket");

    let sessions_json: Vec<protoagent_protocol::SessionInfo> = serde_json::from_slice(
        &std::fs::read(protoagent_core::paths::sessions_file(&home)).unwrap(),
    )
    .unwrap();
    assert_eq!(sessions_json.len(), 1);
    assert_eq!(sessions_json[0].name, "s1");

    let rec_json: BTreeMap<String, protoagent_core::acp::TurnRecoveryState> =
        serde_json::from_slice(&std::fs::read(home.join("turn_recovery.json")).unwrap()).unwrap();
    assert_eq!(rec_json.get("s1").unwrap().base_turn_idx, 2);

    for dir in [&home, &manager.reg.logs_dir] {
        let leftovers: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                n.contains(".tmp.") || n.contains(".wire.tmp.")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover tmp files in {dir:?}: {leftovers:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&home);
}
