use crate::hub::{Hub, HubEvent};
use crate::lock_order::{self, Ranked, RankedGuard, RankedRwLock};
use crate::log::RotatingLog;
use crate::pty::PtyChild;
use crate::turn::{Event, Turn};
use protoagent_protocol::{Health, SessionInfo};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// `(mtime, len)` of a file a cached result was read from.
pub type LoopKey = (Option<std::time::SystemTime>, u64);

/// Cached result of `own_scope(pid)` with a post-spawn grace window before caching `None`.
#[derive(Debug, Clone)]
pub struct ScopeCache {
    pub pid: i32,
    pub path: Option<PathBuf>,
    pub first_seen: std::time::Instant,
    pub settled: bool,
}

type ExitWaker = Arc<dyn Fn() + Send + Sync>;

/// Exit codes recorded by the reaper together with active `wait_exit` / `watch_exit` waiters so
/// bounded pruning never discards a code a reader or terminal manager is still waiting for.
#[derive(Default)]
pub struct ExitsState {
    codes: HashMap<i32, (i32, std::time::Instant)>,
    waiting: HashMap<i32, usize>,
    wakers: HashMap<i32, Vec<ExitWaker>>,
}

fn decrement_waiting(st: &mut ExitsState, pid: i32) {
    if let Some(count) = st.waiting.get_mut(&pid) {
        if *count <= 1 {
            st.waiting.remove(&pid);
        } else {
            *count -= 1;
        }
    }
}

struct WaitingGuard<'a> {
    exits: &'a Ranked<ExitsState, { lock_order::SIGNAL }>,
    pid: i32,
    active: bool,
}

impl Drop for WaitingGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut st = self.exits.lock().unwrap_or_else(|e| e.into_inner());
        decrement_waiting(&mut st, self.pid);
    }
}

pub use protoagent_protocol::Status;

/// The named session is not in the registry; answered with `ERR_NOT_FOUND`.
#[derive(Debug, thiserror::Error)]
#[error("session \"{0}\" not found")]
pub struct SessionNotFound(pub String);

/// With Claude hooks (`{hooks}`) or native OSC 7501 (`agy`) the agent reports its turns,
/// so a fresh run starts idle: nothing to do until the first prompt. Sessions started by an
/// older build call `notify --kind stop`.
pub fn reports_turns_for(kind: protoagent_core::agent::AgentKind, cmd: &str) -> bool {
    cmd.contains("protoagent hook")
        || cmd.contains(" notify --kind stop")
        || kind.caps().osc7501_turns
}

pub fn reports_turns(profile_name: &str, cmd: &str) -> bool {
    reports_turns_for(
        protoagent_core::agent::AgentKind::from_name(profile_name),
        cmd,
    )
}

/// Last normalized turn outcome and compaction capability observed from a driver-backed session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnOutcome {
    /// Strictly monotonic counter incremented on each `TurnEnd` (and `AuthRequired`).
    pub seq: u64,
    pub stop_reason: String,
    pub error: Option<String>,
    pub error_kind: Option<protoagent_protocol::events::TurnErrorKind>,
    pub can_compact: bool,
}

static NEXT_SESSION_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Daemon session. name = assignment id.
pub struct Session {
    /// Process-unique monotonic id distinguishing live reopens from respawned processes.
    pub instance_id: u64,
    pub name: String,
    pub profile_name: String,
    pub cmd: String,
    pub workdir: PathBuf,
    pub info: Ranked<SessionInfo, { lock_order::INFO }>,
    pub hub: Hub,
    pub log: Ranked<RotatingLog, { lock_order::LOG }>,
    /// the session's terminal as the agent drew it; allocated lazily on first use and dropped
    /// when a session stops (`screen_locked` rebuilds from `SCREEN_TAIL`)
    pub screen: Ranked<Option<crate::screen::Screen>, { lock_order::SCREEN }>,
    /// last PTY size packed as `(cols << 16) | rows` so lazy `Screen` creation matches the PTY
    pub last_size: AtomicU32,
    /// unix seconds when `feed` was first seen with 0 hub subscribers (0 = active or absent)
    pub feed_idle_since: AtomicU64,
    /// a stopped session loaded at start: its screen is built from the log tail on first use
    /// (`screen_locked`), not for every session before the socket is bound
    pub screen_pending: AtomicBool,
    /// busy, idle or waiting, by asker: the only owner of `info`'s turn fields, projected
    /// into each snapshot (lock order: turn, then info)
    pub turn: Ranked<Turn, { lock_order::TURN }>,
    pub child: Ranked<Option<Arc<PtyChild>>, { lock_order::CHILD }>,
    /// Shared-server peer handle for sessions running over `SessionChannel::MultiplexedPeer`
    /// (`None` for PTY and `DedicatedPipe` sessions). Never locked while `child` is held.
    pub peer_control: Ranked<Option<Arc<crate::channel::SharedPeerControl>>, { lock_order::CHILD }>,
    pub finalizing: AtomicBool,
    pub user_stopped: AtomicBool,
    pub out_bytes: AtomicU64,
    pub peak_mem_kb: AtomicU64,
    /// current RSS (KB) and process count of the session tree — written by watchdog
    pub rss_kb: AtomicU64,
    pub pids: AtomicU64,
    pub cpu_ms: AtomicU64,
    pub cpu_pct: AtomicU64,
    pub disk_read: AtomicU64,
    pub disk_write: AtomicU64,
    /// cached systemd scope lookup for the child with this pid (watchdog): positive hits settle
    /// immediately; negative lookups settle after a short post-spawn grace window; a restart
    /// brings a new pid
    pub scope: Ranked<Option<ScopeCache>, { lock_order::LEAF }>,
    /// incremental loop scan of the transcript, its last result, and the `(mtime, len)` read at
    pub loop_scan: Ranked<
        Option<(
            LoopKey,
            protoagent_core::stats::LoopScan,
            protoagent_core::stats::IncrementalLoopScan,
        )>,
        { lock_order::LEAF },
    >,
    /// a hash of the transcript's artifacts as the watchdog last saw them; 0 = not seen yet
    pub arts_sig: AtomicU64,
    pub extracted_path: PathBuf,
    pub stats_path: PathBuf,
    /// the profile's `detect.dir` template: where Claude/Codex keeps this session's transcript
    /// ("" = default folder; set by spawn, the watchdog reads it)
    pub detect_dir: String,
    /// the profile's `detect.db` path: where Agy/OpenCode keeps its database
    /// ("" = default location; set by spawn, the watchdog reads it)
    pub detect_db: String,
    /// headless stream-json session over pipes: output is NDJSON, not VT100 terminal bytes
    pub headless: bool,
    /// the agent family, for its capabilities (`AgentCaps`); spawn sets it from the profile
    pub kind: protoagent_core::agent::AgentKind,
    /// whole lines the daemon adds to a headless output: input the agent does not echo
    /// (`AgentCaps::echoes_input`) and its stderr lines; `record_output` writes them at the
    /// next line boundary. Shared with the stderr reader, which starts before the session
    pub echo: Arc<Ranked<Vec<u8>, { lock_order::ECHO }>>,
    /// the output so far ends with a whole line: an echo may go in without splitting one
    pub at_line_start: AtomicBool,
    /// `can_use_tool` request ids the headless agent waits on: each is answered once, and a
    /// cancelled one is not answered at all
    pub asks: Ranked<std::collections::BTreeSet<String>, { lock_order::LEAF }>,
    /// our control requests to the headless agent waiting for its `control_response`, by
    /// request id (`Manager::control`)
    /// a headless session's feed (`core::feed::Stream`), built from the log by the first
    /// attach that asks for it, then fed with the output under the log's lock
    pub feed: Ranked<Option<protoagent_core::feed::Stream>, { lock_order::FEED }>,
    pub replies: Ranked<
        std::collections::HashMap<
            String,
            std::sync::mpsc::Sender<Result<serde_json::Value, String>>,
        >,
        { lock_order::LEAF },
    >,
    /// Priority-separated mailbox for a single-owner ACP/RPC `SessionDriver` living on
    /// `out-mux-<k>` (`None` for PTY and legacy `stream-json` sessions).
    pub driver_mailbox: Option<Arc<crate::driver_runtime::DriverMailbox>>,
    /// Compact turn-level recovery anchor persisted off-shard by `registry-persist`
    /// (`turn_recovery.json`), keeping `out-mux-<k>` free of `atomic_write`/`fsync`.
    pub turn_recovery: Ranked<protoagent_core::acp::TurnRecoveryState, { lock_order::LEAF }>,
    /// Latest typed turn outcome and compaction state for pipeline `TurnErrorKind` reactions.
    pub last_turn_outcome: Ranked<TurnOutcome, { lock_order::LEAF }>,
}

/// Guard dereferencing to a lazily allocated [`crate::screen::Screen`] under `lock_order::SCREEN`.
///
/// Listed in `crates/daemon/clippy.toml` (`await-holding-invalid-types`); any new guard wrapper
/// around `Ranked*Guard` or `std::sync` lock guards must be listed there too because
/// `clippy::await_holding_invalid_type` does not recurse into wrapper fields.
pub struct ScreenGuard<'a>(RankedGuard<'a, Option<crate::screen::Screen>, { lock_order::SCREEN }>);

impl std::ops::Deref for ScreenGuard<'_> {
    type Target = crate::screen::Screen;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("screen_locked initializes Screen")
    }
}

impl std::ops::DerefMut for ScreenGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("screen_locked initializes Screen")
    }
}

impl Session {
    /// Output into the feed, if one is kept; the caller holds the log's lock, as the append.
    pub fn feed_output(&self, data: &[u8]) {
        self.feed_output_with(data, |_| {});
    }

