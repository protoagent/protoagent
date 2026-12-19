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
