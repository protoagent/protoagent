//! Non-blocking `mio` event loop serving daemon Unix sockets with zero per-connection or
//! per-attach threads. Blocking RPCs run on [`super::worker_pool::WorkerPool`] with cooperative
//! cancellation when a client disconnects.

use super::ctl::CtlCmd;
use super::worker_pool::{AttachJob, RpcJob, WorkerJob, WorkerPool, WorkerResult};
use super::{
    batch, err, error_response, ClientRole, PreparedAttach, Replay, ServerResponse,
    HANDSHAKE_TIMEOUT, MAX_CONNS, WRITE_TIMEOUT,
};
use crate::hub::{HubEvent, HubRx};
use crate::manager::{diff_sessions, Manager, WatchSnapshot};
use crate::registry::Session;
use crossbeam_channel::TryRecvError;
use mio::net::{UnixListener as MioListener, UnixStream as MioStream};
use mio::{Events, Interest, Poll, Token, Waker};
use protoagent_protocol::{
    AttachEvent, AttachMode, Hello, HelloAck, Request, WatchDeltaFrame, WireRequest, FLAG_BINARY,
    MAX_FRAME, PROTO_VERSION,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{ErrorKind, IoSlice, Read, Write};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LISTENER_TOKEN: Token = Token(0);
const WAKER_TOKEN: Token = Token(1);
const FIRST_CONN_TOKEN: usize = 2;

const WATCH_HEARTBEAT: Duration = Duration::from_secs(5);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(1);
const WATCH_DELTA_PING: &[u8] = br#"{"type":"ping"}"#;
const ATTACH_WRITE_BACKPRESSURE: usize = 512 * 1024;
const MAX_READ_BUF_KEEP: usize = 64 * 1024;
const MAX_READ_BUF_BYTES: usize = (MAX_FRAME as usize) + 5 + 8192;
const ACCEPT_FD_BACKOFF: Duration = Duration::from_millis(100);

/// Attach input taken from one client per turn of the loop: a client that never stops sending
/// must not keep the others waiting, nor run a large paste into `MAX_READ_BUF_BYTES`.
const ATTACH_READ_PASS: usize = 64 * 1024;
/// The same in frames, for a client that sends tiny ones: each has its own cost.
const ATTACH_FRAMES_PASS: usize = 256;

/// How `Conn::read_available` ended.
enum ReadPass {
    /// the socket is empty; mio reports the next bytes
    Drained,
    /// enough complete input to process first; the socket may hold more
    Partial,
    Closed,
}

/// Coalesced wakeup handle shared with `Hub` subscribers, the RPC worker pool, and the
/// single `watch-notifier` thread.
struct LoopWaker {
    waker: Waker,
    pending: AtomicBool,
}

impl LoopWaker {
    fn new(waker: Waker) -> Arc<Self> {
        Arc::new(Self {
            waker,
            pending: AtomicBool::new(false),
        })
    }

    fn wake(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            let _ = self.waker.wake();
        }
    }

    fn clear(&self) {
        self.pending.store(false, Ordering::Release);
    }
}

struct WriteChunk {
    header: [u8; 5],
    payload: Arc<[u8]>,
    off: usize,
}

enum ConnState {
    Handshake {
        deadline: Instant,
    },
    Control {
        in_flight: Option<Arc<AtomicBool>>,
    },
    Watch {
        last: Option<Arc<[u8]>>,
        last_written: Instant,
    },
    WatchDelta {
        last: Arc<WatchSnapshot>,
        last_written: Instant,
    },
    Attach {
        session: Arc<Session>,
        sub_id: u64,
        rx: HubRx,
        mode: AttachMode,
        /// input the agent has no room for yet; the client is not read until it is taken
        parked: Option<Vec<u8>>,
        close_after_flush: bool,
    },
}

struct Conn {
    stream: MioStream,
    role: ClientRole,
    read_buf: Vec<u8>,
    /// bytes of `read_buf` already handed out as frames; 0 outside `process_incoming`
    read_off: usize,
    write_queue: VecDeque<WriteChunk>,
    write_bytes: usize,
    write_since: Option<Instant>,
    interest: Interest,
    /// the socket, or `read_buf`, may hold input nobody took: mio is edge-triggered and will
    /// not report it again
    unread: bool,
    /// the client closed its side, also reported once
    hung_up: bool,
    close_after_flush: bool,
    state: ConnState,
}

impl Conn {
    fn new(stream: MioStream, handshake_timeout: Duration, role: ClientRole) -> Self {
        Self {
            stream,
            role,
            read_buf: Vec::new(),
            read_off: 0,
            write_queue: VecDeque::new(),
            write_bytes: 0,
            write_since: None,
            interest: Interest::READABLE,
            unread: false,
            hung_up: false,
            close_after_flush: false,
            state: ConnState::Handshake {
                deadline: Instant::now() + handshake_timeout,
            },
        }
    }

    fn enqueue_arc_frame(&mut self, payload: Arc<[u8]>, binary: bool) -> bool {
        if payload.len() > MAX_FRAME as usize {
            self.close_after_flush = true;
            return false;
        }
        let len = (payload.len() as u32).to_le_bytes();
        let header = [
            len[0],
            len[1],
            len[2],
            len[3],
            if binary { FLAG_BINARY } else { 0 },
        ];
        if self.write_queue.is_empty() {
            self.write_since = Some(Instant::now());
        }
        self.write_bytes = self
            .write_bytes
            .saturating_add(header.len() + payload.len());
        self.write_queue.push_back(WriteChunk {
            header,
            payload,
            off: 0,
        });
        true
    }

    fn enqueue_frame(&mut self, payload: &[u8], binary: bool) {
        let _ = self.enqueue_arc_frame(Arc::from(payload), binary);
    }

    fn enqueue_json(&mut self, val: &impl serde::Serialize) -> bool {
        match serde_json::to_vec(val) {
            Ok(bytes) => {
                if bytes.len() > MAX_FRAME as usize {
                    return false;
                }
                self.enqueue_arc_frame(bytes.into(), false)
            }
            Err(_) => false,
        }
    }

