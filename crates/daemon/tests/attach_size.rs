//! Two clients on one session: when one resizes the PTY, the other hears the new size, so its
//! grid parses the output at the width the program writes it for, not at its own.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::{AttachEvent, AttachStream, Connection};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn attach(sock: &Path) -> AttachStream {
    let mut stream = Connection::connect_to(sock).unwrap().attach("tui").unwrap();
    wait_for(&mut stream, |ev| matches!(ev, AttachEvent::TailEnd { .. }));
    stream
}

fn wait_for(stream: &mut AttachStream, want: impl Fn(&AttachEvent) -> bool) {
    let t0 = Instant::now();
    loop {
        assert!(t0.elapsed() < Duration::from_secs(5), "event never came");
        if let Ok(Some(ev)) = stream.pump(&mut std::io::sink()) {
            if want(&ev) {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_resize_reaches_every_attached_client() {
    let home = common::temp_home("pa-attach-size");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("tui.toml"),
        "name = \"tui\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    common::listen(&manager, &sock);
    manager
        .create(
            "tui",
            "tui",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");

    let mut a = attach(&sock);
    let mut b = attach(&sock);
    b.send_resize(132, 41).unwrap();
    let size = |ev: &AttachEvent| {
        matches!(
            ev,
            AttachEvent::Size {
                cols: 132,
                rows: 41
            }
        )
    };
    wait_for(&mut a, size);
    // the client that asked hears it too: one path for every grid
    wait_for(&mut b, size);
    let _ = manager.stop("tui");
}

#[test]
fn initial_attach_emits_size_before_tail_end() {
    let home = common::temp_home("pa-attach-init-size");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("tui.toml"),
        "name = \"tui\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    common::listen(&manager, &sock);
    manager
        .create(
            "tui",
            "tui",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");

    let session = manager.reg.get("tui").unwrap();
    session.resize(111, 33).unwrap();

    let mut stream = Connection::connect_to(&sock)
        .unwrap()
        .attach("tui")
        .unwrap();
    let mut saw_size = None;
    let t0 = Instant::now();
    loop {
        assert!(t0.elapsed() < Duration::from_secs(5), "tail_end never came");
        match stream.pump(&mut std::io::sink()) {
            Ok(Some(AttachEvent::Size { cols, rows })) => saw_size = Some((cols, rows)),
            Ok(Some(AttachEvent::TailEnd { .. })) => break,
            Ok(_) => {}
            Err(e) => panic!("stream failed before TailEnd: {e:#}"),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(saw_size, Some((111, 33)));
    let _ = manager.stop("tui");
}

#[test]
fn concurrent_resizes_keep_screen_and_pty_consistent() {
    let home = common::temp_home("pa-attach-concurrent-resize");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("tui.toml"),
        "name = \"tui\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    common::listen(&manager, &sock);
    manager
        .create(
            "tui",
            "tui",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");

    let session = manager.reg.get("tui").unwrap();
    // Ensure the lazy Screen is initialized before racing resizes.
    {
        let mut log = session.log.lock().unwrap();
        let _ = session.screen_locked(&mut log);
    }

    let sizes: Vec<(u16, u16)> = (0..6).map(|i| (80 + i * 7, 24 + i * 3)).collect();
    std::thread::scope(|scope| {
        for &(c, r) in &sizes {
            let s = Arc::clone(&session);
            scope.spawn(move || {
                for step in 0..40u16 {
                    s.resize(c + (step % 5), r + (step % 3)).unwrap();
                }
            });
        }
    });

    let last = session.size();
    let screen_size = session
        .screen
        .lock()
        .unwrap()
        .as_ref()
        .expect("screen initialized")
        .size();
    assert_eq!(screen_size, last, "Screen and last_size must agree");

    // Verify a fresh attach reports the exact same final size before TailEnd.
    let mut stream = Connection::connect_to(&sock)
        .unwrap()
        .attach("tui")
        .unwrap();
    let mut saw_size = None;
    let t0 = Instant::now();
    loop {
        assert!(t0.elapsed() < Duration::from_secs(5), "tail_end never came");
        match stream.pump(&mut std::io::sink()) {
            Ok(Some(AttachEvent::Size { cols, rows })) => saw_size = Some((cols, rows)),
            Ok(Some(AttachEvent::TailEnd { .. })) => break,
            Ok(_) => {}
            Err(e) => panic!("stream failed before TailEnd: {e:#}"),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(saw_size, Some(last));
    let _ = manager.stop("tui");
}

#[test]
fn initial_attach_emits_size_before_snapshot_output() {
    let home = common::temp_home("pa-attach-size-before-snap");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("tui.toml"),
        "name = \"tui\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    common::listen(&manager, &sock);
    manager
        .create(
            "tui",
            "tui",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");

    let session = manager.reg.get("tui").unwrap();
    session.resize(111, 33).unwrap();
    {
        let mut log = session.log.lock().unwrap();
        let mut scr = session.screen_locked(&mut log);
        // Wide 111-col rule wraps at 80 cols if parsed before Size, breaking relative cursor up.
        let rule = "─".repeat(111);
        let payload = format!("{rule}\r\nprompt> \x1b[1A\x1b[10G");
        scr.feed(payload.as_bytes());
    }

    let mut stream = Connection::connect_to(&sock)
        .unwrap()
        .attach("tui")
        .unwrap();
    let mut client = protoagent_daemon::screen::Screen::new(80, 24);
    let mut saw_size = None;
    let mut first_output_after_size = None;
    let mut total_bytes = 0usize;
    let t0 = Instant::now();
    loop {
        assert!(t0.elapsed() < Duration::from_secs(5), "tail_end never came");
        let ev = stream.pump_with(|chunk| {
            if first_output_after_size.is_none() && !chunk.is_empty() {
                first_output_after_size = Some(saw_size.is_some());
            }
            total_bytes += chunk.len();
            client.feed(chunk);
        });
        match ev {
            Ok(Some(AttachEvent::Size { cols, rows })) => {
                saw_size = Some((cols, rows));
                client.resize(cols, rows);
            }
            Ok(Some(AttachEvent::TailEnd { .. })) => break,
            Ok(_) => {}
            Err(e) => panic!("stream failed before TailEnd: {e:#}"),
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(saw_size, Some((111, 33)));
    assert!(total_bytes > 0, "expected snapshot output bytes");
    assert_eq!(
        first_output_after_size,
        Some(true),
        "AttachEvent::Size must arrive before the first snapshot output frame"
    );

    // Writing at the replayed cursor must land on row 0 col 9 (on the rule), not on a wrapped row.
    client.feed(b"MARK");
    let lines: Vec<String> = client
        .styled_tail(5)
        .into_iter()
        .map(|segs| segs.into_iter().map(|s| s.text).collect())
        .collect();
    assert_eq!(lines.len(), 2, "rule must not wrap: {lines:?}");
    assert!(
        lines[0].contains("MARK"),
        "cursor should be on rule row 0: {lines:?}"
    );
    assert_eq!(lines[1], "prompt>");
    let _ = manager.stop("tui");
}
