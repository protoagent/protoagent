//! Daemon Unix-socket server entry point, shared response/attach helpers, and machine stats.
//! Socket I/O runs in [`event_loop`], request routing in [`dispatch`], and per-session step
//! control listeners in [`ctl`].

use crate::hub::HubEvent;
use crate::manager::Manager;
use crate::registry::Status;
use protoagent_core::github;
use serde::Serialize;
use serde_json::value::RawValue;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Control response serialized directly from pre-encoded JSON `RawValue` data without building
/// an intermediate `serde_json::Value` DOM on the daemon.
#[derive(Default, Serialize)]
pub(crate) struct ServerResponse {
    #[serde(default)]
    pub(crate) id: u64,
    pub(crate) ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) data: Option<Box<RawValue>>,
}

mod ctl;
mod dispatch;
mod event_loop;
pub(crate) mod worker_pool;
pub use ctl::{ClientRole, CtlHub, PermissionDenied};
#[cfg(test)]
pub(crate) use dispatch::dispatch;
pub use event_loop::serve_listener;
pub use event_loop::serve_listener_with_timeouts;

/// Exclusive "I am this home's daemon" lock for the process lifetime.
/// Checking the socket alone is not enough: on restart the window and CLI can start
/// a daemon at the same time — neither sees the socket, the second steals it from the
/// first, and the first is left orphaned with its own copies of agents. flock is released
/// by the kernel even on crash.
pub fn acquire_lock(path: &std::path::Path) -> anyhow::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    if f.try_lock().is_err() {
        anyhow::bail!("another daemon holds {}", path.display());
    }
    Ok(f)
}

pub fn run() -> anyhow::Result<()> {
    // private home (logs, socket) before anything is created in it
    // the env is read once here; everything below gets this home explicitly
    let home = protoagent_core::paths::home();
    protoagent_core::paths::ensure_home(&home)?;
    // before any operations on the socket or sessions.json
    let _lock = acquire_lock(&home.join("daemon.lock"))?;
    let sock = protoagent_core::paths::daemon_sock(&home);
    // a live daemon is already listening — do not steal its socket (its sessions would
    // become unreachable); remove a stale socket file
    if UnixStream::connect(&sock).is_ok() {
        anyhow::bail!("daemon already running on {}", sock.display());
    }
    let _ = std::fs::remove_file(&sock);
    let daemon_pid = std::process::id() as i32;
    let nofile = protoagent_sys::raise_nofile_limit(65_536);
    ddebug!("daemon", "RLIMIT_NOFILE soft limit: {nofile}");
    // orphaned agent processes are re-parented to the daemon, so the reaper collects them
    protoagent_sys::become_subreaper()?;
    let manager = Arc::new(Manager::new(home.clone(), daemon_pid));
    // migrate logs from the old naming (.log.0 → .log)
    if let Ok(entries) = std::fs::read_dir(&manager.reg.logs_dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(base) = name.strip_suffix(".log.0") {
                let target = manager.reg.logs_dir.join(format!("{base}.log"));
                if !target.exists() {
                    let _ = std::fs::rename(e.path(), target);
                }
            }
        }
    }
    let was_running = manager.load_persisted();
    manager.start_background_tasks();
    prime_cpu();
    let listener = UnixListener::bind(&sock)?;
    {
        // after bind: clients can already connect, ensure is serialized
        let manager = Arc::clone(&manager);
        // the engine starts after resume: it reopens only what resume leaves to it (§4)
        std::thread::spawn(move || {
            manager.resume_on_start(&was_running);
            manager.start_engine();
        });
    }
    dinfo!(
        "daemon",
        "protoagentd {} listening on {}",
        protoagent_protocol::VERSION,
        sock.display()
    );
    let _ = protoagent_protocol::client::write_daemon_pid(daemon_pid);
    {
        let manager = Arc::clone(&manager);
        let sock = sock.clone();
        std::thread::spawn(move || {
            let mut signals = signal_hook::iterator::Signals::new([
                signal_hook::consts::SIGTERM,
                signal_hook::consts::SIGINT,
            ])
            .expect("signals");
            if let Some(sig) = signals.forever().next() {
                dinfo!("daemon", "signal {sig}, stopping sessions");
                // snapshot with running → the next start will resume them (resume-on-start)
                manager.reg.persist_now();
                manager.shutdown.store(true, Ordering::SeqCst);
                manager.stop_all_running();
                manager.ctl.close_all();
                let _ = std::fs::remove_file(&sock);
                std::process::exit(0);
            }
        });
    }
    serve_listener(manager, listener)
}

/// Upper bound on concurrent daemon client connections to prevent FD exhaustion.
const MAX_CONNS: usize = 512;
/// Maximum time a freshly accepted client may take to finish the `Hello` handshake.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Maximum time any post-handshake socket write may remain stalled (control replies, Watch updates,
/// Attach tail/live frames) before the daemon drops the client.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Runs `f` with this daemon's GitHub client; a token problem becomes the error text.
fn with_github<T>(
    manager: &Manager,
    f: impl FnOnce(&github::Client) -> Result<T, String>,
) -> Result<T, String> {
    github::client(&manager.github)
        .map_err(|p| p.to_string())
        .and_then(|c| f(&c))
}

