//! Invariant 2 (PLAN §4.5.7): a slow subscriber → the producer does not grow, the client gets a
//! correct gap + tail. A client stops reading an attach stream while the agent floods: the agent
//! keeps going at full speed, daemon memory stays flat (the hub drops a subscriber once
//! `LAG_LIMIT` bytes are queued for it), the client is cut off with EOF. Re-attaching with the
//! cursor it had gets `Gap { dropped: cursor }`, a screen snapshot, `TailEnd` past the cursor,
//! then live output.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_daemon::hub::LAG_LIMIT;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::{
    read_frame, read_json, write_frame, write_json, AttachEvent, FrameError, Hello, HelloAck,
    Response,
};
use std::collections::BTreeMap;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Output produced while the client is stalled: many times `LAG_LIMIT` and twice the memory
/// bound below, so a queue that grew with it would show up in RSS. An unoptimized daemon
/// pushes ~7 MB/s of short lines, hence less in debug.
const STALL_BYTES: u64 = if cfg!(debug_assertions) {
    48 << 20
} else {
    128 << 20
};

fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap()
}

fn attach(sock: &Path, after_off: u64) -> UnixStream {
    let mut s = UnixStream::connect(sock).unwrap();
    let hello = Hello {
        proto: protoagent_protocol::PROTO_VERSION,
        client: "test".into(),
        auth: None,
    };
    write_json(&mut s, &hello).unwrap();
    let _: HelloAck = read_json(&mut s).unwrap();
    let req =
        serde_json::json!({"action": "attach", "name": "flood", "after_off": after_off, "id": 1});
    write_frame(&mut s, req.to_string().as_bytes(), false).unwrap();
    let (_, resp) = read_frame(&mut s).unwrap();
    assert!(serde_json::from_slice::<Response>(&resp).unwrap().ok);
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s
}

enum Frame {
    Output(Vec<u8>),
    Event(AttachEvent),
    Eof,
}

fn next(s: &mut UnixStream) -> Frame {
    match read_frame(s) {
        Ok((true, p)) => Frame::Output(p),
        Ok((false, p)) => Frame::Event(serde_json::from_slice(&p).unwrap()),
        Err(FrameError::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => Frame::Eof,
        Err(e) => panic!("attach stream: {e}"),
    }
}

#[test]
fn slow_subscriber_is_cut_off_and_resumes_with_gap_and_tail() {
    let home = std::env::temp_dir().join(format!("pa-inv-slow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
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
    let sock = home.join("daemon.sock");
    let listener = UnixListener::bind(&sock).unwrap();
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
            "flood",
            "flood",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");
    let flood = manager.reg.get("flood").unwrap();

    // a client that keeps up: snapshot, TailEnd, then live output advances its cursor
    let mut s = attach(&sock, 0);
    let mut cursor = loop {
        match next(&mut s) {
            Frame::Output(_) => {}
            Frame::Event(AttachEvent::TailEnd { offset }) => break offset,
            Frame::Event(e) => panic!("unexpected {e:?}"),
            Frame::Eof => panic!("EOF before TailEnd"),
        }
    };
    let live_from = cursor;
    while cursor < live_from + (256 << 10) {
        match next(&mut s) {
            Frame::Output(p) => cursor += p.len() as u64,
            _ => panic!("expected live output"),
        }
    }

    // the client stops reading; the agent must not wait for it, the daemon must not buffer it
    let rss0 = rss_kb();
    let out0 = flood.out_bytes.load(Ordering::Relaxed);
    let t0 = Instant::now();
    let mut peak = rss0;
    while flood.out_bytes.load(Ordering::Relaxed) < out0 + STALL_BYTES {
        assert!(
            t0.elapsed() < Duration::from_secs(90),
            "the producer is held back by a stalled client"
        );
        peak = peak.max(rss_kb());
        std::thread::sleep(Duration::from_millis(50));
    }
    let stall = t0.elapsed();

    // reading again: whatever was buffered, then EOF — not silence
    let mut drained = 0u64;
    loop {
        match next(&mut s) {
            Frame::Output(p) => {
                drained += p.len() as u64;
                cursor += p.len() as u64;
            }
            Frame::Event(e) => panic!("unexpected {e:?}"),
            Frame::Eof => break,
        }
    }
    eprintln!(
        "stalled {stall:?} while {} MB were produced; RSS {} → peak {} MB; drained {} KB before EOF",
        STALL_BYTES >> 20,
        rss0 / 1024,
        peak / 1024,
        drained >> 10
    );
    // queued for it: at most LAG_LIMIT plus the batch in flight and the socket buffers
    assert!(
        drained < 2 * LAG_LIMIT as u64,
        "the stalled client was not cut off ({drained} bytes buffered)"
    );
    assert!(
        peak - rss0 < 24 * 1024,
        "daemon memory grew by {} MB behind a stalled client",
        (peak - rss0) / 1024
    );

    // re-attach with the old cursor: it fell out of the tail → Gap, snapshot, TailEnd, live
    let mut s = attach(&sock, cursor);
    match next(&mut s) {
        Frame::Event(AttachEvent::Gap { dropped }) => assert_eq!(dropped, cursor),
        _ => panic!("a stale cursor must start with a Gap"),
    }
    let mut snapshot = Vec::new();
    let offset = loop {
        match next(&mut s) {
            Frame::Output(p) => snapshot.extend_from_slice(&p),
            Frame::Event(AttachEvent::TailEnd { offset }) => break offset,
            Frame::Event(e) => panic!("unexpected {e:?}"),
            Frame::Eof => panic!("EOF before TailEnd"),
        }
    };
    assert!(
        offset >= cursor + STALL_BYTES - 2 * LAG_LIMIT as u64,
        "TailEnd {offset} must point past the missed output (cursor {cursor})"
    );
    assert!(
        String::from_utf8_lossy(&snapshot).contains("0123456789abcdef"),
        "the snapshot shows the agent's screen"
    );
    match next(&mut s) {
        Frame::Output(p) => assert!(!p.is_empty()),
        _ => panic!("live output after TailEnd"),
    }
    manager.stop("flood").unwrap();
    let _ = std::fs::remove_dir_all(&home);
}
