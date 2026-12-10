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