/// A GitHub action's result; the error is GitHub's (or the node's token problem) as text.
fn gh_answer<T: serde::Serialize>(r: Result<T, String>) -> ServerResponse {
    match r {
        Ok(v) => json_ok(v),
        Err(e) => err(0, &e),
    }
}

/// A request's value as the answer's data, or its error with the error's code.
fn answer<T: serde::Serialize>(r: anyhow::Result<T>) -> ServerResponse {
    match r {
        Ok(v) => json_ok(v),
        Err(e) => error_response(&e),
    }
}

fn wrap_assignment(
    manager: &Manager,
    r: anyhow::Result<protoagent_core::store::Assignment>,
) -> ServerResponse {
    // a failed request may have written too (worktree added, session started)
    manager.reg.projects_changed();
    answer(r)
}

/// `ok` or the error chain, for the daemon log.
fn outcome<T>(r: &anyhow::Result<T>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => format!("error: {e:#}"),
    }
}

fn wrap_ok(r: anyhow::Result<()>) -> ServerResponse {
    match r {
        Ok(()) => ServerResponse {
            ok: true,
            ..Default::default()
        },
        Err(e) => error_response(&e),
    }
}

/// An error answer with its machine-readable code, if the error has one.
fn error_response(e: &anyhow::Error) -> ServerResponse {
    let code = if e.is::<crate::registry::SessionNotFound>() {
        Some(protoagent_protocol::ERR_NOT_FOUND.to_string())
    } else if e.is::<crate::pipelines::Untrusted>() {
        Some(protoagent_protocol::ERR_UNTRUSTED.to_string())
    } else if e.is::<crate::fs::FileConflict>() {
        Some(protoagent_protocol::ERR_CONFLICT.to_string())
    } else if e.is::<PermissionDenied>() {
        Some(protoagent_protocol::ERR_DENIED.to_string())
    } else if let Some(be) = e.downcast_ref::<crate::blobs::BlobError>() {
        match be {
            crate::blobs::BlobError::NotFound { .. } => {
                Some(protoagent_protocol::ERR_NOT_FOUND.to_string())
            }
            crate::blobs::BlobError::TooLarge { .. }
            | crate::blobs::BlobError::LimitExceeded { .. } => {
                Some(protoagent_protocol::ERR_TOO_LARGE.to_string())
            }
            _ => None,
        }
    } else if e.is::<crate::driver_runtime::DriverBusy>()
        || e.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::WouldBlock)
    {
        Some(protoagent_protocol::ERR_BUSY.to_string())
    } else {
        None
    };
    ServerResponse {
        code,
        ..err(0, &format!("{e:#}"))
    }
}

fn err(id: u64, msg: &str) -> ServerResponse {
    ServerResponse {
        id,
        error: Some(msg.into()),
        ..Default::default()
    }
}

fn json_ok(data: impl serde::Serialize) -> ServerResponse {
    match serde_json::value::to_raw_value(&data) {
        Ok(raw) => ServerResponse {
            ok: true,
            data: Some(raw),
            ..Default::default()
        },
        Err(e) => err(0, &format!("failed to serialize response data: {e}")),
    }
}

/// Snapshot and live subscription prepared atomically for an attach stream.
pub(super) struct PreparedAttach {
    pub(super) tail: Vec<u8>,
    pub(super) size: Option<(u16, u16)>,
    pub(super) replay: Replay,
    pub(super) total: u64,
    pub(super) sub_id: u64,
    pub(super) rx: crate::hub::HubRx,
}

/// Atomically captures the attach tail (or feed/VT100 snapshot), snapshot dimensions,
/// replay mode, log cursor, and a `Hub` subscription under the session's `log` lock.
pub(super) fn prepare_attach(
    session: &Arc<crate::registry::Session>,
    after_off: u64,
    feed: bool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
) -> PreparedAttach {
    let subscribe = |s: &crate::registry::Session| match &wake {
        Some(w) => s.hub.subscribe_with_wake(Arc::clone(w)),
        None => s.hub.subscribe(),
    };
    let stopped = session.status() == Status::Stopped;
    if session.headless && feed && after_off == 0 {
        let (tail, total, (sub_id, rx)) = session.attach_feed_snapshot_with_wake(wake);
        return PreparedAttach {
            tail,
            size: None,
            replay: Replay::Snapshot,
            total,
            sub_id,
            rx,
        };
    }
    let mut log = session.log.lock().unwrap();
    let total = log.total_len();
    let replay = replay_from(after_off, total);
    if session.headless && feed && matches!(replay, Replay::Snapshot | Replay::Gap) {
        drop(log);
        let (tail, total, (sub_id, rx)) = session.attach_feed_snapshot_with_wake(wake);
        return PreparedAttach {
            tail,
            size: None,
            replay,
            total,
            sub_id,
            rx,
        };
    }
    // Subscribe before reading `size()` / `screen_locked()` so any concurrent
    // `Session::resize` either precedes the snapshot or arrives as `HubEvent::Size`.
    let (sub_id, rx) = subscribe(session);
    let (tail, size) = match replay {
        Replay::Missed(n) => (
            log.tail(n as usize),
            (!session.headless).then(|| session.size()),
        ),
        // headless output is raw NDJSON, never a VT100 screen snapshot
        Replay::Snapshot | Replay::Gap if session.headless => {
            (log.tail(crate::registry::HEADLESS_TAIL), None)
        }
        _ if stopped => {
            let scr = session.screen_locked(&mut log);
            (scr.snapshot(), Some(scr.size()))
        }
        // a screen still pending would be built at 80×24, not the width the log was drawn
        // for; the client parses the raw tail at its own size instead.
        // shortcut: a peek that built the screen first brings the 80×24 snapshot back;
        // persist the PTY size if that shows up
        Replay::Snapshot | Replay::Gap
            if session
                .screen_pending
                .load(std::sync::atomic::Ordering::Acquire) =>
        {
            (log.tail(crate::registry::SCREEN_TAIL), Some(session.size()))
        }
        Replay::Snapshot | Replay::Gap => {
            let scr = session.screen_locked(&mut log);
            (scr.snapshot(), Some(scr.size()))
        }
    };
    PreparedAttach {
        tail,
        size,
        replay,
        total,
        sub_id,
        rx,
    }
}

