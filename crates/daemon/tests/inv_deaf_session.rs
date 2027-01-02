//! Invariant: a session whose agent does not read its input affects no other client. Input for it
//! is queued up to a limit; past that an attached client is held back and a request is refused,
//! while the event loop and the RPC workers keep serving everyone.

mod common;

use protoagent_daemon::input::MAX_QUEUED_INPUT;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{
    read_frame, read_json, write_frame, write_json, Hello, HelloAck, Response,
};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A daemon with one running session `s` that launches `cmd`; ready once it printed `ready`.
fn daemon_with(prefix: &str, cmd: &str) -> (Arc<Manager>, PathBuf) {
    let home = common::temp_home(prefix);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("s.toml"),
        format!("name = \"s\"\nlaunch = \"{cmd}\"\n\n[detect]\nkind = \"none\"\n"),
    )
    .unwrap();
    let sock = home.join("daemon.sock");
    common::listen(&manager, &sock);
    manager
        .create("s", "s", &workdir.to_string_lossy(), None, BTreeMap::new())
        .expect("create");
    wait_output(&manager, "ready");
    (manager, sock)
}

fn wait_output(manager: &Manager, what: &str) {
    let s = manager.reg.get("s").unwrap();
    common::wait_for(what, Duration::from_secs(20), || {
        String::from_utf8_lossy(&s.log.lock().unwrap().tail(4096)).contains(what)
    });
}

/// An interactive attach as a raw socket: the client library would hide the push-back.
fn attach(sock: &Path) -> UnixStream {
    let mut s = UnixStream::connect(sock).unwrap();
    let hello = Hello {
        proto: protoagent_protocol::PROTO_VERSION,
        client: "test".into(),
        auth: None,
    };
    write_json(&mut s, &hello).unwrap();
    let _: HelloAck = read_json(&mut s).unwrap();
    let req = serde_json::json!({"action": "attach", "name": "s", "after_off": 0, "id": 1});
    write_frame(&mut s, req.to_string().as_bytes(), false).unwrap();
    let (_, resp) = read_frame(&mut s).unwrap();
    assert!(serde_json::from_slice::<Response>(&resp).unwrap().ok);
    s
}

fn connect(sock: &Path) -> Connection {
    let conn = Connection::connect_to_within(sock, Duration::from_secs(3)).expect("connect");
    conn.set_io_timeout(Some(Duration::from_secs(3))).unwrap();
    conn
}

fn assert_serves(sock: &Path, when: &str) {
    let t0 = Instant::now();
    let list = connect(sock).list();
    assert!(list.is_ok(), "no answer {when}: {:?}", list.err());
    assert!(t0.elapsed() < Duration::from_secs(1), "slow answer {when}");
}

const DEAF: &str = "stty raw -echo; echo ready; exec sleep 600";