    /// Output into the feed, if one is kept, invoking `on_event` once per parsed JSON object.
    /// Returns `true` when the feed was present and consumed `data` (so the caller skips a
    /// second JSON parse).
    pub fn feed_output_with(&self, data: &[u8], on_event: impl FnMut(&serde_json::Value)) -> bool {
        let mut feed = self.feed.lock().unwrap();
        if let Some(s) = feed.as_mut() {
            s.push_with(data, on_event);
            // trimmed in steps: a drain per line would move the whole list each time
            if s.feed.items.len() > 2 * FEED_ITEMS {
                s.feed.keep_last(FEED_ITEMS);
            }
            true
        } else {
            false
        }
    }

    /// Builds or reuses the headless feed snapshot and subscribes atomically to `hub`.
    ///
    /// On a cold cache (`self.feed` is `None`), flushes and snapshots the segment list under
    /// `session.log`, releases `session.log` while reading and parsing up to 256 MiB from disk
    /// (preventing stalls in the `out-mux-<k>` reader shard), then re-acquires `session.log`,
    /// replays only delta bytes written concurrently (or falls back to `HEADLESS_TAIL` if a
    /// rotation deleted a segment mid-read), serializes `&s.feed` without cloning, and subscribes.
    pub fn attach_feed_snapshot(&self) -> (Vec<u8>, u64, (u64, crate::hub::HubRx)) {
        self.attach_feed_snapshot_with_wake(None)
    }

    pub fn attach_feed_snapshot_with_wake(
        &self,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> (Vec<u8>, u64, (u64, crate::hub::HubRx)) {
        let sub = |s: &Self| match &wake {
            Some(w) => s.hub.subscribe_with_wake(Arc::clone(w)),
            None => s.hub.subscribe(),
        };
        // Fast path: feed already built.
        let plan = {
            let mut log = self.log.lock().unwrap();
            let mut feed = self.feed.lock().unwrap();
            if let Some(s) = feed.as_mut() {
                s.feed.keep_last(FEED_ITEMS);
                let snap = s.snapshot();
                let total = log.total_len();
                let sub = sub(self);
                self.feed_idle_since.store(0, Ordering::Relaxed);
                return (snap, total, sub);
            }
            drop(feed);
            log.snapshot_plan()
        };
        let (snap_end, dropped, segments) = plan;
        // Fast cold attach runs entirely unlocked: bound disk reads to `fast_tail_limit` across
        // the snapshotted segment lengths (never reading past `snap_end`, so the subsequent delta
        // replay under `session.log` never duplicates lines).
        let fast_tail_limit = if self.driver_mailbox.is_some()
            || (self.kind.caps().headless && !self.kind.caps().has_transcript)
        {
            4 * 1024 * 1024
        } else {
            HEADLESS_TAIL
        };
        let mut built = protoagent_core::feed::Stream::for_kind(self.kind);
        let rebuilt = if snap_end > fast_tail_limit as u64 {
            let mut skip_partial_line = true;
            RotatingLog::stream_segments_tail(&segments, fast_tail_limit, |chunk| {
                let slice = if skip_partial_line {
                    if let Some(i) = chunk.iter().position(|&b| b == b'\n') {
                        skip_partial_line = false;
                        &chunk[i + 1..]
                    } else {
                        return;
                    }
                } else {
                    chunk
                };
                if !slice.is_empty() {
                    built.push(slice);
                }
            })
            .map(|()| built)
        } else {
            RotatingLog::stream_segments(&segments, |chunk| {
                built.push(chunk);
            })
            .map(|()| built)
        };
        let mut log = self.log.lock().unwrap();
        let mut feed = self.feed.lock().unwrap();
        let s = match feed.as_mut() {
            Some(existing) => existing,
            None => {
                let mut stream = match rebuilt {
                    Some(mut built) if log.dropped_len() == dropped => {
                        let delta = log.total_len().saturating_sub(snap_end);
                        if delta > 0 {
                            let extra = log.tail(delta as usize);
                            built.push(&extra);
                        }
                        built
                    }
                    _ => {
                        // A segment rotated away or disappeared mid-read; rebuild from bounded tail.
                        let mut fallback = protoagent_core::feed::Stream::for_kind(self.kind);
                        fallback.push(&log.tail(HEADLESS_TAIL));
                        fallback
                    }
                };
                stream.feed.keep_last(FEED_ITEMS);
                feed.insert(stream)
            }
        };
        s.feed.keep_last(FEED_ITEMS);
        let snap = s.snapshot();
        let total = log.total_len();
        let sub = sub(self);
        self.feed_idle_since.store(0, Ordering::Relaxed);
        (snap, total, sub)
    }

    /// The feed as a snapshot line, built from the whole log the first time. `log` is the
    /// held lock: the snapshot and the subscription that follows see the same bytes.
    #[cfg(test)]
    pub fn feed_snapshot(&self, log: &mut crate::log::RotatingLog) -> Vec<u8> {
        let mut feed = self.feed.lock().unwrap();
        let s = feed.get_or_insert_with(|| {
            let mut s = protoagent_core::feed::Stream::for_kind(self.kind);
            s.push(&log.tail(usize::MAX));
            s
        });
        s.feed.keep_last(FEED_ITEMS);
        s.snapshot()
    }

    /// Session of assignment `name` (its log and data files are named after it); run counters
    /// start at zero. The one place a Session is built — fields used to be filled in twice.
    pub fn new(
        name: &str,
        profile_name: &str,
        cmd: &str,
        info: SessionInfo,
        child: Option<Arc<PtyChild>>,
        logs_dir: &std::path::Path,
    ) -> Self {
        let workdir = PathBuf::from(&info.workdir);
        let data = workdir.join(protoagent_core::store::ASSIGNMENTS_DIR);
        let running = info.status == Status::Running;
        let kind = info
            .agent_kind
            .unwrap_or_else(|| protoagent_core::agent::AgentKind::from_name(profile_name));
        Self {
            name: name.to_string(),
            profile_name: profile_name.to_string(),
            cmd: cmd.to_string(),
            workdir,
            info: Ranked::new(info),
            hub: Hub::new(),
            log: Ranked::new(RotatingLog::new(
                logs_dir.join(name),
                logs_dir.to_path_buf(),
            )),
            // Screen is allocated lazily on first use (`screen_locked`), saving several MiB
            // for headless and stopped sessions.
            screen: Ranked::new(None),
            // the PTY starts at 80×24 (PtyChild::spawn); resize() keeps both in step
            last_size: AtomicU32::new((80u32 << 16) | 24),
            feed_idle_since: AtomicU64::new(0),
            child: Ranked::new(child),
            peer_control: Ranked::new(None),
            finalizing: AtomicBool::default(),
            user_stopped: AtomicBool::default(),
            out_bytes: AtomicU64::default(),
            peak_mem_kb: AtomicU64::default(),
            rss_kb: AtomicU64::default(),
            pids: AtomicU64::default(),
            cpu_ms: AtomicU64::default(),
            cpu_pct: AtomicU64::default(),
            disk_read: AtomicU64::default(),
            disk_write: AtomicU64::default(),
            scope: Ranked::new(None),
            loop_scan: Ranked::new(None),
            arts_sig: AtomicU64::default(),
            screen_pending: AtomicBool::new(false),
            asks: Ranked::default(),
            replies: Ranked::default(),
            driver_mailbox: None,
            turn_recovery: Ranked::default(),
            last_turn_outcome: Ranked::default(),
            instance_id: NEXT_SESSION_INSTANCE.fetch_add(1, Ordering::Relaxed),
            feed: Ranked::default(),
            turn: Ranked::new({
                let mut t = Turn::default();
                if running {
                    t.apply(
                        &Event::Start {
                            idle: reports_turns_for(kind, cmd),
                        },
                        "",
                    );
                }
                t
            }),
            extracted_path: data.join(format!("{name}.extracted.json")),
            stats_path: data.join(format!("{name}.stats.json")),
            detect_dir: String::new(),
            detect_db: String::new(),
            headless: false,
            kind,
            echo: Arc::default(),
            at_line_start: AtomicBool::new(true),
        }
    }

    /// The screen, allocated lazily and built from the log tail first if it is still pending.
    /// `log` is the session's log, locked by the caller: the screen is fed under it, so the
    /// snapshot and the log offset agree (lock order: log, then screen).
    pub fn screen_locked(&self, log: &mut RotatingLog) -> ScreenGuard<'_> {
        let mut guard = self.screen.lock().unwrap();
        let pending = self.screen_pending.swap(false, Ordering::AcqRel);
        if guard.is_none() {
            let packed = self.last_size.load(Ordering::Relaxed);
            let cols = ((packed >> 16) as u16).max(1);
            let rows = ((packed & 0xffff) as u16).max(1);
            let mut scr = crate::screen::Screen::new(cols, rows);
            if pending {
                scr.feed(&log.tail(SCREEN_TAIL));
            }
            *guard = Some(scr);
        } else if pending {
            if let Some(scr) = guard.as_mut() {
                scr.feed(&log.tail(SCREEN_TAIL));
            }
        }
        ScreenGuard(guard)
    }

    /// Last applied PTY dimensions `(cols, rows)`.
    pub fn size(&self) -> (u16, u16) {
        let packed = self.last_size.load(Ordering::Relaxed);
        (
            ((packed >> 16) as u16).max(1),
            ((packed & 0xffff) as u16).max(1),
        )
    }

