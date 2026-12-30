use crate::hub::HubEvent;
use crate::manager::Manager;
use crate::registry::Status;
use protoagent_core::github;
use protoagent_protocol::{
    read_frame_into, read_json, write_frame, write_json, AttachEvent, AttachMode, Hello, HelloAck,
    Request, WireRequest, PROTO_VERSION,
};
use serde::Serialize;
use serde_json::value::RawValue;
use std::io::BufReader;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::sync::Arc;

const REUSABLE_BUF_CAP: usize = 64 * 1024;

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

fn shrink_buf(buf: &mut Vec<u8>) {
    buf.clear();
    if buf.capacity() > REUSABLE_BUF_CAP {
        buf.shrink_to(0);
    }
}

mod ctl;
mod dispatch;
mod event_loop;
pub(crate) mod worker_pool;
pub use ctl::{ClientRole, CtlHub, PermissionDenied};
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

/// Upper bound on concurrent daemon client connections to prevent thread exhaustion.
const MAX_CONNS: usize = 512;
/// Maximum time a freshly accepted client may take to finish the `Hello` handshake.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Maximum time any post-handshake socket write may block (control replies, Watch updates,
/// Attach tail/live frames) before the daemon drops the stalled client.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(test)]
struct ConnSlot {
    counter: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
impl ConnSlot {
    fn try_acquire(counter: &Arc<std::sync::atomic::AtomicUsize>, max: usize) -> Option<Self> {
        let mut cur = counter.load(Ordering::Relaxed);
        loop {
            if cur >= max {
                return None;
            }
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => {
                    return Some(Self {
                        counter: Arc::clone(counter),
                    })
                }
                Err(next) => cur = next,
            }
        }
    }
}

