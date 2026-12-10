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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub enum TermCmd {
    Input(Vec<u8>),
    /// A whole message (a feed's stream-json line), unlike `Input`'s keys never dropped: the
    /// worker holds it until a live attach takes it, resuming an exited session for it.
    Send(Vec<u8>),
    /// разбудить воркер: появился pending_pty (resize)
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

/// Состояние подключения терминала (шапка экрана).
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

// UI будим не чаще FRAME: на поток вывода — ~120 пересборок окна в секунду, а не на каждую порцию;
// первая порция после тишины (эхо клавиши) уходит сразу
const FRAME: std::time::Duration = std::time::Duration::from_millis(8);

/// Idle wait of a worker with nothing to do. A closed pane wakes it at once: the
/// subscription's `Unregister` guard drops the command sender.
const IDLE: std::time::Duration = std::time::Duration::from_secs(30);

/// A redraw is queued: set by the first worker that sends `TermMsg::Output`, cleared by the
/// next `update` (each update is followed by a view, which draws every pane's current state).
/// Panes printing at once then wake the UI once per frame, not once per pane.
/// Holds when it was raised (ms since `EPOCH`, + 1), 0 = clear.
static REDRAW: AtomicU64 = AtomicU64::new(0);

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

/// Called at the top of `update`: the view after it draws what the workers fed so far.
pub fn redraw_queued_done() {
    REDRAW.store(0, Ordering::Relaxed);
}

/// Sends `Output` unless another pane's is already queued (and not lost).
fn send_output(tx: &tokio::sync::mpsc::UnboundedSender<Msg>, key: &SessionKey) {
    let (now, raised) = (now_ms(), REDRAW.load(Ordering::Relaxed));
    let free = raised == 0 || now.saturating_sub(raised) > REDRAW_LOST_MS;
    if free
        && REDRAW
            .compare_exchange(raised, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        let _ = tx.send(Msg::Term(TermMsg::Output(key.clone())));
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
    /// The session was deleted: close the pane.
    Gone,
    /// The subscription or the command channel is closed.
    Done,
}

/// A failed attach: a session not found is gone, or still starting (see `session_gone`);
/// any other error retries after `RECONNECT`.
fn attach_failed(not_found: bool, attached: bool, waited: std::time::Duration) -> Phase {
    match not_found {
        // сессию удалили (из CLI, другим окном) — панель закрывается сама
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
/// pane disconnects the command channel and wakes it); never past a synchronized-output deadline.
fn stream_wait(
    frame_left: Option<std::time::Duration>,
    until_sync: Option<std::time::Duration>,
) -> std::time::Duration {
    let wait = frame_left.unwrap_or(IDLE);
    until_sync.map_or(wait, |t| wait.min(t))
}

/// Worker state that outlives a single connection.
struct Worker {
    daemon: Daemon,
    key: SessionKey,
    workdir: String,
    shared: Arc<Mutex<TermShared>>,
    cmd_rx: crossbeam_channel::Receiver<TermCmd>,
    tx: tokio::sync::mpsc::UnboundedSender<Msg>,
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
}

/// A Gap: the full tail follows, so the screen is reset right away, before the next feed;
/// the pane's own state (size, focus, visibility, pending resize) stays.
fn on_gap(restoring: &mut Option<(u64, bool)>, shared: &Mutex<TermShared>) {
    if let Some((_, gap)) = restoring {
        *gap = true;
    }
    shared.lock().unwrap().reset();
}

/// Поток: attach к сессии демона, вывод → UI, ввод/resize → PTY, реконнект с cursor.
fn worker_loop(
    daemon: Daemon,
    key: SessionKey,
    workdir: String,
    shared: Arc<Mutex<TermShared>>,
    cmd_rx: crossbeam_channel::Receiver<TermCmd>,
    tx: tokio::sync::mpsc::UnboundedSender<Msg>,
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
    };
    let mut phase = Phase::Attach;
    loop {
        phase = match phase {
            // подписка снята (ушли с экрана/открыли другую сессию) → tx закрыт → выходим
            Phase::Attach if w.tx.is_closed() => return,
            Phase::Attach => w.attach(),
            Phase::Stream(stream, t_attach) => w.stream(stream, t_attach),
            Phase::Backoff(pause) => {
                std::thread::sleep(pause);
                Phase::Attach
            }
            Phase::Exited(status) => w.exited(&status),
            Phase::Gone => {
                let _ = w.tx.send(Msg::Pane(PaneMsg::Close(Some(w.key.clone()))));
                return;
            }
            Phase::Done => return,
        };
    }
}

impl Worker {
    fn attach(&mut self) -> Phase {
        let c = self.daemon.connect();
        if let Err(e) = &c {
            debug(|| format!("{}: connect: {e:#}", self.key.id));
        }
        let Ok(mut conn) = c else {
            self.lost = self.attached;
            let _ = self
                .tx
                .send(Msg::Term(TermMsg::Conn(self.key.clone(), Conn::Lost)));
            return Phase::Backoff(RECONNECT);
        };
        if self.restart_ok {
            let _ = ensure_unless_failed(&self.daemon, &self.workdir, &self.key.id);
        }
        let t_attach = std::time::Instant::now();
        match conn.attach_with(&self.key.id, self.cursor, true) {
            Ok(stream) => {
                // back after a drop: once the tail is in, a toast says the screen is whole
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
        // новый коннект — PTY должен узнать актуальный размер
        let (c, r) = shared.lock().unwrap().want();
        let _ = stream.send_resize(c, r);
        let mut fed = 0usize;
        // past TailEnd (and no Gap since): a replayed OSC 52 is an old copy and must not overwrite the clipboard
        let mut live = false;
        let mut dirty = false;
        let mut last_sent = std::time::Instant::now() - FRAME;
        let mut out = Vec::new();
        let next = loop {
            loop {
                match self.cmd_rx.try_recv() {
                    Ok(TermCmd::Input(d)) => {
                        self.restart_ok = true;
                        // another client's size is on the PTY: the pane typed into takes it back
                        if let Some((c, r)) = shared.lock().unwrap().reclaim() {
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
                    // иначе wait_ready возвращался бы сразу — холостой цикл
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return Phase::Done,
                }
            }
            // a failed write keeps the outbox: the reattach after the lost stream sends it
            if !self.outbox.is_empty() && stream.send_input(&self.outbox).is_ok() {
                self.outbox.clear();
            }
            if let Some((c, r)) = shared.lock().unwrap().pending_pty.take() {
                let _ = stream.send_resize(c, r);
            }
            // весь накопленный вывод — одним сообщением: один redraw вместо N
            out.clear();
            let r = stream.pump_with(|data| out.extend_from_slice(data));
            // разбор здесь, а не в UI-потоке: реплей лога (мегабайты) не морозит окно;
            // кусками — отрисовка не ждёт lock весь реплей
            if !out.is_empty() {
                fed += out.len();
                termw::feed_chunks(shared, &out);
                dirty = true;
                let clip = shared.lock().unwrap().take_clipboard();
                if let (true, Some(text)) = (live, clip) {
                    let _ = tx.send(Msg::Term(TermMsg::Clipboard(text)));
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
                    let _ = tx.send(Msg::Term(TermMsg::Conn(key.clone(), Conn::Connected)));
                    let _ = tx.send(Msg::Term(TermMsg::TailEnd(key.clone())));
                    if let Some((from, gap)) = self.restoring.take() {
                        // a Gap: the output between the old cursor and now is not replayed
                        let skipped = if gap { offset.saturating_sub(from) } else { 0 };
                        debug(|| format!("{}: restored, {skipped} bytes skipped", key.id));
                        let _ = tx.send(Msg::Fleet(FleetMsg::Restored(key.clone(), skipped)));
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
                    let _ = tx.send(Msg::Term(TermMsg::Conn(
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
                    let _ = tx.send(Msg::Term(TermMsg::Conn(key.clone(), Conn::Lost)));
                    break Phase::Backoff(RECONNECT);
                }
            }
            if tx.is_closed() {
                return Phase::Done;
            }
            // one lock per wake for what the frame and the sleep need
            let (visible, deadline) = {
                let mut s = shared.lock().unwrap();
                // a synchronized update without its ESU is shown at the deadline
                if s.expire_sync() {
                    dirty = true;
                }
                (s.visible, s.sync_deadline())
            };
            if dirty && last_sent.elapsed() >= FRAME {
                // скрытая панель: содержимое уже в TermShared, нарисуется при показе
                if visible {
                    send_output(tx, key);
                }
                dirty = false;
                last_sent = std::time::Instant::now();
            }
            // спим до ввода или вывода — без опроса; таймаут — чтобы заметить закрытие подписки
            let frame_left = dirty.then(|| FRAME.saturating_sub(last_sent.elapsed()));
            let until_sync =
                deadline.map(|t| t.saturating_duration_since(std::time::Instant::now()));
            stream.wait_ready(&self.cmd_rx, stream_wait(frame_left, until_sync));
        };
        if dirty {
            send_output(tx, key);
        }
        self.cursor = stream.cursor;
        next
    }

    /// The agent exited: a key resumes it unless it failed; an outside Restart makes it
    /// running again.
    fn exited(&mut self, status: &str) -> Phase {
        // a push that came while still streaming, or one that merged Running→Stopped→Running
        if self.running() {
            return Phase::Attach;
        }
        loop {
            // the app sends Recheck on the node's session push (`newly_running`); the poll
            // every `IDLE` is the fallback for a node whose watch is down; a closed pane
            // disconnects the channel
            match self.cmd_rx.recv_timeout(IDLE) {
                Ok(TermCmd::Wake) => {
                    // a resize while exited: the next attach sends the size, and the view stops
                    // waking us on every layout
                    self.shared.lock().unwrap().pending_pty = None;
                }
                Ok(TermCmd::Recheck) => {
                    if self.running() {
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
                        .send(Msg::Term(TermMsg::Conn(self.key.clone(), Conn::Connecting)));
                    return Phase::Attach;
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if self.tx.is_closed() {
                        return Phase::Done;
                    }
                    if self.running() {
                        return Phase::Attach;
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return Phase::Done,
            }
        }
    }

    fn running(&self) -> bool {
        self.daemon
            .connect()
            .and_then(|mut c| c.list())
            .map(|l| {
                l.iter().any(|i| {
                    i.name == self.key.id && i.status == protoagent_protocol::Status::Running
                })
            })
            .unwrap_or(false)
    }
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
            64,
            move |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
                use iced::futures::SinkExt;
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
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
                    worker_loop(daemon, key.clone(), path, shared, crx, tx);
                    unregister(&mut CMD_TX.lock().unwrap(), &key, id);
                });
                while let Some(msg) = rx.recv().await {
                    if out.send(msg).await.is_err() {
                        return;
                    }
                }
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
mod tests {
    use super::*;

    /// Dropping the subscription's guard disconnects the worker's channel at once.
    #[test]
    fn unregister_guard_disconnects_the_worker() {
        let key = SessionKey::local("guard-test");
        let (ctx, crx) = crossbeam_channel::unbounded::<TermCmd>();
        (CMD_TX.lock().unwrap().get_or_insert_with(HashMap::new))
            .insert(key.clone(), (u64::MAX, ctx));
        drop(Unregister(key, u64::MAX));
        assert!(matches!(
            crx.recv_timeout(std::time::Duration::from_secs(5)),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
    }

    /// Two panes printing before the UI updates send one Output.
    #[test]
    fn output_is_coalesced_until_the_next_update() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        redraw_queued_done();
        send_output(&tx, &SessionKey::local("a"));
        send_output(&tx, &SessionKey::local("b"));
        assert!(rx.try_recv().is_ok());
        assert!(
            rx.try_recv().is_err(),
            "second pane rides on the queued redraw"
        );
        redraw_queued_done();
        send_output(&tx, &SessionKey::local("b"));
        assert!(rx.try_recv().is_ok());
        // that Output is lost: no update clears the flag, a later pane sends anyway
        std::thread::sleep(std::time::Duration::from_millis(REDRAW_LOST_MS + 20));
        send_output(&tx, &SessionKey::local("a"));
        assert!(
            rx.try_recv().is_ok(),
            "a lost redraw does not block the panes"
        );
    }

    #[test]
    fn cmd_label_shows_an_input_size_not_its_bytes() {
        assert_eq!(
            cmd_label(&TermCmd::Input(vec![b'x'; 1 << 20])),
            "Input(1048576 B)"
        );
        assert_eq!(cmd_label(&TermCmd::Wake), "Wake");
    }

    #[test]
    fn newly_running_takes_only_transitions_to_running() {
        use protoagent_protocol::Status::{Running, Stopped};
        let s = |name: &str, status| SessionInfo {
            name: name.into(),
            status,
            ..Default::default()
        };
        let old = [s("a", Stopped), s("b", Running)];
        let new = [
            s("a", Running),
            s("b", Running),
            s("c", Running),
            s("d", Stopped),
        ];
        assert_eq!(newly_running(&old, &new), ["a", "c"]);
    }

    #[test]
    fn a_worker_removes_only_its_own_channel() {
        let key = SessionKey::local("s");
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut map = Some(CmdMap::from([(key.clone(), (2, tx))]));
        unregister(&mut map, &key, 1);
        assert!(
            map.as_ref().is_some_and(|m| m.contains_key(&key)),
            "a reopened pane's"
        );
        unregister(&mut map, &key, 2);
        assert!(map.as_ref().is_some_and(|m| m.is_empty()));
    }
    use std::time::Duration;

    #[test]
    fn a_key_never_restarts_a_failed_session() {
        assert!(!key_resumes("failed"));
        assert!(key_resumes("stopped"));
    }

    /// Ctrl T and split: the pane must survive the attach that beats the session's ensure.
    #[test]
    fn a_new_session_not_found_keeps_its_pane() {
        assert!(!session_gone(false, Duration::ZERO));
        assert!(session_gone(false, ENSURE_WAIT));
        assert!(session_gone(true, Duration::ZERO));
    }

    #[test]
    fn a_failed_attach_closes_waits_or_reconnects() {
        assert!(matches!(
            attach_failed(true, true, Duration::ZERO),
            Phase::Gone
        ));
        assert!(matches!(
            attach_failed(true, false, ENSURE_WAIT),
            Phase::Gone
        ));
        assert!(matches!(
            attach_failed(true, false, Duration::ZERO),
            Phase::Backoff(d) if d < RECONNECT
        ));
        assert!(matches!(
            attach_failed(false, true, ENSURE_WAIT),
            Phase::Backoff(RECONNECT)
        ));
    }

    #[test]
    fn only_a_key_resumes_after_exit() {
        let key = TermCmd::Input(b"x".to_vec());
        assert!(resumes_after_exit(&key, "stopped"));
        assert!(!resumes_after_exit(&key, "failed"));
        let msg = TermCmd::Send(b"x".to_vec());
        assert!(resumes_after_exit(&msg, "stopped"));
        assert!(!resumes_after_exit(&msg, "failed"));
        assert!(!resumes_after_exit(&TermCmd::Wake, "stopped"));
        assert!(!resumes_after_exit(&TermCmd::Recheck, "stopped"));
    }

    /// A resize of an exited pane neither reattaches nor asks the daemon; it clears the
    /// pending size so the view stops sending Wake on every layout (#304).
    #[test]
    fn a_resize_wake_leaves_an_exited_pane_alone() {
        // a node with no tunnel: `running()` fails fast without touching the local daemon
        let node = crate::NodeId::new("box");
        let shared = Arc::new(Mutex::new(TermShared::new(10, 4)));
        shared.lock().unwrap().pending_pty = Some((12, 5));
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        cmd_tx.send(TermCmd::Wake).unwrap();
        drop(cmd_tx);
        let mut w = Worker {
            daemon: Daemon::for_node(&node),
            key: SessionKey {
                node,
                id: "s".into(),
            },
            workdir: String::new(),
            shared: Arc::clone(&shared),
            cmd_rx,
            tx,
            cursor: 0,
            restart_ok: false,
            attached: true,
            lost: false,
            restoring: None,
            opened: std::time::Instant::now(),
            outbox: Vec::new(),
        };
        assert!(matches!(w.exited("stopped"), Phase::Done));
        assert_eq!(shared.lock().unwrap().pending_pty, None);
    }

    /// A message sent to an exited session resumes it and waits in the outbox; one sent to a
    /// failed session waits too, without a resume.
    #[test]
    fn a_message_to_an_exited_session_is_kept() {
        let node = crate::NodeId::new("box");
        let shared = Arc::new(Mutex::new(TermShared::new(10, 4)));
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        cmd_tx.send(TermCmd::Send(b"a\n".to_vec())).unwrap();
        cmd_tx.send(TermCmd::Send(b"b\n".to_vec())).unwrap();
        drop(cmd_tx);
        let mut w = Worker {
            daemon: Daemon::for_node(&node),
            key: SessionKey {
                node,
                id: "s".into(),
            },
            workdir: String::new(),
            shared,
            cmd_rx,
            tx,
            cursor: 0,
            restart_ok: false,
            attached: true,
            lost: false,
            restoring: None,
            opened: std::time::Instant::now(),
            outbox: Vec::new(),
        };
        assert!(matches!(w.exited("failed"), Phase::Done));
        assert_eq!(w.outbox, b"a\nb\n");
    }

    #[test]
    fn a_gap_resets_the_screen_but_keeps_the_pane() {
        let shared = Mutex::new(TermShared::new(10, 3));
        {
            let mut s = shared.lock().unwrap();
            s.feed(b"X");
            (s.focused, s.visible, s.pending_pty) = (false, false, Some((12, 4)));
        }
        let mut restoring = Some((5, false));
        on_gap(&mut restoring, &shared);
        assert_eq!(restoring, Some((5, true)));
        let s = shared.lock().unwrap();
        let origin = alacritty_terminal::index::Point::new(
            alacritty_terminal::index::Line(0),
            alacritty_terminal::index::Column(0),
        );
        assert_eq!(s.term.grid()[origin].c, ' ', "screen reset");
        assert_eq!(
            (s.focused, s.visible, s.pending_pty),
            (false, false, Some((12, 4)))
        );
        assert_eq!((s.cols(), s.rows()), (10, 3));
    }

    #[test]
    fn the_stream_sleeps_until_the_frame_or_the_sync_deadline() {
        let ms = Duration::from_millis;
        assert_eq!(stream_wait(None, None), IDLE);
        assert_eq!(stream_wait(Some(ms(3)), None), ms(3));
        assert_eq!(stream_wait(None, Some(ms(40))), ms(40));
        assert_eq!(stream_wait(Some(ms(3)), Some(ms(1))), ms(1));
    }
}