#[test]
fn a_client_attached_to_a_deaf_session_is_held_back_alone() {
    let (manager, sock) = daemon_with("pa-deaf-attach", DEAF);
    let hub = &manager.reg.get("s").unwrap().hub;

    let mut client = attach(&sock);
    client
        .set_write_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let frame = [&(32_768u32).to_le_bytes()[..], &[1], &[b'x'; 32_768]].concat();
    let mut sent = 0;
    let pushed_back = loop {
        if let Err(e) = client.write_all(&frame) {
            break e;
        }
        sent += frame.len();
        assert!(sent < 4 * MAX_QUEUED_INPUT, "input is not bounded");
    };
    assert!(
        matches!(
            pushed_back.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
        "held back, not cut off: {pushed_back}"
    );
    assert!(sent >= MAX_QUEUED_INPUT, "only {sent} bytes were taken");
    assert_serves(&sock, "while a client waits on a deaf session");

    // the client is not being read, yet its hangup is noticed
    assert_eq!(hub.subscribers(), 1);
    drop(client);
    common::wait_for("hangup", Duration::from_secs(3), || hub.subscribers() == 0);

    let t0 = Instant::now();
    let stop = protoagent_protocol::Request::Stop { name: "s".into() };
    assert!(connect(&sock).call(&stop).expect("stop").ok);
    assert!(t0.elapsed() < Duration::from_secs(3));
}

#[test]
fn requests_to_a_deaf_session_are_refused_and_hold_no_worker() {
    let (manager, sock) = daemon_with("pa-deaf-rpc", DEAF);
    let chunk = vec![b'x'; 256 << 10];
    let mut refused = 0;
    // more refusals than the pool has workers
    for _ in 0..(MAX_QUEUED_INPUT / chunk.len() + 20) {
        if let Err(e) = connect(&sock).input("s", &chunk) {
            assert!(e.to_string().contains("not reading its input"), "{e}");
            refused += 1;
        }
    }
    assert!(refused >= 19, "{refused} refused");
    assert_serves(&sock, "after input to a deaf session");
    manager.stop("s").unwrap();
}

/// The agent dies while a client's input waits for room: the client still gets the final status.
#[test]
fn a_held_back_client_sees_the_session_end() {
    let (manager, sock) = daemon_with("pa-deaf-end", DEAF);
    let mut client = attach(&sock);
    client
        .set_write_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    // set while the socket is open: macOS refuses it (EINVAL) once the daemon has closed its end
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let frame = [&(32_768u32).to_le_bytes()[..], &[1], &[b'x'; 32_768]].concat();
    while client.write_all(&frame).is_ok() {}
    manager.stop("s").unwrap();
    loop {
        let (binary, payload) = read_frame(&mut client).expect("a status before EOF");
        if !binary && String::from_utf8_lossy(&payload).contains(r#""type":"status""#) {
            break;
        }
    }
}

/// Push-back loses nothing: input several times the queue reaches a slow reader whole.
#[test]
fn a_slow_reader_gets_all_of_a_large_paste() {
    let total = 3 * MAX_QUEUED_INPUT;
    let data: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    let paste = std::env::temp_dir().join(format!("pa-slow-paste-{}.bin", std::process::id()));
    std::fs::write(&paste, &data).unwrap();
    let (manager, sock) = daemon_with(
        "pa-slow-paste",
        &format!(
            "stty raw -echo; echo ready; sleep 1; head -c {total} | cmp - {} && echo same; exec sleep 600",
            paste.display()
        ),
    );
    let mut client = attach(&sock);
    for chunk in data.chunks(32 << 10) {
        write_frame(&mut client, chunk, true).unwrap();
    }
    wait_output(&manager, "same");
    manager.stop("s").unwrap();
    let _ = std::fs::remove_file(&paste);
}

/// A hangup is reported once, possibly together with the input that finds the queue full: the
/// client must not stay attached until the agent reads.
#[test]
fn a_client_that_sends_and_leaves_is_let_go() {
    let (manager, sock) = daemon_with("pa-deaf-leave", DEAF);
    let hub = &manager.reg.get("s").unwrap().hub;
    while manager.session_write("s", &[b'x'; 32 << 10]).is_ok() {}
    let frame = [&(32_768u32).to_le_bytes()[..], &[1], &[b'x'; 32_768]].concat();
    let input = frame.repeat(4);
    // a race: about one client in a hundred hits it
    for _ in 0..400 {
        let mut client = attach(&sock);
        // more than the loop takes in one pass, or it would read up to the EOF itself; where
        // socket buffers are small (macOS) the client is held back halfway and leaves then
        client
            .set_write_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let _ = client.write_all(&input);
    }
    common::wait_for("hangups", Duration::from_secs(5), || hub.subscribers() == 0);
    manager.stop("s").unwrap();
}

/// A client that never stops sending gets its share of the loop, not all of it.
#[test]
fn a_nonstop_sender_does_not_slow_the_others() {
    let (manager, sock) = daemon_with(
        "pa-flood-in",
        "stty raw -echo; echo ready; exec cat > /dev/null",
    );
    // the costliest traffic per byte: tiny frames, input and events alike
    let frame = [&1u32.to_le_bytes()[..], &[1], b"x"].concat();
    let event = [&2u32.to_le_bytes()[..], &[0], b"{}"].concat();
    for flood in [frame.repeat(20_000), event.repeat(20_000)] {
        let mut client = attach(&sock);
        let hang = client.try_clone().unwrap();
        let sender = std::thread::spawn(move || {
            let mut sent = 0;
            while client.write_all(&flood).is_ok() {
                sent += flood.len();
            }
            sent
        });
        let (mut other, t0, mut worst) = (connect(&sock), Instant::now(), Duration::ZERO);
        let mut answers = 0;
        while t0.elapsed() < Duration::from_secs(2) {
            let asked = Instant::now();
            other.list().expect("list");
            worst = worst.max(asked.elapsed());
            answers += 1;
        }
        let cut_off = sender.is_finished();
        let _ = hang.shutdown(std::net::Shutdown::Both);
        let sent = sender.join().unwrap();
        eprintln!("{answers} answers, worst {worst:?}, {sent} bytes from the sender");
        assert!(!cut_off, "cut off after {sent} bytes");
        assert!(
            answers > 40,
            "{answers} answers in 2 s, the worst in {worst:?}"
        );
    }
    manager.stop("s").unwrap();
}
