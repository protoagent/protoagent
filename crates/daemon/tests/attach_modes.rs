//! A client attaching after the agent set its terminal modes (alt screen, mouse, bracketed
//! paste) and wrote more than the replayed tail still gets those modes ahead of the tail —
//! opencode after a UI restart ignored the wheel and clicks without them.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::{AttachEvent, Connection};
use std::collections::BTreeMap;
use std::os::unix::net::UnixListener;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn full_tail_attach_restores_modes() {
    let home = std::env::temp_dir().join(format!("pa-attach-modes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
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

    let mut conn = Connection::connect().unwrap();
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
