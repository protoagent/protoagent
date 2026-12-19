//! A client attaching after the agent set its terminal modes (alt screen, mouse, bracketed
//! paste) and wrote more than the replayed tail still gets those modes ahead of the tail —
//! opencode after a UI restart ignored the wheel and clicks without them.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::{AttachEvent, Connection};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn full_tail_attach_restores_modes() {
    let home = common::temp_home("pa-attach-modes");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("tui.toml"),
        "name = \"tui\"\n\
         launch = \"printf '\\\\033[?1049h\\\\033[?1000;1006h\\\\033[?2004h'; yes 0123456789 | head -c 700000; sleep 100\"\n\n\
         [detect]\nkind = \"none\"\n",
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
    let t0 = Instant::now();
    while session.out_bytes.load(Ordering::Relaxed) < 700_000 {
        assert!(t0.elapsed() < Duration::from_secs(10), "agent output");
        std::thread::sleep(Duration::from_millis(20));
    }

    let conn = Connection::connect_to(&sock).unwrap();
    let mut stream = conn.attach_at("tui", 0).unwrap();
    let mut got = Vec::new();
    let t0 = Instant::now();
    loop {
        assert!(t0.elapsed() < Duration::from_secs(5), "tail_end");
        if let Ok(Some(AttachEvent::TailEnd { .. })) = stream.pump(&mut got) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let head = String::from_utf8_lossy(&got[..200.min(got.len())]).to_string();
    for m in ["\x1b[?1049h", "\x1b[?1000h", "\x1b[?1006h", "\x1b[?2004h"] {
        assert!(head.contains(m), "{m:?} not ahead of the tail: {head:?}");
    }
    // the modes are not in the replayed tail itself: without the prelude they would be lost
    assert!(!String::from_utf8_lossy(&got[200..]).contains("\x1b[?1049h"));
    let _ = manager.stop("tui");
}

#[test]
fn read_only_attach_ignores_input_and_resize() {
    use protoagent_protocol::AttachMode;

    let home = common::temp_home("pa-attach-ro");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("echo.toml"),
        "name = \"echo\"\nlaunch = \"cat\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    common::listen(&manager, &sock);
    manager
        .create(
            "echo",
            "echo",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");
    let session = manager.reg.get("echo").unwrap();
    let initial_size = session.size();

    let mut ro = Connection::connect_to(&sock)
        .unwrap()
        .attach_mode("echo", 0, false, AttachMode::ReadOnly)
        .unwrap();
    let mut inter = Connection::connect_to(&sock)
        .unwrap()
        .attach_mode("echo", 0, false, AttachMode::Interactive)
        .unwrap();

    // Drain initial tails for both streams.
    for s in [&mut ro, &mut inter] {
        let t0 = Instant::now();
        loop {
            assert!(t0.elapsed() < Duration::from_secs(5), "tail_end");
            if let Ok(Some(AttachEvent::TailEnd { .. })) = s.pump(&mut std::io::sink()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    ro.send_input(b"FORBIDDEN_RO\r").unwrap();
    ro.send_resize(140, 45).unwrap();
    inter.send_input(b"ALLOWED_INT\r").unwrap();

    let mut got = Vec::new();
    let t0 = Instant::now();
    while !String::from_utf8_lossy(&got).contains("ALLOWED_INT") {
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "expected interactive echo on ro stream"
        );
        let _ = ro.pump(&mut got);
        std::thread::sleep(Duration::from_millis(10));
    }
    let text = String::from_utf8_lossy(&got);
    assert!(
        !text.contains("FORBIDDEN_RO"),
        "read-only input leaked into PTY: {text:?}"
    );
    assert_eq!(
        session.size(),
        initial_size,
        "read-only resize must be ignored"
    );
    let _ = manager.stop("echo");
}

#[test]
fn follow_attach_ignores_resize_but_receives_size_updates() {
    use protoagent_protocol::AttachMode;

    let home = common::temp_home("pa-attach-follow");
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
    let initial_size = session.size();

    let mut follow = Connection::connect_to(&sock)
        .unwrap()
        .attach_mode("tui", 0, false, AttachMode::Follow)
        .unwrap();
    let mut inter = Connection::connect_to(&sock)
        .unwrap()
        .attach_mode("tui", 0, false, AttachMode::Interactive)
        .unwrap();

    for s in [&mut follow, &mut inter] {
        let t0 = Instant::now();
        loop {
            assert!(t0.elapsed() < Duration::from_secs(5), "tail_end");
            if let Ok(Some(AttachEvent::TailEnd { .. })) = s.pump(&mut std::io::sink()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    follow.send_resize(150, 50).unwrap();
    inter.send_resize(123, 37).unwrap();

    let t0 = Instant::now();
    loop {
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "expected interactive resize on follow stream"
        );
        if let Ok(Some(AttachEvent::Size { cols, rows })) = follow.pump(&mut std::io::sink()) {
            assert_ne!((cols, rows), (150, 50), "follow resize must be ignored");
            if (cols, rows) == (123, 37) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(session.size(), (123, 37));
    assert_ne!(initial_size, (150, 50));
    let _ = manager.stop("tui");
}