#[cfg(test)]
impl Drop for ConnSlot {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn serve(manager: Arc<Manager>, stream: UnixStream) {
    serve_with_timeouts(manager, stream, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT);
}

fn serve_with_timeouts(
    manager: Arc<Manager>,
    stream: UnixStream,
    handshake_timeout: std::time::Duration,
    write_timeout: std::time::Duration,
) {
    let mut w = match stream.try_clone() {
        Ok(w) => w,
        Err(e) => {
            dwarn!("daemon", "clone client stream: {e}");
            return;
        }
    };
    let mut r = BufReader::new(stream);

    // Bound the pre-handshake read/write so a silent client cannot pin a conn thread forever.
    let _ = r.get_ref().set_read_timeout(Some(handshake_timeout));
    let _ = w.set_write_timeout(Some(handshake_timeout));

    // handshake
    let hello: Hello = match read_json(&mut r) {
        Ok(h) => h,
        Err(_) => return,
    };
    if hello.proto != PROTO_VERSION {
        dwarn!(
            "daemon",
            "rejecting client {} (proto {} != {PROTO_VERSION})",
            hello.client,
            hello.proto
        );
        let _ = write_json(
            &mut w,
            &HelloAck {
                proto: PROTO_VERSION,
                server: format!("incompatible (want {PROTO_VERSION})"),
                caps: None,
            },
        );
        return;
    }
    ddebug!("daemon", "client connected: {}", hello.client);
    if write_json(
        &mut w,
        &HelloAck {
            proto: PROTO_VERSION,
            server: format!("protoagentd/{}", protoagent_protocol::VERSION),
            caps: Some(
                protoagent_protocol::cap::ALL
                    .iter()
                    .map(|c| c.to_string())
                    .collect(),
            ),
        },
    )
    .is_err()
    {
        return;
    }

    // Clear handshake read timeout (idle control/Watch/Attach readers may stay silent),
    // but keep writes bounded so a stalled client cannot pin threads and ConnSlots forever.
    let _ = r.get_ref().set_read_timeout(None);
    let _ = w.set_write_timeout(Some(write_timeout));

    let mut recv_buf = Vec::new();
    let mut send_buf = Vec::new();

    // requests
    loop {
        let binary = match read_frame_into(&mut r, &mut recv_buf) {
            Ok(b) => b,
            Err(_) => return, // client disconnected
        };
        if binary {
            return; // binary frames only from attach clients on an attach connection
        }
        let wire = WireRequest::from_slice(&recv_buf);
        shrink_buf(&mut recv_buf);
        let wire = match wire {
            Ok(x) => x,
            Err(e) => {
                if write_response(&mut w, &err(0, &e.to_string()), &mut send_buf).is_err() {
                    return;
                }
                continue;
            }
        };
        let req_id = wire.id;
        let req = wire.action;

        if let Request::Attach {
            name,
            after_off,
            feed,
            mode,
        } = &req
        {
            let mut resp = match manager.reg.get(name) {
                Ok(_) => ServerResponse {
                    ok: true,
                    ..Default::default()
                },
                Err(e) => error_response(&e),
            };
            resp.id = req_id;
            let ok = resp.ok;
            if write_response(&mut w, &resp, &mut send_buf).is_err() {
                return;
            }
            if !ok {
                continue;
            }
            // attach connection becomes dedicated; move `BufReader` directly so no buffered bytes drop
            attach_stream(&manager, r, &mut w, name, *after_off, *feed, *mode);
            return;
        }

        if let Request::Watch = req {
            let resp = ServerResponse {
                ok: true,
                id: req_id,
                ..Default::default()
            };
            if write_response(&mut w, &resp, &mut send_buf).is_ok() {
                watch_stream(&manager, &mut w);
            }
            return;
        }

        if let Request::WatchDelta = req {
            let resp = ServerResponse {
                ok: true,
                id: req_id,
                ..Default::default()
            };
            if write_response(&mut w, &resp, &mut send_buf).is_ok() {
                watch_delta_stream(&manager, &mut w);
            }
            return;
        }

        let mut resp = dispatch(&manager, req);
        resp.id = req_id;
        if write_response(&mut w, &resp, &mut send_buf).is_err() {
            return;
        }
    }
}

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

/// Writes a control [`ServerResponse`] frame directly into `send_buf` (avoiding an intermediate
/// `serde_json::Value` DOM). If the serialized response exceeds `MAX_FRAME` (before any bytes
/// touch the stream), replies with a small structured `ERR_TOO_LARGE` error carrying the same
/// `id` and keeps the connection open (`Ok(())`).
fn write_response<W: std::io::Write>(
    w: &mut W,
    resp: &ServerResponse,
    send_buf: &mut Vec<u8>,
) -> Result<(), ()> {
    send_buf.clear();
    let res = serde_json::to_writer(&mut *send_buf, resp)
        .map_err(protoagent_protocol::FrameError::from)
        .and_then(|()| write_frame(w, send_buf, false));
    shrink_buf(send_buf);
    match res {
        Ok(()) => Ok(()),
        Err(protoagent_protocol::FrameError::TooLarge(len)) => {
            dwarn!(
                "daemon",
                "response {} exceeded MAX_FRAME ({len} > {} bytes)",
                resp.id,
                protoagent_protocol::MAX_FRAME
            );
            let fallback = ServerResponse {
                id: resp.id,
                ok: false,
                code: Some(protoagent_protocol::ERR_TOO_LARGE.to_string()),
                error: Some(format!(
                    "response exceeded maximum frame size ({len} > {} bytes)",
                    protoagent_protocol::MAX_FRAME
                )),
                ..Default::default()
            };
            write_json(w, &fallback).map_err(|_| ())
        }
        Err(protoagent_protocol::FrameError::Json(e)) => {
            dwarn!("daemon", "serialize response {}: {e}", resp.id);
            let fallback = err(resp.id, &format!("failed to serialize response: {e}"));
            write_json(w, &fallback).map_err(|_| ())
        }
        Err(_) => Err(()),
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

/// Watch connection: the session list now and after every change. Unchanged lists are not
/// resent (stats tick every second), except as a heartbeat 5 s after the last write — the
/// failed write is how a client that went away ends this thread.
fn watch_stream(manager: &Arc<Manager>, w: &mut UnixStream) {
    const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(5);
    let mut seen = manager.reg.generation();
    let mut last: Option<Arc<[u8]>> = None;
    let mut written = std::time::Instant::now();
    loop {
        let bytes = manager.watch_update(seen);
        // by time since the write: the watchdog notifies every second, so a wait never times out
        if last.as_ref() != Some(&bytes) || written.elapsed() >= HEARTBEAT {
            if write_frame(w, &bytes, false).is_err() {
                return;
            }
            last = Some(bytes);
            written = std::time::Instant::now();
        }
        seen = manager.reg.wait_change(seen, HEARTBEAT);
    }
}

/// Delta watch connection: initial `Snapshot`, then `Delta` frames with `changed`/`removed`
/// sessions and revision counters, or a tiny `Ping` keepalive after 5 s of idle time.
fn watch_delta_stream(manager: &Arc<Manager>, w: &mut UnixStream) {
    const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(5);
    const PING: &[u8] = br#"{"type":"ping"}"#;
    let mut seen = manager.reg.generation();
    let mut last = manager.watch_snapshot(seen);
    if write_frame(w, &last.snapshot_bytes, false).is_err() {
        return;
    }
    let mut written = std::time::Instant::now();
    loop {
        let next = manager.reg.wait_change(seen, HEARTBEAT);
        let due_hb = written.elapsed() >= HEARTBEAT;
        if next != seen {
            seen = next;
            let snap = manager.watch_snapshot(seen);
            let (changed, removed) = crate::manager::diff_sessions(&last.sessions, &snap.sessions);
            let rev_changed = last.revisions() != snap.revisions();
            last = Arc::clone(&snap);
            if !changed.is_empty() || !removed.is_empty() || rev_changed {
                let frame = protoagent_protocol::WatchDeltaFrame::Delta {
                    changed,
                    removed,
                    projects_gen: snap.projects_gen,
                    health_rev: snap.health_rev,
                    machine_rev: snap.machine_rev,
                    github_rev: snap.github_rev,
                    linear_rev: snap.linear_rev,
                };
                if let Ok(bytes) = serde_json::to_vec(&frame) {
                    if write_frame(w, &bytes, false).is_err() {
                        return;
                    }
                    written = std::time::Instant::now();
                }
                continue;
            }
        }
        if due_hb {
            if write_frame(w, PING, false).is_err() {
                return;
            }
            written = std::time::Instant::now();
        }
    }
}

/// Session streaming: tail → tail_end → live. Client input → PTY.
///
/// Phases, in wire order: the replay (`Gap`, tail frames, `tail_end`), the status of a
/// session that is already over, then live output with client input on its own thread,
/// and the end (final status, unsubscribe, socket shutdown).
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

fn attach_stream(
    manager: &Arc<Manager>,
    r: BufReader<UnixStream>,
    w: &mut UnixStream,
    name: &str,
    after_off: u64,
    feed: bool,
    mode: AttachMode,
) {
    let session = match manager.reg.get(name) {
        Ok(s) => s,
        Err(e) => {
            let _ = write_json(
                w,
                &AttachEvent::Status {
                    status: e.to_string(),
                    exit_code: -1,
                },
            );
            return;
        }
    };

    let PreparedAttach {
        tail,
        size,
        replay,
        total,
        sub_id,
        rx,
    } = prepare_attach(&session, after_off, feed, None);
    let mut unsub = HubUnsub::new(Arc::clone(&session), sub_id);
    if !send_tail(w, &tail, size, replay, after_off, total) || send_ended(w, &session) {
        // the client is gone, or a finished session has no live events: no thread to hold
        return;
    }

    let input_thread = match spawn_input(manager, &session, r, name, sub_id, mode) {
        Ok(h) => h,
        Err(e) => {
            dwarn!("daemon", "spawn input thread for {name}: {e}");
            let _ = w.shutdown(std::net::Shutdown::Both);
            return;
        }
    };
    if let Some((status, exit_code)) = stream_live(w, &rx) {
        let _ = write_json(w, &AttachEvent::Status { status, exit_code });
    }

    unsub.unsubscribe_now();
    // the input thread is blocked in read_frame_into, and r/w close only after join — without
    // shutdown that would deadlock: the hub dropped a lagging client, and the client waits for
    // data forever. EOF → client reconnects with cursor and receives Gap + tail.
    let _ = w.shutdown(std::net::Shutdown::Both);
    let _ = input_thread.join();
}

/// Unsubscribes a hub subscriber on drop unless disarmed, ensuring idle-attach disconnects
/// or early returns never leak connection threads, `ConnSlot`s, or `Hub` entries.
struct HubUnsub {
    session: Arc<crate::registry::Session>,
    sub_id: u64,
    active: bool,
}

impl HubUnsub {
    fn new(session: Arc<crate::registry::Session>, sub_id: u64) -> Self {
        Self {
            session,
            sub_id,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }

    fn unsubscribe_now(&mut self) {
        if self.active {
            self.active = false;
            self.session.hub.unsubscribe(self.sub_id);
        }
    }
}

impl Drop for HubUnsub {
    fn drop(&mut self) {
        self.unsubscribe_now();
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

/// Sends `Gap` (if stale), the snapshot's `Size` (for PTY sessions), the tail in frames of at
/// most 32 KB, and `tail_end`. Emitting `Size` before the tail lets clients resize their grid
/// before parsing wrapped lines and relative cursor moves in the snapshot. A snapshot counts into
/// the client's cursor like output; `tail_end` resets the cursor right after. False when the
/// client is gone.
fn send_tail(
    w: &mut UnixStream,
    tail: &[u8],
    size: Option<(u16, u16)>,
    replay: Replay,
    after_off: u64,
    total: u64,
) -> bool {
    if replay == Replay::Gap && write_json(w, &AttachEvent::Gap { dropped: after_off }).is_err() {
        return false;
    }
    if let Some((cols, rows)) = size {
        if write_json(w, &AttachEvent::Size { cols, rows }).is_err() {
            return false;
        }
    }
    for chunk in tail.chunks(32 * 1024) {
        if write_frame(w, chunk, true).is_err() {
            return false;
        }
    }
    write_json(w, &AttachEvent::TailEnd { offset: total }).is_ok()
}

/// Sends the status of a session that is already over; true then: no live events follow.
fn send_ended(w: &mut UnixStream, session: &crate::registry::Session) -> bool {
    let status = session.status();
    if status == Status::Running {
        return false;
    }
    let code = session.snapshot().exit_code;
    let _ = write_json(
        w,
        &AttachEvent::Status {
            status: status.as_str().into(),
            exit_code: code,
        },
    );
    true
}

/// Reads client input and resizes: binary frames go to the PTY, JSON frames are resizes.
/// Ends when the socket or the child is gone. Unsubscribes `sub_id` on client EOF/error so
/// an idle attach wakes `stream_live` immediately.
fn spawn_input(
    manager: &Arc<Manager>,
    session: &Arc<crate::registry::Session>,
    mut r: BufReader<UnixStream>,
    name: &str,
    sub_id: u64,
    mode: AttachMode,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let session_for_input = Arc::clone(session);
    let reg = manager.reg.clone();
    std::thread::Builder::new()
        .name(format!("in-{name}"))
        .spawn(move || {
            let mut unsub = HubUnsub::new(Arc::clone(&session_for_input), sub_id);
            let mut buf = Vec::new();
            loop {
                match read_frame_into(&mut r, &mut buf) {
                    Ok(binary) => {
                        if mode == AttachMode::ReadOnly {
                            shrink_buf(&mut buf);
                            continue;
                        }
                        if binary {
                            let child = session_for_input.child.lock().unwrap().clone();
                            let Some(child) = child else {
                                // session already exiting: let stream_live deliver final output + Status
                                unsub.disarm();
                                return;
                            };
                            let turn_changed = session_for_input.user_input(&buf);
                            if child.write(&buf).is_err() {
                                unsub.disarm();
                                return;
                            }
                            session_for_input.queue_echo(&buf);
                            if turn_changed {
                                reg.notify();
                            }
                        } else if mode == AttachMode::Interactive {
                            if let Ok(ev) = serde_json::from_slice::<ResizeMsg>(&buf) {
                                let _ = session_for_input.resize(ev.cols, ev.rows);
                            }
                        }
                        shrink_buf(&mut buf);
                    }
                    Err(_) => return,
                }
            }
        })
}

/// Streams session output and size changes until its status (returned, to be sent as the last
/// frame), the hub dropping a lagging subscriber (the channel closes: `None`) or a failed write
/// (`None`).
fn stream_live(w: &mut UnixStream, rx: &crate::hub::HubRx) -> Option<(String, i32)> {
    use std::ops::ControlFlow::{Break, Continue};
    // one batch buffer per stream: built from a fresh small Vec, a frame regrew to BATCH
    let mut buf = Vec::new();
    while let Ok(ev) = rx.recv() {
        let first = match ev {
            HubEvent::Output(data) => data,
            ev => match control(w, ev) {
                Break(end) => return end,
                Continue(()) => continue,
            },
        };
        // nothing else queued: the shared buffer goes out as is, no copy per subscriber
        let (out, ctl): (&[u8], _) = match rx.try_recv().ok() {
            None => (&first, None),
            Some(next) => {
                let mut next = Some(next);
                let queued = || next.take().or_else(|| rx.try_recv().ok());
                buf.clear();
                buf.extend_from_slice(&first);
                let ctl = batch(&mut buf, queued);
                (&buf, ctl)
            }
        };
        if rx.is_lagged() || write_frame(w, out, true).is_err() {
            return None;
        }
        if let Some(Break(end)) = ctl.map(|ev| control(w, ev)) {
            return end;
        }
    }
    None
}

/// A non-output hub event on an attach stream: a size goes out as an event and the stream
/// goes on; a status ends it (returned for the caller to send) and so does a failed write.
fn control(w: &mut UnixStream, ev: HubEvent) -> std::ops::ControlFlow<Option<(String, i32)>> {
    use std::ops::ControlFlow::{Break, Continue};
    match ev {
        HubEvent::Status(s, code) => Break(Some((s, code))),
        HubEvent::Size(cols, rows) => match write_json(w, &AttachEvent::Size { cols, rows }) {
            Ok(_) => Continue(()),
            Err(_) => Break(None),
        },
        HubEvent::Output(_) => Continue(()),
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
    use protoagent_protocol::{read_frame, Response};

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
    fn conn_slot_caps_and_releases() {
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let s1 = ConnSlot::try_acquire(&counter, 2).expect("slot 1");
        let s2 = ConnSlot::try_acquire(&counter, 2).expect("slot 2");
        assert!(ConnSlot::try_acquire(&counter, 2).is_none());
        drop(s1);
        let _s3 = ConnSlot::try_acquire(&counter, 2).expect("slot 3 after release");
        drop(s2);
        assert_eq!(counter.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn serve_closes_stalled_handshake_after_timeout() {
        let dir = std::env::temp_dir().join(format!("pa-hs-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let manager = Arc::new(Manager::new(dir.clone(), std::process::id() as i32));
        let (server_end, _client_end) = UnixStream::pair().expect("pair");
        let t0 = std::time::Instant::now();
        serve_with_timeouts(
            manager,
            server_end,
            std::time::Duration::from_millis(50),
            WRITE_TIMEOUT,
        );
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(1),
            "stalled handshake did not time out promptly: {:?}",
            t0.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_manager(tag: &str) -> (std::path::PathBuf, Arc<Manager>) {
        let dir = std::env::temp_dir().join(format!("pa-{tag}-{}", std::process::id()));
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
        let (dir, manager) = temp_manager("idle-attach");
        let session = register_running_session(&manager, &dir, "idle");
        let active_conns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let slot = ConnSlot::try_acquire(&active_conns, MAX_CONNS).expect("slot");
        let (server_end, mut client_end) = UnixStream::pair().expect("pair");
        let m = Arc::clone(&manager);
        let server_thread = std::thread::spawn(move || {
            let _slot = slot;
            serve_with_timeouts(m, server_end, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT);
        });

        client_handshake(&mut client_end);
        client_attach(&mut client_end, "idle");
        assert_eq!(session.hub.subscribers(), 1);
        assert_eq!(active_conns.load(Ordering::Acquire), 1);

        // Disconnect cleanly while zero PTY output is produced.
        drop(client_end);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while active_conns.load(Ordering::Acquire) != 0 || session.hub.subscribers() != 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "idle attach leaked: conns={}, subs={}",
                active_conns.load(Ordering::Acquire),
                session.hub.subscribers()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        server_thread.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stalled_attach_reader_times_out_and_releases_conn_slot() {
        let (dir, manager) = temp_manager("stalled-attach");
        let session = register_running_session(&manager, &dir, "stalled");
        let active_conns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let slot = ConnSlot::try_acquire(&active_conns, MAX_CONNS).expect("slot");
        let (server_end, mut client_end) = UnixStream::pair().expect("pair");
        let m = Arc::clone(&manager);
        let server_thread = std::thread::spawn(move || {
            let _slot = slot;
            serve_with_timeouts(
                m,
                server_end,
                HANDSHAKE_TIMEOUT,
                std::time::Duration::from_millis(150),
            );
        });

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
        while active_conns.load(Ordering::Acquire) != 0 || session.hub.subscribers() != 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "stalled attach did not time out: conns={}, subs={}",
                active_conns.load(Ordering::Acquire),
                session.hub.subscribers()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        server_thread.join().expect("server thread");
        drop(client_end);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stalled_watch_reader_times_out_and_releases_conn_slot() {
        let (dir, manager) = temp_manager("stalled-watch");
        for i in 0..20 {
            register_running_session(&manager, &dir, &format!("s-{i:02}"));
        }
        let active_conns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let slot = ConnSlot::try_acquire(&active_conns, MAX_CONNS).expect("slot");
        let (server_end, mut client_end) = UnixStream::pair().expect("pair");
        let m = Arc::clone(&manager);
        let server_thread = std::thread::spawn(move || {
            let _slot = slot;
            serve_with_timeouts(
                m,
                server_end,
                HANDSHAKE_TIMEOUT,
                std::time::Duration::from_millis(150),
            );
        });

        client_handshake(&mut client_end);
        let req = serde_json::json!({"action": "watch", "id": 1});
        write_frame(&mut client_end, req.to_string().as_bytes(), false).expect("send watch");
        let (_, resp) = read_frame(&mut client_end).expect("read watch resp");
        assert!(serde_json::from_slice::<Response>(&resp).unwrap().ok);
        let _ = read_frame(&mut client_end).expect("read initial watch snapshot");

        // Keep client_end open without reading and churn watch updates to fill the socket buffer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while active_conns.load(Ordering::Acquire) != 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "stalled watch did not time out"
            );
            manager.reg.projects_changed();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        server_thread.join().expect("server thread");
        drop(client_end);
        let _ = std::fs::remove_dir_all(&dir);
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
        let (dir, manager) = temp_manager("attach-req-id");
        register_running_session(&manager, &dir, "live");
        let (server_end, mut client_end) = UnixStream::pair().expect("pair");
        let m = Arc::clone(&manager);
        let server_thread = std::thread::spawn(move || {
            serve_with_timeouts(m, server_end, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT);
        });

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
        server_thread.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_response_returns_too_large_and_keeps_connection_open() {
        let (dir, manager) = temp_manager("too-large");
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

        let (server_end, mut client_end) = UnixStream::pair().expect("pair");
        let m = Arc::clone(&manager);
        let server_thread = std::thread::spawn(move || {
            serve_with_timeouts(m, server_end, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT);
        });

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
        server_thread.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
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
}
