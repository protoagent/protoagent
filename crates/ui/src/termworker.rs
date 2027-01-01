//! Terminal worker: one thread per open pane — attach to the daemon session, output into
//! `TermShared`, input and resizes to the PTY, reconnect by cursor, synchronized-output
//! deadlines. Kept apart from the app's state machine in `main.rs`.

use crate::app::ensure_unless_failed;
use crate::app::FleetMsg;
use crate::{Daemon, Msg, PaneMsg, SessionKey, TermMsg};
use protoagent_protocol::client::{AttachEvent, AttachStream};
use protoagent_protocol::SessionInfo;
use protoagent_ui_lib::termw::{self, TermShared};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub enum TermCmd {
    Input(Vec<u8>),
    /// A whole message (a feed's stream-json line), unlike `Input`'s keys never dropped: the
    /// worker holds it until a live attach takes it, resuming an exited session for it.
    Send(Vec<u8>),
    /// Wake the worker: `pending_pty` (resize) is set.
    Wake,
    /// The node's session push says this session runs again: an exited pane reattaches.
    Recheck,
}

/// Command channels into the workers of the open terminals: session → sender.
/// The value carries the worker's id: a pane reopened on the same session puts its own sender
/// here before the old worker has exited, and that one must not remove it.
type CmdMap = HashMap<SessionKey, (u64, crossbeam_channel::Sender<TermCmd>)>;
static CMD_TX: Mutex<Option<CmdMap>> = Mutex::new(None);

/// Drops the command channel of worker `id` of `session`, if it is still the registered one.
fn unregister(map: &mut Option<CmdMap>, session: &SessionKey, id: u64) {
    if let Some(m) = map.as_mut() {
        if m.get(session).is_some_and(|(w, _)| *w == id) {
            m.remove(session);
        }
    }
}

/// Sessions running in `new` that were not running in `old`: an exited pane of theirs reattaches.
pub fn newly_running(old: &[SessionInfo], new: &[SessionInfo]) -> Vec<String> {
    use protoagent_protocol::Status::Running;
    let was = |name: &str| old.iter().any(|i| i.name == name && i.status == Running);
    (new.iter())
        .filter(|i| i.status == Running && !was(&i.name))
        .map(|i| i.name.clone())
        .collect()
}

pub fn term_cmd(session: &SessionKey, cmd: TermCmd) {
    // a node's tunnel is down: typing is dropped, not buffered for a screen that will have
    // changed by the time it is back (FLEET-DESIGN decision 2; the pane's hold card says so)
    if matches!(cmd, TermCmd::Input(_)) && !crate::daemon::reachable(&session.node) {
        debug(|| format!("term_cmd {}: node down, input dropped", session.id));
        return;
    }
    let map = CMD_TX.lock().unwrap();
    let tx = map.as_ref().and_then(|m| m.get(session)).map(|(_, tx)| tx);
    debug(|| {
        format!(
            "term_cmd {}: worker={} {}",
            session.id,
            tx.is_some(),
            cmd_label(&cmd)
        )
    });
    if let Some(tx) = tx {
        if matches!(cmd, TermCmd::Input(_)) {
            termw::prof::key();
        }
        let _ = tx.send(cmd);
    }
}

/// PROTOAGENT_UI_DEBUG=1: input traces to stderr. The flag is read once, and `msg` is
/// built only when it is on: callers format on every key and every paste.
pub fn debug(msg: impl FnOnce() -> String) {
    if debug_on() {
        eprintln!("[ui] {}", msg());
    }
}

/// PROTOAGENT_UI_DEBUG is set (read once).
pub fn debug_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PROTOAGENT_UI_DEBUG").is_some())
}

/// A command for the trace: an input's size, not a Debug dump of its bytes.
fn cmd_label(cmd: &TermCmd) -> String {
    match cmd {
        TermCmd::Input(b) => format!("Input({} B)", b.len()),
        TermCmd::Send(b) => format!("Send({} B)", b.len()),
        c => format!("{c:?}"),
    }
}

/// Terminal connection status (shown in the screen header).
#[derive(Debug, Clone, PartialEq)]
pub enum Conn {
    Connecting,
    Connected,
    Exited { status: String, code: i32 },
    Lost,
}