/// A cursor further behind than this is stale: `Gap` + snapshot instead of the missed bytes.
const TAIL_MAX: u64 = 512 * 1024;

/// What an attach replays before live output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Replay {
    /// `after_off == 0`: a client starting from a blank terminal gets the screen as it is
    /// now, not a replay that starts mid-screen without the modes set at startup.
    Snapshot,
    /// The cursor is stale (past the history, or lagging more than `TAIL_MAX`, so the
    /// bytes after it are rotated out or too many): `Gap`, then the snapshot; the client
    /// resets its screen.
    Gap,
    /// A plain reconnect keeps its terminal and gets the bytes it missed.
    Missed(u64),
}

/// The cursor is the length of the kept history (`total`, rotated segments included).
fn replay_from(after_off: u64, total: u64) -> Replay {
    if after_off == 0 {
        Replay::Snapshot
    } else if after_off > total || total - after_off > TAIL_MAX {
        Replay::Gap
    } else {
        Replay::Missed(total - after_off)
    }
}

/// The hub hands out PTY reads as they come — ~116 B each under a flood (`seq`), ~300k
/// frames/s, three syscalls each: the 1024-event queue overflowed and the client was
/// dropped about once a second. Whatever is already queued goes out as one frame.
const BATCH: usize = 256 << 10;

/// Glues already queued output onto `first` while under `BATCH`; any other event (a status,
/// a size) ends the batch and is returned so it goes out right after it, in order.
fn batch(out: &mut Vec<u8>, mut queued: impl FnMut() -> Option<HubEvent>) -> Option<HubEvent> {
    while out.len() < BATCH {
        match queued() {
            Some(HubEvent::Output(data)) => out.extend_from_slice(&data),
            Some(ev) => return Some(ev),
            None => break,
        }
    }
    None
}

#[derive(serde::Deserialize)]
struct ResizeMsg {
    #[serde(default)]
    cols: u16,
    #[serde(default)]
    rows: u16,
}