    /// Resizes the PTY and the daemon's copy of the screen atomically under
    /// `child` (`CHILD`) -> `screen` (`SCREEN`).
    ///
    /// Serializing `TIOCSWINSZ`, `Screen::resize`, `last_size`, and `HubEvent::Size` prevents
    /// concurrent resizes from leaving the PTY, screen snapshot, and clients out of sync.
    pub fn resize(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let child_guard = self.child.lock().unwrap();
        let has_child = if let Some(child) = child_guard.as_ref() {
            child.resize(cols, rows)?;
            true
        } else {
            false
        };
        let mut screen = self.screen.lock().unwrap();
        if let Some(scr) = screen.as_mut() {
            scr.resize(cols, rows);
        }
        self.last_size
            .store(((cols as u32) << 16) | (rows as u32), Ordering::Relaxed);
        if has_child {
            self.hub.broadcast(&HubEvent::Size(cols, rows));
        }
        Ok(())
    }

    pub fn status(&self) -> Status {
        self.info.lock().unwrap().status
    }

    /// Input from the user answers a waiting agent, except focus reports (`CSI I` / `CSI O`)
    /// and SGR mouse wheel/motion reports: the terminal sends those when its pane gains focus
    /// or the pointer scrolls over it, nobody answered anything. Clicks still count.
    /// Headless input written to the agent: kept for the output if the agent will not echo it.
    pub fn queue_echo(&self, data: &[u8]) {
        if self.headless && !self.kind.caps().echoes_input {
            push_bounded_echo(&mut self.echo.lock().unwrap(), data, MAX_ECHO_BYTES);
        }
    }

    /// Records user input sent to the session.
    ///
    /// For headless sessions, an NDJSON line that the backend recognizes as
    /// [`protoagent_core::backend::HeadlessEvent::TurnStart`] immediately starts a turn
    /// (`Event::Submit`) so the UI reflects busy state before the agent writes its first output
    /// line. For PTY sessions (and non-turn-start headless input), strips passive focus/mouse
    /// escapes and clears any active wait (`Event::Input`).
    pub fn user_input(&self, data: &[u8]) -> bool {
        if self.headless {
            if let Some(proto) = protoagent_core::backend::backend(self.kind).headless() {
                if let Ok(text) = std::str::from_utf8(data) {
                    if text.lines().any(|line| {
                        line.trim_start().starts_with('{')
                            && matches!(
                                proto.parse_event(line, false),
                                Some(protoagent_core::backend::HeadlessEvent::TurnStart)
                            )
                    }) {
                        return self.on_turn(Event::Submit);
                    }
                }
            }
        }
        let mut rest = data;
        while let Some(r) = rest
            .strip_prefix(b"\x1b[I")
            .or_else(|| rest.strip_prefix(b"\x1b[O"))
            .or_else(|| skip_passive_mouse(rest))
        {
            rest = r;
        }
        let cleared = !rest.is_empty() && self.on_turn(Event::Input);
        if cleared {
            // which bytes count as an answer: the one thing a log can't reconstruct later
            let head = String::from_utf8_lossy(&rest[..rest.len().min(24)]);
            ddebug!("state", "{}: waiting cleared by input {head:?}", self.name);
        }
        cleared
    }

    /// Feeds a signal about the agent's turn. True if that changed anything clients see.
    /// Only a running agent can wait for anything; a run's start and end come from
    /// `set_status`.
    pub fn on_turn(&self, ev: Event) -> bool {
        let mut turn = self.turn.lock().unwrap();
        if self.info.lock().unwrap().status != Status::Running {
            return false;
        }
        let changed = turn.apply(&ev, &protoagent_protocol::now_rfc3339());
        // the journal of turn events; keystrokes and bells only when they changed something
        if changed || !matches!(ev, Event::Input | Event::Bell(_)) {
            ddebug!("turn", "{}: {ev:?} changed={changed}", self.name);
        }
        changed
    }

    /// `(status, idle, waiting, exit_code, turn_seq)` under one `turn → info` hold.
    pub fn step_state(&self) -> (Status, bool, bool, i32, u64) {
        let t = self.turn.lock().unwrap();
        let i = self.info.lock().unwrap();
        (i.status, t.idle(), t.waiting(), i.exit_code, t.turn_seq())
    }

    /// Snapshot of the latest typed turn outcome reported by a driver-backed session.
    pub fn last_turn_outcome(&self) -> TurnOutcome {
        self.last_turn_outcome.lock().unwrap().clone()
    }

    /// OS PID of this session's dedicated child or shared multiplexed server, if running.
    /// Acquires `child` and `peer_control` sequentially so two `CHILD` ranks are never nested.
    pub fn live_pid(&self) -> Option<i32> {
        let dedicated = self.child.lock().unwrap().as_ref().map(|c| c.pid);
        if dedicated.is_some() {
            return dedicated;
        }
        self.peer_control.lock().unwrap().as_ref().map(|p| p.pid())
    }

    pub fn set_status(&self, s: Status, exit_code: i32) {
        {
            let mut turn = self.turn.lock().unwrap();
            let mut info = self.info.lock().unwrap();
            info.status = s;
            info.exit_code = exit_code;
            // a new run or an exit: whatever the agent waited for is gone
            let ev = if s == Status::Running {
                Event::Start {
                    idle: reports_turns_for(self.kind, &self.cmd),
                }
            } else {
                Event::Exit
            };
            turn.apply(&ev, "");
            if s == Status::Running {
                info.started_at = protoagent_protocol::now_rfc3339();
                info.finished_at = String::new();
                info.pid = self.live_pid().unwrap_or(0);
            } else {
                info.finished_at = protoagent_protocol::now_rfc3339();
                info.pid = 0;
            }
        }
        let code = if s == Status::Running { 0 } else { exit_code };
        self.hub.send_status(s.as_str(), code);
    }

    /// Snapshot + live metrics (stopped sessions have rss/pids = 0).
    pub fn snapshot(&self) -> SessionInfo {
        // lock order: turn, then info (`Registry` doc comment), so status and turn cannot tear
        // across a concurrent `set_status`
        let turn = self.turn.lock().unwrap();
        let mut info = self.info.lock().unwrap().clone();
        info.agent_kind = Some(self.kind);
        // the turn fields are never stored in `info`: they are always this projection
        turn.project(&mut info);
        drop(turn);
        let running = info.status == Status::Running;
        info.rss_kb = if running {
            self.rss_kb.load(Ordering::Relaxed)
        } else {
            0
        };
        info.pids = if running {
            self.pids.load(Ordering::Relaxed)
        } else {
            0
        };
        if !running {
            // the watchdog stops counting once the session ends
            info.subagents_active = 0;
            info.loop_active = false;
            info.loop_interval_secs = None;
        }
        info.peak_kb = self.peak_mem_kb.load(Ordering::Relaxed);
        info.out_bytes = self.out_bytes.load(Ordering::Relaxed);
        info.cpu_ms = self.cpu_ms.load(Ordering::Relaxed);
        info.cpu_pct = if running {
            self.cpu_pct.load(Ordering::Relaxed)
        } else {
            0
        };
        info.disk_read = self.disk_read.load(Ordering::Relaxed);
        info.disk_write = self.disk_write.load(Ordering::Relaxed);
        info
    }

    /// Finalization (idempotent): sets terminal status, closes the active `.log` FD, runs
    /// `before_done` (e.g. writing run stats to disk) with no locks held, and only then
    /// signals `PtyChild::set_done` so `stop()` / shutdown cannot exit mid-write.
    pub fn finalize_with(&self, exit_code: i32, before_done: impl FnOnce(Status)) {
        if self.finalizing.swap(true, Ordering::SeqCst) {
            return;
        }
        let user_stopped = self.user_stopped.load(Ordering::SeqCst);
        let interactive_sigint = !self.headless && protoagent_protocol::is_sigint_exit(exit_code);
        let status = if user_stopped || exit_code == 0 || interactive_sigint {
            Status::Stopped
        } else {
            Status::Failed
        };
        self.set_status(status, exit_code);
        self.log.lock().unwrap().close();
        // Reclaim the terminal emulator grid immediately on stop; attaches rebuild from log tail.
        if !self.headless {
            *self.screen.lock().unwrap() = None;
            self.screen_pending.store(true, Ordering::Release);
        }
        let child = self.child.lock().unwrap().take();
        let peer_control = self.peer_control.lock().unwrap().take();
        before_done(status);
        if let Some(c) = child {
            c.set_done(); // stop() waits for exactly this
        }
        if let Some(p) = peer_control {
            p.set_done();
        }
    }

    /// Finalization (idempotent).
    pub fn finalize(&self, exit_code: i32) {
        self.finalize_with(exit_code, |_| {});
    }
}

/// Upper bound on buffered headless echo / stderr NDJSON lines waiting for the next
/// stdout line boundary (`docs/ARCHITECTURE.md` §3.2: no unbounded queues).
pub(crate) const MAX_ECHO_BYTES: usize = 256 * 1024;

/// Appends `data` to `buf`, dropping the oldest complete `\n`-delimited lines if the
/// buffer would exceed `max_bytes`. Drops a single chunk larger than `max_bytes` rather
/// than breaking NDJSON framing.
pub(crate) fn push_bounded_echo(buf: &mut Vec<u8>, data: &[u8], max_bytes: usize) {
    if data.is_empty() || data.len() > max_bytes {
        return;
    }
    let needed = buf.len().saturating_add(data.len());
    if needed > max_bytes {
        let excess = needed - max_bytes;
        let cut = buf[excess..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| excess + p + 1)
            .unwrap_or(buf.len());
        buf.drain(..cut);
    }
    buf.extend_from_slice(data);
}

/// Log bytes a stopped session's screen is rebuilt from.
pub const SCREEN_TAIL: usize = 512 * 1024;
/// The replay of a headless session's log on attach: its feed is rebuilt from it, so it is
/// far longer than a screen's tail.
/// shortcut: a bounded tail, not the whole log (up to 4 × 64 MB, read under the log lock);
/// serve the feed from the daemon if sessions outgrow it.
/// Items a headless session's feed keeps; a view draws its newest ones.
pub const FEED_ITEMS: usize = 2000;