/// Terminal subscription data: iced tells subscriptions apart by the data hash, so only the
/// session is hashed (pane closed → subscription dropped → worker exits).
pub struct TermSub {
    key: SessionKey,
    path: String,
    shared: Arc<Mutex<TermShared>>,
    daemon: Daemon,
}

impl std::hash::Hash for TermSub {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        ("term", &self.key).hash(h);
    }
}

/// `OpenTerminal` starts its ensure beside this worker, so a new session may not be in the
/// daemon yet. Not found means deleted only for a session seen before, or after this long.
const ENSURE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A key resumes a stopped session; a failed one restarts only by the explicit Restart.
pub(crate) fn key_resumes(status: &str) -> bool {
    status != protoagent_protocol::Status::Failed.as_str()
}

fn session_gone(attached: bool, waited: std::time::Duration) -> bool {
    attached || waited >= ENSURE_WAIT
}

/// Pause before the next attempt after a lost or refused connection.
const RECONNECT: std::time::Duration = std::time::Duration::from_millis(1500);

// Wake the UI at most once per FRAME (~60 window rebuilds/sec under heavy output, not per chunk);
// the first chunk after idle (key echo) is sent immediately.
const FRAME: std::time::Duration = crate::app::term::feed_strategy::ACP_COALESCE_INTERVAL;

/// Idle wait of a worker with nothing to do. A closed pane wakes it at once: the
/// subscription's `Unregister` guard drops the command sender.
const IDLE: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a hidden grid pane stays attached before dropping its VT grid and socket.
const IDLE_DETACH: std::time::Duration = std::time::Duration::from_secs(300);

/// A redraw is queued: set by the first worker that sends `TermMsg::Output`, cleared by the
/// next `update` (each update is followed by a view, which draws every pane's current state).
/// Panes printing at once then wake the UI once per frame, not once per pane.
/// Holds when it was raised (ms since `EPOCH`, + 1), 0 = clear.
#[cfg(not(test))]
static REDRAW: AtomicU64 = AtomicU64::new(0);

#[cfg(not(test))]
fn redraw_flag() -> &'static AtomicU64 {
    &REDRAW
}

/// Each test thread has its own flag: the tests run in parallel, and one that raised or cleared
/// a shared flag failed the others.
#[cfg(test)]
fn redraw_flag() -> &'static AtomicU64 {
    thread_local! {
        static FLAG: &'static AtomicU64 = Box::leak(Box::new(AtomicU64::new(0)));
    }
    FLAG.with(|f| *f)
}

/// A queued redraw older than this is taken as lost (its pane closed with the message in
/// flight): the next pane sends its own instead of waiting for an unrelated message.
const REDRAW_LOST_MS: u64 = 50;

fn now_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
        + 1
}

