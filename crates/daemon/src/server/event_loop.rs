//! `tokio`-based Unix socket server replacing the legacy `mio` event loop.
//! Each connection runs an owned reader task and an owned two-lane prioritized writer task
//! (ready for Protocol v3 multiplexing), dynamic `ctl.sock` listeners arrive over
//! `tokio::sync::mpsc`, `Watch` / `WatchDelta` subscribe to `tokio::sync::watch`, and blocking
//! RPCs plus cold `Attach` preparation execute on the bounded dual-lane [`WorkerPool`].

use super::ctl::CtlCmd;
use super::worker_pool::{AttachJob, RpcJob, WorkerJob, WorkerPool};
use super::{
    batch, err, error_response, ClientRole, PreparedAttach, Replay, ServerResponse,
    HANDSHAKE_TIMEOUT, MAX_CONNS, WRITE_TIMEOUT,
};
use crate::hub::{HubEvent, HubRx};
use crate::manager::{diff_sessions, Manager, WatchSnapshot};
use crate::registry::{Session, Status};
use crossbeam_channel::TryRecvError;
use protoagent_protocol::{
    AttachEvent, AttachMode, Hello, HelloAck, Request, WatchDeltaFrame, WireRequest, FLAG_BINARY,
    MAX_FRAME, PROTO_VERSION,
};
use std::collections::HashMap;
use std::future::Future;
use std::io::{ErrorKind, IoSlice};
use std::os::fd::AsFd;
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;
use tokio::io::Interest;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener as TokioListener, UnixStream as TokioStream};
use tokio::sync::{mpsc, oneshot, watch, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::Instant;

const WATCH_HEARTBEAT: Duration = Duration::from_secs(5);
const WATCH_DELTA_PING: &[u8] = br#"{"type":"ping"}"#;
const MAX_READ_BUF_KEEP: usize = 64 * 1024;
const MAX_READ_BUF_BYTES: usize = (MAX_FRAME as usize) + 5 + 8192;
const ACCEPT_FD_BACKOFF: Duration = Duration::from_millis(100);
const PARKED_RETRY_INTERVAL: Duration = Duration::from_millis(5);
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(10);
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// High-priority writer lane capacity (handshake, RPC responses, watch updates/pings).
const HIGH_LANE_CAP: usize = 32;
/// Normal-priority writer lane capacity (attach tail and live PTY output chunks).
const NORMAL_LANE_CAP: usize = 4;

/// Attach input taken from one client per turn so a nonstop sender cannot starve peers.
const ATTACH_READ_PASS: usize = 64 * 1024;
/// Maximum attach frames processed per turn for clients sending tiny frames.
const ATTACH_FRAMES_PASS: usize = 256;

enum Either<A, B> {
    A(A),
    B(B),
}

/// Biased two-future race polling `a` strictly before `b` without needing `tokio::select!`.
async fn race2<A, B>(a: A, b: B) -> Either<A::Output, B::Output>
where
    A: Future,
    B: Future,
{
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(v) = a.as_mut().poll(cx) {
            return Poll::Ready(Either::A(v));
        }
        if let Poll::Ready(v) = b.as_mut().poll(cx) {
            return Poll::Ready(Either::B(v));
        }
        Poll::Pending
    })
    .await
}

/// Race-free cancellation flag backed by `tokio::sync::Notify`.
#[derive(Clone, Default)]
struct CancelFlag {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelFlag {
    fn cancel(&self) {
        if !self.flag.swap(true, Ordering::Release) {
            self.notify.notify_waiters();
        }
    }

    fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        loop {
            let mut notified = std::pin::pin!(self.notify.notified());
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

/// Per-connection cancellation combined with server-wide shutdown.
#[derive(Clone)]
struct ConnCancel {
    local: CancelFlag,
    server: CancelFlag,
}

impl ConnCancel {
    fn new(server: CancelFlag) -> Self {
        Self {
            local: CancelFlag::default(),
            server,
        }
    }

    fn cancel(&self) {
        self.local.cancel();
    }

    fn is_cancelled(&self) -> bool {
        self.local.is_cancelled() || self.server.is_cancelled()
    }

    async fn cancelled(&self) {
        let _ = race2(self.local.cancelled(), self.server.cancelled()).await;
    }
}

/// Sets a worker job's cooperative cancellation flag if the caller drops before completion.
struct CancelOnDrop {
    flag: Arc<AtomicBool>,
    active: bool,
}

impl CancelOnDrop {
    fn new(flag: Arc<AtomicBool>) -> Self {
        Self { flag, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.active {
            self.flag.store(true, Ordering::Release);
        }
    }
}

/// Guarantees an attached `Hub` subscription is released on every exit or cancellation path.
struct SubGuard {
    session: Arc<Session>,
    sub_id: u64,
    active: bool,
}

impl SubGuard {
    fn new(session: Arc<Session>, sub_id: u64) -> Self {
        Self {
            session,
            sub_id,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for SubGuard {
    fn drop(&mut self) {
        if self.active {
            self.session.hub.unsubscribe(self.sub_id);
        }
    }
}

/// Tracks active connection supervisor tasks for graceful shutdown draining.
struct ActiveConnGuard {
    count: Arc<AtomicUsize>,
    done: Arc<Notify>,
}

impl ActiveConnGuard {
    fn new(count: Arc<AtomicUsize>, done: Arc<Notify>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self { count, done }
    }
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        if self.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.done.notify_waiters();
        }
    }
}

struct OutboundFrame {
    payload: Arc<[u8]>,
    binary: bool,
    close_after: bool,
}

impl OutboundFrame {
    fn new(payload: Arc<[u8]>, binary: bool, close_after: bool) -> Self {
        Self {
            payload,
            binary,
            close_after,
        }
    }
}

fn encode_json(val: &impl serde::Serialize, close_after: bool) -> Option<OutboundFrame> {
    let bytes = serde_json::to_vec(val).ok()?;
    if bytes.len() > MAX_FRAME as usize {
        return None;
    }
    Some(OutboundFrame::new(bytes.into(), false, close_after))
}

fn encode_response(resp: &ServerResponse) -> OutboundFrame {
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
        Ok(()) => OutboundFrame::new(bytes.into(), false, false),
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
            encode_json(&fallback, false).unwrap_or_else(|| {
                OutboundFrame::new(
                    Arc::from(br#"{"id":0,"ok":false,"code":"too_large","error":"response exceeded maximum frame size"}"#.as_slice()),
                    false,
                    false,
                )
            })
        }
        Err(protoagent_protocol::FrameError::Json(e)) => {
            dwarn!("daemon", "serialize response {}: {e}", resp.id);
            let fallback = err(resp.id, &format!("failed to serialize response: {e}"));
            encode_json(&fallback, false).unwrap_or_else(|| {
                OutboundFrame::new(
                    Arc::from(
                        br#"{"id":0,"ok":false,"error":"failed to serialize response"}"#.as_slice(),
                    ),
                    false,
                    false,
                )
            })
        }
        Err(_) => OutboundFrame::new(
            Arc::from(br#"{"id":0,"ok":false,"error":"failed to encode response"}"#.as_slice()),
            false,
            false,
        ),
    }
}

/// Shared per-generation cache so multiple `WatchDelta` clients compute each
/// `(prev_snapshot_id, cur_snapshot_id)` diff once. Snapshots advance strictly monotonically
/// by `gen`, and locks are never held across `.await`.
#[derive(Default)]
struct WatchDeltaCacheInner {
    snap: Option<Arc<WatchSnapshot>>,
    deltas: HashMap<u64, Option<Arc<[u8]>>>,
}

#[derive(Default)]
struct WatchDeltaCache {
    inner: Mutex<WatchDeltaCacheInner>,
}

impl WatchDeltaCache {
    fn delta_for(
        &self,
        manager: &Manager,
        cur_gen: u64,
        last: &Arc<WatchSnapshot>,
    ) -> (Arc<WatchSnapshot>, Option<Arc<[u8]>>) {
        let cached_snap = {
            let guard = self.inner.lock().unwrap();
            guard.snap.as_ref().filter(|s| s.gen >= cur_gen).cloned()
        };
        let snap = match cached_snap {
            Some(s) => s,
            None => {
                let fresh = manager.watch_snapshot(cur_gen);
                let mut guard = self.inner.lock().unwrap();
                if guard.snap.as_ref().is_none_or(|s| fresh.gen > s.gen) {
                    guard.snap = Some(Arc::clone(&fresh));
                    guard.deltas.clear();
                    fresh
                } else {
                    guard.snap.clone().unwrap_or(fresh)
                }
            }
        };

        if last.id == snap.id {
            return (snap, None);
        }

        let prev_id = last.id;
        {
            let guard = self.inner.lock().unwrap();
            if guard.snap.as_ref().is_some_and(|s| s.id == snap.id) {
                if let Some(delta) = guard.deltas.get(&prev_id) {
                    return (snap, delta.clone());
                }
            }
        }

        let (changed, removed) = diff_sessions(&last.sessions, &snap.sessions);
        let rev_changed = last.revisions() != snap.revisions();
        let computed: Option<Arc<[u8]>> =
            if changed.is_empty() && removed.is_empty() && !rev_changed {
                None
            } else {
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
            };

        let mut guard = self.inner.lock().unwrap();
        if guard.snap.as_ref().is_some_and(|s| s.id == snap.id) {
            guard
                .deltas
                .entry(prev_id)
                .or_insert_with(|| computed.clone());
        }
        (snap, computed)
    }
}

struct ServerCtx {
    manager: Arc<Manager>,
    pool: Arc<WorkerPool>,
    conns: Arc<Semaphore>,
    active_conns: Arc<AtomicUsize>,
    active_done: Arc<Notify>,
    watch_delta_cache: WatchDeltaCache,
    ping_bytes: Arc<[u8]>,
    handshake_timeout: Duration,
    write_timeout: Duration,
    max_conns: usize,
    server_cancel: CancelFlag,
    rt_handle: tokio::runtime::Handle,
}

/// Incremental frame buffer for one connection's owned reader task.
#[derive(Default)]
struct ReaderBuf {
    buf: Vec<u8>,
    off: usize,
}

impl ReaderBuf {
    fn len(&self) -> usize {
        self.buf.len().saturating_sub(self.off)
    }

    fn has_frame(&self) -> bool {
        let slice = &self.buf[self.off..];
        slice.first_chunk::<4>().is_some_and(|h| {
            let len = u32::from_le_bytes(*h);
            len > MAX_FRAME || slice.len() >= 5 + len as usize
        })
    }

    fn next_frame(&mut self) -> Result<Option<(bool, Vec<u8>)>, ()> {
        let slice = &self.buf[self.off..];
        let Some((head, body)) = slice.split_first_chunk::<5>() else {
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
        self.off += head.len() + payload.len();
        Ok(Some(frame))
    }

    fn compact(&mut self) {
        if self.off > 0 {
            self.buf.drain(..std::mem::take(&mut self.off));
        }
        if self.buf.is_empty() && self.buf.capacity() > MAX_READ_BUF_KEEP {
            self.buf.shrink_to(0);
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) -> bool {
        if self.buf.len().saturating_add(bytes.len()) > MAX_READ_BUF_BYTES {
            self.compact();
            if self.buf.len().saturating_add(bytes.len()) > MAX_READ_BUF_BYTES {
                return false;
            }
        }
        self.buf.extend_from_slice(bytes);
        true
    }
}

enum ReadOnce {
    Drained,
    Read,
    Closed,
}

/// Performs one non-blocking read pass into `rbuf`, returning `Drained` on `WouldBlock` and
/// tracking `hung_up` from Tokio's `READ_CLOSED` readiness flag.
fn try_read_into(
    read_half: &OwnedReadHalf,
    rbuf: &mut ReaderBuf,
    max_bytes: usize,
    tmp: &mut [u8],
) -> ReadOnce {
    let mut read_total = 0usize;
    loop {
        if max_bytes > 0 && read_total >= max_bytes && rbuf.has_frame() {
            return ReadOnce::Read;
        }
        let avail = MAX_READ_BUF_BYTES.saturating_sub(rbuf.len());
        if avail == 0 {
            return ReadOnce::Closed;
        }
        let to_read = tmp.len().min(avail);
        match read_half.try_read(&mut tmp[..to_read]) {
            Ok(0) => return ReadOnce::Closed,
            Ok(n) => {
                if !rbuf.push_bytes(&tmp[..n]) {
                    return ReadOnce::Closed;
                }
                read_total += n;
                if max_bytes == 0 {
                    return ReadOnce::Read;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                return if read_total > 0 {
                    ReadOnce::Read
                } else {
                    ReadOnce::Drained
                };
            }
            Err(_) => return ReadOnce::Closed,
        }
    }
}

enum ReadEvent {
    Data,
    Closed,
    Cancelled,
    TimedOut,
}

async fn read_next(
    read_half: &OwnedReadHalf,
    rbuf: &mut ReaderBuf,
    hung_up: &mut bool,
    cancel: &ConnCancel,
    deadline: Option<Instant>,
    max_bytes: usize,
    tmp: &mut [u8],
) -> ReadEvent {
    loop {
        match try_read_into(read_half, rbuf, max_bytes, tmp) {
            ReadOnce::Read => return ReadEvent::Data,
            ReadOnce::Closed => return ReadEvent::Closed,
            ReadOnce::Drained => {}
        }
        if *hung_up {
            return ReadEvent::Closed;
        }
        let ready_fut = async {
            match deadline {
                Some(dl) => tokio::time::timeout_at(dl, read_half.ready(Interest::READABLE)).await,
                None => Ok(read_half.ready(Interest::READABLE).await),
            }
        };
        match race2(cancel.cancelled(), ready_fut).await {
            Either::A(()) => return ReadEvent::Cancelled,
            Either::B(Err(_)) => return ReadEvent::TimedOut,
            Either::B(Ok(Err(_))) => return ReadEvent::Closed,
            Either::B(Ok(Ok(ready))) => {
                *hung_up |= ready.is_read_closed();
            }
        }
    }
}

/// Checks for peer hangup without reading bytes from the socket (preserves push-back while parked).
fn check_read_closed_nonblocking(read_half: &OwnedReadHalf) -> bool {
    {
        use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
        let mut fds = [PollFd::new(read_half.as_ref().as_fd(), PollFlags::empty())];
        if let Ok(n) = poll(&mut fds, PollTimeout::ZERO) {
            if n > 0
                && fds[0]
                    .revents()
                    .is_some_and(|r| r.intersects(PollFlags::POLLHUP | PollFlags::POLLERR))
            {
                return true;
            }
        }
    }
    let mut ready_fut = std::pin::pin!(read_half.ready(Interest::READABLE));
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    matches!(
        ready_fut.as_mut().poll(&mut cx),
        Poll::Ready(Ok(ready)) if ready.is_read_closed()
    )
}

pub fn serve_listener(manager: Arc<Manager>, listener: UnixListener) -> anyhow::Result<()> {
    serve_listener_inner(
        manager,
        listener,
        HANDSHAKE_TIMEOUT,
        WRITE_TIMEOUT,
        MAX_CONNS,
        None,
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
    serve_listener_inner(
        manager,
        listener,
        handshake_timeout,
        write_timeout,
        max_conns,
        Some(stop),
    )
}

fn serve_listener_inner(
    manager: Arc<Manager>,
    listener: UnixListener,
    handshake_timeout: Duration,
    write_timeout: Duration,
    max_conns: usize,
    stop: Option<Arc<AtomicBool>>,
) -> anyhow::Result<()> {
    listener.set_nonblocking(true)?;
    let workers = (protoagent_sys::cores() as usize).clamp(2, 4);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(4)
        .thread_name("net-tokio")
        .enable_io()
        .enable_time()
        .build()?;

    let server_cancel = CancelFlag::default();
    let pool = Arc::new(WorkerPool::new(rt.handle().clone()));
    let active_conns = Arc::new(AtomicUsize::new(0));
    let active_done = Arc::new(Notify::new());
    let ctx = Arc::new(ServerCtx {
        manager: Arc::clone(&manager),
        pool: Arc::clone(&pool),
        conns: Arc::new(Semaphore::new(max_conns)),
        active_conns: Arc::clone(&active_conns),
        active_done: Arc::clone(&active_done),
        watch_delta_cache: WatchDeltaCache::default(),
        ping_bytes: Arc::from(WATCH_DELTA_PING),
        handshake_timeout,
        write_timeout,
        max_conns,
        server_cancel: server_cancel.clone(),
        rt_handle: rt.handle().clone(),
    });

    let res = rt.block_on(async move {
        let tokio_listener = TokioListener::from_std(listener)?;
        let (ctl_initial, ctl_rx) = ctx.manager.ctl.attach();
        let ctl_handle = tokio::spawn(run_ctl_coordinator(Arc::clone(&ctx), ctl_initial, ctl_rx));
        let stop_handle = stop.map(|stop_flag| {
            let cancel = ctx.server_cancel.clone();
            tokio::spawn(async move {
                loop {
                    if stop_flag.load(Ordering::Acquire) {
                        cancel.cancel();
                        return;
                    }
                    if matches!(
                        race2(cancel.cancelled(), tokio::time::sleep(STOP_POLL_INTERVAL)).await,
                        Either::A(())
                    ) {
                        return;
                    }
                }
            })
        });

        run_accept_loop(
            Arc::clone(&ctx),
            tokio_listener,
            ClientRole::Human,
            ctx.server_cancel.clone(),
        )
        .await;
        ctx.server_cancel.cancel();
        ctx.manager.ctl.detach();

        let _ = ctl_handle.await;
        if let Some(h) = stop_handle {
            let _ = h.await;
        }
        let _ = tokio::time::timeout(
            SHUTDOWN_DRAIN_TIMEOUT,
            wait_active_conns_zero(&ctx.active_conns, &ctx.active_done),
        )
        .await;
        Ok::<(), anyhow::Error>(())
    });

    server_cancel.cancel();
    manager.ctl.detach();
    rt.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    drop(pool);
    res
}

async fn wait_active_conns_zero(count: &AtomicUsize, done: &Notify) {
    loop {
        if count.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut notified = std::pin::pin!(done.notified());
        notified.as_mut().enable();
        if count.load(Ordering::Acquire) == 0 {
            return;
        }
        notified.await;
    }
}

async fn run_accept_loop(
    ctx: Arc<ServerCtx>,
    listener: TokioListener,
    role: ClientRole,
    cancel: CancelFlag,
) {
    loop {
        match race2(cancel.cancelled(), listener.accept()).await {
            Either::A(()) => return,
            Either::B(Ok((stream, _))) => {
                let Ok(permit) = Arc::clone(&ctx.conns).try_acquire_owned() else {
                    match &role {
                        ClientRole::Human => dwarn!(
                            "daemon",
                            "connection limit ({}) reached, dropping client",
                            ctx.max_conns
                        ),
                        ClientRole::Step { .. } => dwarn!(
                            "daemon",
                            "connection limit ({}) reached, dropping ctl client",
                            ctx.max_conns
                        ),
                    }
                    drop(stream);
                    continue;
                };
                spawn_connection(Arc::clone(&ctx), stream, permit, role.clone());
            }
            Either::B(Err(e)) if e.kind() == ErrorKind::Interrupted => continue,
            Either::B(Err(e)) if protoagent_sys::is_fd_limit_error(&e) => {
                dwarn!(
                    "daemon",
                    "accept hit fd limit ({e}); pausing accept for {}ms",
                    ACCEPT_FD_BACKOFF.as_millis()
                );
                if matches!(
                    race2(cancel.cancelled(), tokio::time::sleep(ACCEPT_FD_BACKOFF)).await,
                    Either::A(())
                ) {
                    return;
                }
            }
            Either::B(Err(e)) => {
                match &role {
                    ClientRole::Human => dwarn!("daemon", "accept: {e}"),
                    ClientRole::Step { session } => dwarn!("daemon", "ctl accept ({session}): {e}"),
                }
                if matches!(
                    race2(cancel.cancelled(), tokio::time::sleep(ACCEPT_FD_BACKOFF)).await,
                    Either::A(())
                ) {
                    return;
                }
            }
        }
    }
}

struct CtlEntry {
    cancel: CancelFlag,
    handle: JoinHandle<()>,
}

/// Applies a dynamic `ctl.sock` lifecycle command without unlinking socket files on Tokio
/// workers; `CtlHub::{open, close, close_all}` already unlink under `CtlHub::inner` lock,
/// preventing a late `Unregister` / `CloseAll` from deleting a freshly reopened socket.
async fn apply_ctl_cmd(
    ctx: &Arc<ServerCtx>,
    listeners: &mut HashMap<String, CtlEntry>,
    cmd: CtlCmd,
) {
    match cmd {
        CtlCmd::Register {
            session, listener, ..
        } => {
            if let Some(old) = listeners.remove(&session) {
                old.cancel.cancel();
                let _ = old.handle.await;
            }
            if let Ok(tokio_l) = TokioListener::from_std(listener) {
                let cancel = CancelFlag::default();
                let handle = tokio::spawn(run_accept_loop(
                    Arc::clone(ctx),
                    tokio_l,
                    ClientRole::Step {
                        session: session.clone(),
                    },
                    cancel.clone(),
                ));
                listeners.insert(session, CtlEntry { cancel, handle });
            }
        }
        CtlCmd::Unregister { session } => {
            if let Some(old) = listeners.remove(&session) {
                old.cancel.cancel();
                let _ = old.handle.await;
            }
        }
        CtlCmd::CloseAll => {
            for (_, old) in listeners.drain() {
                old.cancel.cancel();
                let _ = old.handle.await;
            }
        }
    }
}

async fn run_ctl_coordinator(
    ctx: Arc<ServerCtx>,
    initial: Vec<CtlCmd>,
    mut rx: mpsc::Receiver<CtlCmd>,
) {
    let mut listeners: HashMap<String, CtlEntry> = HashMap::new();
    for cmd in initial {
        apply_ctl_cmd(&ctx, &mut listeners, cmd).await;
    }

    loop {
        if ctx.server_cancel.is_cancelled() {
            break;
        }
        match race2(ctx.server_cancel.cancelled(), rx.recv()).await {
            Either::A(()) | Either::B(None) => break,
            Either::B(Some(cmd)) => {
                apply_ctl_cmd(&ctx, &mut listeners, cmd).await;
                // Drain `rx` and `pending` atomically under `CtlHub::inner` to preserve FIFO order.
                for next in ctx.manager.ctl.drain_ready(&mut rx) {
                    apply_ctl_cmd(&ctx, &mut listeners, next).await;
                }
            }
        }
    }

    for (_, entry) in listeners.drain() {
        entry.cancel.cancel();
        let _ = entry.handle.await;
    }
}

fn spawn_connection(
    ctx: Arc<ServerCtx>,
    stream: TokioStream,
    permit: OwnedSemaphorePermit,
    role: ClientRole,
) {
    let conn_guard =
        ActiveConnGuard::new(Arc::clone(&ctx.active_conns), Arc::clone(&ctx.active_done));
    let conn_cancel = ConnCancel::new(ctx.server_cancel.clone());
    let (read_half, write_half) = stream.into_split();
    let (high_tx, high_rx) = mpsc::channel(HIGH_LANE_CAP);
    let (normal_tx, normal_rx) = mpsc::channel(NORMAL_LANE_CAP);

    let rt_handle = ctx.rt_handle.clone();
    let mut writer_handle = rt_handle.spawn(run_writer(
        write_half,
        high_rx,
        normal_rx,
        ctx.write_timeout,
        conn_cancel.clone(),
    ));
    let mut reader_handle = rt_handle.spawn(run_reader(
        read_half,
        Arc::clone(&ctx),
        role,
        high_tx,
        normal_tx,
        conn_cancel.clone(),
    ));

    rt_handle.spawn(async move {
        let _conn_guard = conn_guard;
        let (read_half, write_half) = match race2(&mut writer_handle, &mut reader_handle).await {
            Either::A(writer_res) => {
                conn_cancel.cancel();
                let reader_res = reader_handle.await;
                (reader_res.ok().map(|r| r.1), writer_res.ok())
            }
            Either::B(reader_res) => {
                let (exit, rh) = match reader_res {
                    Ok((exit, rh)) => (exit, Some(rh)),
                    Err(_) => (ReaderExit::Abort, None),
                };
                if matches!(exit, ReaderExit::Abort) {
                    conn_cancel.cancel();
                }
                let wh = writer_handle.await.ok();
                (rh, wh)
            }
        };
        // Release the connection slot BEFORE dropping socket halves so a peer observing EOF
        // immediately sees the freed slot and unsubscribed Hub entry.
        drop(permit);
        drop(read_half);
        drop(write_half);
    });
}

enum ReaderExit {
    /// Reader finished normally after enqueueing final frames; let writer flush them cleanly.
    FlushWriter,
    /// Reader hit EOF, timeout, protocol error, or cancellation; tear down writer immediately.
    Abort,
}

async fn recv_prioritized(
    high_rx: &mut mpsc::Receiver<OutboundFrame>,
    normal_rx: &mut mpsc::Receiver<OutboundFrame>,
    stashed_normal: &mut Option<OutboundFrame>,
) -> Option<OutboundFrame> {
    if let Ok(frame) = high_rx.try_recv() {
        return Some(frame);
    }
    if let Some(normal) = stashed_normal.take() {
        if let Ok(high) = high_rx.try_recv() {
            *stashed_normal = Some(normal);
            return Some(high);
        }
        return Some(normal);
    }
    std::future::poll_fn(|cx| {
        let mut high_closed = false;
        match high_rx.poll_recv(cx) {
            Poll::Ready(Some(frame)) => return Poll::Ready(Some(frame)),
            Poll::Ready(None) => high_closed = true,
            Poll::Pending => {}
        }
        match normal_rx.poll_recv(cx) {
            Poll::Ready(Some(normal)) => {
                // Re-check `high_rx` after dequeueing from `normal_rx` so a high-priority frame
                // sent between the two polls never gets overtaken by a subsequent normal frame.
                if let Ok(high) = high_rx.try_recv() {
                    *stashed_normal = Some(normal);
                    Poll::Ready(Some(high))
                } else {
                    Poll::Ready(Some(normal))
                }
            }
            Poll::Ready(None) if high_closed => Poll::Ready(None),
            Poll::Ready(None) | Poll::Pending => Poll::Pending,
        }
    })
    .await
}

async fn write_frame_with_timeout(
    write_half: &mut OwnedWriteHalf,
    frame: &OutboundFrame,
    write_timeout: Duration,
    cancel: &ConnCancel,
) -> bool {
    if frame.payload.len() > MAX_FRAME as usize {
        return false;
    }
    let len = (frame.payload.len() as u32).to_le_bytes();
    let header = [
        len[0],
        len[1],
        len[2],
        len[3],
        if frame.binary { FLAG_BINARY } else { 0 },
    ];
    let total = header.len() + frame.payload.len();
    let mut off = 0usize;
    let mut deadline = Instant::now() + write_timeout;
    while off < total {
        let res = if off < header.len() {
            let slices = [IoSlice::new(&header[off..]), IoSlice::new(&frame.payload)];
            write_half.try_write_vectored(&slices)
        } else {
            let payload_off = off - header.len();
            let slices = [IoSlice::new(&frame.payload[payload_off..])];
            write_half.try_write_vectored(&slices)
        };
        match res {
            Ok(0) => return false,
            Ok(n) => {
                off += n;
                // Advance the stall deadline strictly on forward write progress.
                deadline = Instant::now() + write_timeout;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if cancel.is_cancelled() {
                    return false;
                }
                let wait = tokio::time::timeout_at(deadline, write_half.writable());
                match race2(cancel.cancelled(), wait).await {
                    Either::A(()) => return false,
                    Either::B(Ok(Ok(()))) => continue,
                    Either::B(Ok(Err(_))) | Either::B(Err(_)) => return false,
                }
            }
            Err(_) => return false,
        }
    }
    true
}

async fn run_writer(
    mut write_half: OwnedWriteHalf,
    mut high_rx: mpsc::Receiver<OutboundFrame>,
    mut normal_rx: mpsc::Receiver<OutboundFrame>,
    write_timeout: Duration,
    cancel: ConnCancel,
) -> OwnedWriteHalf {
    let mut stashed_normal = None;
    while let Either::B(Some(frame)) = race2(
        cancel.cancelled(),
        recv_prioritized(&mut high_rx, &mut normal_rx, &mut stashed_normal),
    )
    .await
    {
        let close_after = frame.close_after;
        if !write_frame_with_timeout(&mut write_half, &frame, write_timeout, &cancel).await {
            return write_half;
        }
        if close_after {
            return write_half;
        }
    }
    write_half
}

async fn send_high(
    tx: &mpsc::Sender<OutboundFrame>,
    frame: OutboundFrame,
    cancel: &ConnCancel,
) -> bool {
    matches!(
        race2(cancel.cancelled(), tx.send(frame)).await,
        Either::B(Ok(()))
    )
}

async fn send_normal_cancel(
    tx: &mpsc::Sender<OutboundFrame>,
    frame: OutboundFrame,
    cancel: &ConnCancel,
) -> bool {
    matches!(
        race2(cancel.cancelled(), tx.send(frame)).await,
        Either::B(Ok(()))
    )
}

async fn send_attach_frame(
    normal_tx: &mpsc::Sender<OutboundFrame>,
    frame: OutboundFrame,
    cancel: &ConnCancel,
    hub_notify: &Notify,
    rx: &HubRx,
) -> bool {
    loop {
        if rx.is_lagged() || cancel.is_cancelled() {
            return false;
        }
        let mut notified = std::pin::pin!(hub_notify.notified());
        notified.as_mut().enable();
        if rx.is_lagged() {
            return false;
        }
        match normal_tx.try_reserve() {
            Ok(permit) => {
                if rx.is_lagged() {
                    return false;
                }
                permit.send(frame);
                return true;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return false,
            Err(mpsc::error::TrySendError::Full(_)) => {
                match race2(cancel.cancelled(), race2(notified, normal_tx.reserve())).await {
                    Either::A(()) => return false,
                    Either::B(Either::A(())) => continue,
                    Either::B(Either::B(Ok(permit))) => {
                        if rx.is_lagged() {
                            return false;
                        }
                        permit.send(frame);
                        return true;
                    }
                    Either::B(Either::B(Err(_))) => return false,
                }
            }
        }
    }
}

/// Awaits a `WorkerPool` `oneshot` reply while reading the socket to detect disconnect/cancel
/// and buffer any pipelined requests.
async fn await_reply_reading_socket<T>(
    read_half: &OwnedReadHalf,
    rbuf: &mut ReaderBuf,
    hung_up: &mut bool,
    cancel: &ConnCancel,
    mut reply_rx: oneshot::Receiver<T>,
    tmp: &mut [u8],
) -> Option<T> {
    loop {
        if *hung_up {
            return None;
        }
        let avail = MAX_READ_BUF_BYTES.saturating_sub(rbuf.len());
        if avail == 0 {
            return match race2(cancel.cancelled(), &mut reply_rx).await {
                Either::A(()) => None,
                Either::B(res) => res.ok(),
            };
        }
        let read_fut = read_half.ready(Interest::READABLE);
        match race2(cancel.cancelled(), race2(&mut reply_rx, read_fut)).await {
            Either::A(()) => return None,
            Either::B(Either::A(res)) => return res.ok(),
            Either::B(Either::B(Err(_))) => return None,
            Either::B(Either::B(Ok(ready))) => {
                *hung_up |= ready.is_read_closed();
                match try_read_into(read_half, rbuf, 0, tmp) {
                    ReadOnce::Closed => return None,
                    ReadOnce::Read | ReadOnce::Drained => {}
                }
                if *hung_up {
                    return None;
                }
            }
        }
    }
}

async fn run_reader(
    read_half: OwnedReadHalf,
    ctx: Arc<ServerCtx>,
    role: ClientRole,
    high_tx: mpsc::Sender<OutboundFrame>,
    normal_tx: mpsc::Sender<OutboundFrame>,
    cancel: ConnCancel,
) -> (ReaderExit, OwnedReadHalf) {
    let mut rbuf = ReaderBuf::default();
    let mut hung_up = false;
    let mut tmp = [0u8; 8192];

    // 1. Handshake phase (bounded by `handshake_timeout`).
    let hs_deadline = Instant::now() + ctx.handshake_timeout;
    let hello = loop {
        match rbuf.next_frame() {
            Ok(Some((binary, payload))) => {
                if binary {
                    return (ReaderExit::Abort, read_half);
                }
                let Ok(hello) = serde_json::from_slice::<Hello>(&payload) else {
                    return (ReaderExit::Abort, read_half);
                };
                rbuf.compact();
                break hello;
            }
            Ok(None) => {
                match read_next(
                    &read_half,
                    &mut rbuf,
                    &mut hung_up,
                    &cancel,
                    Some(hs_deadline),
                    0,
                    &mut tmp,
                )
                .await
                {
                    ReadEvent::Data => continue,
                    ReadEvent::Closed | ReadEvent::Cancelled | ReadEvent::TimedOut => {
                        return (ReaderExit::Abort, read_half);
                    }
                }
            }
            Err(()) => return (ReaderExit::Abort, read_half),
        }
    };

    if hello.proto != PROTO_VERSION {
        dwarn!(
            "daemon",
            "rejecting client {} (proto {} != {PROTO_VERSION})",
            hello.client,
            hello.proto
        );
        let ack = HelloAck {
            proto: PROTO_VERSION,
            server: format!("incompatible (want {PROTO_VERSION})"),
            caps: None,
        };
        if let Some(frame) = encode_json(&ack, true) {
            let _ = send_high(&high_tx, frame, &cancel).await;
        }
        return (ReaderExit::FlushWriter, read_half);
    }

    ddebug!("daemon", "client connected: {}", hello.client);
    let ack = HelloAck {
        proto: PROTO_VERSION,
        server: format!("protoagentd/{}", protoagent_protocol::VERSION),
        caps: Some(
            protoagent_protocol::cap::ALL
                .iter()
                .map(|c| c.to_string())
                .collect(),
        ),
    };
    let Some(ack_frame) = encode_json(&ack, false) else {
        return (ReaderExit::Abort, read_half);
    };
    if !send_high(&high_tx, ack_frame, &cancel).await {
        return (ReaderExit::Abort, read_half);
    }

    // 2. Control phase.
    loop {
        let (binary, payload) = match rbuf.next_frame() {
            Ok(Some(f)) => f,
            Ok(None) => {
                rbuf.compact();
                match read_next(
                    &read_half,
                    &mut rbuf,
                    &mut hung_up,
                    &cancel,
                    None,
                    0,
                    &mut tmp,
                )
                .await
                {
                    ReadEvent::Data => continue,
                    ReadEvent::Closed | ReadEvent::Cancelled | ReadEvent::TimedOut => {
                        return (ReaderExit::Abort, read_half);
                    }
                }
            }
            Err(()) => return (ReaderExit::Abort, read_half),
        };
        if binary {
            return (ReaderExit::Abort, read_half);
        }

        let wire = match WireRequest::from_slice(&payload) {
            Ok(w) => w,
            Err(e) => {
                let frame = encode_response(&err(0, &e.to_string()));
                if !send_high(&high_tx, frame, &cancel).await {
                    return (ReaderExit::Abort, read_half);
                }
                continue;
            }
        };
        let req_id = wire.id;
        // Check role inline only for loop-handled streaming upgrades (pure in-memory);
        // regular RPCs check role inside `dispatch_cancellable_with_role` on the worker pool
        // so `Request::Handoff`'s `read_assignment` disk read never stalls Tokio workers.
        let action = match wire.action {
            req @ (Request::Watch | Request::WatchDelta | Request::Attach { .. }) => {
                match super::dispatch::check_role(&ctx.manager, req, &role) {
                    Ok(req) => req,
                    Err(mut resp) => {
                        resp.id = req_id;
                        if !send_high(&high_tx, encode_response(&resp), &cancel).await {
                            return (ReaderExit::Abort, read_half);
                        }
                        continue;
                    }
                }
            }
            req => req,
        };

        match action {
            Request::Watch => {
                let ok_frame = encode_response(&ServerResponse {
                    id: req_id,
                    ok: true,
                    ..Default::default()
                });
                if !send_high(&high_tx, ok_frame, &cancel).await {
                    return (ReaderExit::Abort, read_half);
                }
                drop(normal_tx);
                let pump = tokio::spawn(run_watch_pump(
                    Arc::clone(&ctx.manager),
                    high_tx,
                    cancel.clone(),
                ));
                let exit =
                    drain_until_disconnect(&read_half, &mut hung_up, &cancel, &mut tmp).await;
                cancel.cancel();
                let _ = pump.await;
                return (exit, read_half);
            }
            Request::WatchDelta => {
                let ok_frame = encode_response(&ServerResponse {
                    id: req_id,
                    ok: true,
                    ..Default::default()
                });
                if !send_high(&high_tx, ok_frame, &cancel).await {
                    return (ReaderExit::Abort, read_half);
                }
                drop(normal_tx);
                let pump = tokio::spawn(run_watch_delta_pump(
                    Arc::clone(&ctx),
                    high_tx,
                    cancel.clone(),
                ));
                let exit =
                    drain_until_disconnect(&read_half, &mut hung_up, &cancel, &mut tmp).await;
                cancel.cancel();
                let _ = pump.await;
                return (exit, read_half);
            }
            Request::Attach {
                name,
                after_off,
                feed,
                mode,
            } => {
                let session = match ctx.manager.reg.get(&name) {
                    Ok(s) => s,
                    Err(e) => {
                        let mut resp = error_response(&e);
                        resp.id = req_id;
                        if !send_high(&high_tx, encode_response(&resp), &cancel).await {
                            return (ReaderExit::Abort, read_half);
                        }
                        continue;
                    }
                };
                let hub_notify = Arc::new(Notify::new());
                let wake_fn: Arc<dyn Fn() + Send + Sync> = {
                    let n = Arc::clone(&hub_notify);
                    Arc::new(move || n.notify_one())
                };
                let job_cancel = Arc::new(AtomicBool::new(false));
                let mut cancel_guard = CancelOnDrop::new(Arc::clone(&job_cancel));
                let (reply_tx, reply_rx) = oneshot::channel();
                let job = WorkerJob::Attach(AttachJob {
                    session: Arc::clone(&session),
                    after_off,
                    feed,
                    wake: wake_fn,
                    cancel: job_cancel,
                    reply: reply_tx,
                });
                if ctx.pool.try_submit(job).is_err() {
                    cancel_guard.disarm();
                    let frame = encode_response(&err(req_id, "daemon busy, try again"));
                    if !send_high(&high_tx, frame, &cancel).await {
                        return (ReaderExit::Abort, read_half);
                    }
                    continue;
                }
                rbuf.compact();
                let Some(prepared) = await_reply_reading_socket(
                    &read_half,
                    &mut rbuf,
                    &mut hung_up,
                    &cancel,
                    reply_rx,
                    &mut tmp,
                )
                .await
                else {
                    return (ReaderExit::Abort, read_half);
                };
                cancel_guard.disarm();
                let mut sub_guard = SubGuard::new(Arc::clone(&session), prepared.sub_id);

                // Send the Attach ok ack on `normal_tx` (after dropping `high_tx`) so the ok ack
                // and every Attach preamble/live frame form one strict FIFO lane; `recv_prioritized`
                // still drains any earlier control reply on `high_rx` first.
                drop(high_tx);
                let ok_frame = encode_response(&ServerResponse {
                    id: req_id,
                    ok: true,
                    ..Default::default()
                });
                if !send_normal_cancel(&normal_tx, ok_frame, &cancel).await {
                    return (ReaderExit::Abort, read_half);
                }

                let status = session.status();
                if status != Status::Running {
                    // Emit tail + final status cleanly and drop `SubGuard` immediately.
                    drop(sub_guard);
                    let code = session.snapshot().exit_code;
                    let ok =
                        send_attach_preamble(&normal_tx, &prepared, after_off, &cancel, None).await;
                    if ok {
                        if let Some(frame) = encode_json(
                            &AttachEvent::Status {
                                status: status.as_str().into(),
                                exit_code: code,
                            },
                            true,
                        ) {
                            let _ = send_normal_cancel(&normal_tx, frame, &cancel).await;
                        }
                    }
                    return (ReaderExit::FlushWriter, read_half);
                }

                sub_guard.disarm();
                let sub_guard = SubGuard::new(Arc::clone(&session), prepared.sub_id);
                let pump = tokio::spawn(run_attach_pump(
                    prepared,
                    after_off,
                    sub_guard,
                    hub_notify,
                    normal_tx,
                    cancel.clone(),
                ));
                let exit = run_attach_input(
                    &read_half,
                    &mut AttachReadState {
                        rbuf: &mut rbuf,
                        hung_up: &mut hung_up,
                        tmp: &mut tmp,
                    },
                    &ctx.manager,
                    &session,
                    mode,
                    &cancel,
                )
                .await;
                if matches!(exit, ReaderExit::Abort) {
                    cancel.cancel();
                }
                let _ = pump.await;
                return (exit, read_half);
            }
            req => {
                let job_cancel = Arc::new(AtomicBool::new(false));
                let mut cancel_guard = CancelOnDrop::new(Arc::clone(&job_cancel));
                let (reply_tx, reply_rx) = oneshot::channel();
                let job = WorkerJob::Rpc(Box::new(RpcJob {
                    req_id,
                    req,
                    role: role.clone(),
                    cancel: job_cancel,
                    manager: Arc::clone(&ctx.manager),
                    reply: reply_tx,
                }));
                if let Err(j) = ctx.pool.try_submit(job) {
                    cancel_guard.disarm();
                    let frame = encode_response(&err(j.req_id(), "daemon busy, try again"));
                    if !send_high(&high_tx, frame, &cancel).await {
                        return (ReaderExit::Abort, read_half);
                    }
                    continue;
                }
                let Some(resp) = await_reply_reading_socket(
                    &read_half,
                    &mut rbuf,
                    &mut hung_up,
                    &cancel,
                    reply_rx,
                    &mut tmp,
                )
                .await
                else {
                    return (ReaderExit::Abort, read_half);
                };
                cancel_guard.disarm();
                if !send_high(&high_tx, encode_response(&resp), &cancel).await {
                    return (ReaderExit::Abort, read_half);
                }
            }
        }
    }
}

async fn drain_until_disconnect(
    read_half: &OwnedReadHalf,
    hung_up: &mut bool,
    cancel: &ConnCancel,
    tmp: &mut [u8],
) -> ReaderExit {
    loop {
        if *hung_up || cancel.is_cancelled() {
            return ReaderExit::Abort;
        }
        match race2(cancel.cancelled(), read_half.ready(Interest::READABLE)).await {
            Either::A(()) | Either::B(Err(_)) => return ReaderExit::Abort,
            Either::B(Ok(ready)) => {
                *hung_up |= ready.is_read_closed();
                match read_half.try_read(tmp) {
                    Ok(0) => return ReaderExit::Abort,
                    Ok(_) => continue,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        if *hung_up {
                            return ReaderExit::Abort;
                        }
                    }
                    Err(_) => return ReaderExit::Abort,
                }
            }
        }
    }
}

async fn run_watch_pump(
    manager: Arc<Manager>,
    high_tx: mpsc::Sender<OutboundFrame>,
    cancel: ConnCancel,
) {
    let mut watch_rx: watch::Receiver<u64> = manager.reg.subscribe_watch();
    let seen = manager.reg.generation();
    let initial = manager.watch_update(seen);
    let mut last: Option<Arc<[u8]>> = Some(Arc::clone(&initial));
    if !send_high(&high_tx, OutboundFrame::new(initial, false, false), &cancel).await {
        return;
    }
    let mut next_hb = Instant::now() + WATCH_HEARTBEAT;
    loop {
        let changed = watch_rx.changed();
        let hb = tokio::time::sleep_until(next_hb);
        match race2(cancel.cancelled(), race2(changed, hb)).await {
            Either::A(()) => return,
            Either::B(Either::A(Ok(()))) => {
                let cur_gen = manager.reg.generation();
                let bytes = manager.watch_update(cur_gen);
                if last.as_ref() != Some(&bytes) {
                    last = Some(Arc::clone(&bytes));
                    next_hb = Instant::now() + WATCH_HEARTBEAT;
                    if !send_high(&high_tx, OutboundFrame::new(bytes, false, false), &cancel).await
                    {
                        return;
                    }
                }
            }
            Either::B(Either::A(Err(_))) => return,
            Either::B(Either::B(())) => {
                let cur_gen = manager.reg.generation();
                let bytes = manager.watch_update(cur_gen);
                last = Some(Arc::clone(&bytes));
                next_hb = Instant::now() + WATCH_HEARTBEAT;
                if !send_high(&high_tx, OutboundFrame::new(bytes, false, false), &cancel).await {
                    return;
                }
            }
        }
    }
}

async fn run_watch_delta_pump(
    ctx: Arc<ServerCtx>,
    high_tx: mpsc::Sender<OutboundFrame>,
    cancel: ConnCancel,
) {
    let mut watch_rx: watch::Receiver<u64> = ctx.manager.reg.subscribe_watch();
    let seen = ctx.manager.reg.generation();
    let mut last = ctx.manager.watch_snapshot(seen);
    if !send_high(
        &high_tx,
        OutboundFrame::new(Arc::clone(&last.snapshot_bytes), false, false),
        &cancel,
    )
    .await
    {
        return;
    }
    let mut next_hb = Instant::now() + WATCH_HEARTBEAT;
    loop {
        let changed = watch_rx.changed();
        let hb = tokio::time::sleep_until(next_hb);
        match race2(cancel.cancelled(), race2(changed, hb)).await {
            Either::A(()) => return,
            Either::B(Either::A(Ok(()))) => {
                let _ = *watch_rx.borrow_and_update();
                let cur_gen = ctx.manager.reg.generation();
                if cur_gen <= last.gen {
                    continue;
                }
                let (snap, delta) = ctx
                    .watch_delta_cache
                    .delta_for(&ctx.manager, cur_gen, &last);
                last = snap;
                if let Some(bytes) = delta {
                    next_hb = Instant::now() + WATCH_HEARTBEAT;
                    if !send_high(&high_tx, OutboundFrame::new(bytes, false, false), &cancel).await
                    {
                        return;
                    }
                }
            }
            Either::B(Either::A(Err(_))) => return,
            Either::B(Either::B(())) => {
                next_hb = Instant::now() + WATCH_HEARTBEAT;
                if !send_high(
                    &high_tx,
                    OutboundFrame::new(Arc::clone(&ctx.ping_bytes), false, false),
                    &cancel,
                )
                .await
                {
                    return;
                }
            }
        }
    }
}

/// Streams the initial attach preamble (`Gap`, `Size`, `32 KiB` tail chunks, `TailEnd`).
/// When `live` is `Some`, every frame races `hub_notify` and checks `rx.is_lagged()` so a
/// stalled client evicted for `LAG_LIMIT` drops promptly instead of waiting for `WRITE_TIMEOUT`.
async fn send_attach_preamble(
    normal_tx: &mpsc::Sender<OutboundFrame>,
    prepared: &PreparedAttach,
    after_off: u64,
    cancel: &ConnCancel,
    live: Option<(&Notify, &HubRx)>,
) -> bool {
    let send = |frame: OutboundFrame| async {
        match live {
            Some((hub_notify, rx)) => {
                send_attach_frame(normal_tx, frame, cancel, hub_notify, rx).await
            }
            None => send_normal_cancel(normal_tx, frame, cancel).await,
        }
    };
    if prepared.replay == Replay::Gap {
        if let Some(frame) = encode_json(&AttachEvent::Gap { dropped: after_off }, false) {
            if !send(frame).await {
                return false;
            }
        }
    }
    if let Some((cols, rows)) = prepared.size {
        if let Some(frame) = encode_json(&AttachEvent::Size { cols, rows }, false) {
            if !send(frame).await {
                return false;
            }
        }
    }
    for chunk in prepared.tail.chunks(32 * 1024) {
        if !send(OutboundFrame::new(Arc::from(chunk), true, false)).await {
            return false;
        }
    }
    if let Some(frame) = encode_json(
        &AttachEvent::TailEnd {
            offset: prepared.total,
        },
        false,
    ) {
        if !send(frame).await {
            return false;
        }
    }
    true
}

async fn run_attach_pump(
    prepared: PreparedAttach,
    after_off: u64,
    _sub_guard: SubGuard,
    hub_notify: Arc<Notify>,
    normal_tx: mpsc::Sender<OutboundFrame>,
    cancel: ConnCancel,
) {
    if !send_attach_preamble(
        &normal_tx,
        &prepared,
        after_off,
        &cancel,
        Some((&hub_notify, &prepared.rx)),
    )
    .await
    {
        cancel.cancel();
        return;
    }
    let rx = prepared.rx;

    loop {
        if rx.is_lagged() || cancel.is_cancelled() {
            cancel.cancel();
            return;
        }
        let mut notified = std::pin::pin!(hub_notify.notified());
        notified.as_mut().enable();
        if rx.is_lagged() {
            cancel.cancel();
            return;
        }
        match rx.try_recv() {
            Ok(HubEvent::Status(status, exit_code)) => {
                if let Some(frame) = encode_json(&AttachEvent::Status { status, exit_code }, true) {
                    let _ = send_normal_cancel(&normal_tx, frame, &cancel).await;
                }
                // Do not call `cancel.cancel()`: let the writer flush `Status` and close cleanly.
                return;
            }
            Ok(HubEvent::Size(cols, rows)) => {
                if let Some(frame) = encode_json(&AttachEvent::Size { cols, rows }, false) {
                    if !send_attach_frame(&normal_tx, frame, &cancel, &hub_notify, &rx).await {
                        cancel.cancel();
                        return;
                    }
                }
            }
            Ok(HubEvent::Output(data)) => {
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
                    cancel.cancel();
                    return;
                }
                if !send_attach_frame(
                    &normal_tx,
                    OutboundFrame::new(frame, true, false),
                    &cancel,
                    &hub_notify,
                    &rx,
                )
                .await
                {
                    cancel.cancel();
                    return;
                }
                match ctl {
                    Some(HubEvent::Status(status, exit_code)) => {
                        if let Some(frame) =
                            encode_json(&AttachEvent::Status { status, exit_code }, true)
                        {
                            let _ = send_normal_cancel(&normal_tx, frame, &cancel).await;
                        }
                        return;
                    }
                    Some(HubEvent::Size(cols, rows)) => {
                        if let Some(frame) = encode_json(&AttachEvent::Size { cols, rows }, false) {
                            if !send_attach_frame(&normal_tx, frame, &cancel, &hub_notify, &rx)
                                .await
                            {
                                cancel.cancel();
                                return;
                            }
                        }
                    }
                    Some(HubEvent::Output(_)) | None => {}
                }
            }
            Err(TryRecvError::Disconnected) => {
                cancel.cancel();
                return;
            }
            Err(TryRecvError::Empty) => {
                if matches!(race2(cancel.cancelled(), notified).await, Either::A(())) {
                    return;
                }
            }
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

struct AttachReadState<'a> {
    rbuf: &'a mut ReaderBuf,
    hung_up: &'a mut bool,
    tmp: &'a mut [u8],
}

async fn run_attach_input(
    read_half: &OwnedReadHalf,
    io: &mut AttachReadState<'_>,
    manager: &Manager,
    session: &Session,
    mode: AttachMode,
    cancel: &ConnCancel,
) -> ReaderExit {
    let mut parked: Option<Vec<u8>> = None;
    let in_passes = mode != AttachMode::ReadOnly;

    loop {
        if cancel.is_cancelled() {
            return ReaderExit::Abort;
        }

        if let Some(data) = parked.take() {
            match attach_input(manager, session, &data) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if *io.hung_up || check_read_closed_nonblocking(read_half) {
                        return ReaderExit::Abort;
                    }
                    parked = Some(data);
                    if matches!(
                        race2(
                            cancel.cancelled(),
                            tokio::time::sleep(PARKED_RETRY_INTERVAL)
                        )
                        .await,
                        Either::A(())
                    ) {
                        return ReaderExit::Abort;
                    }
                    continue;
                }
                // The agent is gone: the hub pump still delivers its final output and status.
                Err(_) => {}
            }
        }

        let mut attach_frames = 0usize;
        let mut hit_frame_cap = false;
        while attach_frames < ATTACH_FRAMES_PASS {
            let Ok(opt) = io.rbuf.next_frame() else {
                return ReaderExit::Abort;
            };
            let Some((binary, payload)) = opt else {
                break;
            };
            attach_frames += 1;
            if mode == AttachMode::ReadOnly {
                continue;
            }
            if binary {
                match attach_input(manager, session, &payload) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        parked = Some(payload);
                        break;
                    }
                    Err(_) => {}
                }
            } else if mode == AttachMode::Interactive {
                if let Ok(ev) = serde_json::from_slice::<super::ResizeMsg>(&payload) {
                    let _ = session.resize(ev.cols, ev.rows);
                }
            }
        }
        if attach_frames == ATTACH_FRAMES_PASS && io.rbuf.has_frame() {
            hit_frame_cap = true;
        }
        io.rbuf.compact();

        if parked.is_some() {
            continue;
        }
        if hit_frame_cap {
            tokio::task::yield_now().await;
            continue;
        }
        if in_passes && io.rbuf.has_frame() {
            tokio::task::yield_now().await;
            continue;
        }

        match read_next(
            read_half,
            io.rbuf,
            io.hung_up,
            cancel,
            None,
            if in_passes { ATTACH_READ_PASS } else { 0 },
            io.tmp,
        )
        .await
        {
            ReadEvent::Data => {
                if in_passes && io.rbuf.len() >= ATTACH_READ_PASS && io.rbuf.has_frame() {
                    tokio::task::yield_now().await;
                }
            }
            ReadEvent::Closed | ReadEvent::Cancelled | ReadEvent::TimedOut => {
                return ReaderExit::Abort;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recv_prioritized_drains_high_lane_before_normal_lane() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("current_thread rt");
        rt.block_on(async {
            let (high_tx, mut high_rx) = mpsc::channel(4);
            let (normal_tx, mut normal_rx) = mpsc::channel(4);

            normal_tx
                .send(OutboundFrame::new(Arc::from(b"n1".as_slice()), true, false))
                .await
                .unwrap();
            normal_tx
                .send(OutboundFrame::new(Arc::from(b"n2".as_slice()), true, false))
                .await
                .unwrap();
            high_tx
                .send(OutboundFrame::new(
                    Arc::from(b"h1".as_slice()),
                    false,
                    false,
                ))
                .await
                .unwrap();
            high_tx
                .send(OutboundFrame::new(
                    Arc::from(b"h2".as_slice()),
                    false,
                    false,
                ))
                .await
                .unwrap();

            let mut order = Vec::new();
            let mut stashed_normal = None;
            drop(high_tx);
            drop(normal_tx);
            while let Some(frame) =
                recv_prioritized(&mut high_rx, &mut normal_rx, &mut stashed_normal).await
            {
                order.push(String::from_utf8(frame.payload.to_vec()).unwrap());
            }
            assert_eq!(order, vec!["h1", "h2", "n1", "n2"]);
        });
    }

    #[test]
    fn recv_prioritized_never_inverts_high_before_normal_under_multithread_contention() {
        const ITERS: usize = 50_000;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .expect("multi_thread rt");
        rt.block_on(async {
            for iter in 0..ITERS {
                let (high_tx, mut high_rx) = mpsc::channel(4);
                let (normal_tx, mut normal_rx) = mpsc::channel(4);
                let producer = tokio::spawn(async move {
                    high_tx
                        .send(OutboundFrame::new(
                            Arc::from(b"ok".as_slice()),
                            false,
                            false,
                        ))
                        .await
                        .unwrap();
                    normal_tx
                        .send(OutboundFrame::new(
                            Arc::from(b"data".as_slice()),
                            true,
                            false,
                        ))
                        .await
                        .unwrap();
                });
                let mut stashed_normal = None;
                let first = recv_prioritized(&mut high_rx, &mut normal_rx, &mut stashed_normal)
                    .await
                    .expect("first frame");
                let second = recv_prioritized(&mut high_rx, &mut normal_rx, &mut stashed_normal)
                    .await
                    .expect("second frame");
                producer.await.unwrap();
                assert_eq!(
                    &*first.payload, b"ok",
                    "normal frame overtook high frame on iteration {iter}"
                );
                assert_eq!(&*second.payload, b"data");
            }
        });
    }

    #[test]
    fn watch_delta_cache_keys_by_snapshot_identity_and_never_regresses_gen() {
        let dir = std::env::temp_dir().join(format!("pa-wdc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let manager = Manager::new(dir.clone(), std::process::id() as i32);

        let info = protoagent_protocol::SessionInfo {
            name: "foo".into(),
            status: Status::Running,
            ..Default::default()
        };
        let make_snap = |id: u64, gen: u64, sessions: Vec<protoagent_protocol::SessionInfo>| {
            Arc::new(WatchSnapshot {
                id,
                gen,
                sessions: Arc::new(sessions),
                projects_gen: gen,
                health_rev: gen,
                machine_rev: gen,
                github_rev: 1,
                linear_rev: 1,
                snapshot_bytes: Arc::from(b"{}".as_slice()),
            })
        };

        // Two distinct snapshots share gen=1 (simulating concurrent watch_snapshot callers
        // racing across a registry update), while gen=2 already contains "foo".
        let s1_empty = make_snap(10, 1, vec![]);
        let s1_foo = make_snap(11, 1, vec![info.clone()]);
        let session = Arc::new(Session::new(
            "foo",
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
            .insert("foo".into(), session);
        manager.reg.notify();
        let g2 = manager.reg.generation();
        assert!(g2 >= 1);

        let cache = WatchDeltaCache::default();
        // Seed `cache` with `cur_gen = g2` by computing against `s1_foo` first:
        // diff(s1_foo -> s2_foo) has no session change (only revisions changed if g2 != 1),
        // or specifically match revisions so `computed` is `None`.
        let s2_foo = make_snap(12, 2, vec![manager.list()[0].clone()]);
        {
            let mut guard = cache.inner.lock().unwrap();
            guard.snap = Some(Arc::clone(&s2_foo));
            guard.deltas.clear();
        }
        let s1_foo_same_rev = Arc::new(WatchSnapshot {
            id: s1_foo.id,
            gen: s1_foo.gen,
            sessions: Arc::clone(&s2_foo.sessions),
            projects_gen: s2_foo.projects_gen,
            health_rev: s2_foo.health_rev,
            machine_rev: s2_foo.machine_rev,
            github_rev: s2_foo.github_rev,
            linear_rev: s2_foo.linear_rev,
            snapshot_bytes: Arc::clone(&s1_foo.snapshot_bytes),
        });
        let (_, late_delta) = cache.delta_for(&manager, 2, &s1_foo_same_rev);
        assert!(
            late_delta.is_none(),
            "s1_foo_same_rev -> s2_foo should cache None for id=11"
        );

        // Client holding s1_empty (same gen=1, different id=10) must NOT hit id=11's None cache.
        let (got_snap, client_delta) = cache.delta_for(&manager, 2, &s1_empty);
        assert_eq!(got_snap.id, s2_foo.id);
        let bytes = client_delta.expect("s1_empty must receive Delta containing foo");
        let frame: WatchDeltaFrame = serde_json::from_slice(&bytes).expect("decode delta");
        match frame {
            WatchDeltaFrame::Delta { changed, .. } => {
                assert!(
                    changed.iter().any(|s| s.name == "foo"),
                    "missing foo in delta: {changed:?}"
                );
            }
            other => panic!("expected Delta, got {other:?}"),
        }

        // Calling delta_for with an older cur_gen=1 must never overwrite cached cur_gen=2 backwards.
        let (mono_snap, _) = cache.delta_for(&manager, 1, &s1_empty);
        assert_eq!(mono_snap.id, s2_foo.id);
        assert_eq!(mono_snap.gen, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