    fn enqueue_response(&mut self, resp: &ServerResponse) {
        let mut bytes = Vec::new();
        let res = serde_json::to_writer(&mut bytes, resp)
            .map_err(protoagent_protocol::FrameError::from)
            .and_then(|()| {
                let len = bytes.len();
                if len > MAX_FRAME as usize {
                    Err(protoagent_protocol::FrameError::TooLarge(
                        len.min(u32::MAX as usize) as u32,
                    ))
                } else {
                    Ok(())
                }
            });
        match res {
            Ok(()) => {
                let _ = self.enqueue_arc_frame(bytes.into(), false);
            }
            Err(protoagent_protocol::FrameError::TooLarge(len)) => {
                dwarn!(
                    "daemon",
                    "response {} exceeded MAX_FRAME ({len} > {} bytes)",
                    resp.id,
                    MAX_FRAME
                );
                let fallback = ServerResponse {
                    id: resp.id,
                    ok: false,
                    code: Some(protoagent_protocol::ERR_TOO_LARGE.to_string()),
                    error: Some(format!(
                        "response exceeded maximum frame size ({len} > {} bytes)",
                        MAX_FRAME
                    )),
                    ..Default::default()
                };
                let _ = self.enqueue_json(&fallback);
            }
            Err(protoagent_protocol::FrameError::Json(e)) => {
                dwarn!("daemon", "serialize response {}: {e}", resp.id);
                let fallback = err(resp.id, &format!("failed to serialize response: {e}"));
                let _ = self.enqueue_json(&fallback);
            }
            Err(_) => {}
        }
    }