pub const HEADLESS_TAIL: usize = 16 * 1024 * 1024;

/// Cloneable registry: Arc inside.
///
/// # Lock order
///
/// A lock on the left may be held while taking one on its right, never the reverse:
///
/// - `Manager::spawn_lock` → everything below: a spawn holds it across registry lookups,
///   and the new session's `child` (while `live_sessions()` and `persist_now()` run outside it).
///   Nothing takes it while holding another lock.
/// - `persist_lock` → `sessions` (`RwLock`, read-mostly) → `Session::turn` → `Session::info`
///   (`persist_now` snapshots every session).
/// - `sessions` → `Session::child` (`health`), `sessions` → `Session::turn` → `Session::info`
///   (`sid_taken`, `list`, watchdog), `sessions` → `exits` (watchdog prunes it).
/// - `Session::turn` → `Session::info` (`on_turn`, `set_status`).
/// - `Session::info` → `Session::child` (`set_status` reads the pid); the watchdog lets go
///   of `child` before taking `info` for that reason.
/// - `Session::log` → `Session::screen` and `Session::log` → `Hub` subscribers: the PTY reader
///   appends, feeds the screen and broadcasts under the log lock; attach reads the tail or
///   the screen snapshot and subscribes under it. A stopped session's screen is built from
///   the log tail on first use, under the log lock too (`Session::screen_locked`).
/// - `Manager::assign_lock` is a per-project leaf: it guards one project's assignment files
///   only, and its holders (`assignments.rs`, `moves.rs`, discovery, `follow_session_id`) take
///   no other lock under it and call `reg.projects_changed()` / `ensure` / `delete` only after
///   releasing it.
/// - `Manager::watch_cache` → `sessions` (`watch_update` lists under it, one build per
///   generation).
/// - `Session::child` → `PtyChild::done` (`finish` sets it while taking the child).
/// - `pid_index`, `exits`, `changes`, `PersistWorker::state`, `PtyChild::done` and the
///   `PtyChild` input queue and master locks are leaves.
///
/// These locks are `lock_order::Ranked` / `RankedRwLock`: debug builds panic on an acquire
/// against this order, as the total order `spawn_lock` → `persist_lock` → `sessions` → turn →
/// info → child → log → screen → feed → echo → the leaves (`asks`, `replies`, `scope`,
/// `loop_scan`, `pid_index`) → the condvar leaves (`exits`, `changes`, `PtyChild::done`). A
/// condvar wait (`RankedGuard::wait_timeout_while`) lets go of the rank while the lock is
/// released. `assign_lock`, `watch_cache`, `PersistWorker` and the `PtyChild` input queue and
/// master are not ranked.
#[derive(Clone)]
pub struct Registry {
    /// Declared first so Rust drops it before `sessions`, `persist_lock`, and `shutdown`;
    /// `PersistWorker::drop` flushes and joins `registry-persist` while those remain alive.
    persist_worker: Arc<PersistWorker>,
    pub sessions: Arc<RankedRwLock<HashMap<String, Arc<Session>>, { lock_order::SESSIONS }>>,
    /// pid → live session for O(1) reaper lookup (updated on spawn, exit finalize, and delete).
    pub pid_index: Arc<Ranked<HashMap<i32, Arc<Session>>, { lock_order::LEAF }>>,
    /// pid → exit code. Written by the reaper thread, read by the session reader on EOF.
    /// The condvar wakes readers waiting for a code (`record_exit`, `wait_exit`).
    pub exits: Arc<(
        Ranked<ExitsState, { lock_order::SIGNAL }>,
        std::sync::Condvar,
    )>,
    /// protoagent home this daemon serves: sessions.json, logs, the index, agents.d, projects,
    /// recents, General and the GitHub cache all derive from it
    pub home: PathBuf,
    pub logs_dir: PathBuf,
    /// Daemon is shutting down: it stops sessions itself — in sessions.json they remain
    /// running so the next start brings them back (resume-on-start).
    pub shutdown: Arc<AtomicBool>,
    /// snapshot+write sessions.json one at a time — a later snapshot is not overwritten by an earlier one.
    persist_lock: Arc<Ranked<(), { lock_order::PERSIST }>>,
    /// `(all_gen, lifecycle_gen)` generations; watchers wait on `all_gen` while `pipeline-watch`
    /// waits on `lifecycle_gen` so pure metrics pushes do not wake the pipeline engine.
    changes: Arc<(
        Ranked<(u64, u64), { lock_order::SIGNAL }>,
        std::sync::Condvar,
    )>,
    /// Async generation broadcast for the Tokio Unix socket server's `Watch` / `WatchDelta` tasks.
    watch_gen: Arc<tokio::sync::watch::Sender<u64>>,
    /// generation of project data clients cache (`SessionsUpdate::projects_gen`)
    projects_gen: Arc<AtomicU64>,
    /// pushed revision counters for `Request::WatchDelta` clients (initialized to 1)
    health_rev: Arc<AtomicU64>,
    machine_rev: Arc<AtomicU64>,
    github_rev: Arc<AtomicU64>,
    linear_rev: Arc<AtomicU64>,
}

/// Debounce window coalescing turn-end `sessions.json` / `turn_recovery.json` writes so rapid
/// turn completions do not trigger a durable `fsync` per turn.
const PERSIST_DEBOUNCE_MS: u64 = 2_000;

#[derive(Default)]
struct PersistQueue {
    dirty: bool,
    due_at: Option<std::time::Instant>,
    stopped: bool,
    writes: u64,
}

struct PersistWorkerInner {
    state: Mutex<PersistQueue>,
    cv: std::sync::Condvar,
    debounce_ms: AtomicU64,
}

