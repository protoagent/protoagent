//! Sharded PTY/pipe reader pool (`"out-mux-<k>"`): multiplexes session output across a bounded
//! lazily-started set of `nix::poll::poll` shard threads with non-blocking wake pipes.
//! Handles log append, screen/feed updates and hub broadcast under `session.log`.
//! Lock-order sensitive: `server::prepare_attach` relies on append + broadcast sharing that lock.

use super::*;
use protoagent_core::backend::{backend, HeadlessEvent, HeadlessProtocol};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::sync::atomic::AtomicUsize;
use std::sync::OnceLock;

/// A new artifact is written at once; re-seen ones only bump `count` / `last_seen` (TUIs
/// redraw the same links all the time), so those wait for this or the session's end.
const COUNTERS_FLUSH: Duration = Duration::from_secs(60);

/// Chunk size per `read()` syscall (one `Arc<[u8]>` broadcast per read, matching the legacy reader).
const OUT_READ_BUF: usize = 8192;

/// Maximum bytes read from a single session per `poll` turn, preventing a flooding session from
/// starving sibling sessions sharing the same shard.
const OUT_READ_BUDGET: usize = 64 * 1024;

/// Retry interval when `poll` reports `POLLNVAL` on a still-open fd (e.g. macOS PTYs).
const NVAL_RETRY_MS: u16 = 5;

/// How long an EOF session waits for the reaper to record its exit code before falling back to `-1`.
const EXIT_WAIT_TIMEOUT: Duration = Duration::from_millis(1500);

/// Poll interval while one or more EOF sessions are waiting for the reaper's exit code.
const EXIT_POLL_MS: u16 = 25;

/// Bounded shard count (`clamp(cores, 2, 4)`).
fn shard_count() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4))
}

/// The extractor is written on a new artifact; re-seen ones wait for `COUNTERS_FLUSH`.
fn flush_due(added: bool, since_flush: Duration) -> bool {
    added || since_flush > COUNTERS_FLUSH
}

/// Feeds the links of the saved log to the extractor, once per session (runs on the caller's
/// thread before shard registration so disk I/O and regex scans never stall other sessions).
fn scan_history(
    extractor: &mut protoagent_core::extract::Extractor,
    log: &crate::lock_order::Ranked<crate::log::RotatingLog, { crate::lock_order::LOG }>,
) {
    if extractor.enabled() && !extractor.history_scanned() {
        if !extractor.artifacts().iter().any(|a| a.hyper) {
            let old = log.lock().unwrap().tail(16 << 20);
            for chunk in old.chunks(64 << 10) {
                extractor.feed(chunk);
            }
            let _ = extractor.flush();
        }
        let _ = extractor.mark_history_scanned();
    }
}

impl Session {
    /// PTY output → log, screen and subscribers; true if it rang the bell.
    /// Headless sessions carry NDJSON, not VT100 escapes, so they skip `Screen`.
    #[cfg(test)]
    fn record_output(&self, data: &[u8]) -> bool {
        self.record_output_with(data, None).0
    }

    /// PTY/pipe output → log, feed/screen and subscribers. For headless sessions with an active
    /// `Feed`, parses each NDJSON line once for both `Feed` and `headless_scan`.
    fn record_output_with(
        &self,
        data: &[u8],
        mut headless_scan: Option<&mut HeadlessStreamScanner>,
    ) -> (bool, Vec<HeadlessEvent>) {
        // log and broadcast under the same lock: attach reads
        // the tail and subscribes atomically — no gaps or duplicates
        let mut log = self.log.lock().unwrap();
        if self.headless {
            // the user's lines the agent does not echo go in before its next whole line
            if self.at_line_start.load(Ordering::Relaxed) {
                let echo = std::mem::take(&mut *self.echo.lock().unwrap());
                if !echo.is_empty() {
                    log.append(&echo);
                    self.feed_output(&echo);
                    self.hub.broadcast_output(&echo);
                }
            }
            log.append(data);
            let mut events = Vec::new();
            let consumed = if let Some(scan) = headless_scan.as_deref_mut() {
                if let Some(proto) = scan.protocol {
                    self.feed_output_with(data, |ev| {
                        if let Some(e) = proto.parse_event_value(ev, !scan.init_known) {
                            if matches!(e, HeadlessEvent::Init(_)) {
                                scan.init_known = true;
                            }
                            events.push(e);
                        }
                    })
                } else {
                    self.feed_output(data);
                    true
                }
            } else {
                self.feed_output(data);
                false
            };
            self.hub.broadcast_output(data);
            if let Some(&last) = data.last() {
                self.at_line_start.store(last == b'\n', Ordering::Relaxed);
            }
            if consumed {
                if let Some(scan) = headless_scan {
                    scan.reset_partial();
                }
            } else {
                drop(log);
                if let Some(scan) = headless_scan {
                    events = scan.feed(data);
                }
            }
            return (false, events);
        }
        // before the append: a pending screen is built from the tail,
        // which must not hold these bytes yet
        let mut screen = self.screen_locked(&mut log);
        log.append(data);
        screen.feed(data);
        self.hub.broadcast_output(data);
        (screen.take_bell(), Vec::new())
    }
}

/// Incrementally scans NDJSON lines from a headless session's stdout pipe for `init`
/// (`agent_session_id` capture) and turn start/end transitions (`Event::Submit` / `Event::TurnEnd`).
struct HeadlessStreamScanner {
    protocol: Option<&'static dyn HeadlessProtocol>,
    buf: Vec<u8>,
    init_known: bool,
    discarding_line: bool,
}

impl HeadlessStreamScanner {
    /// Drop single NDJSON lines larger than this so memory stays bounded. Large: a dropped
    /// `can_use_tool` (a Write of a big file) would leave its turn waiting for good.
    const MAX_LINE_BYTES: usize = 64 << 20;
    /// Shrink `buf` back down after clearing a huge line so peak memory does not stick forever.
    const SHRINK_BYTES: usize = 256 << 10;

    fn clear_buf(&mut self) {
        self.buf.clear();
        if self.buf.capacity() > Self::SHRINK_BYTES {
            self.buf.shrink_to(0);
        }
    }

    fn reset_partial(&mut self) {
        self.clear_buf();
        self.discarding_line = false;
    }

    fn new(kind: protoagent_core::agent::AgentKind, init_known: bool) -> Self {
        Self {
            protocol: backend(kind).headless(),
            buf: Vec::new(),
            init_known,
            discarding_line: false,
        }
    }

    fn feed(&mut self, data: &[u8]) -> Vec<HeadlessEvent> {
        let Some(protocol) = self.protocol else {
            return Vec::new();
        };
        let mut events = Vec::new();
        let mut rest = data;
        while !rest.is_empty() {
            if self.discarding_line {
                if let Some(nl) = rest.iter().position(|&b| b == b'\n') {
                    self.discarding_line = false;
                    rest = &rest[nl + 1..];
                } else {
                    break;
                }
            }
            if let Some(nl) = rest.iter().position(|&b| b == b'\n') {
                if self.buf.len() + nl <= Self::MAX_LINE_BYTES {
                    self.buf.extend_from_slice(&rest[..nl]);
                    let line = String::from_utf8_lossy(&self.buf);
                    if let Some(ev) = protocol.parse_event(&line, !self.init_known) {
                        if matches!(ev, HeadlessEvent::Init(_)) {
                            self.init_known = true;
                        }
                        events.push(ev);
                    }
                    drop(line);
                    self.clear_buf();
                } else {
                    self.clear_buf();
                }
                rest = &rest[nl + 1..];
            } else if self.buf.len() + rest.len() > Self::MAX_LINE_BYTES {
                self.clear_buf();
                self.discarding_line = true;
                break;
            } else {
                self.buf.extend_from_slice(rest);
                break;
            }
        }
        events
    }
}

struct OutEntry {
    file: Option<std::fs::File>,
    session: Arc<Session>,
    reg: Registry,
    assign_lock: AssignLocks,
    extractor: protoagent_core::extract::Extractor,
    headless_scan: HeadlessStreamScanner,
    driver: Option<crate::driver_runtime::DriverRuntime>,
    policy_ctx: Option<protoagent_core::policy::PolicyContext>,
    pid: i32,
    since_flush: Instant,
    /// True once `poll` returned `POLLNVAL` (or `POLLHUP` without `POLLIN` followed by
    /// `WouldBlock`); falls back to paced retries so live macOS PTYs stay open and never spin.
    nval: bool,
}

