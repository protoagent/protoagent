//! Lagging attach client: when the hub drops it, the daemon must close the socket;
//! otherwise the client waits for data forever (the UI terminal freezes until restart).

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::{read_frame, read_json, write_frame, write_json, Hello, HelloAck};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn lagging_attach_client_gets_eof() {
    let home = common::temp_home("pa-attach-lag");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();

    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("flood.toml"),
        "name = \"flood\"\nlaunch = \"yes 0123456789abcdef0123456789abcdef\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    manager
        .create(
            "flood",
            "flood",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");

    common::listen(&manager, &home.join("daemon.sock"));

    // raw client: AttachStream reads the socket on a background thread and cannot lag behind
    let mut s = UnixStream::connect(home.join("daemon.sock")).unwrap();
    let hello = Hello {
        proto: protoagent_protocol::PROTO_VERSION,
        client: "test".into(),
        auth: None,
    };
    write_json(&mut s, &hello).unwrap();
    let _: HelloAck = read_json(&mut s).unwrap();
    // Set read timeout while connected: on macOS, SO_RCVTIMEO returns EINVAL after peer close.
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let req = serde_json::json!({"action": "attach", "name": "flood", "after_off": 0, "id": 1});
    write_frame(&mut s, req.to_string().as_bytes(), false).unwrap();

    // not reading: the socket fills up, the subscriber's queue passes LAG_LIMIT and the hub
    // drops it. Wait for that, not for a fixed time: under load `yes` may take far longer
    // than 2 s to queue LAG_LIMIT, and reading early never sees the EOF
    let hub = || manager.reg.get("flood").map(|s| s.hub.subscribers());
    let attached = Instant::now() + Duration::from_secs(10);
    while hub().unwrap_or(0) == 0 {
        assert!(Instant::now() < attached, "the attach never subscribed");
        std::thread::sleep(Duration::from_millis(20));
    }
    let dropped = Instant::now() + Duration::from_secs(120);
    while hub().unwrap_or(0) > 0 {
        assert!(
            Instant::now() < dropped,
            "the lagging client was never dropped"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // now read: EOF must arrive after the buffered data, not silence
    let deadline = Instant::now() + Duration::from_secs(20);
    let eof = loop {
        assert!(
            Instant::now() < deadline,
            "no EOF: client would hang forever"
        );
        match read_frame(&mut s) {
            Ok(_) => continue,
            Err(protoagent_protocol::FrameError::Io(e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break true
            }
            Err(protoagent_protocol::FrameError::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break false
            }
            Err(_) => break true,
        }
    };
    assert!(eof, "daemon dropped the client without closing the socket");
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest);
    manager.stop("flood").unwrap();
}