    /// Reads until `WouldBlock`, or for an attach that sends input until `ATTACH_READ_PASS`
    /// with a complete frame in it. `Closed` if the connection closed, errored, or buffered
    /// more than [`MAX_READ_BUF_BYTES`].
    fn read_available(&mut self) -> ReadPass {
        let in_passes =
            matches!(&self.state, ConnState::Attach { mode, .. } if *mode != AttachMode::ReadOnly);
        if in_passes && self.has_frame() {
            return ReadPass::Partial; // left over from the last pass
        }
        let mut tmp = [0u8; 8192];
        loop {
            if in_passes && self.read_buf.len() >= ATTACH_READ_PASS && self.has_frame() {
                return ReadPass::Partial;
            }
            match self.stream.read(&mut tmp) {
                Ok(0) => return ReadPass::Closed,
                Ok(n) => {
                    if self.read_buf.len().saturating_add(n) > MAX_READ_BUF_BYTES {
                        return ReadPass::Closed;
                    }
                    self.read_buf.extend_from_slice(&tmp[..n]);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return ReadPass::Drained,
                Err(_) => return ReadPass::Closed,
            }
        }
    }

    /// Whether `next_frame` has something to say: a complete frame, or an oversized header.
    fn has_frame(&self) -> bool {
        self.read_buf.first_chunk::<4>().is_some_and(|h| {
            let len = u32::from_le_bytes(*h);
            len > MAX_FRAME || self.read_buf.len() >= 5 + len as usize
        })
    }

    /// Attempts to extract one complete wire frame from `read_buf`.
    /// Returns `Err(())` if the frame header exceeds `MAX_FRAME`.
    fn next_frame(&mut self) -> Result<Option<(bool, Vec<u8>)>, ()> {
        let buf = &self.read_buf[self.read_off..];
        let Some((head, body)) = buf.split_first_chunk::<5>() else {
            return Ok(None);
        };
        let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        if len > MAX_FRAME {
            return Err(());
        }
        let Some(payload) = body.get(..len as usize) else {
            return Ok(None);
        };
        let frame = ((head[4] & FLAG_BINARY) != 0, payload.to_vec());
        self.read_off += head.len() + payload.len();
        Ok(Some(frame))
    }

    /// Drops the frames already handed out: once for all of them, since moving the rest of the
    /// buffer after each of many tiny frames would be quadratic.
    fn compact_read_buf(&mut self) {
        self.read_buf.drain(..std::mem::take(&mut self.read_off));
        if self.read_buf.is_empty() && self.read_buf.capacity() > MAX_READ_BUF_KEEP {
            self.read_buf.shrink_to(0);
        }
    }

    /// Drains queued writes until empty or `WouldBlock`. Returns `false` on error or stall timeout.
    fn flush_writes(&mut self, write_timeout: Duration) -> bool {
        while let Some(front) = self.write_queue.front_mut() {
            let total = front.header.len() + front.payload.len();
            if front.off >= total {
                self.write_queue.pop_front();
                continue;
            }
            let res = if front.off < front.header.len() {
                let slices = [
                    IoSlice::new(&front.header[front.off..]),
                    IoSlice::new(&front.payload),
                ];
                self.stream.write_vectored(&slices)
            } else {
                let payload_off = front.off - front.header.len();
                let slices = [IoSlice::new(&front.payload[payload_off..])];
                self.stream.write_vectored(&slices)
            };
            match res {
                Ok(0) => return false,
                Ok(n) => {
                    front.off += n;
                    self.write_bytes = self.write_bytes.saturating_sub(n);
                    self.write_since = Some(Instant::now());
                    if front.off >= total {
                        self.write_queue.pop_front();
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if self
                        .write_since
                        .is_some_and(|since| since.elapsed() >= write_timeout)
                    {
                        return false;
                    }
                    return true;
                }
                Err(_) => return false,
            }
        }
        self.write_since = None;
        true
    }

    fn input_parked(&self) -> bool {
        matches!(
            self.state,
            ConnState::Attach {
                parked: Some(_),
                close_after_flush: false,
                ..
            }
        )
    }

    fn desired_interest(&self) -> Interest {
        if self.write_queue.is_empty() {
            Interest::READABLE
        } else {
            Interest::READABLE | Interest::WRITABLE
        }
    }

    fn cleanup(&mut self) {
        match &mut self.state {
            ConnState::Control { in_flight } => {
                if let Some(cancel) = in_flight.take() {
                    cancel.store(true, Ordering::Release);
                }
            }
            ConnState::Attach {
                session, sub_id, ..
            } => {
                session.hub.unsubscribe(*sub_id);
            }
            ConnState::Handshake { .. }
            | ConnState::Watch { .. }
            | ConnState::WatchDelta { .. } => {}
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Per-loop index sets of active connections to avoid scanning all `conns` on every poll wakeup.
#[derive(Default)]
struct ConnSets {
    unread: HashSet<Token>,
    parked: HashSet<Token>,
    handshake: HashSet<Token>,
    pending_control: HashSet<Token>,
    watch: HashSet<Token>,
    watch_delta: HashSet<Token>,
    attach: HashSet<Token>,
    pending_write: HashSet<Token>,
}

impl ConnSets {
    fn sync(&mut self, tok: Token, conn: &Conn) {
        set_membership(&mut self.unread, tok, conn.unread);
        set_membership(&mut self.parked, tok, conn.input_parked());
        set_membership(
            &mut self.handshake,
            tok,
            matches!(conn.state, ConnState::Handshake { .. }),
        );
        set_membership(
            &mut self.pending_control,
            tok,
            matches!(conn.state, ConnState::Control { in_flight: None })
                && !conn.read_buf.is_empty(),
        );
        set_membership(
            &mut self.watch,
            tok,
            matches!(conn.state, ConnState::Watch { .. }),
        );
        set_membership(
            &mut self.watch_delta,
            tok,
            matches!(conn.state, ConnState::WatchDelta { .. }),
        );
        set_membership(
            &mut self.attach,
            tok,
            matches!(
                conn.state,
                ConnState::Attach {
                    close_after_flush: false,
                    ..
                }
            ),
        );
        set_membership(&mut self.pending_write, tok, !conn.write_queue.is_empty());
    }

    fn remove(&mut self, tok: Token) {
        self.unread.remove(&tok);
        self.parked.remove(&tok);
        self.handshake.remove(&tok);
        self.pending_control.remove(&tok);
        self.watch.remove(&tok);
        self.watch_delta.remove(&tok);
        self.attach.remove(&tok);
        self.pending_write.remove(&tok);
    }

    fn has_runnable_unread(&self) -> bool {
        self.unread.iter().any(|tok| !self.parked.contains(tok))
    }
}

fn set_membership(set: &mut HashSet<Token>, tok: Token, present: bool) {
    if present {
        set.insert(tok);
    } else {
        set.remove(&tok);
    }
}

pub fn serve_listener(manager: Arc<Manager>, listener: UnixListener) -> anyhow::Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    serve_listener_with_timeouts(
        manager,
        listener,
        HANDSHAKE_TIMEOUT,
        WRITE_TIMEOUT,
        MAX_CONNS,
        stop,
    )
}

pub fn serve_listener_with_timeouts(
    manager: Arc<Manager>,
    listener: UnixListener,
    handshake_timeout: Duration,
    write_timeout: Duration,
    max_conns: usize,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    listener.set_nonblocking(true)?;
    let mut mio_listener = MioListener::from_std(listener);
    let mut poll = Poll::new()?;
    poll.registry()
        .register(&mut mio_listener, LISTENER_TOKEN, Interest::READABLE)?;

    let waker = LoopWaker::new(Waker::new(poll.registry(), WAKER_TOKEN)?);
    let wake_fn: Arc<dyn Fn() + Send + Sync> = {
        let w = Arc::clone(&waker);
        Arc::new(move || w.wake())
    };
    manager.ctl.attach(Arc::clone(&wake_fn));
    let pool = WorkerPool::new(Arc::clone(&wake_fn));

    let watch_clients = Arc::new(AtomicUsize::new(0));
    let watch_delta_clients = Arc::new(AtomicUsize::new(0));
    let notifier_stop = Arc::clone(&stop);
    let notifier_manager = Arc::clone(&manager);
    let notifier_reg = manager.reg.clone();
    let notifier_wake = Arc::clone(&waker);
    let notifier_watch = Arc::clone(&watch_clients);
    let notifier_watch_delta = Arc::clone(&watch_delta_clients);
    let notifier = std::thread::Builder::new()
        .name("watch-notifier".into())
        .spawn(move || {
            let mut seen = notifier_reg.generation();
            while !notifier_stop.load(Ordering::Acquire) {
                let next = notifier_reg.wait_change(seen, Duration::from_millis(250));
                if next != seen {
                    seen = next;
                    // Pre-build cached watch frames off the mio event loop when watchers exist.
                    if notifier_watch_delta.load(Ordering::Relaxed) > 0 {
                        let _ = notifier_manager.watch_snapshot(seen);
                    }
                    if notifier_watch.load(Ordering::Relaxed) > 0 {
                        let _ = notifier_manager.watch_update(seen);
                    }
                    notifier_wake.wake();
                }
            }
        })?;

    let maintenance_interval = MAINTENANCE_INTERVAL
        .min(handshake_timeout / 2)
        .min(write_timeout / 2)
        .max(Duration::from_millis(5));
    let poll_timeout = Duration::from_millis(50)
        .min(maintenance_interval)
        .max(Duration::from_millis(5));
    let mut events = Events::with_capacity(256);
    let mut conns: HashMap<Token, Conn> = HashMap::new();
    let mut sets = ConnSets::default();
    let mut ctl_listeners: HashMap<Token, (String, std::path::PathBuf, MioListener)> =
        HashMap::new();
    let mut ctl_by_session: HashMap<String, Token> = HashMap::new();
    let mut next_token: usize = FIRST_CONN_TOKEN;
    let mut last_watch_gen = manager.reg.generation();
    let mut next_maintenance = Instant::now() + maintenance_interval;
    let mut accept_paused_until: Option<Instant> = None;
    let ping_bytes: Arc<[u8]> = Arc::from(WATCH_DELTA_PING);
    let mut ctl_accept_ready = Vec::new();
    let mut writable = Vec::new();
    let mut dirty: HashSet<Token> = HashSet::new();
    let mut attach_ready: Vec<Token> = Vec::new();
    let mut scratch: Vec<Token> = Vec::new();
    let mut to_close: HashSet<Token> = HashSet::new();

    let alloc_token =
        |next_token: &mut usize,
         conns: &HashMap<Token, Conn>,
         ctl_listeners: &HashMap<Token, (String, std::path::PathBuf, MioListener)>| {
            let mut tok = Token(*next_token);
            while tok.0 < FIRST_CONN_TOKEN
                || conns.contains_key(&tok)
                || ctl_listeners.contains_key(&tok)
            {
                *next_token = next_token.wrapping_add(1).max(FIRST_CONN_TOKEN);
                tok = Token(*next_token);
            }
            *next_token = next_token.wrapping_add(1).max(FIRST_CONN_TOKEN);
            tok
        };

    while !stop.load(Ordering::Acquire) {
        // Register/unregister any per-session ctl.sock listeners requested by Manager.
        for cmd in manager.ctl.drain() {
            match cmd {
                CtlCmd::Register {
                    session,
                    path,
                    listener,
                } => {
                    if let Some(old_tok) = ctl_by_session.remove(&session) {
                        if let Some((_, old_path, mut old_l)) = ctl_listeners.remove(&old_tok) {
                            let _ = poll.registry().deregister(&mut old_l);
                            if old_path != path {
                                let _ = std::fs::remove_file(old_path);
                            }
                        }
                    }
                    let mut mio_l = MioListener::from_std(listener);
                    let ltok = alloc_token(&mut next_token, &conns, &ctl_listeners);
                    if poll
                        .registry()
                        .register(&mut mio_l, ltok, Interest::READABLE)
                        .is_ok()
                    {
                        ctl_by_session.insert(session.clone(), ltok);
                        ctl_listeners.insert(ltok, (session, path, mio_l));
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                CtlCmd::Unregister { session } => {
                    if let Some(old_tok) = ctl_by_session.remove(&session) {
                        if let Some((_, old_path, mut old_l)) = ctl_listeners.remove(&old_tok) {
                            let _ = poll.registry().deregister(&mut old_l);
                            let _ = std::fs::remove_file(old_path);
                        }
                    }
                }
            }
        }

        // a client read only in part has its turn again right after everyone else's
        let timeout = if sets.has_runnable_unread() {
            Duration::ZERO
        } else {
            poll_timeout
        };
        if let Err(e) = poll.poll(&mut events, Some(timeout)) {
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            dwarn!("daemon", "mio poll error: {e}");
            break;
        }

        let mut wake_fired = false;
        let mut accept_ready = false;
        ctl_accept_ready.clear();
        writable.clear();
        dirty.clear();
        attach_ready.clear();
        to_close.clear();

        for ev in &events {
            match ev.token() {
                LISTENER_TOKEN => accept_ready = true,
                WAKER_TOKEN => wake_fired = true,
                tok if ctl_listeners.contains_key(&tok) => ctl_accept_ready.push(tok),
                tok => {
                    if let Some(conn) = conns.get_mut(&tok) {
                        if ev.is_readable() {
                            conn.unread = true;
                            sets.unread.insert(tok);
                        }
                        conn.hung_up |= ev.is_read_closed();
                    }
                    if ev.is_writable() {
                        writable.push(tok);
                    }
                }
            }
        }

        if accept_ready && accept_paused_until.is_none() {
            loop {
                match mio_listener.accept() {
                    Ok((mut stream, _)) => {
                        if conns.len() >= max_conns {
                            dwarn!(
                                "daemon",
                                "connection limit ({max_conns}) reached, dropping client"
                            );
                            continue;
                        }
                        let tok = alloc_token(&mut next_token, &conns, &ctl_listeners);
                        if poll
                            .registry()
                            .register(&mut stream, tok, Interest::READABLE)
                            .is_ok()
                        {
                            let conn = Conn::new(stream, handshake_timeout, ClientRole::Human);
                            sets.sync(tok, &conn);
                            conns.insert(tok, conn);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if protoagent_sys::is_fd_limit_error(&e) => {
                        dwarn!(
                            "daemon",
                            "accept hit fd limit ({e}); pausing accept for {}ms",
                            ACCEPT_FD_BACKOFF.as_millis()
                        );
                        let _ = poll.registry().deregister(&mut mio_listener);
                        accept_paused_until = Some(Instant::now() + ACCEPT_FD_BACKOFF);
                        break;
                    }
                    Err(e) => {
                        dwarn!("daemon", "accept: {e}");
                        break;
                    }
                }
            }
        }

        for &ltok in &ctl_accept_ready {
            while let Some((session, _, l)) = ctl_listeners.get(&ltok) {
                let accepted = (session.clone(), l.accept());
                match accepted.1 {
                    Ok((mut stream, _)) => {
                        if conns.len() >= max_conns {
                            dwarn!(
                                "daemon",
                                "connection limit ({max_conns}) reached, dropping ctl client"
                            );
                            continue;
                        }
                        let tok = alloc_token(&mut next_token, &conns, &ctl_listeners);
                        if poll
                            .registry()
                            .register(&mut stream, tok, Interest::READABLE)
                            .is_ok()
                        {
                            let conn = Conn::new(
                                stream,
                                handshake_timeout,
                                ClientRole::Step {
                                    session: accepted.0,
                                },
                            );
                            sets.sync(tok, &conn);
                            conns.insert(tok, conn);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => {
                        dwarn!("daemon", "ctl accept ({}): {e}", accepted.0);
                        break;
                    }
                }
            }
        }

        if wake_fired {
            // Clear before draining so concurrent producers re-arm the waker instead of losing a wakeup.
            waker.clear();
        }

        // Drain completed worker results (RPC responses and prepared Attach streams).
        while let Some(res) = pool.try_recv_result() {
            match res {
                WorkerResult::Rpc { token, resp } => {
                    if let Some(conn) = conns.get_mut(&token) {
                        if let ConnState::Control { in_flight } = &mut conn.state {
                            in_flight.take();
                            conn.enqueue_response(&resp);
                            sets.sync(token, conn);
                            dirty.insert(token);
                        }
                    }
                }
                WorkerResult::Attach {
                    token,
                    req_id,
                    session,
                    after_off,
                    mode,
                    prepared:
                        PreparedAttach {
                            tail,
                            size,
                            replay,
                            total,
                            sub_id,
                            rx,
                        },
                } => {
                    let Some(conn) = conns.get_mut(&token) else {
                        session.hub.unsubscribe(sub_id);
                        continue;
                    };
                    if !matches!(conn.state, ConnState::Control { .. }) {
                        session.hub.unsubscribe(sub_id);
                        continue;
                    }
                    conn.enqueue_response(&ServerResponse {
                        id: req_id,
                        ok: true,
                        ..Default::default()
                    });
                    if replay == Replay::Gap {
                        let _ = conn.enqueue_json(&AttachEvent::Gap { dropped: after_off });
                    }
                    if let Some((cols, rows)) = size {
                        let _ = conn.enqueue_json(&AttachEvent::Size { cols, rows });
                    }
                    for chunk in tail.chunks(32 * 1024) {
                        conn.enqueue_frame(chunk, true);
                    }
                    let _ = conn.enqueue_json(&AttachEvent::TailEnd { offset: total });

                    let status = session.status();
                    if status != crate::registry::Status::Running {
                        let code = session.snapshot().exit_code;
                        let _ = conn.enqueue_json(&AttachEvent::Status {
                            status: status.as_str().into(),
                            exit_code: code,
                        });
                        session.hub.unsubscribe(sub_id);
                        conn.close_after_flush = true;
                        conn.state = ConnState::Control { in_flight: None };
                    } else {
                        conn.state = ConnState::Attach {
                            session,
                            sub_id,
                            rx,
                            mode,
                            parked: None,
                            close_after_flush: false,
                        };
                        if !conn.read_buf.is_empty() {
                            conn.unread = true;
                        }
                        attach_ready.push(token);
                    }
                    sets.sync(token, conn);
                    dirty.insert(token);
                }
            }
        }

        scratch.clear();
        scratch.extend(
            sets.unread
                .iter()
                .copied()
                .filter(|tok| !sets.parked.contains(tok)),
        );
        for &tok in &scratch {
            let Some(conn) = conns.get_mut(&tok) else {
                sets.remove(tok);
                continue;
            };
            if !read_incoming(tok, conn, &manager, &pool, &wake_fn) {
                to_close.insert(tok);
            } else {
                sets.sync(tok, conn);
                dirty.insert(tok);
            }
        }

        for &tok in &writable {
            let Some(conn) = conns.get_mut(&tok) else {
                continue;
            };
            if !conn.flush_writes(write_timeout) {
                to_close.insert(tok);
            } else {
                sets.sync(tok, conn);
                dirty.insert(tok);
                if !wake_fired && sets.attach.contains(&tok) {
                    attach_ready.push(tok);
                }
            }
        }

        // Process Control buffered frames (after an RPC completes), parked Attach input,
        // Watch updates immediately on generation change, and periodic maintenance
        // (handshake deadlines, watch heartbeats, write stall timeouts).
        let cur_watch_gen = manager.reg.generation();
        let watch_changed = cur_watch_gen != last_watch_gen;
        if watch_changed {
            last_watch_gen = cur_watch_gen;
        }
        let now = Instant::now();
        let run_maintenance = now >= next_maintenance;
        if run_maintenance {
            next_maintenance = now + maintenance_interval;
        }

        if run_maintenance && !sets.handshake.is_empty() {
            for &tok in &sets.handshake {
                if to_close.contains(&tok) {
                    continue;
                }
                if let Some(conn) = conns.get(&tok) {
                    if matches!(conn.state, ConnState::Handshake { deadline } if now >= deadline) {
                        to_close.insert(tok);
                    }
                }
            }
        }

        if !sets.pending_control.is_empty() {
            scratch.clear();
            scratch.extend(sets.pending_control.iter().copied());
            for &tok in &scratch {
                if to_close.contains(&tok) {
                    continue;
                }
                let Some(conn) = conns.get_mut(&tok) else {
                    sets.remove(tok);
                    continue;
                };
                if !process_incoming(tok, conn, &manager, &pool, &wake_fn) {
                    to_close.insert(tok);
                } else {
                    sets.sync(tok, conn);
                    dirty.insert(tok);
                }
            }
        }

        if !sets.parked.is_empty() {
            scratch.clear();
            scratch.extend(sets.parked.iter().copied());
            for &tok in &scratch {
                if to_close.contains(&tok) {
                    continue;
                }
                let Some(conn) = conns.get_mut(&tok) else {
                    sets.remove(tok);
                    continue;
                };
                if !resume_input(tok, conn, &manager, &pool, &wake_fn) {
                    to_close.insert(tok);
                    continue;
                }
                // not reading pushes back on the client, but its hangup still counts
                if conn.input_parked() && conn.hung_up {
                    to_close.insert(tok);
                    continue;
                }
                if !conn.input_parked() {
                    sets.sync(tok, conn);
                    dirty.insert(tok);
                }
            }
        }

        if (watch_changed || run_maintenance)
            && (!sets.watch.is_empty() || !sets.watch_delta.is_empty())
        {
            let mut cur_snap: Option<Arc<WatchSnapshot>> = None;
            let mut delta_cache: HashMap<u64, Option<Arc<[u8]>>> = HashMap::new();

            for &tok in &sets.watch {
                if to_close.contains(&tok) {
                    continue;
                }
                let Some(conn) = conns.get_mut(&tok) else {
                    continue;
                };
                let watch_to_send = match &mut conn.state {
                    ConnState::Watch { last, last_written } => {
                        let due_hb = now.duration_since(*last_written) >= WATCH_HEARTBEAT;
                        if watch_changed || due_hb {
                            let bytes = manager.watch_update(cur_watch_gen);
                            if last.as_ref() != Some(&bytes) || due_hb {
                                *last = Some(Arc::clone(&bytes));
                                *last_written = now;
                                Some(bytes)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(bytes) = watch_to_send {
                    let _ = conn.enqueue_arc_frame(bytes, false);
                    dirty.insert(tok);
                }
            }

            for &tok in &sets.watch_delta {
                if to_close.contains(&tok) {
                    continue;
                }
                let Some(conn) = conns.get_mut(&tok) else {
                    continue;
                };
                let watch_to_send = match &mut conn.state {
                    ConnState::WatchDelta { last, last_written } => {
                        let due_hb = now.duration_since(*last_written) >= WATCH_HEARTBEAT;
                        if watch_changed && last.gen != cur_watch_gen {
                            let snap = cur_snap
                                .get_or_insert_with(|| manager.watch_snapshot(cur_watch_gen));
                            let prev_gen = last.gen;
                            let delta_bytes = delta_cache
                                .entry(prev_gen)
                                .or_insert_with(|| {
                                    let (changed, removed) =
                                        diff_sessions(&last.sessions, &snap.sessions);
                                    let rev_changed = last.revisions() != snap.revisions();
                                    if changed.is_empty() && removed.is_empty() && !rev_changed {
                                        return None;
                                    }
                                    let frame = WatchDeltaFrame::Delta {
                                        changed,
                                        removed,
                                        projects_gen: snap.projects_gen,
                                        health_rev: snap.health_rev,
                                        machine_rev: snap.machine_rev,
                                        github_rev: snap.github_rev,
                                        linear_rev: snap.linear_rev,
                                    };
                                    serde_json::to_vec(&frame).ok().map(Into::into)
                                })
                                .clone();
                            *last = Arc::clone(snap);
                            if let Some(bytes) = delta_bytes {
                                *last_written = now;
                                Some(bytes)
                            } else if due_hb {
                                *last_written = now;
                                Some(Arc::clone(&ping_bytes))
                            } else {
                                None
                            }
                        } else if due_hb {
                            *last_written = now;
                            Some(Arc::clone(&ping_bytes))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(bytes) = watch_to_send {
                    let _ = conn.enqueue_arc_frame(bytes, false);
                    dirty.insert(tok);
                }
            }
        }

        if wake_fired && !sets.attach.is_empty() {
            scratch.clear();
            scratch.extend(sets.attach.iter().copied());
        } else {
            scratch.clear();
            scratch.append(&mut attach_ready);
        }
        for &tok in &scratch {
            if to_close.contains(&tok) {
                continue;
            }
            let Some(conn) = conns.get_mut(&tok) else {
                continue;
            };
            let prev_write = conn.write_bytes;
            if !drain_attach_hub(conn) {
                to_close.insert(tok);
                continue;
            }
            let now_closing = matches!(
                conn.state,
                ConnState::Attach {
                    close_after_flush: true,
                    ..
                }
            );
            if conn.write_bytes != prev_write || now_closing {
                sets.sync(tok, conn);
                dirty.insert(tok);
            }
        }

        if run_maintenance && !sets.pending_write.is_empty() {
            for &tok in &sets.pending_write {
                if to_close.contains(&tok) {
                    continue;
                }
                if let Some(conn) = conns.get(&tok) {
                    if conn
                        .write_since
                        .is_some_and(|since| now.duration_since(since) >= write_timeout)
                    {
                        dirty.insert(tok);
                    }
                }
            }
        }

        for &tok in &dirty {
            if to_close.contains(&tok) {
                continue;
            }
            let Some(conn) = conns.get_mut(&tok) else {
                continue;
            };
            if !conn.flush_writes(write_timeout) {
                to_close.insert(tok);
                continue;
            }
            let finished = conn.close_after_flush && conn.write_queue.is_empty()
                || matches!(
                    conn.state,
                    ConnState::Attach {
                        close_after_flush: true,
                        ..
                    }
                ) && conn.write_queue.is_empty();
            if finished {
                to_close.insert(tok);
                continue;
            }
            sets.sync(tok, conn);
            let want = conn.desired_interest();
            if want != conn.interest {
                if poll
                    .registry()
                    .reregister(&mut conn.stream, tok, want)
                    .is_ok()
                {
                    conn.interest = want;
                } else {
                    to_close.insert(tok);
                }
            }
        }

        let closed_any = !to_close.is_empty();
        for &tok in &to_close {
            sets.remove(tok);
            if let Some(mut conn) = conns.remove(&tok) {
                let _ = poll.registry().deregister(&mut conn.stream);
            }
        }

        watch_clients.store(sets.watch.len(), Ordering::Relaxed);
        watch_delta_clients.store(sets.watch_delta.len(), Ordering::Relaxed);

        if let Some(until) = accept_paused_until {
            if closed_any || Instant::now() >= until {
                if poll
                    .registry()
                    .register(&mut mio_listener, LISTENER_TOKEN, Interest::READABLE)
                    .is_ok()
                {
                    accept_paused_until = None;
                } else {
                    accept_paused_until = Some(Instant::now() + ACCEPT_FD_BACKOFF);
                }
            }
        }
    }

    stop.store(true, Ordering::Release);
    manager.ctl.detach();
    let _ = notifier.join();
    for (_, (_, path, mut l)) in ctl_listeners.drain() {
        let _ = poll.registry().deregister(&mut l);
        let _ = std::fs::remove_file(path);
    }
    drop(conns);
    drop(pool);
    Ok(())
}

/// Reads and processes what the client sent: all of it, or one pass of an attach (`unread` then
/// stays set). Returns `false` if the connection should be closed immediately.
fn read_incoming(
    tok: Token,
    conn: &mut Conn,
    manager: &Arc<Manager>,
    pool: &WorkerPool,
    wake_fn: &Arc<dyn Fn() + Send + Sync>,
) -> bool {
    let more = match conn.read_available() {
        ReadPass::Drained => false,
        ReadPass::Partial => true,
        ReadPass::Closed => return false,
    };
    // once the session is over nothing the client sends matters, only the flush to it
    let closing = matches!(
        conn.state,
        ConnState::Attach {
            close_after_flush: true,
            ..
        }
    );
    conn.unread = more && !closing;
    process_incoming(tok, conn, manager, pool, wake_fn)
}

/// Processes complete incoming frames from `conn.read_buf` according to its current phase.
/// Returns `false` if the connection should be closed immediately.
fn process_incoming(
    tok: Token,
    conn: &mut Conn,
    manager: &Arc<Manager>,
    pool: &WorkerPool,
    wake_fn: &Arc<dyn Fn() + Send + Sync>,
) -> bool {
    let keep = process_frames(tok, conn, manager, pool, wake_fn);
    conn.compact_read_buf();
    keep
}

fn process_frames(
    tok: Token,
    conn: &mut Conn,
    manager: &Arc<Manager>,
    pool: &WorkerPool,
    wake_fn: &Arc<dyn Fn() + Send + Sync>,
) -> bool {
    let mut attach_frames = 0;
    loop {
        if conn.close_after_flush {
            return true;
        }
        match &conn.state {
            ConnState::Control {
                in_flight: Some(_), ..
            } => return true,
            ConnState::Watch { .. } | ConnState::WatchDelta { .. } => return true,
            ConnState::Attach {
                close_after_flush: true,
                ..
            }
            | ConnState::Attach {
                parked: Some(_), ..
            } => return true,
            ConnState::Handshake { .. }
            | ConnState::Control { in_flight: None }
            | ConnState::Attach {
                close_after_flush: false,
                ..
            } => {}
        }

        if matches!(conn.state, ConnState::Attach { .. }) {
            if attach_frames == ATTACH_FRAMES_PASS {
                conn.unread = true;
                return true;
            }
            attach_frames += 1;
        }
        let Ok(opt) = conn.next_frame() else {
            return false;
        };
        let Some((binary, payload)) = opt else {
            return true;
        };

        match &mut conn.state {
            ConnState::Handshake { .. } => {
                if binary {
                    return false;
                }
                let Ok(hello) = serde_json::from_slice::<Hello>(&payload) else {
                    return false;
                };
                if hello.proto != PROTO_VERSION {
                    dwarn!(
                        "daemon",
                        "rejecting client {} (proto {} != {PROTO_VERSION})",
                        hello.client,
                        hello.proto
                    );
                    let _ = conn.enqueue_json(&HelloAck {
                        proto: PROTO_VERSION,
                        server: format!("incompatible (want {PROTO_VERSION})"),
                        caps: None,
                    });
                    conn.close_after_flush = true;
                    return true;
                }
                ddebug!("daemon", "client connected: {}", hello.client);
                if !conn.enqueue_json(&HelloAck {
                    proto: PROTO_VERSION,
                    server: format!("protoagentd/{}", protoagent_protocol::VERSION),
                    caps: Some(
                        protoagent_protocol::cap::ALL
                            .iter()
                            .map(|c| c.to_string())
                            .collect(),
                    ),
                }) {
                    return false;
                }
                conn.state = ConnState::Control { in_flight: None };
            }
            ConnState::Control { in_flight } => {
                if binary {
                    return false;
                }
                let wire = match WireRequest::from_slice(&payload) {
                    Ok(w) => w,
                    Err(e) => {
                        conn.enqueue_response(&err(0, &e.to_string()));
                        continue;
                    }
                };
                let req_id = wire.id;
                // Only check role inline for loop-handled streaming upgrades (pure in-memory);
                // regular RPCs check role inside `dispatch_cancellable_with_role` on a worker
                // so `Request::Handoff`'s `read_assignment` disk read never stalls the event loop.
                let action = match wire.action {
                    req @ (Request::Watch | Request::WatchDelta | Request::Attach { .. }) => {
                        match super::dispatch::check_role(manager, req, &conn.role) {
                            Ok(req) => req,
                            Err(mut resp) => {
                                resp.id = req_id;
                                conn.enqueue_response(&resp);
                                continue;
                            }
                        }
                    }
                    req => req,
                };
                match action {
                    Request::Watch => {
                        conn.enqueue_response(&ServerResponse {
                            id: req_id,
                            ok: true,
                            ..Default::default()
                        });
                        let seen = manager.reg.generation();
                        let bytes = manager.watch_update(seen);
                        let _ = conn.enqueue_arc_frame(Arc::clone(&bytes), false);
                        conn.state = ConnState::Watch {
                            last: Some(bytes),
                            last_written: Instant::now(),
                        };
                        return true;
                    }
                    Request::WatchDelta => {
                        conn.enqueue_response(&ServerResponse {
                            id: req_id,
                            ok: true,
                            ..Default::default()
                        });
                        let seen = manager.reg.generation();
                        let snap = manager.watch_snapshot(seen);
                        let _ = conn.enqueue_arc_frame(Arc::clone(&snap.snapshot_bytes), false);
                        conn.state = ConnState::WatchDelta {
                            last: snap,
                            last_written: Instant::now(),
                        };
                        return true;
                    }
                    Request::Attach {
                        name,
                        after_off,
                        feed,
                        mode,
                    } => {
                        let session = match manager.reg.get(&name) {
                            Ok(s) => s,
                            Err(e) => {
                                let mut resp = error_response(&e);
                                resp.id = req_id;
                                conn.enqueue_response(&resp);
                                continue;
                            }
                        };
                        let cancel = Arc::new(AtomicBool::new(false));
                        let job = WorkerJob::Attach(AttachJob {
                            token: tok,
                            req_id,
                            session,
                            after_off,
                            feed,
                            mode,
                            wake: Arc::clone(wake_fn),
                            cancel: Arc::clone(&cancel),
                        });
                        match pool.try_submit(job) {
                            Ok(()) => {
                                *in_flight = Some(cancel);
                                return true;
                            }
                            Err(j) => {
                                conn.enqueue_response(&err(j.req_id(), "daemon busy, try again"));
                            }
                        }
                    }
                    req => {
                        let cancel = Arc::new(AtomicBool::new(false));
                        let job = WorkerJob::Rpc(Box::new(RpcJob {
                            token: tok,
                            req_id,
                            req,
                            role: conn.role.clone(),
                            cancel: Arc::clone(&cancel),
                            manager: Arc::clone(manager),
                        }));
                        match pool.try_submit(job) {
                            Ok(()) => {
                                *in_flight = Some(cancel);
                                return true;
                            }
                            Err(j) => {
                                conn.enqueue_response(&err(j.req_id(), "daemon busy, try again"));
                            }
                        }
                    }
                }
            }
            ConnState::Attach {
                session,
                mode,
                parked,
                ..
            } => {
                if *mode == AttachMode::ReadOnly {
                    continue;
                }
                if binary {
                    match attach_input(manager, session, &payload) {
                        Ok(()) => {}
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            *parked = Some(payload);
                            return true;
                        }
                        // the agent is gone: the hub still brings its last output and status
                        Err(_) => {}
                    }
                } else if *mode == AttachMode::Interactive {
                    if let Ok(ev) = serde_json::from_slice::<super::ResizeMsg>(&payload) {
                        let _ = session.resize(ev.cols, ev.rows);
                    }
                }
            }
            ConnState::Watch { .. } | ConnState::WatchDelta { .. } => return true,
        }
    }
}

/// Queues a client's input for the agent; `WouldBlock` (and no effect) while there is no room.
fn attach_input(manager: &Manager, session: &Session, data: &[u8]) -> std::io::Result<()> {
    let child = session.child.lock().unwrap().clone();
    let child = child.ok_or(ErrorKind::BrokenPipe)?;
    let room = child.reserve_input(data.len())?;
    let turn_changed = session.user_input(data);
    room.send(data)?;
    session.queue_echo(data);
    if turn_changed {
        manager.reg.notify();
    }
    Ok(())
}

/// Retries the parked input of an attached client and, once it is taken, what came after it.
/// Returns `false` if the connection should be closed.
fn resume_input(
    tok: Token,
    conn: &mut Conn,
    manager: &Arc<Manager>,
    pool: &WorkerPool,
    wake_fn: &Arc<dyn Fn() + Send + Sync>,
) -> bool {
    let ConnState::Attach {
        session, parked, ..
    } = &mut conn.state
    else {
        return true;
    };
    let Some(data) = parked.take() else {
        return true;
    };
    match attach_input(manager, session, &data) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::WouldBlock => {
            *parked = Some(data);
            return true;
        }
        Err(_) => {} // as in `process_incoming`
    }
    process_incoming(tok, conn, manager, pool, wake_fn)
}

/// Drains live `Hub` events for an attached client without blocking, respecting write backpressure
/// and disconnecting immediately if the subscriber fell behind `LAG_LIMIT`.
/// Returns `false` if the connection should be dropped right away.
fn drain_attach_hub(conn: &mut Conn) -> bool {
    let mut queued_frames: Vec<(Arc<[u8]>, bool)> = Vec::new();
    let mut closed = false;
    let lagged = match &conn.state {
        ConnState::Attach { rx, .. } => {
            if rx.is_lagged() {
                return false;
            }
            let mut budget = ATTACH_WRITE_BACKPRESSURE.saturating_sub(conn.write_bytes);
            let mut hit_lag = false;
            while budget > 0 {
                let ev = match rx.try_recv() {
                    Ok(ev) => ev,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return false,
                };
                match ev {
                    HubEvent::Status(status, exit_code) => {
                        if let Ok(bytes) =
                            serde_json::to_vec(&AttachEvent::Status { status, exit_code })
                        {
                            queued_frames.push((bytes.into(), false));
                        }
                        closed = true;
                        break;
                    }
                    HubEvent::Size(cols, rows) => {
                        if let Ok(bytes) = serde_json::to_vec(&AttachEvent::Size { cols, rows }) {
                            budget = budget.saturating_sub(bytes.len() + 5);
                            queued_frames.push((bytes.into(), false));
                        }
                    }
                    HubEvent::Output(data) => {
                        let (frame, ctl) = if data.len() < super::BATCH {
                            match rx.try_recv() {
                                Ok(HubEvent::Output(second)) => {
                                    let mut next = Some(HubEvent::Output(second));
                                    let queued = || next.take().or_else(|| rx.try_recv().ok());
                                    let mut batch_buf = Vec::with_capacity(data.len() * 2);
                                    batch_buf.extend_from_slice(&data);
                                    let ctl = batch(&mut batch_buf, queued);
                                    (Arc::from(batch_buf), ctl)
                                }
                                Ok(ctl) => (data, Some(ctl)),
                                Err(_) => (data, None),
                            }
                        } else {
                            (data, None)
                        };
                        if rx.is_lagged() {
                            hit_lag = true;
                            break;
                        }
                        budget = budget.saturating_sub(frame.len() + 5);
                        queued_frames.push((frame, true));
                        match ctl {
                            Some(HubEvent::Status(status, exit_code)) => {
                                if let Ok(bytes) =
                                    serde_json::to_vec(&AttachEvent::Status { status, exit_code })
                                {
                                    queued_frames.push((bytes.into(), false));
                                }
                                closed = true;
                                break;
                            }
                            Some(HubEvent::Size(cols, rows)) => {
                                if let Ok(bytes) =
                                    serde_json::to_vec(&AttachEvent::Size { cols, rows })
                                {
                                    budget = budget.saturating_sub(bytes.len() + 5);
                                    queued_frames.push((bytes.into(), false));
                                }
                            }
                            Some(HubEvent::Output(_)) | None => {}
                        }
                    }
                }
            }
            hit_lag || rx.is_lagged()
        }
        _ => return true,
    };
    if lagged {
        return false;
    }
    for (bytes, binary) in queued_frames {
        let _ = conn.enqueue_arc_frame(bytes, binary);
    }
    if closed {
        if let ConnState::Attach {
            close_after_flush, ..
        } = &mut conn.state
        {
            *close_after_flush = true;
        }
    }
    true
}