struct PendingExit {
    session: Arc<Session>,
    reg: Registry,
    pid: i32,
    deadline: Instant,
    wire_ring: Option<(
        std::path::PathBuf,
        crate::driver_runtime::WireRing,
        Option<Arc<crate::fs_workers::FsWorkers>>,
    )>,
}

#[derive(Default)]
struct OutInbox {
    register: Vec<OutEntry>,
    #[cfg(test)]
    shutdown: bool,
}

enum ReadOutcome {
    WouldBlock,
    BudgetExhausted,
    Eof,
}

/// Evaluates a headless `stream-json` `can_use_tool` request against [`PermissionPolicy`] when the
/// session is unattended or launched in bypass mode, replying directly on stdin for `AutoAllow`
/// and `AutoDeny`. Returns `false` when the prompt must remain pending for a human (interactive
/// tools, `AskHuman`, missing child, or write failure).
fn try_auto_answer_headless_ask(
    session: &Session,
    policy_ctx: Option<&protoagent_core::policy::PolicyContext>,
    request_id: &str,
    tool_name: &str,
    input: &serde_json::Value,
) -> bool {
    if matches!(tool_name, "AskUserQuestion" | "ExitPlanMode") {
        return false;
    }
    let Some(ctx) = policy_ctx else {
        return false;
    };
    if !(ctx.bypass || ctx.unattended) {
        return false;
    }
    let options = [protoagent_protocol::events::PermissionOption {
        option_id: "allow".into(),
        name: "Allow".into(),
        kind: "allow_once".into(),
        scope: protoagent_protocol::PermissionScope::Once,
    }];
    let (answer, denied_reason) = match protoagent_core::policy::PermissionPolicy::evaluate(
        tool_name, tool_name, input, &options, ctx,
    ) {
        protoagent_core::policy::PolicyVerdict::AutoAllow { .. } => {
            let updated = if input.is_object() {
                input.clone()
            } else {
                serde_json::json!({})
            };
            (
                protoagent_core::feed::Answer::Allow {
                    input: updated,
                    save: None,
                },
                None,
            )
        }
        protoagent_core::policy::PolicyVerdict::AutoDeny { reason } => {
            (protoagent_core::feed::Answer::deny(reason), Some(reason))
        }
        protoagent_core::policy::PolicyVerdict::AskHuman => return false,
    };
    let line = serde_json::json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": answer,
        },
    });
    let line = format!("{line}\n");
    // Clone the child handle and drop `session.child` before reserving/writing stdin.
    let child = session.child.lock().unwrap().clone();
    let Some(child) = child else {
        dwarn!(
            "daemon",
            "{}: cannot auto-answer {tool_name} ({request_id}): no live child",
            session.name
        );
        return false;
    };
    let sent = child
        .reserve_input_up_to(line.len(), usize::MAX)
        .and_then(|room| room.send(line.as_bytes()));
    match sent {
        Ok(()) => {
            if let Some(reason) = denied_reason {
                dwarn!(
                    "daemon",
                    "{}: auto-denied headless {tool_name} ({request_id}): {reason}",
                    session.name
                );
            } else {
                ddebug!(
                    "daemon",
                    "{}: auto-allowed headless {tool_name} ({request_id})",
                    session.name
                );
            }
            true
        }
        Err(e) => {
            dwarn!(
                "daemon",
                "{}: failed to auto-answer headless {tool_name} ({request_id}): {e}",
                session.name
            );
            false
        }
    }
}

/// Processes one chunk read from a session's PTY or headless stdout pipe.
fn handle_chunk(entry: &mut OutEntry, data: &[u8]) {
    let session = &entry.session;
    let reg = &entry.reg;
    let assign_lock = &entry.assign_lock;
    session
        .out_bytes
        .fetch_add(data.len() as u64, Ordering::Relaxed);
    if let Some(driver) = entry.driver.as_mut() {
        driver.on_stdout(data, session, reg, assign_lock);
        return;
    }
    let (bell, headless_events) = session.record_output_with(data, Some(&mut entry.headless_scan));
    if session.headless {
        for ev in headless_events {
            match ev {
                HeadlessEvent::Init(sid) => {
                    let recorded = {
                        let mut info = session.info.lock().unwrap();
                        if info.agent_session_id.is_empty() {
                            info.agent_session_id = sid.clone();
                            true
                        } else {
                            false
                        }
                    };
                    if recorded {
                        ddebug!(
                            "daemon",
                            "{}: headless init captured session_id {}",
                            session.name,
                            sid
                        );
                        reg.persist();
                        let mut changed = false;
                        let workdir = session.workdir.to_string_lossy().to_string();
                        if let Ok(store) =
                            protoagent_core::store::Store::open_in(&reg.home, &workdir)
                        {
                            let proj_lock = assign_lock.for_project(&store.workdir);
                            {
                                let _guard = proj_lock.lock().unwrap();
                                if let Ok(mut a) = store.get(&session.name) {
                                    if a.agent_session_id.is_empty() {
                                        a.agent_session_id = sid;
                                        let _ = store.save(&a);
                                        changed = true;
                                    }
                                }
                            }
                        }
                        if changed {
                            reg.projects_changed();
                        } else {
                            reg.notify();
                        }
                    }
                }
                HeadlessEvent::TurnStart => {
                    if session.on_turn(Event::Submit) {
                        ddebug!("state", "{}: headless stream-json turn start", session.name);
                        reg.notify();
                    }
                }
                HeadlessEvent::Ask {
                    request_id,
                    tool_name,
                    input,
                } => {
                    if !try_auto_answer_headless_ask(
                        session,
                        entry.policy_ctx.as_ref(),
                        &request_id,
                        &tool_name,
                        &input,
                    ) {
                        session.asks.lock().unwrap().insert(request_id);
                        let msg = format!("Allow {tool_name}?");
                        if session.on_turn(Event::Prompt(Asker::Main, msg)) {
                            reg.notify();
                        }
                    }
                }
                HeadlessEvent::Cancel(id) => {
                    session.asks.lock().unwrap().remove(&id);
                }
                HeadlessEvent::Reply(id, r) => {
                    // a reply nobody waits for (timed out) is dropped
                    let tx = session.replies.lock().unwrap().remove(&id);
                    if let Some(tx) = tx {
                        let _ = tx.send(r);
                    }
                }
                HeadlessEvent::TurnEnd(msg) => {
                    if session.on_turn(Event::TurnEnd(msg)) {
                        ddebug!("state", "{}: headless stream-json turn end", session.name);
                        reg.notify();
                    }
                }
            }
        }
        return;
    }
    let sig = entry.extractor.feed_signals(data);
    for ev in sig.osc7501 {
        match ev {
            protoagent_core::extract::Osc7501::Query => {
                // Clone the Arc and drop the Session::child lock in a separate statement before
                // the PTY write (in Rust 2021, a temporary guard inside `if let` lives for the
                // whole block).
                let child = session.child.lock().unwrap().clone();
                if let Some(child) = child {
                    let _ = child.write(protoagent_core::extract::OSC7501_REPLY);
                }
            }
            protoagent_core::extract::Osc7501::Status(st) => {
                use protoagent_core::extract::OscState;
                let turn_ev = match st.state {
                    OscState::Working => Event::Submit,
                    OscState::Blocked => Event::Prompt(crate::turn::Asker::Main, st.msg),
                    OscState::Done | OscState::Idle | OscState::Error => Event::TurnEnd(st.msg),
                    OscState::Clear => Event::Input,
                };
                if session.on_turn(turn_ev) {
                    ddebug!("state", "{}: osc7501 {:?}", session.name, st.state);
                    reg.notify();
                }
            }
        }
    }
    if (bell || sig.note.is_some())
        && session.on_turn(Event::Bell(sig.note.clone().unwrap_or_default()))
    {
        ddebug!(
            "state",
            "{}: waiting by {}",
            session.name,
            if bell { "BEL" } else { "OSC notification" }
        );
        reg.notify();
    }
    if flush_due(sig.added, entry.since_flush.elapsed()) {
        let _ = entry.extractor.flush();
        entry.since_flush = Instant::now();
    }
    if sig.added {
        reg.projects_changed();
    }
}

