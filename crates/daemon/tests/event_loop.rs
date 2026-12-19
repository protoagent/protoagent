//! Integration and stress tests for the daemon's non-blocking `mio` event loop,
//! bounded RPC worker pool, cooperative cancellation, and batched halt.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_daemon::server::serve_listener_with_timeouts;
use protoagent_protocol::client::{AttachEvent, Connection};
use protoagent_protocol::Request;
use std::collections::BTreeMap;
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
fn thread_count() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("Threads:"))
        .and_then(|v| v.trim().parse().ok())
}

#[cfg(not(target_os = "linux"))]
fn thread_count() -> Option<usize> {
    None
}

#[test]
fn five_hundred_concurrent_clients_keep_threads_bounded() {
    // 500 in-process clients × ~3 FDs each exceed Linux's default soft limit of 1024.
    let nofile = protoagent_sys::raise_nofile_limit(8192);
    assert!(
        nofile >= 2048,
        "test requires RLIMIT_NOFILE >= 2048, got {nofile}"
    );
    let home = common::temp_home("pa-mio-500");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("idle.toml"),
        "name = \"idle\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let listener = UnixListener::bind(&sock).unwrap();
    let server_mgr = Arc::clone(&manager);
    let server_stop = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        serve_listener_with_timeouts(
            server_mgr,
            listener,
            Duration::from_secs(5),
            Duration::from_secs(10),
            512,
            server_stop,
        )
        .expect("mio event loop");
    });

    manager
        .create(
            "idle",
            "idle",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");

    // Let the server settle before measuring baseline threads.
    std::thread::sleep(Duration::from_millis(50));
    let threads_before = thread_count();

    let mut conns = Vec::with_capacity(500);
    for i in 0..500 {
        let mut c = Connection::connect_to_within(&sock, Duration::from_secs(5)).expect("connect");
        c.set_io_timeout(Some(Duration::from_secs(5)))
            .expect("set_io_timeout");
        if i % 10 == 0 {
            let mut s = c.attach("idle").expect("attach");
            let t0 = Instant::now();
            loop {
                assert!(t0.elapsed() < Duration::from_secs(5), "tail_end");
                if let Ok(Some(AttachEvent::TailEnd { .. })) = s.pump(&mut std::io::sink()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            // Keep the AttachStream alive via a boxed enum.
            conns.push(Client::Attach(s));
        } else {
            let _ = c.call(&Request::Health).expect("health");
            conns.push(Client::Control(c));
        }
    }

    if let (Some(before), Some(after)) = (threads_before, thread_count()) {
        // AttachStream spawns 1 client-side reader thread per test client (50 of them);
        // server threads themselves stay flat (mio-server + watch-notifier + bounded pool).
        // Even counting the 50 client-side reader threads, growth is far below MAX_CONNS (512).
        let delta = after.saturating_sub(before);
        assert!(
            delta < 100,
            "thread count exploded with 500 clients: before={before} after={after} delta={delta}"
        );
    }

    // Verify a control RPC still works cleanly at 500 connected clients.
    if let Some(Client::Control(c)) = conns.iter_mut().find(|x| matches!(x, Client::Control(_))) {
        assert_eq!(c.list().expect("list").len(), 1);
    }

    drop(conns);
    let _ = manager.stop("idle");
    stop.store(true, Ordering::Release);
    server.join().expect("event loop joins cleanly");
    let _ = std::fs::remove_dir_all(&home);
}

enum Client {
    Control(Connection),
    Attach(#[allow(dead_code)] protoagent_protocol::client::AttachStream),
}

#[test]
fn disconnected_search_client_does_not_wedge_event_loop() {
    let home = common::temp_home("pa-mio-cancel");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    for i in 0..100 {
        std::fs::write(workdir.join(format!("file-{i}.txt")), "needle haystack\n").unwrap();
    }

    let stop = Arc::new(AtomicBool::new(false));
    let listener = UnixListener::bind(&sock).unwrap();
    let server_mgr = Arc::clone(&manager);
    let server_stop = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        serve_listener_with_timeouts(
            server_mgr,
            listener,
            Duration::from_secs(5),
            Duration::from_secs(10),
            64,
            server_stop,
        )
        .expect("mio event loop");
    });

    // Fire SearchFiles requests and immediately drop sockets to trigger cooperative cancellation.
    for _ in 0..10 {
        use protoagent_protocol::{write_json, Hello, HelloAck, PROTO_VERSION};
        let mut s = std::os::unix::net::UnixStream::connect(&sock).expect("connect");
        write_json(
            &mut s,
            &Hello {
                proto: PROTO_VERSION,
                client: "cancel-test".into(),
                auth: None,
            },
        )
        .unwrap();
        let _: HelloAck = protoagent_protocol::read_json(&mut s).unwrap();
        let req = serde_json::json!({
            "id": 1,
            "action": "search_files",
            "root": workdir.to_string_lossy(),
            "query": "needle",
        });
        protoagent_protocol::write_frame(&mut s, req.to_string().as_bytes(), false).unwrap();
        drop(s);
    }

    // Event loop and worker pool remain healthy and answer subsequent requests.
    let mut c = Connection::connect_to_within(&sock, Duration::from_secs(5))
        .expect("connect after cancels");
    c.set_io_timeout(Some(Duration::from_secs(5)))
        .expect("set_io_timeout");
    let _ = c.call(&Request::Health).expect("health");

    stop.store(true, Ordering::Release);
    server.join().expect("event loop joins cleanly");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn halt_stops_multiple_running_sessions_batched() {
    let home = common::temp_home("pa-mio-halt");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("sleeper.toml"),
        "name = \"sleeper\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();

    for i in 0..4 {
        manager
            .create(
                &format!("s{i}"),
                "sleeper",
                &workdir.to_string_lossy(),
                None,
                BTreeMap::new(),
            )
            .expect("create");
    }

    manager.halt(true).expect("halt on");
    assert!(manager
        .list()
        .iter()
        .all(|s| { s.status != protoagent_protocol::Status::Running }));
    manager.halt(false).expect("halt off");
    let _ = std::fs::remove_dir_all(&home);
}