/// Outer drop handle separated from `PersistWorkerInner` so the background thread holds only
/// `Arc<PersistWorkerInner>` and never prevents `PersistWorker::drop` from running.
struct PersistWorker {
    inner: Arc<PersistWorkerInner>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl PersistWorker {
    fn new() -> Self {
        Self {
            inner: Arc::new(PersistWorkerInner {
                state: Mutex::new(PersistQueue::default()),
                cv: std::sync::Condvar::new(),
                debounce_ms: AtomicU64::new(PERSIST_DEBOUNCE_MS),
            }),
            thread: Mutex::new(None),
        }
    }
}

impl Drop for PersistWorker {
    fn drop(&mut self) {
        {
            let mut q = self.inner.state.lock().unwrap();
            q.stopped = true;
            q.due_at = None;
            self.inner.cv.notify_all();
        }
        if let Some(h) = self.thread.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

fn write_sessions_snapshot(
    sessions: &RankedRwLock<HashMap<String, Arc<Session>>, { lock_order::SESSIONS }>,
    persist_lock: &Ranked<(), { lock_order::PERSIST }>,
    home: &std::path::Path,
    worker: &PersistWorkerInner,
    skip_if_shutdown: Option<&AtomicBool>,
) {
    let _guard = persist_lock.lock().unwrap();
    // Background writes must never overwrite the pre-stop Running snapshot after SIGTERM latches
    // `shutdown` and calls `persist_now()`.
    if skip_if_shutdown.is_some_and(|s| s.load(Ordering::SeqCst)) {
        return;
    }
    let (mut infos, recoveries): (
        Vec<SessionInfo>,
        std::collections::BTreeMap<String, protoagent_core::acp::TurnRecoveryState>,
    ) = {
        let reg = sessions.read().unwrap();
        let mut infos = Vec::with_capacity(reg.len());
        let mut rec = std::collections::BTreeMap::new();
        for s in reg.values() {
            infos.push(s.snapshot());
            let r = s.turn_recovery.lock().unwrap().clone();
            if r.base_turn_idx > 0 || !r.turn_fingerprints.is_empty() || r.in_progress_turn {
                rec.insert(s.name.clone(), r);
            }
        }
        (infos, rec)
    };
    infos.sort_by(|a, b| a.name.cmp(&b.name));
    if let Ok(data) = serde_json::to_vec_pretty(&infos) {
        let _ = protoagent_core::paths::atomic_write_durable(
            &protoagent_core::paths::sessions_file(home),
            &data,
        );
        worker.state.lock().unwrap().writes += 1;
    }
    let rec_path = home.join("turn_recovery.json");
    if !recoveries.is_empty() {
        if let Ok(data) = serde_json::to_vec(&recoveries) {
            let _ = protoagent_core::paths::atomic_write_durable(&rec_path, &data);
        }
    }
}

impl Registry {
    pub fn new(home: PathBuf) -> Self {
        Self {
            persist_worker: Arc::new(PersistWorker::new()),
            sessions: Arc::new(RankedRwLock::new(HashMap::new())),
            pid_index: Arc::default(),
            exits: Arc::default(),
            logs_dir: protoagent_core::paths::logs_dir(&home),
            home,
            shutdown: Arc::new(AtomicBool::new(false)),
            persist_lock: Arc::new(Ranked::new(())),
            changes: Arc::default(),
            watch_gen: Arc::new(tokio::sync::watch::channel(0u64).0),
            projects_gen: Arc::default(),
            health_rev: Arc::new(AtomicU64::new(1)),
            machine_rev: Arc::new(AtomicU64::new(1)),
            github_rev: Arc::new(AtomicU64::new(1)),
            linear_rev: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn register_pid(&self, pid: i32, session: Arc<Session>) {
        self.pid_index.lock().unwrap().insert(pid, session);
    }

    pub fn unregister_pid(&self, pid: i32, session: &Arc<Session>) {
        let mut idx = self.pid_index.lock().unwrap();
        if idx.get(&pid).is_some_and(|cur| Arc::ptr_eq(cur, session)) {
            idx.remove(&pid);
        }
    }

    pub fn session_by_pid(&self, pid: i32) -> Option<Arc<Session>> {
        self.pid_index.lock().unwrap().get(&pid).cloned()
    }

    /// Subscribes to monotonic `all_gen` updates without a polling notifier thread.
    pub fn subscribe_watch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.watch_gen.subscribe()
    }

    fn publish_watch_gen(&self, next: u64) {
        self.watch_gen.send_if_modified(|cur| {
            if next > *cur {
                *cur = next;
                true
            } else {
                false
            }
        });
    }

    /// Something in the session list changed (status, a session added or removed, turn state).
    pub fn notify(&self) {
        self.health_rev.fetch_add(1, Ordering::Release);
        self.machine_rev.fetch_add(1, Ordering::Release);
        let next = {
            let (gen, cv) = &*self.changes;
            let mut g = gen.lock().unwrap();
            g.0 += 1;
            g.1 += 1;
            let next = g.0;
            cv.notify_all();
            next
        };
        self.publish_watch_gen(next);
    }

    /// Pure metrics tick (rss, cpu, bytes): wakes session-list watchers, not `pipeline-watch`.
    pub fn notify_metrics(&self) {
        self.machine_rev.fetch_add(1, Ordering::Release);
        let next = {
            let (gen, cv) = &*self.changes;
            let mut g = gen.lock().unwrap();
            g.0 += 1;
            let next = g.0;
            cv.notify_all();
            next
        };
        self.publish_watch_gen(next);
    }

    /// Bumps the daemon health revision and wakes watch clients without waking `pipeline-watch`.
    pub fn health_changed(&self) {
        self.health_rev.fetch_add(1, Ordering::Release);
        let next = {
            let (gen, cv) = &*self.changes;
            let mut g = gen.lock().unwrap();
            g.0 += 1;
            let next = g.0;
            cv.notify_all();
            next
        };
        self.publish_watch_gen(next);
    }

    /// Bumps the GitHub revision and wakes watch clients without waking `pipeline-watch`.
    pub fn github_changed(&self) {
        self.github_rev.fetch_add(1, Ordering::Release);
        let next = {
            let (gen, cv) = &*self.changes;
            let mut g = gen.lock().unwrap();
            g.0 += 1;
            let next = g.0;
            cv.notify_all();
            next
        };
        self.publish_watch_gen(next);
    }

    /// Bumps the Linear revision and wakes watch clients without waking `pipeline-watch`.
    pub fn linear_changed(&self) {
        self.linear_rev.fetch_add(1, Ordering::Release);
        let next = {
            let (gen, cv) = &*self.changes;
            let mut g = gen.lock().unwrap();
            g.0 += 1;
            let next = g.0;
            cv.notify_all();
            next
        };
        self.publish_watch_gen(next);
    }

    pub fn health_rev(&self) -> u64 {
        self.health_rev.load(Ordering::Acquire)
    }

    pub fn machine_rev(&self) -> u64 {
        self.machine_rev.load(Ordering::Acquire)
    }

    pub fn github_rev(&self) -> u64 {
        self.github_rev.load(Ordering::Acquire)
    }

    pub fn linear_rev(&self) -> u64 {
        self.linear_rev.load(Ordering::Acquire)
    }

    pub fn generation(&self) -> u64 {
        self.changes.0.lock().unwrap().0
    }

    pub fn record_exit(&self, pid: i32, code: i32) {
        let wakers = {
            let mut st = self.exits.0.lock().unwrap();
            st.codes.insert(pid, (code, std::time::Instant::now()));
            st.wakers.remove(&pid).unwrap_or_default()
        };
        self.exits.1.notify_all();
        // Invoke wake callbacks strictly after dropping `lock_order::SIGNAL`.
        for wake in wakers {
            wake();
        }
    }

    /// Non-blocking exit registration: returns `Some(code)` immediately if `pid` already exited
    /// at or after `spawned_at` (purging any stale exit recorded before `spawned_at` from an
    /// earlier process that reused `pid`), otherwise increments the pin count and invokes `wake`
    /// once the reaper records the exit.
    ///
    /// Callers receiving `None` must call [`Self::unwatch_exit`] once done (including after
    /// observing the exit via `try_exit`) so `exits` pruning is not pinned indefinitely.
    pub fn watch_exit(
        &self,
        pid: i32,
        spawned_at: std::time::Instant,
        wake: ExitWaker,
    ) -> Option<i32> {
        let mut st = self.exits.0.lock().unwrap();
        if let Some(&(code, at)) = st.codes.get(&pid) {
            if at >= spawned_at {
                return Some(code);
            }
            // Stale exit code from an earlier process that reused this PID: purge it so
            // neither `watch_exit` nor subsequent `try_exit` calls mistake it for the new child.
            st.codes.remove(&pid);
        }
        *st.waiting.entry(pid).or_insert(0) += 1;
        st.wakers.entry(pid).or_default().push(wake);
        None
    }

    /// Releases a watch registered via [`Self::watch_exit`].
    pub fn unwatch_exit(&self, pid: i32) {
        let mut st = self.exits.0.lock().unwrap();
        decrement_waiting(&mut st, pid);
        if !st.waiting.contains_key(&pid) {
            st.wakers.remove(&pid);
        }
    }

    /// The exit code the reaper recorded for `pid`, without blocking.
    pub fn try_exit(&self, pid: i32) -> Option<i32> {
        self.exits
            .0
            .lock()
            .unwrap()
            .codes
            .get(&pid)
            .map(|&(code, _)| code)
    }

    /// The exit code the reaper recorded for `pid`, waiting up to `timeout` for it.
    pub fn wait_exit(&self, pid: i32, timeout: std::time::Duration) -> Option<i32> {
        let (exits, cv) = &*self.exits;
        // Declared before locking so any guard unwinds before `WaitingGuard::drop` re-locks.
        let mut guard = WaitingGuard {
            exits,
            pid,
            active: false,
        };
        let mut st = exits.lock().unwrap();
        if let Some(&(code, _)) = st.codes.get(&pid) {
            return Some(code);
        }
        *st.waiting.entry(pid).or_insert(0) += 1;
        guard.active = true;
        let mut st = st
            .wait_timeout_while(cv, timeout, |e| !e.codes.contains_key(&pid))
            .unwrap()
            .0;
        let code = st.codes.get(&pid).map(|&(code, _)| code);
        decrement_waiting(&mut st, pid);
        guard.active = false;
        code
    }

    /// Bounds `exits` without discarding any pid that is actively waited on or still live.
    pub fn prune_exits(
        &self,
        max_len: usize,
        keep_age: std::time::Duration,
        live_pids: &std::collections::HashSet<i32>,
    ) {
        let mut st = self.exits.0.lock().unwrap();
        if st.codes.len() <= max_len {
            return;
        }
        let ExitsState { codes, waiting, .. } = &mut *st;
        let now = std::time::Instant::now();
        codes.retain(|pid, &mut (_, at)| {
            waiting.contains_key(pid)
                || live_pids.contains(pid)
                || now.saturating_duration_since(at) < keep_age
        });
        if codes.len() <= max_len {
            return;
        }
        let excess = codes.len() - max_len;
        let mut candidates: Vec<(std::time::Instant, i32)> = codes
            .iter()
            .filter(|(pid, _)| !waiting.contains_key(pid) && !live_pids.contains(pid))
            .map(|(&pid, &(_, at))| (at, pid))
            .collect();
        candidates.sort_unstable();
        for (_, pid) in candidates.into_iter().take(excess) {
            codes.remove(&pid);
        }
    }

    /// Project data changed (an assignment file, artifacts, the session set): watchers reload.
    pub fn projects_changed(&self) {
        self.projects_gen.fetch_add(1, Ordering::SeqCst);
        self.notify();
    }

    pub fn projects_gen(&self) -> u64 {
        self.projects_gen.load(Ordering::SeqCst)
    }

    /// Waits until a lifecycle/turn change moves `lifecycle_gen` past `seen` or `timeout` passes.
    pub fn wait_lifecycle_change(&self, seen: u64, timeout: std::time::Duration) -> u64 {
        let (gen, cv) = &*self.changes;
        let g = gen.lock().unwrap();
        g.wait_timeout_while(cv, timeout, |g| g.1 == seen)
            .unwrap()
            .0
             .1
    }

    fn persist_debounce(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.persist_worker
                .inner
                .debounce_ms
                .load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub fn set_persist_debounce(&self, d: std::time::Duration) {
        self.persist_worker
            .inner
            .debounce_ms
            .store(d.as_millis() as u64, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn persist_writes(&self) -> u64 {
        self.persist_worker.inner.state.lock().unwrap().writes
    }

    /// sessions.json (v1 format). Not written during shutdown (see `shutdown`).
    /// Coalesces burst updates onto a lazy background writer thread without bumping
    /// `projects_gen` or waking watchers; callers that changed session state call `notify()`.
    /// Use `persist_now()` when a synchronous flush is required (e.g. shutdown).
    pub fn persist(&self) {
        if self.shutdown.load(Ordering::SeqCst) {
            return;
        }
        {
            let mut q = self.persist_worker.inner.state.lock().unwrap();
            q.dirty = true;
            q.due_at = None;
        }
        if self.ensure_persist_worker() {
            self.persist_worker.inner.cv.notify_one();
        }
    }

    /// Schedules a debounced background `sessions.json` / `turn_recovery.json` write without
    /// bumping `projects_gen` or waking watchers. Repeated calls while dirty keep the earliest
    /// deadline so continuous bursts still flush within the debounce window.
    pub fn persist_debounced(&self) {
        if self.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let should_notify = {
            let mut q = self.persist_worker.inner.state.lock().unwrap();
            if q.dirty {
                false
            } else {
                q.dirty = true;
                q.due_at = Some(std::time::Instant::now() + self.persist_debounce());
                true
            }
        };
        if self.ensure_persist_worker() && should_notify {
            self.persist_worker.inner.cv.notify_one();
        }
    }

    /// Synchronously flushes `sessions.json` and `turn_recovery.json` without bumping
    /// `projects_gen` or waking watchers.
    pub fn persist_now(&self) {
        {
            let mut q = self.persist_worker.inner.state.lock().unwrap();
            q.dirty = false;
            q.due_at = None;
        }
        self.write_snapshot();
    }

    fn write_snapshot(&self) {
        write_sessions_snapshot(
            &self.sessions,
            &self.persist_lock,
            &self.home,
            &self.persist_worker.inner,
            None,
        );
    }

    fn ensure_persist_worker(&self) -> bool {
        let mut slot = self.persist_worker.thread.lock().unwrap();
        if slot.is_some() {
            return true;
        }
        let inner = Arc::clone(&self.persist_worker.inner);
        let sessions = Arc::downgrade(&self.sessions);
        let persist_lock = Arc::clone(&self.persist_lock);
        let shutdown = Arc::clone(&self.shutdown);
        let home = self.home.clone();
        match std::thread::Builder::new()
            .name("registry-persist".into())
            .spawn(move || loop {
                let should_write = {
                    let mut q = inner.state.lock().unwrap();
                    loop {
                        if !q.dirty {
                            if q.stopped {
                                break false;
                            }
                            q = inner.cv.wait(q).unwrap();
                            continue;
                        }
                        if q.stopped {
                            q.dirty = false;
                            q.due_at = None;
                            break true;
                        }
                        match q.due_at {
                            None => {
                                q.dirty = false;
                                break true;
                            }
                            Some(due) => {
                                let now = std::time::Instant::now();
                                if now >= due {
                                    q.dirty = false;
                                    q.due_at = None;
                                    break true;
                                }
                                q = inner.cv.wait_timeout(q, due - now).unwrap().0;
                            }
                        }
                    }
                };
                if !should_write {
                    break;
                }
                let Some(sess_arc) = sessions.upgrade() else {
                    break;
                };
                write_sessions_snapshot(&sess_arc, &persist_lock, &home, &inner, Some(&shutdown));
            }) {
            Ok(handle) => {
                *slot = Some(handle);
                true
            }
            Err(e) => {
                dwarn!("daemon", "spawn registry-persist: {e}");
                false
            }
        }
    }

    /// Sessions whose agent is running now.
    pub fn running(&self) -> usize {
        let sessions = self.sessions.read().unwrap();
        sessions
            .values()
            .filter(|s| s.info.lock().unwrap().status == Status::Running)
            .count()
    }

    pub fn health(&self, daemon_pid: i32) -> Health {
        // pids under the lock, /proc reads after: `Health` is the UI's latency ping, and
        // every `reg.get` waits on this lock
        let (sessions, pids): (usize, Vec<i32>) = {
            let sessions = self.sessions.read().unwrap();
            let mut seen = std::collections::HashSet::new();
            let mut pids = Vec::new();
            for s in sessions.values() {
                if let Some(pid) = s.live_pid() {
                    if seen.insert(pid) {
                        pids.push(pid);
                    }
                }
            }
            (sessions.len(), pids)
        };
        let zombies = pids
            .into_iter()
            .filter(|&pid| protoagent_sys::proc_info(pid).is_some_and(|p| p.zombie))
            .count();
        let daemon_rss_kb = protoagent_sys::proc_info(daemon_pid).map_or(0, |p| p.rss_kb);
        Health {
            pid: daemon_pid,
            budget_mode: protoagent_core::budgets::mode_str().into(),
            sessions,
            zombies,
            daemon_rss_kb,
            halted: protoagent_core::paths::halted_file(&self.home).exists(),
            runtime: None,
        }
    }

    /// conversation id is already held by another daemon session
    pub fn sid_taken(&self, sid: &str, except: &str) -> bool {
        self.sessions
            .read()
            .unwrap()
            .values()
            .any(|s| s.name != except && s.info.lock().unwrap().agent_session_id == sid)
    }

    pub fn get(&self, name: &str) -> anyhow::Result<Arc<Session>> {
        self.sessions
            .read()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| SessionNotFound(name.to_string()).into())
    }
}

/// `CSI < b ; x ; y M|m` with the wheel (64) or motion (32) bit set → the bytes after it.
fn skip_passive_mouse(data: &[u8]) -> Option<&[u8]> {
    let body = data.strip_prefix(b"\x1b[<")?;
    let end = body.iter().position(|&c| c == b'M' || c == b'm')?;
    let params = std::str::from_utf8(&body[..end]).ok()?;
    let button: u32 = params.split(';').next()?.parse().ok()?;
    (button & (64 | 32) != 0).then(|| &body[end + 1..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_screen_is_built_from_the_log_once() {
        let dir = std::env::temp_dir().join(format!("pa-screen-pending-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let info = SessionInfo {
            name: "s".into(),
            workdir: dir.display().to_string(),
            ..Default::default()
        };
        let s = Session::new("s", "claude", "claude", info, None, &dir);
        s.log.lock().unwrap().append(b"hello from the log\r\n");
        s.screen_pending.store(true, Ordering::Relaxed);
        let text = |s: &Session| {
            let mut log = s.log.lock().unwrap();
            let rows = s.screen_locked(&mut log).styled_tail(5);
            rows.iter()
                .map(|l| l.iter().map(|g| g.text.as_str()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(text(&s).contains("hello from the log"));
        assert!(!s.screen_pending.load(Ordering::Relaxed));
        assert_eq!(text(&s).matches("hello").count(), 1, "the tail is fed once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_session_files_follow_the_assignment() {
        let info = SessionInfo {
            name: "ab12".into(),
            workdir: "/proj".into(),
            status: Status::Running,
            ..Default::default()
        };
        let s = Session::new(
            "ab12",
            "claude",
            "claude",
            info,
            None,
            std::path::Path::new("/logs"),
        );
        assert_eq!(s.workdir, PathBuf::from("/proj"));
        assert_eq!(
            s.extracted_path,
            PathBuf::from("/proj/.protoagent/assignments/ab12.extracted.json")
        );
        assert_eq!(
            s.stats_path,
            PathBuf::from("/proj/.protoagent/assignments/ab12.stats.json")
        );
        assert_eq!(s.status(), Status::Running);
        assert_eq!(s.out_bytes.load(Ordering::Relaxed), 0);
        assert!(s.child.lock().unwrap().is_none());
    }

    #[test]
    fn wheel_and_motion_are_passive_clicks_are_not() {
        assert_eq!(
            super::skip_passive_mouse(b"\x1b[<64;5;3Mx"),
            Some(&b"x"[..])
        );
        assert_eq!(super::skip_passive_mouse(b"\x1b[<65;5;3M"), Some(&b""[..]));
        assert_eq!(super::skip_passive_mouse(b"\x1b[<35;5;3M"), Some(&b""[..]));
        assert_eq!(super::skip_passive_mouse(b"\x1b[<0;5;3M"), None);
        assert_eq!(super::skip_passive_mouse(b"1"), None);
    }

    #[test]
    fn persist_coalesces_bursts_and_flushes_on_persist_now() {
        let dir = std::env::temp_dir().join(format!("pa-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let reg = Registry::new(dir.clone());
        let gen0 = reg.projects_gen();
        let all0 = reg.generation();

        for _ in 0..25 {
            reg.persist();
        }
        assert_eq!(
            reg.projects_gen(),
            gen0,
            "persist must not bump projects_gen"
        );
        assert_eq!(reg.generation(), all0, "persist must not wake watchers");

        // Wait up to 1s for the coalesced background write to land.
        let file = protoagent_core::paths::sessions_file(&dir);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while !file.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            file.exists(),
            "coalesced persist should write sessions.json"
        );
        let writes = reg.persist_worker.inner.state.lock().unwrap().writes;
        assert!(
            writes <= 3,
            "expected burst of 25 persist() calls to coalesce, got {writes} writes"
        );

        // Synchronous flush works immediately even during shutdown without bumping generations.
        reg.shutdown.store(true, Ordering::SeqCst);
        let before = reg.persist_worker.inner.state.lock().unwrap().writes;
        reg.persist();
        assert_eq!(
            reg.persist_worker.inner.state.lock().unwrap().writes,
            before,
            "persist() is a no-op during shutdown"
        );
        reg.persist_now();
        assert_eq!(
            reg.persist_worker.inner.state.lock().unwrap().writes,
            before + 1
        );
        assert_eq!(
            reg.projects_gen(),
            gen0,
            "persist_now must not bump projects_gen"
        );
        assert_eq!(reg.generation(), all0, "persist_now must not wake watchers");

        drop(reg);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_debounced_coalesces_window_promotes_on_persist_and_flushes_on_persist_now() {
        let dir = std::env::temp_dir().join(format!("pa-persist-debounce-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let reg = Registry::new(dir.clone());
        reg.set_persist_debounce(std::time::Duration::from_millis(600));
        let p0 = reg.projects_gen();
        let g0 = reg.generation();
        let l0 = reg.changes.0.lock().unwrap().1;

        for _ in 0..20 {
            reg.persist_debounced();
        }
        assert_eq!(reg.projects_gen(), p0);
        assert_eq!(reg.generation(), g0);
        assert_eq!(
            reg.wait_lifecycle_change(l0, std::time::Duration::from_millis(10)),
            l0
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert_eq!(
            reg.persist_writes(),
            0,
            "debounced burst must wait for debounce window"
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while reg.persist_writes() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            reg.persist_writes(),
            1,
            "burst of 20 debounced calls must coalesce into 1 write"
        );

        // persist() promotes a pending debounced write to immediate.
        reg.set_persist_debounce(std::time::Duration::from_secs(10));
        let before = reg.persist_writes();
        reg.persist_debounced();
        reg.persist();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while reg.persist_writes() == before && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(reg.persist_writes(), before + 1);

        // persist_now() flushes a pending debounced write immediately.
        let before = reg.persist_writes();
        reg.persist_debounced();
        reg.persist_now();
        assert_eq!(reg.persist_writes(), before + 1);
        assert!(!reg.persist_worker.inner.state.lock().unwrap().dirty);

        // Background write skips once shutdown is latched.
        let before = reg.persist_writes();
        reg.shutdown.store(true, Ordering::SeqCst);
        write_sessions_snapshot(
            &reg.sessions,
            &reg.persist_lock,
            &reg.home,
            &reg.persist_worker.inner,
            Some(&reg.shutdown),
        );
        assert_eq!(
            reg.persist_writes(),
            before,
            "background snapshot must not overwrite state after shutdown latch"
        );
        assert_eq!(reg.projects_gen(), p0);
        assert_eq!(reg.generation(), g0);

        drop(reg);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_flushes_pending_debounced_state_and_joins_worker() {
        let dir = std::env::temp_dir().join(format!("pa-persist-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let reg = Registry::new(dir.clone());
        reg.set_persist_debounce(std::time::Duration::from_secs(60));
        let info = SessionInfo {
            name: "s-drop".into(),
            workdir: dir.display().to_string(),
            status: Status::Stopped,
            ..Default::default()
        };
        let session = Arc::new(Session::new("s-drop", "claude", "claude", info, None, &dir));
        session.turn_recovery.lock().unwrap().base_turn_idx = 3;
        reg.sessions
            .write()
            .unwrap()
            .insert("s-drop".into(), session);

        // Holding `inner` does not keep the outer `PersistWorker` drop handle alive.
        let inner = Arc::clone(&reg.persist_worker.inner);
        reg.persist_debounced();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let sessions_path = protoagent_core::paths::sessions_file(&dir);
        let rec_path = dir.join("turn_recovery.json");
        assert!(!sessions_path.exists());
        assert!(!rec_path.exists());
        assert_eq!(inner.state.lock().unwrap().writes, 0);

        let t0 = std::time::Instant::now();
        drop(reg);
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(2),
            "Registry::drop must wake and join registry-persist promptly"
        );
        let st = inner.state.lock().unwrap();
        assert!(st.stopped, "PersistWorker::drop must stop worker thread");
        assert_eq!(
            st.writes, 1,
            "Registry::drop must flush pending debounced state exactly once"
        );
        drop(st);

        let saved_sessions: Vec<SessionInfo> =
            serde_json::from_slice(&std::fs::read(&sessions_path).unwrap()).unwrap();
        assert_eq!(saved_sessions.len(), 1);
        assert_eq!(saved_sessions[0].name, "s-drop");

        let saved_rec: std::collections::BTreeMap<String, protoagent_core::acp::TurnRecoveryState> =
            serde_json::from_slice(&std::fs::read(&rec_path).unwrap()).unwrap();
        assert_eq!(saved_rec.get("s-drop").unwrap().base_turn_idx, 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finalize_closes_log_fd_and_reopens_on_append() {
        let dir = std::env::temp_dir().join(format!("pa-fin-close-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let info = SessionInfo {
            name: "s".into(),
            workdir: dir.display().to_string(),
            status: Status::Running,
            ..Default::default()
        };
        let s = Session::new("s", "claude", "claude", info, None, &dir);
        s.log.lock().unwrap().append(b"before\n");
        assert!(s.log.lock().unwrap().is_open());

        s.finalize(0);
        assert!(!s.log.lock().unwrap().is_open());

        s.log.lock().unwrap().append(b"after\n");
        assert!(s.log.lock().unwrap().is_open());
        assert_eq!(s.log.lock().unwrap().tail(100), b"before\nafter\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_bounded_echo_caps_bytes_and_preserves_newlines() {
        let mut buf = Vec::new();
        for i in 0..20 {
            push_bounded_echo(&mut buf, format!("line-{i:02}\n").as_bytes(), 30);
        }
        assert!(buf.len() <= 30, "len={}", buf.len());
        let text = String::from_utf8(buf.clone()).unwrap();
        assert!(text.ends_with("line-19\n"), "{text:?}");
        assert!(
            text.lines().all(|l| l.starts_with("line-")),
            "expected complete lines: {text:?}"
        );
        // A single chunk larger than max_bytes is dropped without breaking framing.
        let before = buf.clone();
        push_bounded_echo(&mut buf, &[b'x'; 31], 30);
        assert_eq!(buf, before);
    }

    #[test]
    fn screen_is_allocated_lazily_dropped_on_finalize_and_rebuilt() {
        let dir = std::env::temp_dir().join(format!("pa-screen-reclaim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let info = SessionInfo {
            name: "s".into(),
            workdir: dir.display().to_string(),
            status: Status::Running,
            ..Default::default()
        };
        let s = Session::new("s", "claude", "claude", info, None, &dir);
        assert!(s.screen.lock().unwrap().is_none(), "starts unallocated");
        {
            let mut log = s.log.lock().unwrap();
            log.append(b"persisted-screen-text\r\n");
            s.screen_locked(&mut log).feed(b"persisted-screen-text\r\n");
        }
        assert!(s.screen.lock().unwrap().is_some());
        s.finalize(0);
        assert!(s.screen.lock().unwrap().is_none(), "reclaimed on stop");
        assert!(s.screen_pending.load(Ordering::Acquire));

        let mut log = s.log.lock().unwrap();
        let rows = s.screen_locked(&mut log).styled_tail(5);
        let text: String = rows
            .iter()
            .map(|l| l.iter().map(|g| g.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("persisted-screen-text"), "{text:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attach_feed_snapshot_concurrent_append_has_no_gaps_or_duplicates() {
        let dir = std::env::temp_dir().join(format!("pa-feed-conc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let info = SessionInfo {
            name: "h".into(),
            workdir: dir.display().to_string(),
            status: Status::Running,
            ..Default::default()
        };
        let s = Arc::new(Session {
            headless: true,
            ..Session::new("h", "claude", "claude", info, None, &dir)
        });
        for i in 0..50 {
            let line = format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"pre-{i}"}}]}}}}"#
            );
            s.log.lock().unwrap().append(format!("{line}\n").as_bytes());
        }
        let writer_s = Arc::clone(&s);
        let writer = std::thread::spawn(move || {
            for i in 0..50 {
                let line = format!(
                    r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"live-{i}"}}]}}}}"#
                );
                let bytes = format!("{line}\n").into_bytes();
                let mut log = writer_s.log.lock().unwrap();
                log.append(&bytes);
                writer_s.feed_output(&bytes);
                writer_s.hub.broadcast_output(&bytes);
                drop(log);
                std::thread::yield_now();
            }
        });
        let (snap, _total, (_id, rx)) = s.attach_feed_snapshot();
        let mut combined = protoagent_core::feed::Stream::for_kind(s.kind);
        combined.push(&snap);
        writer.join().unwrap();
        while let Ok(HubEvent::Output(chunk)) = rx.try_recv() {
            combined.push(&chunk);
        }
        let texts: Vec<String> = combined
            .feed
            .items
            .iter()
            .filter_map(|it| match it {
                protoagent_core::feed::Item::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        let expected: Vec<String> = (0..50)
            .map(|i| format!("pre-{i}"))
            .chain((0..50).map(|i| format!("live-{i}")))
            .collect();
        assert_eq!(texts, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_exits_keeps_waited_and_live_pids_while_evicting_oldest() {
        let dir = std::env::temp_dir().join(format!("pa-prune-exits-{}", std::process::id()));
        let reg = Registry::new(dir);
        let now = std::time::Instant::now();
        let old = now - std::time::Duration::from_secs(60);
        let mid = now - std::time::Duration::from_secs(40);
        let newer = now - std::time::Duration::from_secs(1);
        {
            let mut st = reg.exits.0.lock().unwrap();
            st.codes.insert(1, (10, old)); // waited: must survive
            st.waiting.insert(1, 1);
            st.codes.insert(2, (20, old)); // live: must survive
            st.codes.insert(3, (30, old)); // stale & unwaited: evicted
            st.codes.insert(4, (40, mid)); // older unwaited: evicted over budget
            st.codes.insert(5, (50, newer)); // recent unwaited: kept if room
            st.codes.insert(6, (60, now)); // newest unwaited: kept
        }
        let live: std::collections::HashSet<i32> = [2].into_iter().collect();
        reg.prune_exits(3, std::time::Duration::from_secs(30), &live);
        let st = reg.exits.0.lock().unwrap();
        assert_eq!(st.codes.get(&1).map(|v| v.0), Some(10));
        assert_eq!(st.codes.get(&2).map(|v| v.0), Some(20));
        assert!(!st.codes.contains_key(&3));
        assert!(
            st.codes.len() == 3 && st.codes.contains_key(&6),
            "expected waited/live/newest kept: {:?}",
            st.codes.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn wait_exit_tracks_waiters_and_receives_code() {
        let dir = std::env::temp_dir().join(format!("pa-wait-exit-{}", std::process::id()));
        let reg = Registry::new(dir);
        let reg_w = reg.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            reg_w.record_exit(42, 7);
        });
        assert_eq!(
            reg.wait_exit(42, std::time::Duration::from_secs(1)),
            Some(7)
        );
        t.join().unwrap();
        assert!(reg.exits.0.lock().unwrap().waiting.is_empty());
        assert_eq!(
            reg.wait_exit(99, std::time::Duration::from_millis(10)),
            None
        );
        assert!(reg.exits.0.lock().unwrap().waiting.is_empty());
    }

    #[test]
    fn pid_index_tracks_sessions_and_guards_against_pid_reuse() {
        let dir = std::env::temp_dir().join(format!("pa-pid-idx-{}", std::process::id()));
        let reg = Registry::new(dir.clone());
        let make = |name: &str| {
            Arc::new(Session::new(
                name,
                "claude",
                "true",
                SessionInfo {
                    name: name.into(),
                    workdir: dir.display().to_string(),
                    ..Default::default()
                },
                None,
                &dir,
            ))
        };
        let s1 = make("s1");
        let s2 = make("s2");
        reg.register_pid(1234, Arc::clone(&s1));
        assert!(Arc::ptr_eq(&reg.session_by_pid(1234).unwrap(), &s1));

        // PID reused by s2; late unregister of s1 must not evict s2.
        reg.register_pid(1234, Arc::clone(&s2));
        reg.unregister_pid(1234, &s1);
        assert!(Arc::ptr_eq(&reg.session_by_pid(1234).unwrap(), &s2));

        reg.unregister_pid(1234, &s2);
        assert!(reg.session_by_pid(1234).is_none());
    }

    #[test]
    fn notify_metrics_does_not_wake_lifecycle_waiters() {
        let reg = Registry::new(std::env::temp_dir().join("pa-metrics-gen"));
        let g0 = reg.generation();
        let l0 = reg.changes.0.lock().unwrap().1;
        reg.notify_metrics();
        assert_eq!(reg.generation(), g0 + 1);
        assert_eq!(
            reg.wait_lifecycle_change(l0, std::time::Duration::from_millis(10)),
            l0
        );
        reg.notify();
        assert_eq!(reg.generation(), g0 + 2);
        assert_eq!(
            reg.wait_lifecycle_change(l0, std::time::Duration::from_millis(10)),
            l0 + 1
        );
    }

    #[test]
    fn set_status_uses_resolved_kind_for_osc7501_turns() {
        let dir = std::env::temp_dir().join(format!("pa-kind-turns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let info = SessionInfo {
            name: "custom-agy".into(),
            workdir: dir.display().to_string(),
            status: Status::Stopped,
            ..Default::default()
        };
        let s = Session {
            kind: protoagent_core::agent::AgentKind::Agy,
            ..Session::new("custom-agy", "work", "agy", info, None, &dir)
        };
        s.set_status(Status::Running, 0);
        assert!(
            s.snapshot().idle,
            "custom profile name with AgentKind::Agy should start idle via osc7501_turns"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headless_agy_user_input_transitions_idle_to_busy_on_turn_start() {
        let dir = std::env::temp_dir().join(format!("pa-agy-input-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let info = SessionInfo {
            name: "agy-headless".into(),
            workdir: dir.display().to_string(),
            status: Status::Running,
            agent_kind: Some(protoagent_core::agent::AgentKind::Agy),
            ..Default::default()
        };
        let s = Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Agy,
            ..Session::new("agy-headless", "agy", "agy", info, None, &dir)
        };
        assert!(s.snapshot().idle, "agy starts idle before any prompt");

        // End a turn on a question so waiting_since is populated while idle.
        assert!(s.on_turn(Event::TurnEnd("Continue?".into())));
        let snap = s.snapshot();
        assert!(snap.idle);
        assert!(!snap.waiting_since.is_empty());

        // Non-turn-start input clears waiting but keeps idle=true.
        assert!(s.user_input(br#"{"event":"other"}"#));
        let snap = s.snapshot();
        assert!(snap.idle);
        assert!(snap.waiting_since.is_empty());

        // Restore closing question, then send a real user message.
        assert!(s.on_turn(Event::TurnEnd("Ship it?".into())));
        assert!(s.user_input(b"{\"event\":\"user\",\"message\":{\"content\":\"hi\"}}\n"));
        let snap = s.snapshot();
        assert!(!snap.idle, "user message must mark turn busy");
        assert!(snap.waiting_since.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_exit_fires_waker_outside_lock_and_pins_until_unwatch() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = std::env::temp_dir().join(format!("pa-watch-exit-{}", std::process::id()));
        let reg = Registry::new(dir);

        // Already exited at or after spawned_at: returns code immediately without pinning or storing a waker.
        let before = std::time::Instant::now() - std::time::Duration::from_secs(1);
        reg.record_exit(10, 0);
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        assert_eq!(
            reg.watch_exit(
                10,
                before,
                Arc::new(move || {
                    hits_c.fetch_add(1, Ordering::Relaxed);
                })
            ),
            Some(0)
        );
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        assert!(reg.exits.0.lock().unwrap().waiting.is_empty());

        // Stale exit recorded before spawned_at (PID reuse): purged, returns None, and new exit wakes.
        let hits_s = Arc::clone(&hits);
        let stale_spawn = std::time::Instant::now();
        assert_eq!(
            reg.watch_exit(
                10,
                stale_spawn,
                Arc::new(move || {
                    hits_s.fetch_add(1, Ordering::Relaxed);
                })
            ),
            None
        );
        assert_eq!(reg.try_exit(10), None);
        reg.record_exit(10, 9);
        assert_eq!(reg.try_exit(10), Some(9));
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        reg.unwatch_exit(10);

        // Not yet exited: waker runs on record_exit after SIGNAL lock is released.
        let reg_check = reg.clone();
        let hits_w = Arc::clone(&hits);
        assert_eq!(
            reg.watch_exit(
                20,
                std::time::Instant::now(),
                Arc::new(move || {
                    // Re-acquiring exits lock inside waker proves SIGNAL is already dropped.
                    assert_eq!(reg_check.try_exit(20), Some(17));
                    hits_w.fetch_add(1, Ordering::Relaxed);
                })
            ),
            None
        );
        assert!(reg.exits.0.lock().unwrap().waiting.contains_key(&20));

        reg.record_exit(20, 17);
        assert_eq!(hits.load(Ordering::Relaxed), 2);

        // Pinned against pruning until unwatch_exit.
        {
            let mut st = reg.exits.0.lock().unwrap();
            let old = std::time::Instant::now() - std::time::Duration::from_secs(60);
            st.codes.insert(20, (17, old));
            st.codes.insert(21, (0, old));
            st.codes.insert(22, (0, old));
        }
        reg.prune_exits(
            1,
            std::time::Duration::from_secs(30),
            &std::collections::HashSet::new(),
        );
        assert_eq!(reg.try_exit(20), Some(17));

        reg.unwatch_exit(20);
        assert!(reg.exits.0.lock().unwrap().waiting.is_empty());
        assert!(reg.exits.0.lock().unwrap().wakers.is_empty());

        // Unwatching before exit drops the waker cleanly.
        let hits_u = Arc::clone(&hits);
        assert_eq!(
            reg.watch_exit(
                30,
                std::time::Instant::now(),
                Arc::new(move || {
                    hits_u.fetch_add(1, Ordering::Relaxed);
                })
            ),
            None
        );
        reg.unwatch_exit(30);
        reg.record_exit(30, 0);
        assert_eq!(hits.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn finalize_with_treats_interactive_pty_sigint_as_stopped_and_preserves_exit_code() {
        let dir = std::env::temp_dir().join(format!("pa-fin-sigint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let make_session = |name: &str, headless: bool, user_stopped: bool| {
            let info = SessionInfo {
                name: name.into(),
                workdir: dir.display().to_string(),
                status: Status::Running,
                ..Default::default()
            };
            let s = Session {
                headless,
                ..Session::new(name, "shell", "sh", info, None, &dir)
            };
            s.user_stopped.store(user_stopped, Ordering::SeqCst);
            s
        };

        // Interactive PTY: SIGINT (-2, 130) resolves to Stopped while keeping raw exit_code.
        for code in [-2, 130] {
            let s = make_session(&format!("pty-sigint-{code}"), false, false);
            let mut seen_status = None;
            s.finalize_with(code, |st| seen_status = Some(st));
            assert_eq!(seen_status, Some(Status::Stopped), "pty code {code}");
            let snap = s.snapshot();
            assert_eq!(snap.status, Status::Stopped, "pty code {code}");
            assert_eq!(snap.exit_code, code, "raw exit_code preserved");
        }

        // Interactive PTY: other signals and non-zero exits stay Failed with raw exit_code.
        for code in [-9, 137, -15, 143, -11, 1] {
            let s = make_session(&format!("pty-fail-{code}"), false, false);
            let mut seen_status = None;
            s.finalize_with(code, |st| seen_status = Some(st));
            assert_eq!(seen_status, Some(Status::Failed), "pty fail code {code}");
            let snap = s.snapshot();
            assert_eq!(snap.status, Status::Failed, "pty fail code {code}");
            assert_eq!(snap.exit_code, code, "raw exit_code preserved");
        }

        // Headless: SIGINT without user_stopped stays Failed; with user_stopped becomes Stopped.
        for code in [-2, 130] {
            let s = make_session(&format!("hl-fail-{code}"), true, false);
            let mut seen_status = None;
            s.finalize_with(code, |st| seen_status = Some(st));
            assert_eq!(seen_status, Some(Status::Failed), "headless code {code}");
            let snap = s.snapshot();
            assert_eq!(snap.status, Status::Failed, "headless code {code}");
            assert_eq!(snap.exit_code, code, "raw exit_code preserved");

            let s_user = make_session(&format!("hl-stop-{code}"), true, true);
            let mut seen_user = None;
            s_user.finalize_with(code, |st| seen_user = Some(st));
            assert_eq!(
                seen_user,
                Some(Status::Stopped),
                "headless user_stopped code {code}"
            );
            let snap_user = s_user.snapshot();
            assert_eq!(
                snap_user.status,
                Status::Stopped,
                "headless user_stopped code {code}"
            );
            assert_eq!(snap_user.exit_code, code, "raw exit_code preserved");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