/// Called on redraw/frame paths: the view after it draws what the workers fed so far.
pub fn redraw_queued_done() {
    redraw_flag().store(0, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn redraw_is_queued() -> bool {
    redraw_flag().load(Ordering::Relaxed) != 0
}

#[cfg(test)]
pub(crate) fn queue_redraw_for_test() {
    redraw_flag().store(now_ms(), Ordering::Relaxed);
}

/// Bounded capacity of each terminal worker's UI message channel.
const WORKER_CHAN_CAP: usize = 64;

/// Bounded sender from a terminal worker thread to the iced subscription stream.
///
/// Coalesces [`TermMsg::Output`] to at most one queued notification per worker via
/// `output_pending` (cleared when the forwarder receives the message), so output bursts can
/// never fill the channel or starve lifecycle/control messages. Control and lifecycle messages
/// use [`Self::send_control`] so they are never dropped while the subscription is alive.
#[derive(Clone)]
struct WorkerTx {
    tx: tokio::sync::mpsc::Sender<Msg>,
    output_pending: Arc<AtomicBool>,
}

impl WorkerTx {
    fn new(tx: tokio::sync::mpsc::Sender<Msg>) -> Self {
        Self {
            tx,
            output_pending: Arc::new(AtomicBool::new(false)),
        }
    }

    fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// Sends a lifecycle/control message without dropping it. Returns `false` if closed.
    fn send_control(&self, msg: Msg) -> bool {
        self.tx.blocking_send(msg).is_ok()
    }

    /// Clears this worker's pending-output flag when the forwarder dequeues an `Output`.
    #[cfg(test)]
    fn mark_output_received(&self) {
        self.output_pending.store(false, Ordering::Release);
    }
}

/// Sends `Output` unless this worker already has one queued or another pane's redraw is queued
/// (and not lost). Never blocks the sender and never fails loudly on a full/closed channel.
fn send_output(tx: &WorkerTx, key: &SessionKey) -> bool {
    if tx.output_pending.load(Ordering::Acquire) {
        return false;
    }
    let (now, raised) = (now_ms(), redraw_flag().load(Ordering::Relaxed));
    let free = raised == 0 || now.saturating_sub(raised) > REDRAW_LOST_MS;
    if !free {
        return false;
    }
    if tx
        .output_pending
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    if redraw_flag()
        .compare_exchange(raised, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        tx.output_pending.store(false, Ordering::Release);
        return false;
    }
    match tx.tx.try_send(Msg::Term(TermMsg::Output(key.clone()))) {
        Ok(()) => true,
        Err(tokio::sync::mpsc::error::TrySendError::Full(_))
        | Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
            tx.output_pending.store(false, Ordering::Release);
            let _ =
                redraw_flag().compare_exchange(now, raised, Ordering::Relaxed, Ordering::Relaxed);
            false
        }
    }
}

/// Forwards messages from a worker's bounded channel to the iced subscription sink, clearing
/// `output_pending` before forwarding each `Output` so bursts coalesce without missed redraws.
async fn forward_worker_msgs(
    mut rx: tokio::sync::mpsc::Receiver<Msg>,
    output_pending: Arc<AtomicBool>,
    mut out: iced::futures::channel::mpsc::Sender<Msg>,
) {
    use iced::futures::SinkExt;
    while let Some(msg) = rx.recv().await {
        if matches!(msg, Msg::Term(TermMsg::Output(_))) {
            output_pending.store(false, Ordering::Release);
        }
        if out.send(msg).await.is_err() {
            return;
        }
    }
}

/// Phases of a pane's worker. Each phase function returns the next one; `worker_loop`
/// dispatches them.
enum Phase {
    /// Connect, ensure the session after a key, attach by cursor.
    Attach,
    /// Attached: output into `TermShared`, input and resizes to the PTY. The instant is
    /// when the attach started (restore profiling).
    Stream(AttachStream, std::time::Instant),
    /// Wait, then attach again.
    Backoff(std::time::Duration),
    /// The agent exited with this status: wait for a key or an outside restart.
    Exited(String),
    /// Hidden grid pane detached after [`IDLE_DETACH`]: sleep until visible again or input arrives.
    Dormant,
    /// The session was deleted: close the pane.
    Gone,
    /// The subscription or the command channel is closed.
    Done,
}

/// A failed attach: a session not found is gone, or still starting (see `session_gone`);
/// any other error retries after `RECONNECT`.
fn attach_failed(not_found: bool, attached: bool, waited: std::time::Duration) -> Phase {
    match not_found {
        // Session was deleted (via CLI or another window) — close the pane.
        true if session_gone(attached, waited) => Phase::Gone,
        true => Phase::Backoff(std::time::Duration::from_millis(100)),
        false => Phase::Backoff(RECONNECT),
    }
}

/// After the agent exited only a key (not a resize wake) resumes it, and never a failed one.
fn resumes_after_exit(cmd: &TermCmd, status: &str) -> bool {
    matches!(cmd, TermCmd::Input(_) | TermCmd::Send(_)) && key_resumes(status)
}

/// How long the stream phase sleeps: until the pending frame is due, else `IDLE` (a closed
/// pane disconnects the command channel and wakes it); never past a synchronized-output deadline,
/// nor a frame while the daemon has yet to take some input (`unsent`).
fn stream_wait(
    frame_left: Option<std::time::Duration>,
    until_sync: Option<std::time::Duration>,
    unsent: bool,
) -> std::time::Duration {
    let wait = frame_left.unwrap_or(if unsent { FRAME } else { IDLE });
    until_sync.map_or(wait, |t| wait.min(t))
}

/// Worker state that outlives a single connection.
struct Worker {
    daemon: Daemon,
    key: SessionKey,
    workdir: String,
    shared: Arc<Mutex<TermShared>>,
    cmd_rx: crossbeam_channel::Receiver<TermCmd>,
    tx: WorkerTx,
    /// Log offset to reattach after.
    cursor: u64,
    /// A key was typed: the next attach ensures the session first.
    restart_ok: bool,
    /// An attach succeeded once: not found now means deleted.
    attached: bool,
    /// The connection was lost after an attach: the next one is a restore (fleet toast).
    lost: bool,
    /// Restoring after a loss: the cursor it resumes from, and whether a Gap came.
    restoring: Option<(u64, bool)>,
    opened: std::time::Instant,
    /// `TermCmd::Send` bytes not yet taken by a live attach, in order.
    outbox: Vec<u8>,
    /// Edge-trigger guard so repeated reconnect backoffs while a node is offline do not emit
    /// redundant `Conn::Lost` messages (and full-window redraws) every 1.5 s.
    conn_lost_sent: bool,
}

/// Pre-parses and syntax-highlights any uncached visible `Item::Text` entries outside
/// `feed.lock()` so `views::feed::feed_pane` hits the cache on the UI thread instead of running
/// `syntect` synchronously during `view()`.
fn prewarm_feed_md(shared: &Mutex<TermShared>) {
    let feed = {
        let s = shared.lock().unwrap();
        let mut hidden_rev = 0u64;
        if s.feed_view == Some(false)
            || !crate::app::term::feed_strategy::AcpFeedStrategy::should_rebuild_on_update(
                s.visible,
                &mut hidden_rev,
            )
        {
            return;
        }
        Arc::clone(&s.feed)
    };
    let (gen, skip, visible, md_misses) = {
        let mut f = feed.lock().unwrap();
        let is_acp = f.feed().capabilities.is_some();
        let (skip, visible) = f.visible_items(termw::FEED_CACHE_WINDOW);
        let gen = f.gen();
        let md_misses: Vec<usize> = {
            let mut misses: Vec<usize> = visible
                .iter()
                .enumerate()
                .filter_map(|(offset, it)| {
                    let idx = skip + offset;
                    (matches!(it, protoagent_core::feed::Item::Text { .. })
                        && !f.md.contains_key(&idx))
                    .then_some(idx)
                })
                .collect();
            if is_acp {
                if let Some(active) =
                    crate::app::term::feed_strategy::AcpFeedStrategy::active_markdown_target(
                        &visible,
                    )
                    .map(|offset| skip + offset)
                {
                    if let Some(pos) = misses.iter().position(|&idx| idx == active) {
                        misses.swap(0, pos);
                    }
                }
            }
            misses
        };
        (gen, skip, visible, md_misses)
    };
    if md_misses.is_empty() {
        return;
    }
    let parsed: Vec<(usize, Arc<termw::CachedMd>)> = md_misses
        .into_iter()
        .filter_map(|idx| {
            let protoagent_core::feed::Item::Text { text, .. } = visible.get(idx - skip)? else {
                return None;
            };
            let md = Arc::new(termw::CachedMd::parse_with(
                text,
                crate::views::feed::code_block_spans,
            ));
            Some((idx, md))
        })
        .collect();
    if parsed.is_empty() {
        return;
    }
    let mut f = feed.lock().unwrap();
    if f.gen() == gen {
        let min_idx = f
            .feed()
            .items
            .len()
            .saturating_sub(termw::FEED_CACHE_WINDOW);
        for (idx, md) in parsed {
            if idx >= min_idx {
                f.md.entry(idx).or_insert(md);
            }
        }
    }
}

/// A Gap: the full tail follows, so the screen is reset right away, before the next feed;
/// the pane's own state (size, focus, visibility, pending resize) stays.
fn on_gap(restoring: &mut Option<(u64, bool)>, shared: &Mutex<TermShared>) {
    if let Some((_, gap)) = restoring {
        *gap = true;
    }
    shared.lock().unwrap().reset();
}

/// Worker thread: attach to the daemon session, output → UI, input/resize → PTY, reconnect by cursor.
fn worker_loop(
    daemon: Daemon,
    key: SessionKey,
    workdir: String,
    shared: Arc<Mutex<TermShared>>,
    cmd_rx: crossbeam_channel::Receiver<TermCmd>,
    tx: WorkerTx,
) {
    let mut w = Worker {
        daemon,
        key,
        workdir,
        shared,
        cmd_rx,
        tx,
        cursor: 0,
        restart_ok: false,
        attached: false,
        lost: false,
        restoring: None,
        opened: std::time::Instant::now(),
        outbox: Vec::new(),
        conn_lost_sent: false,
    };
    let mut phase = Phase::Attach;
    loop {
        phase = match phase {
            // Subscription dropped (left the screen or opened another session) → tx closed → exit.
            Phase::Attach if w.tx.is_closed() => return,
            Phase::Attach => w.attach(),
            Phase::Stream(stream, t_attach) => w.stream(stream, t_attach),
            Phase::Backoff(pause) => w.backoff(pause),
            Phase::Exited(status) => w.exited(&status),
            Phase::Dormant => w.dormant(),
            Phase::Gone => {
                let _ =
                    w.tx.send_control(Msg::Pane(PaneMsg::Close(Some(w.key.clone()))));
                return;
            }
            Phase::Done => return,
        };
    }
}

impl Worker {
    fn backoff(&mut self, pause: std::time::Duration) -> Phase {
        let deadline = std::time::Instant::now() + pause;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Phase::Attach;
            }
            match self.cmd_rx.recv_timeout(left) {
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return Phase::Done,
                Ok(TermCmd::Recheck) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    return Phase::Attach;
                }
                // Never drop `TermCmd::Send` (e.g. a feed message queued during a brief local
                // daemon restart): hold it in `outbox` for the next live attach.
                Ok(TermCmd::Send(bytes)) => self.outbox.extend_from_slice(&bytes),
                // Drop stray PTY keys while disconnected (FLEET-DESIGN decision 2) and ignore
                // `Wake` (resize) so dragging a window edge does not hammer `attach()`.
                Ok(TermCmd::Input(_) | TermCmd::Wake) => {}
            }
        }
    }

    fn attach(&mut self) -> Phase {
        let c = self.daemon.connect();
        if let Err(e) = &c {
            debug(|| format!("{}: connect: {e:#}", self.key.id));
        }
        let Ok(conn) = c else {
            self.lost = self.attached;
            if !std::mem::replace(&mut self.conn_lost_sent, true) {
                let _ = self
                    .tx
                    .send_control(Msg::Term(TermMsg::Conn(self.key.clone(), Conn::Lost)));
            }
            return Phase::Backoff(RECONNECT);
        };
        if self.restart_ok {
            match ensure_unless_failed(&self.daemon, &self.workdir, &self.key.id) {
                Ok(()) => self.clear_resume_err(),
                Err(e) => {
                    self.restart_ok = false;
                    let _ = self.tx.send_control(Msg::Term(TermMsg::ResumeErr(
                        self.key.clone(),
                        Some(format!("{e:#}")),
                    )));
                }
            }
        }
        let t_attach = std::time::Instant::now();
        match conn.attach_with(&self.key.id, self.cursor, true) {
            Ok(stream) => {
                // back after a drop: once the tail is in, a toast says the screen is whole
                self.conn_lost_sent = false;
                self.restoring = std::mem::take(&mut self.lost).then_some((self.cursor, false));
                debug(|| format!("{}: attached, restoring {:?}", self.key.id, self.restoring));
                self.attached = true;
                Phase::Stream(stream, t_attach)
            }
            Err(e) => {
                debug(|| format!("{}: attach: {e:#}", self.key.id));
                attach_failed(
                    protoagent_protocol::is_not_found(&e),
                    self.attached,
                    self.opened.elapsed(),
                )
            }
        }
    }

    fn stream(&mut self, mut stream: AttachStream, t_attach: std::time::Instant) -> Phase {
        let (key, shared, tx) = (&self.key, &self.shared, &self.tx);
        // Adopt the daemon's initial `AttachEvent::Size` instead of pushing this pane's size
        // unconditionally on every fresh attach or reconnect; focus/input/layout resizes still
        // flow via `pending_pty` and `reclaim()`.
        let mut fed = 0usize;
        // past TailEnd (and no Gap since): a replayed OSC 52 is an old copy and must not overwrite the clipboard
        let mut live = false;
        let mut dirty = false;
        let mut last_sent = std::time::Instant::now() - FRAME;
        let mut out = Vec::new();
        // bytes of the outbox given to this stream but maybe not taken by the daemon yet
        let mut handed = 0;
        let mut hidden_since: Option<std::time::Instant> = None;
        let next = loop {
            loop {
                match self.cmd_rx.try_recv() {
                    Ok(TermCmd::Input(d)) => {
                        self.restart_ok = true;
                        // another client's size is on the PTY: the pane typed into takes it back
                        if let Some((c, r)) = shared.lock().unwrap().take_reclaim() {
                            let _ = stream.send_resize(c, r);
                        }
                        let _ = stream.send_input(&d);
                    }
                    Ok(TermCmd::Send(d)) => {
                        self.restart_ok = true;
                        self.outbox.extend_from_slice(&d);
                    }
                    // attached: the session runs, a push saying so has nothing to add
                    Ok(TermCmd::Wake | TermCmd::Recheck) => {}
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    // Otherwise wait_ready would return immediately, causing a busy loop.
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return Phase::Done,
                }
            }
            // a stream lost before the daemon took the outbox leaves it: the reattach sends it
            if handed == 0 && !self.outbox.is_empty() {
                handed = self.outbox.len();
                let _ = stream.send_input(&self.outbox);
            }
            if !stream.has_unsent() {
                self.outbox.drain(..std::mem::take(&mut handed));
            }
            if let Some((c, r)) = shared.lock().unwrap().pending_pty.take() {
                let _ = stream.send_resize(c, r);
            }
            // Batch all queued output into one message: one redraw instead of N.
            out.clear();
            let r = stream.pump_with(|data| out.extend_from_slice(data));
            // Parse here rather than on the UI thread so megabyte log replays don't freeze the window;
            // feed in chunks so rendering doesn't wait on the lock for the whole replay.
            if !out.is_empty() {
                fed += out.len();
                termw::feed_chunks(shared, &out);
                prewarm_feed_md(shared);
                dirty = true;
                let clip = shared.lock().unwrap().take_clipboard();
                if let (true, Some(text)) = (live, clip) {
                    let _ = tx.send_control(Msg::Term(TermMsg::Clipboard(text)));
                }
            }
            match r {
                Ok(Some(AttachEvent::TailEnd { offset })) => {
                    live = true;
                    if termw::prof::on() {
                        eprintln!(
                            "[restore] {}: tail_end {:.0}ms after start, attach→tail {:.0}ms, {}KB",
                            key.id,
                            termw::prof::since_start().as_secs_f64() * 1e3,
                            t_attach.elapsed().as_secs_f64() * 1e3,
                            fed / 1024
                        );
                    }
                    let _ = tx.send_control(Msg::Term(TermMsg::Conn(key.clone(), Conn::Connected)));
                    let _ = tx.send_control(Msg::Term(TermMsg::TailEnd(key.clone())));
                    if let Some((from, gap)) = self.restoring.take() {
                        // a Gap: the output between the old cursor and now is not replayed
                        let skipped = if gap { offset.saturating_sub(from) } else { 0 };
                        debug(|| format!("{}: restored, {skipped} bytes skipped", key.id));
                        let _ =
                            tx.send_control(Msg::Fleet(FleetMsg::Restored(key.clone(), skipped)));
                    }
                }
                Ok(Some(AttachEvent::Size { cols, rows })) => {
                    shared.lock().unwrap().set_pty(cols, rows);
                    dirty = true;
                }
                Ok(Some(AttachEvent::Gap { .. })) => {
                    // the tail is replayed again: its OSC 52 writes are old copies
                    live = false;
                    on_gap(&mut self.restoring, shared);
                }
                Ok(Some(AttachEvent::Status { status, exit_code })) => {
                    let _ = tx.send_control(Msg::Term(TermMsg::Conn(
                        key.clone(),
                        Conn::Exited {
                            status: status.clone(),
                            code: exit_code,
                        },
                    )));
                    break Phase::Exited(status);
                }
                Ok(None) => {}
                Err(_) => {
                    self.lost = true;
                    debug(|| format!("{}: attach stream lost", key.id));
                    let _ = tx.send_control(Msg::Term(TermMsg::Conn(key.clone(), Conn::Lost)));
                    break Phase::Backoff(RECONNECT);
                }
            }
            if tx.is_closed() {
                return Phase::Done;
            }
            // one lock per wake for what the frame and the sleep need
            let (visible, feed_view, deadline) = {
                let mut s = shared.lock().unwrap();
                // a synchronized update without its ESU is shown at the deadline
                if s.expire_sync() {
                    dirty = true;
                }
                (s.visible, s.feed_view, s.sync_deadline())
            };
            if dirty && last_sent.elapsed() >= FRAME {
                // Hidden pane: contents are already in TermShared and will render when shown.
                if visible {
                    send_output(tx, key);
                }
                dirty = false;
                last_sent = std::time::Instant::now();
            }
            if live
                && !visible
                && !stream.has_unsent()
                && self.outbox.is_empty()
                && feed_view == Some(false)
            {
                let since = *hidden_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() >= IDLE_DETACH {
                    shared.lock().unwrap().drop_term_for_idle();
                    self.cursor = 0;
                    drop(stream);
                    return Phase::Dormant;
                }
            } else {
                hidden_since = None;
            }
            // Sleep until input or output without polling; timeout detects subscription close.
            let frame_left = dirty.then(|| FRAME.saturating_sub(last_sent.elapsed()));
            let until_sync =
                deadline.map(|t| t.saturating_duration_since(std::time::Instant::now()));
            let mut wait = stream_wait(frame_left, until_sync, stream.has_unsent());
            if let Some(left) = hidden_since.map(|t| IDLE_DETACH.saturating_sub(t.elapsed())) {
                wait = wait.min(left);
            }
            stream.wait_ready(&self.cmd_rx, wait);
        };
        if dirty {
            send_output(tx, key);
        }
        self.cursor = stream.cursor;
        next
    }

    /// Hidden grid pane detached after [`IDLE_DETACH`]: sleep without a socket or VT grid
    /// until the pane becomes visible again or receives input/a message.
    fn dormant(&mut self) -> Phase {
        loop {
            if self.tx.is_closed() {
                return Phase::Done;
            }
            match self.cmd_rx.recv() {
                Ok(TermCmd::Input(d)) => {
                    self.outbox.extend_from_slice(&d);
                    self.restart_ok = true;
                    return Phase::Attach;
                }
                Ok(TermCmd::Send(d)) => {
                    self.outbox.extend_from_slice(&d);
                    self.restart_ok = true;
                    return Phase::Attach;
                }
                Ok(TermCmd::Recheck | TermCmd::Wake) => {
                    if self.shared.lock().unwrap().visible {
                        return Phase::Attach;
                    }
                }
                Err(_) => return Phase::Done,
            }
        }
    }

    /// Clears any displayed resume error in the UI.
    fn clear_resume_err(&self) {
        let _ = self
            .tx
            .send_control(Msg::Term(TermMsg::ResumeErr(self.key.clone(), None)));
    }

    /// The agent exited: a key resumes it unless it failed; an outside Restart makes it
    /// running again.
    fn exited(&mut self, status: &str) -> Phase {
        let daemon = self.daemon.clone();
        let id = self.key.id.clone();
        self.exited_with(status, IDLE, || is_running(&daemon, &id))
    }

    fn exited_with<F>(
        &mut self,
        status: &str,
        poll: std::time::Duration,
        mut check_running: F,
    ) -> Phase
    where
        F: FnMut() -> bool,
    {
        // a push that came while still streaming, or one that merged Running→Stopped→Running
        if check_running() {
            self.clear_resume_err();
            return Phase::Attach;
        }
        loop {
            // the app sends Recheck on the node's session push (`newly_running`); the poll
            // every `IDLE` is the fallback for a node whose watch is down; a closed pane
            // disconnects the channel
            match self.cmd_rx.recv_timeout(poll) {
                Ok(TermCmd::Wake) => {
                    // a resize while exited: the next attach sends the size, and the view stops
                    // waking us on every layout
                    self.shared.lock().unwrap().pending_pty = None;
                }
                Ok(TermCmd::Recheck) => {
                    if check_running() {
                        self.clear_resume_err();
                        return Phase::Attach;
                    }
                }
                Ok(cmd) => {
                    let resumes = resumes_after_exit(&cmd, status);
                    // a message waits for the next run, even of a failed session (its Restart)
                    if let TermCmd::Send(d) = cmd {
                        self.outbox.extend_from_slice(&d);
                    }
                    if !resumes {
                        continue;
                    }
                    self.restart_ok = true;
                    let _ = self
                        .tx
                        .send_control(Msg::Term(TermMsg::Conn(self.key.clone(), Conn::Connecting)));
                    return Phase::Attach;
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if self.tx.is_closed() {
                        return Phase::Done;
                    }
                    if check_running() {
                        self.clear_resume_err();
                        return Phase::Attach;
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return Phase::Done,
            }
        }
    }
}

fn is_running(daemon: &Daemon, id: &str) -> bool {
    daemon
        .with_conn_retry(|c| c.list())
        .map(|l| {
            l.iter()
                .any(|i| i.name == id && i.status == protoagent_protocol::Status::Running)
        })
        .unwrap_or(false)
}

/// Subscription that runs the worker of one pane; dropped by iced when the pane closes,
/// which closes the channel and ends the worker.
pub fn subscription(t: &crate::TermScreen) -> iced::Subscription<Msg> {
    let (key, path) = (t.session.clone(), t.project.path.clone());
    let shared = Arc::clone(&t.shared);
    let daemon = Daemon::for_node(&key.node);
    let sub = TermSub {
        key,
        path,
        shared,
        daemon,
    };
    iced::Subscription::run_with(sub, |d: &TermSub| {
        let (key, path, shared) = (d.key.clone(), d.path.clone(), Arc::clone(&d.shared));
        let daemon = d.daemon.clone();
        iced::stream::channel(
            WORKER_CHAN_CAP,
            move |out: iced::futures::channel::mpsc::Sender<Msg>| async move {
                let (tx, rx) = tokio::sync::mpsc::channel::<Msg>(WORKER_CHAN_CAP);
                let worker_tx = WorkerTx::new(tx);
                let output_pending = Arc::clone(&worker_tx.output_pending);
                let (ctx, crx) = crossbeam_channel::unbounded();
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                CMD_TX
                    .lock()
                    .unwrap()
                    .get_or_insert_with(HashMap::new)
                    .insert(key.clone(), (id, ctx));
                // iced drops this future when the pane closes: the sender goes, the worker's
                // wait returns Disconnected instead of sleeping out its timeout
                let _guard = Unregister(key.clone(), id);
                std::thread::spawn(move || {
                    worker_loop(daemon, key.clone(), path, shared, crx, worker_tx);
                    unregister(&mut CMD_TX.lock().unwrap(), &key, id);
                });
                forward_worker_msgs(rx, output_pending, out).await;
            },
        )
    })
}

/// Removes worker `id`'s command sender from `CMD_TX` on drop.
struct Unregister(SessionKey, u64);

impl Drop for Unregister {
    fn drop(&mut self) {
        unregister(&mut CMD_TX.lock().unwrap(), &self.0, self.1);
    }
}

#[cfg(test)]
#[path = "termworker_tests.rs"]
mod tests;

#[cfg(test)]
mod prewarm_tests {
    use super::*;

    #[test]
    fn prewarm_feed_md_caches_visible_text_and_skips_grid_panes() {
        let line = serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "text",
                    "text": "Hello\n\n```rust\nfn main() {}\n```"
                }]
            }
        })
        .to_string()
            + "\n";
        let shared = Mutex::new(TermShared::new(80, 24));
        shared.lock().unwrap().set_feed_view(true);
        termw::feed_chunks(&shared, line.as_bytes());
        prewarm_feed_md(&shared);
        {
            let s = shared.lock().unwrap();
            let f = s.feed.lock().unwrap();
            assert_eq!(f.md.len(), 1);
            let cached = f.md.get(&0).expect("index 0 cached");
            assert_eq!(cached.code_blocks.len(), 1);
        }

        // Grid panes skip pre-warming.
        let grid = Mutex::new(TermShared::new(80, 24));
        grid.lock().unwrap().set_feed_view(false);
        prewarm_feed_md(&grid);
        assert!(grid.lock().unwrap().feed.lock().unwrap().md.is_empty());
    }
}