/// Last `n` lines of a headless session's log as plain unstyled `ScreenLine`s.
fn plain_tail(bytes: &[u8], n: usize) -> Vec<protoagent_protocol::ScreenLine> {
    if n == 0 {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .map(|l| {
            vec![protoagent_protocol::Segment {
                text: (*l).to_string(),
                ..Default::default()
            }]
        })
        .collect()
}

/// CPU ticks `(busy, total)` of the previous `machine` call (or of the daemon start, see
/// `prime_cpu`): cpu_pct averages since then.
/// and the cpu_pct it gave, answered again while a new interval is too short
static LAST_CPU: std::sync::Mutex<(Option<(u64, u64)>, f32)> = std::sync::Mutex::new((None, 0.0));

/// Gives the first `machine` call something to average over without sleeping.
pub fn prime_cpu() {
    LAST_CPU.lock().unwrap().0 = protoagent_sys::cpu_ticks();
}

/// CPU % between two `(busy, total)` tick samples; None when the interval is under ~0.25 s
/// of all cores (two calls at once: the second would read about 0 %).
fn cpu_pct(prev: (u64, u64), now: (u64, u64), cores: u32) -> Option<f32> {
    let (b0, t0) = prev;
    let (b1, t1) = now;
    // ticks are summed over cores at ~100 per core-second
    let total = t1
        .checked_sub(t0)
        .filter(|&t| t >= u64::from(cores.max(1)) * 25)?;
    Some((b1.saturating_sub(b0) as f32 * 100.0 / total as f32).clamp(0.0, 100.0))
}

fn machine(manager: &Manager) -> protoagent_protocol::Machine {
    let now = protoagent_sys::cpu_ticks();
    let cpu_pct = {
        // under one lock: concurrent calls each get a distinct interval or the last answer
        let mut last = LAST_CPU.lock().unwrap();
        match (last.0, now) {
            (Some(prev), Some(now)) => match cpu_pct(prev, now, protoagent_sys::cores()) {
                Some(p) => {
                    *last = (Some(now), p);
                    p
                }
                None => last.1,
            },
            (None, now) => {
                last.0 = now;
                0.0
            }
            (Some(_), None) => 0.0,
        }
    };
    let home = &manager.reg.home;
    let (mem_used, mem_total) = protoagent_sys::memory();
    let (disk_used, disk_total) = protoagent_sys::disk_usage(home);
    protoagent_protocol::Machine {
        cpu_pct,
        cores: protoagent_sys::cores(),
        mem_used,
        mem_total,
        disk_used,
        disk_total,
        disk_path: home.to_string_lossy().into_owned(),
        load1: protoagent_sys::load1(),
        uptime_s: protoagent_sys::uptime_s(),
        agents: manager.reg.running() as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_protocol::{
        read_frame, read_json, write_frame, write_json, AttachEvent, Hello, HelloAck, Request,
        Response, PROTO_VERSION,
    };
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestServer {
        dir: std::path::PathBuf,
        sock: std::path::PathBuf,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl TestServer {
        fn start(
            dir: std::path::PathBuf,
            manager: Arc<Manager>,
            handshake_timeout: std::time::Duration,
            write_timeout: std::time::Duration,
            max_conns: usize,
        ) -> Self {
            let sock = dir.join("d.sock");
            let listener = UnixListener::bind(&sock).expect("bind test listener");
            let stop = Arc::new(AtomicBool::new(false));
            let srv_mgr = Arc::clone(&manager);
            let srv_stop = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                serve_listener_with_timeouts(
                    srv_mgr,
                    listener,
                    handshake_timeout,
                    write_timeout,
                    max_conns,
                    srv_stop,
                )
                .expect("event loop");
            });
            Self {
                dir,
                sock,
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn connect_client(sock: &std::path::Path) -> UnixStream {
        let stream = UnixStream::connect(sock).expect("connect test client");
        let timeout = Some(std::time::Duration::from_secs(5));
        stream.set_read_timeout(timeout).expect("set read timeout");
        stream
            .set_write_timeout(timeout)
            .expect("set write timeout");
        stream
    }

    fn probe_health(sock: &std::path::Path) -> bool {
        let Ok(mut stream) = UnixStream::connect(sock) else {
            return false;
        };
        let timeout = Some(std::time::Duration::from_millis(500));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        if write_json(
            &mut stream,
            &Hello {
                proto: PROTO_VERSION,
                client: "probe".into(),
                auth: None,
            },
        )
        .is_err()
        {
            return false;
        }
        if read_json::<_, HelloAck>(&mut stream).is_err() {
            return false;
        }
        let req = serde_json::json!({"action": "health", "id": 1});
        if write_frame(&mut stream, req.to_string().as_bytes(), false).is_err() {
            return false;
        }
        read_json::<_, Response>(&mut stream).is_ok_and(|resp| resp.ok)
    }

    /// The second of two calls at once answers the last value, not about 0 % (#318).
    #[test]
    fn cpu_pct_needs_a_long_enough_interval() {
        // 4 cores, 1 s: 400 ticks, half busy
        assert_eq!(cpu_pct((0, 0), (200, 400), 4), Some(50.0));
        assert_eq!(cpu_pct((200, 400), (201, 402), 4), None, "a few ms later");
        assert_eq!(
            cpu_pct((200, 400), (100, 300), 4),
            None,
            "counters went back"
        );
    }

    #[test]
    fn replay_from_cursor() {
        // a fresh client gets the screen, even from an empty log
        assert_eq!(replay_from(0, 0), Replay::Snapshot);
        assert_eq!(replay_from(0, 10 * TAIL_MAX), Replay::Snapshot);
        // a reconnect gets what it missed, nothing when it is up to date
        assert_eq!(replay_from(100, 100), Replay::Missed(0));
        assert_eq!(replay_from(100, 150), Replay::Missed(50));
        assert_eq!(replay_from(1, TAIL_MAX + 1), Replay::Missed(TAIL_MAX));
        // lagging more than TAIL_MAX, or a cursor past the history (another log): stale
        assert_eq!(replay_from(1, TAIL_MAX + 2), Replay::Gap);
        assert_eq!(replay_from(101, 100), Replay::Gap);
    }

    fn queue(evs: Vec<HubEvent>) -> impl FnMut() -> Option<HubEvent> {
        let mut evs = evs.into_iter();
        move || evs.next()
    }

    #[test]
    fn batch_glues_queued_output() {
        let out = |d: &[u8]| HubEvent::Output(d.into());
        // an empty queue ends the batch
        let mut b = b"a".to_vec();
        let st = batch(&mut b, queue(vec![out(b"b"), out(b"c")]));
        assert_eq!(b, b"abc".to_vec());
        assert!(st.is_none());
        // a status ends it and output queued after it stays unread
        let mut q = queue(vec![
            out(b"b"),
            HubEvent::Status("exited".into(), 3),
            out(b"x"),
        ]);
        let mut b = b"a".to_vec();
        let st = batch(&mut b, &mut q);
        assert!(matches!(st, Some(HubEvent::Status(ref s, 3)) if s == "exited"));
        assert_eq!(b, b"ab".to_vec());
        assert!(matches!(q(), Some(HubEvent::Output(d)) if &*d == b"x"));
        // BATCH reached: the rest waits for the next frame (the last read may overshoot)
        let mut q = queue(vec![out(&[0; 10]), out(b"next")]);
        let mut b = vec![0; BATCH - 1];
        let st = batch(&mut b, &mut q);
        assert_eq!(b.len(), BATCH + 9);
        assert!(st.is_none());
        assert!(q().is_some());
    }

    #[test]
    fn plain_tail_takes_last_lines_without_vt_wrapping() {
        let data = b"{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n";
        let got = plain_tail(data, 2);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0][0].text, "{\"b\":2}");
        assert_eq!(got[1][0].text, "{\"c\":3}");
        assert!(plain_tail(data, 0).is_empty());
    }

    #[test]
    fn connection_limit_caps_and_releases() {
        let (dir, manager) = temp_manager();
        let srv = TestServer::start(dir, manager, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, 2);

        let mut c1 = connect_client(&srv.sock);
        client_handshake(&mut c1);
        let req = serde_json::json!({"action": "health", "id": 1});
        write_frame(&mut c1, req.to_string().as_bytes(), false).expect("c1 health");
        assert!(read_json::<_, Response>(&mut c1).expect("c1 resp").ok);

        let mut c2 = connect_client(&srv.sock);
        client_handshake(&mut c2);
        let req = serde_json::json!({"action": "health", "id": 2});
        write_frame(&mut c2, req.to_string().as_bytes(), false).expect("c2 health");
        assert!(read_json::<_, Response>(&mut c2).expect("c2 resp").ok);

        // Third client exceeds max_conns=2 and is dropped immediately.
        let mut c3 = connect_client(&srv.sock);
        let _ = write_json(
            &mut c3,
            &Hello {
                proto: PROTO_VERSION,
                client: "overflow".into(),
                auth: None,
            },
        );
        assert!(
            read_json::<_, HelloAck>(&mut c3).is_err(),
            "connection beyond max_conns must be dropped"
        );
        drop(c3);

        // Dropping one live client frees a slot for a subsequent connection.
        drop(c1);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !probe_health(&srv.sock) {
            assert!(
                std::time::Instant::now() < deadline,
                "connection slot was not released after client disconnect"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(c2);
    }

    #[test]
    fn serve_closes_stalled_handshake_after_timeout() {
        let (dir, manager) = temp_manager();
        let srv = TestServer::start(
            dir,
            manager,
            std::time::Duration::from_millis(80),
            WRITE_TIMEOUT,
            1,
        );
        let mut client_end = connect_client(&srv.sock);
        client_end
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .expect("set read timeout");
        let t0 = std::time::Instant::now();
        let mut byte = [0u8; 1];
        let closed = match client_end.read(&mut byte) {
            Ok(0) => true,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                false
            }
            Err(_) => true,
            Ok(_) => false,
        };
        assert!(
            closed && t0.elapsed() < std::time::Duration::from_secs(2),
            "stalled handshake did not close promptly: closed={closed} elapsed={:?}",
            t0.elapsed()
        );
        assert!(
            probe_health(&srv.sock),
            "connection slot was not released after stalled handshake timeout"
        );
        drop(client_end);
    }

    fn temp_manager() -> (std::path::PathBuf, Arc<Manager>) {
        // Keep paths short so Unix socket addresses stay well under macOS SUN_LEN (104 bytes).
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pa-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let manager = Arc::new(Manager::new(dir.clone(), std::process::id() as i32));
        (dir, manager)
    }

    fn register_running_session(
        manager: &Manager,
        dir: &std::path::Path,
        name: &str,
    ) -> Arc<crate::registry::Session> {
        let info = protoagent_protocol::SessionInfo {
            name: name.into(),
            workdir: dir.display().to_string(),
            status: Status::Running,
            ..Default::default()
        };
        let session = Arc::new(crate::registry::Session::new(
            name,
            "claude",
            "claude",
            info,
            None,
            &dir.join("logs"),
        ));
        manager
            .reg
            .sessions
            .write()
            .unwrap()
            .insert(name.into(), Arc::clone(&session));
        session
    }

    fn client_handshake(stream: &mut UnixStream) {
        write_json(
            stream,
            &Hello {
                proto: PROTO_VERSION,
                client: "test".into(),
                auth: None,
            },
        )
        .expect("send hello");
        let _: HelloAck = read_json(stream).expect("read hello ack");
    }

    fn client_attach(stream: &mut UnixStream, name: &str) {
        let req = serde_json::json!({
            "action": "attach",
            "name": name,
            "after_off": 0,
            "id": 1,
        });
        write_frame(stream, req.to_string().as_bytes(), false).expect("send attach");
        let (_, resp) = read_frame(stream).expect("read attach resp");
        assert!(serde_json::from_slice::<Response>(&resp).unwrap().ok);
        loop {
            let (binary, payload) = read_frame(stream).expect("read tail");
            if !binary {
                let ev: AttachEvent = serde_json::from_slice(&payload).unwrap();
                if matches!(ev, AttachEvent::TailEnd { .. }) {
                    break;
                }
            }
        }
    }

    #[test]
    fn idle_attach_disconnect_releases_hub_subscriber_and_conn_slot() {
        let (dir, manager) = temp_manager();
        let session = register_running_session(&manager, &dir, "idle");
        let srv = TestServer::start(dir, manager, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, 1);
        let mut client_end = connect_client(&srv.sock);

        client_handshake(&mut client_end);
        client_attach(&mut client_end, "idle");
        assert_eq!(session.hub.subscribers(), 1);

        // Disconnect cleanly while zero PTY output is produced.
        drop(client_end);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while session.hub.subscribers() != 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "idle attach leaked subscriber: subs={}",
                session.hub.subscribers()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        while !probe_health(&srv.sock) {
            assert!(
                std::time::Instant::now() < deadline,
                "idle attach leaked connection slot"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn stalled_attach_reader_times_out_and_releases_conn_slot() {
        let (dir, manager) = temp_manager();
        let session = register_running_session(&manager, &dir, "stalled");
        let srv = TestServer::start(
            dir,
            manager,
            HANDSHAKE_TIMEOUT,
            std::time::Duration::from_millis(150),
            1,
        );
        let mut client_end = connect_client(&srv.sock);

        client_handshake(&mut client_end);
        client_attach(&mut client_end, "stalled");
        assert_eq!(session.hub.subscribers(), 1);

        // Keep client_end open without reading; send enough bytes to fill the Unix socket buffer
        // while staying strictly below LAG_LIMIT (4 MiB) so write_timeout is what drops it.
        let chunk = vec![b'a'; 64 << 10];
        for _ in 0..16 {
            session.hub.broadcast_output(&chunk);
        }
        const { assert!(16 * (64 << 10) < crate::hub::LAG_LIMIT) };

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while session.hub.subscribers() != 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "stalled attach did not time out: subs={}",
                session.hub.subscribers()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        while !probe_health(&srv.sock) {
            assert!(
                std::time::Instant::now() < deadline,
                "stalled attach leaked connection slot"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(client_end);
    }

    #[test]
    fn stalled_watch_reader_times_out_and_releases_conn_slot() {
        let (dir, manager) = temp_manager();
        for i in 0..20 {
            register_running_session(&manager, &dir, &format!("s-{i:02}"));
        }
        let srv = TestServer::start(
            dir,
            Arc::clone(&manager),
            HANDSHAKE_TIMEOUT,
            std::time::Duration::from_millis(150),
            1,
        );
        let mut client_end = connect_client(&srv.sock);

        client_handshake(&mut client_end);
        let req = serde_json::json!({"action": "watch", "id": 1});
        write_frame(&mut client_end, req.to_string().as_bytes(), false).expect("send watch");
        let (_, resp) = read_frame(&mut client_end).expect("read watch resp");
        assert!(serde_json::from_slice::<Response>(&resp).unwrap().ok);
        let _ = read_frame(&mut client_end).expect("read initial watch snapshot");

        // Keep client_end open without reading and churn watch updates to fill the socket buffer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            for _ in 0..10 {
                manager.reg.projects_changed();
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            if probe_health(&srv.sock) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "stalled watch did not time out and release connection slot"
            );
        }
        drop(client_end);
    }

    #[test]
    fn json_ok_propagates_serialization_error() {
        struct Boom;
        impl serde::Serialize for Boom {
            fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("boom"))
            }
        }
        let resp = json_ok(Boom);
        assert!(!resp.ok);
        assert!(resp.data.is_none());
        assert!(resp.error.as_deref().unwrap_or("").contains("boom"));
        let wire = serde_json::to_value(&resp).expect("serialize response");
        assert_eq!(wire["ok"], false);
        assert!(wire.get("data").is_none());
    }

    #[test]
    fn attach_response_echoes_request_id_on_ok_and_not_found() {
        let (dir, manager) = temp_manager();
        register_running_session(&manager, &dir, "live");
        let srv = TestServer::start(dir, manager, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, MAX_CONNS);
        let mut client_end = connect_client(&srv.sock);

        client_handshake(&mut client_end);
        let missing = serde_json::json!({
            "action": "attach",
            "name": "missing",
            "after_off": 0,
            "id": 42,
        });
        write_frame(&mut client_end, missing.to_string().as_bytes(), false).expect("send missing");
        let resp: Response = read_json(&mut client_end).expect("read missing resp");
        assert_eq!(resp.id, 42);
        assert!(!resp.ok);
        assert_eq!(
            resp.code.as_deref(),
            Some(protoagent_protocol::ERR_NOT_FOUND)
        );

        let present = serde_json::json!({
            "action": "attach",
            "name": "live",
            "after_off": 0,
            "id": 99,
        });
        write_frame(&mut client_end, present.to_string().as_bytes(), false).expect("send live");
        let resp: Response = read_json(&mut client_end).expect("read live resp");
        assert_eq!(resp.id, 99);
        assert!(resp.ok);

        drop(client_end);
    }

    #[test]
    fn oversized_response_returns_too_large_and_keeps_connection_open() {
        let (dir, manager) = temp_manager();
        let big_cmd = "x".repeat(10_000);
        for i in 0..500 {
            let name = format!("s-{i:04}");
            let info = protoagent_protocol::SessionInfo {
                name: name.clone(),
                cmd: big_cmd.clone(),
                workdir: dir.display().to_string(),
                status: Status::Stopped,
                ..Default::default()
            };
            let session = Arc::new(crate::registry::Session::new(
                &name,
                "claude",
                "claude",
                info,
                None,
                &dir.join("logs"),
            ));
            manager.reg.sessions.write().unwrap().insert(name, session);
        }

        let srv = TestServer::start(dir, manager, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, MAX_CONNS);
        let mut client_end = connect_client(&srv.sock);

        client_handshake(&mut client_end);
        let list_req = serde_json::json!({"action": "list", "id": 7});
        write_frame(&mut client_end, list_req.to_string().as_bytes(), false).expect("send list");
        let resp: Response = read_json(&mut client_end).expect("read too_large resp");
        assert_eq!(resp.id, 7);
        assert!(!resp.ok);
        assert_eq!(
            resp.code.as_deref(),
            Some(protoagent_protocol::ERR_TOO_LARGE)
        );

        let health_req = serde_json::json!({"action": "health", "id": 8});
        write_frame(&mut client_end, health_req.to_string().as_bytes(), false)
            .expect("send health");
        let resp: Response = read_json(&mut client_end).expect("read health resp");
        assert_eq!(resp.id, 8);
        assert!(resp.ok);

        drop(client_end);
    }

    #[test]
    fn error_response_preserves_full_anyhow_cause() {
        let missing = "/nonexistent/protoagent-missing-file.md";
        let err = crate::fs::stat_file(missing).expect_err("expected stat error");
        let resp = error_response(&err);
        let msg = resp.error.expect("error message");
        assert!(msg.contains(&format!("stat {missing}")), "msg: {msg}");
        assert!(
            msg.to_ascii_lowercase().contains("no such file"),
            "msg: {msg}"
        );
    }

    #[test]
    fn acp_dispatch_stubs_return_expected_codes() {
        let dir = std::env::temp_dir().join(format!("pa-acp-stubs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mgr = std::sync::Arc::new(crate::manager::Manager::new(
            dir.clone(),
            std::process::id() as i32,
        ));
        // Wave 1A wired SessionPrompt; a missing session now reports ERR_NOT_FOUND.
        let prompt_resp = dispatch(
            &mgr,
            Request::SessionPrompt {
                name: "s1".into(),
                text: "hi".into(),
                images: vec![],
            },
        );
        assert!(!prompt_resp.ok);
        assert_eq!(
            prompt_resp.code.as_deref(),
            Some(protoagent_protocol::ERR_NOT_FOUND)
        );
        // Wave 1B wired BlobPut and BlobGet onto rpc-io backed by BlobStore.
        let put_resp = dispatch(
            &mgr,
            Request::BlobPut {
                session: "s1".into(),
                mime: "text/plain".into(),
                data_b64: "aGVsbG8=".into(),
            },
        );
        assert!(put_resp.ok, "blob_put failed: {:?}", put_resp.error);
        let blob: protoagent_protocol::BlobRef =
            serde_json::from_str(put_resp.data.unwrap().get()).unwrap();
        let get_resp = dispatch(
            &mgr,
            Request::BlobGet {
                session: "s1".into(),
                sha256: blob.sha256,
                offset: 0,
                limit: 1024,
            },
        );
        assert!(get_resp.ok, "blob_get failed: {:?}", get_resp.error);
        let slice: crate::blobs::BlobSlice =
            serde_json::from_str(get_resp.data.unwrap().get()).unwrap();
        assert_eq!(slice.data_b64, "aGVsbG8=");
        assert!(slice.eof);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pipelined_control_requests_reply_in_fifo_order() {
        let (dir, manager) = temp_manager();
        let srv = TestServer::start(dir, manager, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, 4);
        let mut client = connect_client(&srv.sock);
        client_handshake(&mut client);

        let mut batch = Vec::new();
        for id in 1..=5u64 {
            let req = serde_json::json!({"action": "health", "id": id});
            write_frame(&mut batch, req.to_string().as_bytes(), false).expect("encode req");
        }
        std::io::Write::write_all(&mut client, &batch).expect("send pipelined batch");

        for expected_id in 1..=5u64 {
            let resp: Response = read_json(&mut client).expect("read pipelined resp");
            assert_eq!(resp.id, expected_id);
            assert!(resp.ok);
        }
    }

    #[test]
    fn incompatible_hello_receives_ack_before_eof() {
        let (dir, manager) = temp_manager();
        let srv = TestServer::start(dir, manager, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, 4);
        let mut client = connect_client(&srv.sock);
        write_json(
            &mut client,
            &Hello {
                proto: PROTO_VERSION + 1,
                client: "future-client".into(),
                auth: None,
            },
        )
        .expect("send incompatible hello");
        let ack: HelloAck = read_json(&mut client).expect("read incompatible ack");
        assert!(ack.server.contains("incompatible"), "ack={ack:?}");
        let mut eof = [0u8; 1];
        assert_eq!(client.read(&mut eof).expect("read eof"), 0);
    }

    #[test]
    fn ctl_sock_dynamic_register_enforce_and_unregister() {
        let (dir, manager) = temp_manager();
        let ctl_mgr = Arc::clone(&manager);
        let srv = TestServer::start(dir.clone(), manager, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, 8);
        let ctl_path = ctl_mgr.ctl.open(&dir, "step-a").expect("open ctl");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut client = loop {
            match UnixStream::connect(&ctl_path) {
                Ok(s) => break s,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("ctl listener never registered: {e}"),
            }
        };
        let timeout = Some(std::time::Duration::from_secs(5));
        client.set_read_timeout(timeout).unwrap();
        client.set_write_timeout(timeout).unwrap();
        client_handshake(&mut client);

        // Privileged Watch request on step ctl.sock must return ERR_DENIED.
        let watch_req = serde_json::json!({"action": "watch", "id": 1});
        write_frame(&mut client, watch_req.to_string().as_bytes(), false).expect("send watch");
        let resp: Response = read_json(&mut client).expect("read watch denied");
        assert_eq!(resp.id, 1);
        assert!(!resp.ok);
        assert_eq!(resp.code.as_deref(), Some(protoagent_protocol::ERR_DENIED));

        // Foreign Handoff on step ctl.sock must return ERR_DENIED.
        let handoff_req = serde_json::json!({"action": "handoff", "name": "other", "id": 2});
        write_frame(&mut client, handoff_req.to_string().as_bytes(), false).expect("send handoff");
        let resp: Response = read_json(&mut client).expect("read handoff denied");
        assert_eq!(resp.id, 2);
        assert!(!resp.ok);
        assert_eq!(resp.code.as_deref(), Some(protoagent_protocol::ERR_DENIED));
        drop(client);

        // Closing ctl socket unregisters listener and removes socket file.
        ctl_mgr.ctl.close("step-a");
        assert!(!ctl_path.exists());
        assert!(probe_health(&srv.sock));
    }

    #[test]
    fn ctl_sock_rapid_close_and_reopen_never_unlinks_new_socket() {
        let (dir, manager) = temp_manager();
        let ctl_mgr = Arc::clone(&manager);
        let _srv = TestServer::start(dir.clone(), manager, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, 8);

        let mut last_path = ctl_mgr.ctl.open(&dir, "step-r").expect("initial open");
        for i in 0..100 {
            ctl_mgr.ctl.close("step-r");
            last_path = ctl_mgr.ctl.open(&dir, "step-r").expect("reopen");
            assert!(
                last_path.exists(),
                "reopened ctl.sock was unlinked on iteration {i}"
            );
        }

        // Wait briefly for any late Unregister tasks to run, then verify socket is still intact.
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(last_path.exists(), "ctl.sock disappeared after reopen");
        let mut client = connect_client(&last_path);
        client_handshake(&mut client);
        let watch_req = serde_json::json!({"action": "watch", "id": 1});
        write_frame(&mut client, watch_req.to_string().as_bytes(), false).expect("send watch");
        let resp: Response = read_json(&mut client).expect("read denied");
        assert!(!resp.ok);
        assert_eq!(resp.code.as_deref(), Some(protoagent_protocol::ERR_DENIED));
        drop(client);
        ctl_mgr.ctl.close("step-r");
        assert!(!last_path.exists());
    }

    #[test]
    fn stalled_attach_during_large_tail_evicts_immediately_on_lag_limit() {
        let (dir, manager) = temp_manager();
        let session = register_running_session(&manager, &dir, "bigtail");
        // 500 KiB missed tail exceeds typical Unix socket sendbuf + normal lane buffer (4 * 32 KiB)
        // while staying within TAIL_MAX (512 KiB) so Replay::Missed streams raw tail chunks.
        let tail_data = vec![b't'; 500 * 1024];
        session.log.lock().unwrap().append(&tail_data);

        // Use a long write_timeout (10s) so only LAG_LIMIT eviction can drop the client quickly.
        let srv = TestServer::start(
            dir,
            manager,
            HANDSHAKE_TIMEOUT,
            std::time::Duration::from_secs(10),
            1,
        );
        let mut client_end = connect_client(&srv.sock);
        client_handshake(&mut client_end);
        let req = serde_json::json!({
            "action": "attach",
            "name": "bigtail",
            "after_off": 1,
            "id": 1,
        });
        write_frame(&mut client_end, req.to_string().as_bytes(), false).expect("send attach");

        // Do NOT read from client_end so preamble stalls on socket sendbuf + normal lane.
        let sub_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while session.hub.subscribers() == 0 {
            assert!(
                std::time::Instant::now() < sub_deadline,
                "attach never subscribed"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));

        let t0 = std::time::Instant::now();
        let chunk = vec![b'f'; 64 << 10];
        let deadline = t0 + std::time::Duration::from_secs(2);
        while session.hub.subscribers() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "stalled attach during preamble was not evicted by LAG_LIMIT"
            );
            session.hub.broadcast_output(&chunk);
        }
        while !probe_health(&srv.sock) {
            assert!(
                std::time::Instant::now() < deadline,
                "stalled attach during preamble did not release conn slot promptly (elapsed {:?})",
                t0.elapsed()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(client_end);
    }
}