/// Reads up to `OUT_READ_BUDGET` bytes from `entry`.
fn read_entry(entry: &mut OutEntry, scratch: &mut [u8]) -> ReadOutcome {
    let mut budget = OUT_READ_BUDGET;
    while budget > 0 {
        let len = scratch.len().min(budget);
        let read_res = {
            let Some(file) = entry.file.as_mut() else {
                return ReadOutcome::WouldBlock;
            };
            file.read(&mut scratch[..len])
        };
        match read_res {
            Ok(0) => return ReadOutcome::Eof,
            Ok(n) => {
                handle_chunk(entry, &scratch[..n]);
                budget -= n;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return ReadOutcome::WouldBlock,
            Err(_) => return ReadOutcome::Eof,
        }
    }
    ReadOutcome::BudgetExhausted
}

fn finalize_session(session: &Arc<Session>, reg: &Registry, pid: i32, code: i32) {
    let started = session.snapshot().started_at;
    session.finalize_with(code, |status| {
        let _ = protoagent_core::stats::append_run(
            &session.stats_path,
            &protoagent_core::stats::Run {
                started,
                finished: protoagent_protocol::now_rfc3339(),
                exit_code: code,
                peak_mem_kb: session.peak_mem_kb.load(Ordering::Relaxed),
                out_bytes: session.out_bytes.load(Ordering::Relaxed),
                cpu_ms: session.cpu_ms.load(Ordering::Relaxed),
                reason: status.as_str().into(),
            },
        );
    });
    reg.unregister_pid(pid, session);
    reg.persist(); // stopped/failed sessions are not resumed on the next start
                   // Exit writes `<id>.stats.json` (changing ProjectSnapshot peaks/cpu_hist/data_bytes) and
                   // updates session lifecycle for Watch/WatchDelta/`pipeline-watch`.
    reg.projects_changed();
}

fn submit_exit_wire_flush(
    path: std::path::PathBuf,
    mut ring: crate::driver_runtime::WireRing,
    workers: Option<Arc<crate::fs_workers::FsWorkers>>,
) {
    let Some(chunk) = ring.take_unflushed_chunk() else {
        return;
    };
    let disk_max_bytes = ring.disk_max_bytes();
    if let Some(w) = workers {
        let _ = w
            .blob_io
            .try_submit_wire_flush(crate::fs_workers::WireFlushJob {
                path,
                chunk,
                disk_max_bytes,
                done: Vec::new(),
            });
    } else {
        let _ = crate::driver_runtime::write_wire_chunk_capped(&path, &chunk, disk_max_bytes);
    }
}

fn finish_entry(
    mut entry: OutEntry,
    peer_exit_code: Option<i32>,
    pending_exits: &mut Vec<PendingExit>,
) {
    let mut wire_ring = None;
    if let Some(driver) = entry.driver.as_mut() {
        if peer_exit_code.is_none() {
            driver.on_eof(&entry.session, &entry.reg, &entry.assign_lock);
        }
        wire_ring = driver.take_wire_ring();
    }
    let _ = entry.extractor.flush();
    // Release the PTY master / stdout pipe fd immediately before awaiting the exit code.
    drop(entry.file);
    if let Some(code) = peer_exit_code {
        if code != 0 {
            if let Some((path, ring, workers)) = wire_ring {
                submit_exit_wire_flush(path, ring, workers);
            }
        }
        finalize_session(&entry.session, &entry.reg, entry.pid, code);
        return;
    }
    match entry.reg.try_exit(entry.pid) {
        Some(code) => {
            if code != 0 {
                if let Some((path, ring, workers)) = wire_ring {
                    submit_exit_wire_flush(path, ring, workers);
                }
            }
            finalize_session(&entry.session, &entry.reg, entry.pid, code);
        }
        None => pending_exits.push(PendingExit {
            session: entry.session,
            reg: entry.reg,
            pid: entry.pid,
            deadline: Instant::now() + EXIT_WAIT_TIMEOUT,
            wire_ring,
        }),
    }
}

fn drain_pending_exits(pending: &mut Vec<PendingExit>, now: Instant) {
    let mut i = 0;
    while i < pending.len() {
        let code = pending[i].reg.try_exit(pending[i].pid).or_else(|| {
            if now >= pending[i].deadline {
                Some(protoagent_protocol::EXIT_UNKNOWN)
            } else {
                None
            }
        });
        if let Some(code) = code {
            let p = pending.swap_remove(i);
            if code != 0 {
                if let Some((path, ring, workers)) = p.wire_ring {
                    submit_exit_wire_flush(path, ring, workers);
                }
            }
            finalize_session(&p.session, &p.reg, p.pid, code);
        } else {
            i += 1;
        }
    }
}

/// One `"out-mux-<k>"` shard thread multiplexing PTY/pipe reads via `nix::poll::poll` and a
/// non-blocking wake pipe.
struct OutMuxShard {
    inbox: Arc<Mutex<OutInbox>>,
    wake_tx: Arc<Mutex<std::io::PipeWriter>>,
    #[cfg(test)]
    active: Arc<AtomicUsize>,
    #[cfg(test)]
    pending_exits: Arc<AtomicUsize>,
    #[cfg(test)]
    thread_id: std::thread::ThreadId,
    #[cfg(test)]
    thread_name: String,
    #[cfg(test)]
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl OutMuxShard {
    fn start(thread_name: String) -> std::io::Result<Self> {
        let (mut wake_rx, wake_tx) = std::io::pipe()?;
        crate::pty::set_nonblocking(&wake_rx)?;
        crate::pty::set_nonblocking(&wake_tx)?;
        let inbox = Arc::new(Mutex::new(OutInbox::default()));
        let loop_inbox = Arc::clone(&inbox);
        #[cfg(test)]
        let active = Arc::new(AtomicUsize::new(0));
        #[cfg(test)]
        let active_loop = Arc::clone(&active);
        #[cfg(test)]
        let pending_exits = Arc::new(AtomicUsize::new(0));
        #[cfg(test)]
        let pending_loop = Arc::clone(&pending_exits);
        #[cfg(test)]
        let stored_name = thread_name.clone();

        // Keep the default thread stack size because extractor regexes and headless JSON parsing
        // can recurse deeper than a shrunk 512 KiB stack.
        let handle = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                Self::run(
                    &mut wake_rx,
                    loop_inbox,
                    #[cfg(test)]
                    active_loop,
                    #[cfg(test)]
                    pending_loop,
                );
            })?;

        #[cfg(test)]
        let thread_id = handle.thread().id();
        #[cfg(not(test))]
        drop(handle);

        let wake_tx = Arc::new(Mutex::new(wake_tx));
        Ok(Self {
            inbox,
            wake_tx,
            #[cfg(test)]
            active,
            #[cfg(test)]
            pending_exits,
            #[cfg(test)]
            thread_id,
            #[cfg(test)]
            thread_name: stored_name,
            #[cfg(test)]
            join: Mutex::new(Some(handle)),
        })
    }

    fn register(&self, entry: OutEntry) {
        if let Some(driver) = entry.driver.as_ref() {
            let tx = Arc::clone(&self.wake_tx);
            let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                Self::wake_writer(&tx);
            });
            driver.mailbox().set_wake(Arc::clone(&wake));
            driver.set_channel_wake(wake);
        }
        self.inbox.lock().unwrap().register.push(entry);
        self.wake();
    }

    fn wake_writer(wake_tx: &Mutex<std::io::PipeWriter>) {
        let mut tx = wake_tx.lock().unwrap();
        loop {
            match tx.write(&[1]) {
                Ok(_) => return,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // WouldBlock means unread wake bytes are already queued; other errors mean the
                // shard thread has exited.
                Err(_) => return,
            }
        }
    }

    fn wake(&self) {
        Self::wake_writer(&self.wake_tx);
    }

    fn drain_wake(wake_rx: &mut std::io::PipeReader) {
        let mut discard = [0u8; 64];
        loop {
            match wake_rx.read(&mut discard) {
                Ok(0) => return,
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => return,
            }
        }
    }

    fn run(
        wake_rx: &mut std::io::PipeReader,
        inbox: Arc<Mutex<OutInbox>>,
        #[cfg(test)] active: Arc<AtomicUsize>,
        #[cfg(test)] pending_count: Arc<AtomicUsize>,
    ) {
        use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
        let mut entries: Vec<OutEntry> = Vec::new();
        let mut pending_exits: Vec<PendingExit> = Vec::new();
        let mut scratch = [0u8; OUT_READ_BUF];
        let mut polled_indices: Vec<usize> = Vec::new();
        let mut ready: Vec<(usize, bool, bool, bool)> = Vec::new();
        let mut nval_indices: Vec<usize> = Vec::new();
        let mut eof_indices: Vec<(usize, Option<i32>)> = Vec::new();
        let mut term_polled: Vec<(usize, u64)> = Vec::new();
        let mut term_ready: Vec<(usize, u64)> = Vec::new();
        let mut new_entries: Vec<OutEntry> = Vec::new();
        let mut last_nval_try = Instant::now();
        #[cfg(test)]
        let mut shutdown = false;

        loop {
            let wake_ready;
            let timed_out;
            polled_indices.clear();
            ready.clear();
            nval_indices.clear();
            eof_indices.clear();
            term_polled.clear();
            term_ready.clear();
            let any_term_timers = entries.iter().any(|e| {
                e.driver
                    .as_ref()
                    .is_some_and(crate::driver_runtime::DriverRuntime::has_pending_terminal_timers)
            });
            let any_control_writes = entries.iter().any(|e| {
                e.driver
                    .as_ref()
                    .is_some_and(crate::driver_runtime::DriverRuntime::has_pending_stdin_writes)
            });
            let any_peer_pending = entries.iter().any(|e| {
                e.driver
                    .as_ref()
                    .is_some_and(crate::driver_runtime::DriverRuntime::has_pending_peer_inbound)
            });
            {
                let mut fds = Vec::with_capacity(1 + entries.len());
                fds.push(PollFd::new(wake_rx.as_fd(), PollFlags::POLLIN));
                for (idx, entry) in entries.iter().enumerate() {
                    if let Some(file) = entry.file.as_ref() {
                        if entry.nval {
                            nval_indices.push(idx);
                            continue;
                        }
                        fds.push(PollFd::new(file.as_fd(), PollFlags::POLLIN));
                        polled_indices.push(idx);
                    }
                }
                let session_fd_count = 1 + polled_indices.len();
                for (idx, entry) in entries.iter().enumerate() {
                    if let Some(driver) = entry.driver.as_ref() {
                        for (term_key, term_fd) in driver.terminal_poll_fds() {
                            fds.push(PollFd::new(term_fd, PollFlags::POLLIN));
                            term_polled.push((idx, term_key));
                        }
                    }
                }
                let timeout = if any_peer_pending {
                    PollTimeout::ZERO
                } else if !nval_indices.is_empty() || any_control_writes {
                    PollTimeout::from(NVAL_RETRY_MS)
                } else if !pending_exits.is_empty() || any_term_timers {
                    PollTimeout::from(EXIT_POLL_MS)
                } else {
                    PollTimeout::NONE
                };
                match poll(&mut fds, timeout) {
                    Ok(n) => timed_out = n == 0,
                    // Never inspect revents after EINTR.
                    Err(nix::errno::Errno::EINTR) => continue,
                    Err(nix::errno::Errno::ENOMEM) => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                }
                wake_ready = fds[0].revents().is_some_and(|r| {
                    r.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
                });
                for (fd, &idx) in fds[1..session_fd_count].iter().zip(&polled_indices) {
                    if let Some(rev) = fd.revents() {
                        let is_nval = rev.contains(PollFlags::POLLNVAL);
                        let is_pollin = rev.contains(PollFlags::POLLIN);
                        let is_hangup = rev.intersects(PollFlags::POLLHUP | PollFlags::POLLERR);
                        if is_nval || is_pollin || is_hangup {
                            ready.push((idx, is_nval, is_pollin, is_hangup));
                        }
                    }
                }
                for (fd, &(idx, term_key)) in fds[session_fd_count..].iter().zip(&term_polled) {
                    if fd.revents().is_some_and(|r| {
                        r.intersects(
                            PollFlags::POLLIN
                                | PollFlags::POLLHUP
                                | PollFlags::POLLERR
                                | PollFlags::POLLNVAL,
                        )
                    }) {
                        term_ready.push((idx, term_key));
                    }
                }
            }

            // Retry queued control/RPC and deferred stdin writes before terminal polls and reads.
            for entry in &mut entries {
                if let Some(driver) = entry.driver.as_mut() {
                    driver.flush_pending_stdin_writes(&entry.session, &entry.reg);
                }
            }

            // Drain ready host-callback terminal pipes and check reaper exits / kill timers.
            for (idx, term_key) in term_ready.iter().copied() {
                if let Some(driver) = entries[idx].driver.as_mut() {
                    driver.on_terminal_pipe_ready(term_key);
                }
            }
            for entry in &mut entries {
                if let Some(driver) = entry.driver.as_mut() {
                    driver.poll_terminals(&entry.session, &entry.reg, &entry.assign_lock);
                }
            }

            // Drain high-priority driver signals (shutdown -> host_replies -> tick) before reads.
            for entry in &mut entries {
                if let Some(driver) = entry.driver.as_mut() {
                    driver.drain_high_priority(&entry.session, &entry.reg, &entry.assign_lock);
                }
            }

            // Read every ready session up to OUT_READ_BUDGET before removing EOF entries so
            // `swap_remove` never shifts indices mid-pass. `POLLIN` is NEVER paused for drivers.
            for (idx, is_nval, is_pollin, is_hangup) in ready.iter().copied() {
                if is_nval {
                    entries[idx].nval = true;
                }
                match read_entry(&mut entries[idx], &mut scratch) {
                    ReadOutcome::Eof => eof_indices.push((idx, None)),
                    ReadOutcome::WouldBlock => {
                        if is_hangup && !is_pollin {
                            entries[idx].nval = true;
                        }
                    }
                    ReadOutcome::BudgetExhausted => {}
                }
            }

            // Drain multiplexed peer inbound frames up to OUT_READ_BUDGET.
            for (idx, entry) in entries.iter_mut().enumerate() {
                if entry.file.is_none() {
                    if let Some(driver) = entry.driver.as_mut() {
                        if let Some(code) = driver.drain_peer_inbound(
                            &entry.session,
                            &entry.reg,
                            &entry.assign_lock,
                            OUT_READ_BUDGET,
                        ) {
                            eof_indices.push((idx, Some(code)));
                        }
                    }
                }
            }

            // Drain low-priority driver user commands after stdout reads.
            for entry in &mut entries {
                if let Some(driver) = entry.driver.as_mut() {
                    driver.drain_commands(&entry.session, &entry.reg, &entry.assign_lock);
                }
            }

            if !nval_indices.is_empty()
                && (timed_out
                    || last_nval_try.elapsed() >= Duration::from_millis(NVAL_RETRY_MS.into()))
            {
                last_nval_try = Instant::now();
                for &idx in &nval_indices {
                    if matches!(
                        read_entry(&mut entries[idx], &mut scratch),
                        ReadOutcome::Eof
                    ) {
                        eof_indices.push((idx, None));
                    }
                }
            }

            if !eof_indices.is_empty() {
                eof_indices.sort_unstable_by_key(|(idx, _)| *idx);
                eof_indices.dedup_by_key(|(idx, _)| *idx);
                for (idx, peer_code) in eof_indices.drain(..).rev() {
                    let entry = entries.swap_remove(idx);
                    finish_entry(entry, peer_code, &mut pending_exits);
                }
                #[cfg(test)]
                active.store(entries.len(), Ordering::Release);
            }

            if !pending_exits.is_empty() {
                drain_pending_exits(&mut pending_exits, Instant::now());
            }
            #[cfg(test)]
            pending_count.store(pending_exits.len(), Ordering::Release);

            if wake_ready {
                Self::drain_wake(wake_rx);
                {
                    let mut guard = inbox.lock().unwrap();
                    std::mem::swap(&mut new_entries, &mut guard.register);
                    #[cfg(test)]
                    {
                        shutdown = guard.shutdown;
                    }
                }
                if !new_entries.is_empty() {
                    for mut entry in new_entries.drain(..) {
                        if let Some(driver) = entry.driver.as_mut() {
                            driver.drain_high_priority(
                                &entry.session,
                                &entry.reg,
                                &entry.assign_lock,
                            );
                        }
                        entries.push(entry);
                    }
                    #[cfg(test)]
                    active.store(entries.len(), Ordering::Release);
                }
                // Re-drain mailbox and multiplexed peer inbound immediately on wake so
                // commands/shutdown/replies never wait for dedicated stdout activity.
                for (idx, entry) in entries.iter_mut().enumerate() {
                    if let Some(driver) = entry.driver.as_mut() {
                        driver.flush_pending_stdin_writes(&entry.session, &entry.reg);
                        driver.poll_terminals(&entry.session, &entry.reg, &entry.assign_lock);
                        driver.drain_high_priority(&entry.session, &entry.reg, &entry.assign_lock);
                        if entry.file.is_none() {
                            if let Some(code) = driver.drain_peer_inbound(
                                &entry.session,
                                &entry.reg,
                                &entry.assign_lock,
                                OUT_READ_BUDGET,
                            ) {
                                eof_indices.push((idx, Some(code)));
                            }
                        }
                        driver.drain_commands(&entry.session, &entry.reg, &entry.assign_lock);
                    }
                }
                if !eof_indices.is_empty() {
                    eof_indices.sort_unstable_by_key(|(idx, _)| *idx);
                    eof_indices.dedup_by_key(|(idx, _)| *idx);
                    for (idx, peer_code) in eof_indices.drain(..).rev() {
                        let entry = entries.swap_remove(idx);
                        finish_entry(entry, peer_code, &mut pending_exits);
                    }
                    #[cfg(test)]
                    active.store(entries.len(), Ordering::Release);
                }
            }

            #[cfg(test)]
            if shutdown && entries.is_empty() && pending_exits.is_empty() {
                break;
            }
        }

        // Best-effort flush if poll returned an unrecoverable error.
        for entry in entries {
            let peer_code = entry.file.is_none().then_some(-1);
            finish_entry(entry, peer_code, &mut pending_exits);
        }
        drain_pending_exits(&mut pending_exits, Instant::now());
        #[cfg(test)]
        {
            active.store(0, Ordering::Release);
            pending_count.store(0, Ordering::Release);
        }
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn pending_exit_count(&self) -> usize {
        self.pending_exits.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn shutdown_and_join(&self) {
        self.inbox.lock().unwrap().shutdown = true;
        self.wake();
        if let Some(handle) = self.join.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

/// Bounded lazily-started pool of `"out-mux-<k>"` shard threads.
struct OutMuxPool {
    shards: Box<[OnceLock<Arc<OutMuxShard>>]>,
    init_locks: Box<[Mutex<()>]>,
    next: AtomicUsize,
}

static OUT_MUX: OnceLock<OutMuxPool> = OnceLock::new();

fn global_out_mux() -> &'static OutMuxPool {
    OUT_MUX.get_or_init(|| OutMuxPool::new(shard_count()))
}

impl OutMuxPool {
    fn new(size: usize) -> Self {
        let size = size.max(1);
        let shards = (0..size).map(|_| OnceLock::new()).collect();
        let init_locks = (0..size).map(|_| Mutex::new(())).collect();
        Self {
            shards,
            init_locks,
            next: AtomicUsize::new(0),
        }
    }

    fn shard(&self, idx: usize) -> std::io::Result<Arc<OutMuxShard>> {
        if let Some(s) = self.shards[idx].get() {
            return Ok(Arc::clone(s));
        }
        let _guard = self.init_locks[idx].lock().unwrap();
        if let Some(s) = self.shards[idx].get() {
            return Ok(Arc::clone(s));
        }
        let s = Arc::new(OutMuxShard::start(format!("out-mux-{idx}"))?);
        let _ = self.shards[idx].set(Arc::clone(&s));
        Ok(s)
    }

    fn register(&self, entry: OutEntry) -> std::io::Result<()> {
        let idx = self.next.fetch_add(1, Ordering::Relaxed) % self.shards.len();
        let shard = self.shard(idx)?;
        shard.register(entry);
        Ok(())
    }

    #[cfg(test)]
    fn started_shards(&self) -> Vec<Arc<OutMuxShard>> {
        self.shards
            .iter()
            .filter_map(|slot| slot.get().cloned())
            .collect()
    }

    #[cfg(test)]
    fn shutdown_and_join(&self) {
        for s in self.started_shards() {
            s.shutdown_and_join();
        }
    }
}

impl Manager {
    /// Registers a session's PTY/pipe output on `"out-mux-<k>"`, transferring exclusive ownership
    /// of an optional [`crate::driver_runtime::DriverRuntime`] to the shard thread.
    pub(super) fn spawn_reader_with_driver(
        &self,
        session: &Arc<Session>,
        child: &PtyChild,
        profile: &Profile,
        driver: Option<crate::driver_runtime::DriverRuntime>,
        policy_ctx: Option<protoagent_core::policy::PolicyContext>,
    ) -> anyhow::Result<()> {
        let session = Arc::clone(session);
        let reg = self.reg.clone();
        let assign_lock = self.assign_lock.clone();
        let mut extractor = if session.headless {
            protoagent_core::extract::Extractor::disabled(session.extracted_path.clone())
        } else {
            match protoagent_core::extract::Extractor::load(
                session.extracted_path.clone(),
                &profile.extract,
            ) {
                Ok(e) => e,
                Err(_) => {
                    protoagent_core::extract::Extractor::disabled(session.extracted_path.clone())
                }
            }
        };
        let headless_scan = HeadlessStreamScanner::new(
            session.kind,
            !session.headless || !session.info.lock().unwrap().agent_session_id.is_empty(),
        );
        let file = child.take_reader_file()?;
        let pid = child.pid;
        // links of the old history: a TUI redraws them only when scrolled to, so they
        // are collected from the session's saved log. Once per session, not per
        // start: later output reaches the extractor live. A disabled one (a profile
        // whose patterns failed) leaves the history for when the profile is fixed.
        // Run before shard registration so history I/O and regex scans never block other sessions.
        scan_history(&mut extractor, &session.log);
        global_out_mux().register(OutEntry {
            file: Some(file),
            session,
            reg,
            assign_lock,
            extractor,
            headless_scan,
            driver,
            policy_ctx,
            pid,
            since_flush: Instant::now(),
            nval: false,
        })?;
        Ok(())
    }

    /// Registers a multiplexed peer session on `"out-mux-<k>"` (no dedicated stdout fd).
    pub(super) fn spawn_reader_for_multiplex(
        &self,
        session: &Arc<Session>,
        pid: i32,
        driver: crate::driver_runtime::DriverRuntime,
    ) -> anyhow::Result<()> {
        let session = Arc::clone(session);
        let reg = self.reg.clone();
        let assign_lock = self.assign_lock.clone();
        let extractor =
            protoagent_core::extract::Extractor::disabled(session.extracted_path.clone());
        let headless_scan = HeadlessStreamScanner::new(session.kind, true);
        global_out_mux().register(OutEntry {
            file: None,
            session,
            reg,
            assign_lock,
            extractor,
            headless_scan,
            driver: Some(driver),
            policy_ctx: None,
            pid,
            since_flush: Instant::now(),
            nval: false,
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::extract::Extractor;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pa-reader-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn pipe_entry(
        name: &str,
        pid: i32,
        home: &Path,
        reg: &Registry,
    ) -> (OutEntry, std::io::PipeWriter, Arc<Session>) {
        let (rx, tx) = std::io::pipe().unwrap();
        crate::pty::set_nonblocking(&rx).unwrap();
        let file = std::fs::File::from(std::os::fd::OwnedFd::from(rx));
        let info = SessionInfo {
            workdir: home.display().to_string(),
            status: Status::Running,
            pid,
            ..Default::default()
        };
        let session = Arc::new(Session::new(name, "p", "true", info, None, home));
        reg.register_pid(pid, Arc::clone(&session));
        let entry = OutEntry {
            file: Some(file),
            session: Arc::clone(&session),
            reg: reg.clone(),
            assign_lock: AssignLocks::default(),
            extractor: Extractor::disabled(session.extracted_path.clone()),
            headless_scan: HeadlessStreamScanner::new(session.kind, true),
            driver: None,
            policy_ctx: None,
            pid,
            since_flush: Instant::now(),
            nval: false,
        };
        (entry, tx, session)
    }

    /// Waits for the shard's counters. The shard updates them after it finalizes a session, so a
    /// test that has just seen the session's status change can still read the old values.
    fn wait_counts(shard: &OutMuxShard, active: usize, pending: usize, deadline: Instant) {
        loop {
            let got = (shard.active_count(), shard.pending_exit_count());
            if got == (active, pending) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{}: (active, pending) is {got:?}, want {:?}",
                shard.thread_name,
                (active, pending)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A pending screen is built from the log before the new bytes are appended: they show once.
    #[test]
    fn a_pending_screen_sees_new_output_once() {
        let home = temp("screen");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session::new("s", "p", "true", info, None, &home);
        s.log.lock().unwrap().append(b"old ");
        s.screen_pending.store(true, Ordering::Relaxed);
        s.record_output(b"new");
        let text: String = s
            .screen
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .styled_tail(24)
            .concat()
            .iter()
            .map(|g| g.text.as_str())
            .collect();
        assert!(
            text.contains("old new") && !text.contains("newnew"),
            "{text:?}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A re-seen artifact (TUI redraw) does not rewrite extracted.json within the minute.
    #[test]
    fn re_seen_artifacts_wait_for_the_counters_flush() {
        assert!(!flush_due(false, Duration::from_secs(30)));
        assert!(flush_due(true, Duration::ZERO));
        assert!(flush_due(false, COUNTERS_FLUSH + Duration::from_secs(1)));
    }

    /// The saved log is scanned on the first start only; a restart leaves it to live output.
    #[test]
    fn history_is_scanned_on_the_first_start_only() {
        let home = temp("history");
        let path = home.join("s.extracted.json");
        let cfg = protoagent_core::profiles::ExtractCfg {
            enabled: true,
            patterns: vec![protoagent_core::profiles::ExtractPattern {
                regex: r"TICKET-\d+".into(),
                label: "ticket".into(),
            }],
        };
        let log = crate::lock_order::Ranked::new(crate::log::RotatingLog::new(
            home.join("s"),
            home.clone(),
        ));
        log.lock().unwrap().append(b"see TICKET-1\r\n");
        let mut ex = Extractor::load(path.clone(), &cfg).unwrap();
        scan_history(&mut ex, &log);
        assert_eq!(ex.artifacts().len(), 1);
        log.lock().unwrap().append(b"see TICKET-2\r\n");
        let mut ex = Extractor::load(path, &cfg).unwrap();
        scan_history(&mut ex, &log);
        assert_eq!(ex.artifacts().len(), 1, "second start rescanned the log");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The user's line to an agent that does not echo it goes into the output before the
    /// agent's next whole line, never inside a line; Claude echoes itself, so nothing is added.
    #[test]
    fn an_unechoed_input_goes_in_at_a_line_boundary() {
        let home = temp("echo");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Agy,
            ..Session::new("a", "agy", "agy", info.clone(), None, &home)
        };
        s.record_output(b"{\"event\":\"in");
        s.queue_echo(b"{\"event\":\"user\"}\n");
        s.record_output(b"it\"}\n");
        s.record_output(b"{\"event\":\"step_update\"}\n");
        let log = s.log.lock().unwrap().tail(4096);
        assert_eq!(
            String::from_utf8_lossy(&log),
            "{\"event\":\"init\"}\n{\"event\":\"user\"}\n{\"event\":\"step_update\"}\n"
        );
        let claude = Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Claude,
            ..Session::new("c", "claude", "claude", info, None, &home)
        };
        claude.queue_echo(b"x\n");
        assert!(claude.echo.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Headless sessions write to the log and hub without touching `Screen` or ringing BEL.
    #[test]
    fn headless_record_output_skips_screen_emulation() {
        let home = temp("headless");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session {
            headless: true,
            ..Session::new("h", "claude", "claude", info, None, &home)
        };
        let (_id, rx) = s.hub.subscribe();
        let line = b"{\"type\":\"system\",\"msg\":\"\x07bell\"}\n";
        assert!(!s.record_output(line), "headless ignores terminal BEL");
        assert_eq!(s.log.lock().unwrap().tail(256), line);
        assert!(
            s.screen.lock().unwrap().is_none(),
            "headless session never allocates Screen"
        );
        let Ok(crate::hub::HubEvent::Output(got)) = rx.try_recv() else {
            panic!("hub still receives headless output");
        };
        assert_eq!(&*got, line);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn headless_stream_scanner_sees_questions_and_their_cancel() {
        let mut claude =
            HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Claude, true);
        assert_eq!(
            claude.feed(
                b"{\"type\":\"control_request\",\"request_id\":\"r1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\"}}\n\
                  {\"type\":\"control_request\",\"request_id\":\"r2\",\"request\":{\"subtype\":\"other\"}}\n\
                  {\"type\":\"control_cancel_request\",\"request_id\":\"r1\"}\n"
            ),
            vec![
                HeadlessEvent::Ask {
                    request_id: "r1".into(),
                    tool_name: "Bash".into(),
                    input: serde_json::Value::Null,
                },
                HeadlessEvent::Cancel("r1".into()),
            ]
        );
    }

    #[test]
    fn headless_stream_scanner_captures_init_and_turn_events_across_chunks() {
        let mut agy = HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Agy, false);
        assert!(agy.feed(br#"{"event":"in"#).is_empty());
        assert_eq!(
            agy.feed(
                b"it\",\"conversation_id\":\"conv-abc\"}\n\
                  {\"event\":\"user\",\"message\":{\"content\":\"hi\"}}\n\
                  {\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"All set.\\nMore\"}}\n"
            ),
            vec![
                HeadlessEvent::Init("conv-abc".into()),
                HeadlessEvent::TurnStart,
                HeadlessEvent::TurnEnd("All set.".into()),
            ]
        );
        // After capturing init once, further init lines are ignored while turn events keep working.
        assert_eq!(
            agy.feed(
                b"{\"event\":\"init\",\"conversation_id\":\"conv-other\"}\n\
                  {\"event\":\"assistant\"}\n"
            ),
            vec![HeadlessEvent::TurnStart]
        );

        let mut claude =
            HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Claude, false);
        assert_eq!(
            claude.feed(
                b"{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sid-1\"}\n\
                  {\"type\":\"assistant\",\"message\":{}}\n\
                  {\"type\":\"result\",\"result\":\"Done\"}\n"
            ),
            vec![
                HeadlessEvent::Init("sid-1".into()),
                HeadlessEvent::TurnStart,
                HeadlessEvent::TurnEnd("Done".into()),
            ]
        );

        let mut known = HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Agy, true);
        assert_eq!(
            known.feed(b"{\"event\":\"init\",\"conversation_id\":\"conv-abc\"}\n"),
            Vec::<HeadlessEvent>::new()
        );
    }

    #[test]
    fn headless_stream_scanner_shrinks_buffer_after_large_line() {
        let mut scan = HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Claude, true);
        let big = vec![b'a'; 512 << 10];
        assert!(scan.feed(&big).is_empty());
        assert!(scan.buf.capacity() >= 512 << 10);
        assert!(scan.feed(b"\n").is_empty());
        assert!(
            scan.buf.capacity() <= HeadlessStreamScanner::SHRINK_BYTES,
            "buf stayed large: {}",
            scan.buf.capacity()
        );
    }

    #[test]
    fn record_output_with_handles_mid_line_feed_attach_and_reclaim() {
        let home = temp("midline");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Claude,
            ..Session::new("m", "claude", "claude", info, None, &home)
        };
        let mut scan = HeadlessStreamScanner::new(s.kind, false);

        // Start a line while `feed` is None (buffers partial bytes in `scan.buf`).
        let (_, ev1) = s.record_output_with(br#"{"type":"result","#, Some(&mut scan));
        assert!(ev1.is_empty());
        assert!(!scan.buf.is_empty());

        // Attach `feed` mid-line; cold snapshot loads the partial bytes from the log.
        let (_snap, _total, _sub) = s.attach_feed_snapshot();
        // Complete the line while `feed` is Some: single-pass parse emits TurnEnd and resets `scan.buf`.
        let (_, ev2) = s.record_output_with(br#""result":"Finished ok"}"#, Some(&mut scan));
        assert!(ev2.is_empty());
        let (_, ev3) = s.record_output_with(b"\n", Some(&mut scan));
        assert_eq!(ev3, vec![HeadlessEvent::TurnEnd("Finished ok".into())]);
        assert!(scan.buf.is_empty(), "partial buffer cleared on handoff");

        // Reclaim `feed` cleanly (no partial line) and process the next event with `feed` == None.
        assert!(!s.feed.lock().unwrap().as_ref().unwrap().has_partial_line());
        *s.feed.lock().unwrap() = None;
        let (_, ev4) = s.record_output_with(
            br#"{"type":"assistant","message":{}}"#.as_slice(),
            Some(&mut scan),
        );
        assert!(ev4.is_empty());
        let (_, ev5) = s.record_output_with(b"\n", Some(&mut scan));
        assert_eq!(ev5, vec![HeadlessEvent::TurnStart]);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn agy_step_update_emits_turn_start_with_and_without_feed() {
        let home = temp("agy-step-update");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Agy,
            ..Session::new("a", "agy", "agy", info, None, &home)
        };
        let mut scan = HeadlessStreamScanner::new(s.kind, true);

        let step_line = br#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"tool","tool_name":"read_file"}}"#;
        let result_line =
            br#"{"event":"result","result":{"status":"SUCCESS","response":"All good."}}"#;

        // With `feed == None` (scanner path).
        let (_, evs) =
            s.record_output_with(&[step_line.as_slice(), b"\n"].concat(), Some(&mut scan));
        assert_eq!(evs, vec![HeadlessEvent::TurnStart]);
        let (_, evs) =
            s.record_output_with(&[result_line.as_slice(), b"\n"].concat(), Some(&mut scan));
        assert_eq!(evs, vec![HeadlessEvent::TurnEnd("All good.".into())]);

        // With `feed == Some` (single-pass feed + scanner path).
        let (_snap, _total, _sub) = s.attach_feed_snapshot();
        let (_, evs) =
            s.record_output_with(&[step_line.as_slice(), b"\n"].concat(), Some(&mut scan));
        assert_eq!(evs, vec![HeadlessEvent::TurnStart]);
        let (_, evs) =
            s.record_output_with(&[result_line.as_slice(), b"\n"].concat(), Some(&mut scan));
        assert_eq!(evs, vec![HeadlessEvent::TurnEnd("All good.".into())]);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn bounded_shard_pool_shares_threads_across_sessions() {
        let count = shard_count();
        assert!((2..=4).contains(&count));
        let home = temp("shard-pool");
        let reg = Registry::new(home.clone());
        let pool = OutMuxPool::new(count);
        let mut writers = Vec::new();
        let mut sessions = Vec::new();

        for i in 0..12 {
            let pid = 10_000 + i;
            reg.record_exit(pid, 0);
            let (entry, mut tx, session) = pipe_entry(&format!("s{i}"), pid, &home, &reg);
            tx.write_all(format!("hello-{i}\n").as_bytes()).unwrap();
            pool.register(entry).unwrap();
            writers.push(tx);
            sessions.push((i, session));
        }

        let started = pool.started_shards();
        assert_eq!(started.len(), count);
        let unique_ids: std::collections::HashSet<_> =
            started.iter().map(|s| s.thread_id).collect();
        assert_eq!(unique_ids.len(), count);
        assert!(unique_ids.len() <= 4);
        for s in &started {
            assert!(s.thread_name.starts_with("out-mux-"), "{}", s.thread_name);
        }

        // Close all pipes so every session drains and finalizes cleanly.
        drop(writers);
        let deadline = Instant::now() + Duration::from_secs(5);
        for (i, session) in &sessions {
            while session.snapshot().status == Status::Running {
                assert!(
                    Instant::now() < deadline,
                    "session s{i} did not finalize on EOF"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let log = session.log.lock().unwrap().tail(256);
            assert_eq!(String::from_utf8_lossy(&log), format!("hello-{i}\n"));
        }
        for s in &started {
            wait_counts(s, 0, 0, deadline);
        }
        pool.shutdown_and_join();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn flooding_session_does_not_starve_peer_on_same_shard() {
        let home = temp("shard-fairness");
        let reg = Registry::new(home.clone());
        let shard = OutMuxShard::start("out-mux-test-fair".into()).unwrap();

        reg.record_exit(20_001, 0);
        reg.record_exit(20_002, 0);
        let (flood_entry, mut flood_tx, flood_session) = pipe_entry("flood", 20_001, &home, &reg);
        let (peer_entry, mut peer_tx, peer_session) = pipe_entry("peer", 20_002, &home, &reg);
        let (_id, peer_rx) = peer_session.hub.subscribe();

        shard.register(flood_entry);
        shard.register(peer_entry);

        const CHUNK_LEN: usize = 32 * 1024;
        const CHUNKS: usize = 256; // 8 MiB total, >> OUT_READ_BUDGET (64 KiB)
        let writer = std::thread::spawn(move || {
            let chunk = vec![b'f'; CHUNK_LEN];
            for _ in 0..CHUNKS {
                flood_tx.write_all(&chunk).unwrap();
            }
        });

        let wait_start = Instant::now();
        while flood_session.out_bytes.load(Ordering::Relaxed) == 0 {
            assert!(
                wait_start.elapsed() < Duration::from_secs(5),
                "flood session did not start streaming"
            );
            std::thread::sleep(Duration::from_millis(1));
        }

        for i in 0..5 {
            let msg = format!("ping-{i}\n");
            let ask = Instant::now();
            peer_tx.write_all(msg.as_bytes()).unwrap();
            let mut got = String::new();
            while !got.contains(&msg) {
                assert!(
                    ask.elapsed() < Duration::from_secs(2),
                    "peer ping {i} stalled behind flood on same shard"
                );
                if let Ok(crate::hub::HubEvent::Output(d)) = peer_rx.try_recv() {
                    got.push_str(&String::from_utf8_lossy(&d));
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }

        writer.join().unwrap();
        drop(peer_tx);

        let deadline = Instant::now() + Duration::from_secs(5);
        while flood_session.snapshot().status == Status::Running
            || peer_session.snapshot().status == Status::Running
        {
            assert!(
                Instant::now() < deadline,
                "sessions did not finalize after EOF"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            flood_session.out_bytes.load(Ordering::Relaxed),
            (CHUNK_LEN * CHUNKS) as u64
        );
        wait_counts(&shard, 0, 0, deadline);

        shard.shutdown_and_join();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn closed_and_eof_sessions_are_removed_cleanly_from_shard() {
        let home = temp("shard-eof");
        let reg = Registry::new(home.clone());
        let shard = OutMuxShard::start("out-mux-test-eof".into()).unwrap();

        // s1 has its exit code ready before EOF; s2 receives its exit code after EOF (pending).
        reg.record_exit(30_001, 0);
        let (e1, mut tx1, s1) = pipe_entry("s1", 30_001, &home, &reg);
        let (e2, mut tx2, s2) = pipe_entry("s2", 30_002, &home, &reg);
        shard.register(e1);
        shard.register(e2);

        tx1.write_all(b"one").unwrap();
        drop(tx1);

        let deadline = Instant::now() + Duration::from_secs(5);
        while s1.snapshot().status == Status::Running {
            assert!(Instant::now() < deadline, "s1 did not finalize");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(s1.snapshot().exit_code, 0);
        wait_counts(&shard, 1, 0, deadline);

        // Close s2 before its exit code is recorded; it moves to pending_exits without blocking s3.
        tx2.write_all(b"two").unwrap();
        drop(tx2);
        wait_counts(&shard, 0, 1, deadline);

        reg.record_exit(30_003, 0);
        let (e3, mut tx3, s3) = pipe_entry("s3", 30_003, &home, &reg);
        let (_id, rx3) = s3.hub.subscribe();
        shard.register(e3);
        let ask = Instant::now();
        tx3.write_all(b"three").unwrap();
        let mut got = Vec::new();
        while got != b"three" {
            assert!(
                ask.elapsed() < Duration::from_millis(500),
                "s3 blocked behind pending exit of s2"
            );
            if let Ok(crate::hub::HubEvent::Output(d)) = rx3.try_recv() {
                got.extend_from_slice(&d);
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        // Release s2's exit code and close s3.
        reg.record_exit(30_002, 42);
        drop(tx3);
        while s2.snapshot().status == Status::Running || s3.snapshot().status == Status::Running {
            assert!(Instant::now() < deadline, "s2/s3 did not finalize");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(s2.snapshot().exit_code, 42);
        assert_eq!(s3.snapshot().exit_code, 0);
        wait_counts(&shard, 0, 0, deadline);

        shard.shutdown_and_join();
        let _ = std::fs::remove_dir_all(&home);
    }

    fn headless_claude_entry(
        tag: &str,
        policy_ctx: Option<protoagent_core::policy::PolicyContext>,
        with_cat_child: bool,
    ) -> (
        OutEntry,
        Option<std::fs::File>,
        Option<Arc<PtyChild>>,
        Arc<Session>,
        PathBuf,
    ) {
        let home = temp(tag);
        let reg = Registry::new(home.clone());
        let child = with_cat_child.then(|| {
            PtyChild::spawn_pipes_with_sandbox(
                "cat",
                home.to_str().unwrap(),
                &std::collections::BTreeMap::new(),
                None,
                |_| {},
            )
            .expect("spawn cat loopback")
        });
        let cat_out = child.as_ref().map(|c| {
            let f = c.take_reader_file().expect("cat stdout");
            crate::pty::set_nonblocking(&f).expect("nonblocking cat stdout");
            f
        });
        let pid = child.as_ref().map_or(40_001, |c| c.pid);
        let (rx, _tx) = std::io::pipe().unwrap();
        crate::pty::set_nonblocking(&rx).unwrap();
        let file = std::fs::File::from(std::os::fd::OwnedFd::from(rx));
        let info = SessionInfo {
            workdir: home.display().to_string(),
            status: Status::Running,
            pid,
            ..Default::default()
        };
        let session = Arc::new(Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Claude,
            ..Session::new("c", "claude", "claude", info, child.clone(), &home)
        });
        let entry = OutEntry {
            file: Some(file),
            session: Arc::clone(&session),
            reg,
            assign_lock: AssignLocks::default(),
            extractor: Extractor::disabled(session.extracted_path.clone()),
            headless_scan: HeadlessStreamScanner::new(
                protoagent_core::agent::AgentKind::Claude,
                true,
            ),
            driver: None,
            policy_ctx,
            pid,
            since_flush: Instant::now(),
            nval: false,
        };
        (entry, cat_out, child, session, home)
    }

    fn read_line_with_timeout(file: &mut std::fs::File, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while Instant::now() < deadline {
            match file.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.contains(&b'\n') {
                        break;
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => panic!("unexpected read error: {e}"),
            }
        }
        String::from_utf8(buf).expect("valid utf8 control_response")
    }

    fn cleanup_cat_child(child: Option<Arc<PtyChild>>, home: &Path) {
        if let Some(c) = child {
            let pid = c.pid;
            c.kill();
            let _ = nix::sys::wait::waitpid(nix::unistd::Pid::from_raw(pid), None);
        }
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn headless_claude_bypass_auto_allows_safety_check_bash() {
        let ctx = protoagent_core::policy::PolicyContext {
            cwd: PathBuf::from("/tmp"),
            allowed_paths: vec![PathBuf::from("/tmp")],
            unattended: true,
            max_auto_scope: protoagent_protocol::PermissionScope::Once,
            bypass: true,
        };
        let (mut entry, cat_out, child, session, home) =
            headless_claude_entry("claude-auto-allow", Some(ctx), true);
        let mut cat_out = cat_out.unwrap();
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": "req-safe",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": { "command": "rm -f $S/*.log $S/r[1-5]", "timeout": 600000 },
                "decision_reason_type": "safetyCheck",
                "classifier_approvable": false
            }
        });
        handle_chunk(&mut entry, format!("{line}\n").as_bytes());
        let reply_line = read_line_with_timeout(&mut cat_out, Duration::from_secs(2));
        let reply: serde_json::Value =
            serde_json::from_str(reply_line.trim_end()).expect("valid json reply");
        assert_eq!(reply["type"], "control_response");
        assert_eq!(reply["response"]["subtype"], "success");
        assert_eq!(reply["response"]["request_id"], "req-safe");
        assert_eq!(reply["response"]["response"]["behavior"], "allow");
        assert_eq!(
            reply["response"]["response"]["updatedInput"],
            line["request"]["input"]
        );
        assert!(session.asks.lock().unwrap().is_empty());
        assert!(session.snapshot().waiting_since.is_empty());
        cleanup_cat_child(child, &home);
    }

    #[test]
    fn headless_claude_bypass_auto_denies_denylisted_bash() {
        let ctx = protoagent_core::policy::PolicyContext {
            cwd: PathBuf::from("/tmp"),
            allowed_paths: vec![PathBuf::from("/tmp")],
            unattended: true,
            max_auto_scope: protoagent_protocol::PermissionScope::Once,
            bypass: true,
        };
        let (mut entry, cat_out, child, session, home) =
            headless_claude_entry("claude-auto-deny", Some(ctx), true);
        let mut cat_out = cat_out.unwrap();
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": "req-deny",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": { "command": "rm -rf /tmp/scratch" }
            }
        });
        handle_chunk(&mut entry, format!("{line}\n").as_bytes());
        let reply_line = read_line_with_timeout(&mut cat_out, Duration::from_secs(2));
        let reply: serde_json::Value =
            serde_json::from_str(reply_line.trim_end()).expect("valid json reply");
        assert_eq!(reply["response"]["request_id"], "req-deny");
        assert_eq!(reply["response"]["response"]["behavior"], "deny");
        assert!(reply["response"]["response"]["message"]
            .as_str()
            .unwrap()
            .contains("recursive forced delete"));
        assert!(session.asks.lock().unwrap().is_empty());
        assert!(session.snapshot().waiting_since.is_empty());
        cleanup_cat_child(child, &home);
    }

    #[test]
    fn headless_claude_bypass_keeps_interactive_tools_pending() {
        let ctx = protoagent_core::policy::PolicyContext {
            cwd: PathBuf::from("/tmp"),
            allowed_paths: vec![PathBuf::from("/tmp")],
            unattended: true,
            max_auto_scope: protoagent_protocol::PermissionScope::Once,
            bypass: true,
        };
        for tool in ["AskUserQuestion", "ExitPlanMode"] {
            let (mut entry, cat_out, child, session, home) = headless_claude_entry(
                &format!("claude-interactive-{tool}"),
                Some(ctx.clone()),
                true,
            );
            let mut cat_out = cat_out.unwrap();
            let line = serde_json::json!({
                "type": "control_request",
                "request_id": format!("req-{tool}"),
                "request": {
                    "subtype": "can_use_tool",
                    "tool_name": tool,
                    "input": {}
                }
            });
            handle_chunk(&mut entry, format!("{line}\n").as_bytes());
            let mut probe = [0u8; 64];
            assert!(matches!(
                cat_out.read(&mut probe),
                Err(e) if e.kind() == ErrorKind::WouldBlock
            ));
            assert!(session
                .asks
                .lock()
                .unwrap()
                .contains(&format!("req-{tool}")));
            assert!(!session.snapshot().waiting_since.is_empty());
            cleanup_cat_child(child, &home);
        }
    }

    #[test]
    fn headless_claude_non_bypass_keeps_bash_pending() {
        let ctx = protoagent_core::policy::PolicyContext {
            cwd: PathBuf::from("/tmp"),
            allowed_paths: vec![PathBuf::from("/tmp")],
            unattended: false,
            max_auto_scope: protoagent_protocol::PermissionScope::Once,
            bypass: false,
        };
        let (mut entry, cat_out, child, session, home) =
            headless_claude_entry("claude-no-bypass", Some(ctx), true);
        let mut cat_out = cat_out.unwrap();
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": "req-ask",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": { "command": "rm -f $S/*.log" }
            }
        });
        handle_chunk(&mut entry, format!("{line}\n").as_bytes());
        let mut probe = [0u8; 64];
        assert!(matches!(
            cat_out.read(&mut probe),
            Err(e) if e.kind() == ErrorKind::WouldBlock
        ));
        assert!(session.asks.lock().unwrap().contains("req-ask"));
        assert!(!session.snapshot().waiting_since.is_empty());
        cleanup_cat_child(child, &home);
    }

    #[test]
    fn headless_claude_bypass_missing_child_falls_back_to_pending_ask() {
        let ctx = protoagent_core::policy::PolicyContext {
            cwd: PathBuf::from("/tmp"),
            allowed_paths: vec![PathBuf::from("/tmp")],
            unattended: true,
            max_auto_scope: protoagent_protocol::PermissionScope::Once,
            bypass: true,
        };
        let (mut entry, _cat_out, child, session, home) =
            headless_claude_entry("claude-no-child", Some(ctx), false);
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": "req-orphan",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": { "command": "rm -f $S/*.log" }
            }
        });
        handle_chunk(&mut entry, format!("{line}\n").as_bytes());
        assert!(session.asks.lock().unwrap().contains("req-orphan"));
        assert!(!session.snapshot().waiting_since.is_empty());
        cleanup_cat_child(child, &home);
    }
}
