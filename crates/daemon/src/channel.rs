//! Transport channel abstraction between `out-mux-<k>` and a headless agent process.
//!
//! - [`SessionChannel::DedicatedPipe`] (default) wraps a 1:1 [`PtyChild`] backed by
//!   [`crate::input::InputQueue`] (`MAX_QUEUED_INPUT = 4 MiB`), enforcing a `2 MiB` soft limit for
//!   non-control writes so the upper `2 MiB` remains strictly reserved for control/RPC replies
//!   (`HostReply`, `request_permission`, `session/cancel`).
//! - [`SessionChannel::MultiplexedPeer`] shares a single OS server process across compatible
//!   logical sessions keyed by an exact [`MultiplexKey`], remapping outbound JSON-RPC IDs as
//!   `"s{seq}:{id}"`, failing closed on unroutable server requests, fanning out crashes via
//!   `ExitsState`, and shutting down idle servers after [`IDLE_SERVER_TTL`] (`60 s`).
//!
//! `out-mux-<k>` never stops polling `stdout` `POLLIN`; `"mux-peer"` pauses shared `stdout`
//! `POLLIN` only while a peer above [`PEER_INBOX_HIGH_WATER`] is actively draining (evicting
//! stalled multi-peer consumers after ~1 s so healthy siblings are never starved).

use crate::input::MAX_QUEUED_INPUT;
use crate::lock_order::{self, Ranked};
use crate::pty::PtyChild;
use crate::registry::Registry;
use protoagent_core::driver::common::{LineSplitter, SplitEvent};
use protoagent_protocol::agent::HeadlessTransport;
use protoagent_sys::sandbox::SandboxPolicy;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{Error, ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// User prompt/command soft limit (50% of [`MAX_QUEUED_INPUT`]). Above this threshold,
/// non-control writes fail immediately with `WouldBlock` (`ERR_BUSY`), reserving the upper
/// `2 MiB` strictly for control/RPC replies.
pub const STDIN_USER_SOFT_LIMIT: usize = 2 << 20;

/// Maximum duration a session's stdin pipe may remain completely stalled (`WouldBlock` with
/// unsent bytes) before the watchdog triggers a clean shutdown to prevent wedged sessions.
pub const STDIN_STALL_TIMEOUT_MS: u64 = 30_000;

/// Idle time after the last attached session detaches before a shared server process is shut
/// down cleanly (zero zombies, zero fd leaks).
pub const IDLE_SERVER_TTL: Duration = Duration::from_secs(60);

/// Default timeout for a shared server's connection-scoped `initialize` handshake before
/// retiring the wedged server so retries can spawn a fresh process.
pub const DEFAULT_INIT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum NDJSON line size accepted from a shared multiplexed server (matches `MAX_LINE_BYTES`).
const MAX_SHARED_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Default duration a backpressured sole peer may make zero drain progress before being detached.
const DEFAULT_PEER_STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Default duration a backpressured peer sharing a server with siblings may make zero drain
/// progress before being detached so healthy siblings are never starved.
const DEFAULT_MULTI_PEER_STALL_TIMEOUT: Duration = Duration::from_secs(1);
/// Brief grace window when a multi-peer consumer first crosses [`PEER_INBOX_HIGH_WATER`] so
/// `out-mux-<k>` can perform its initial `drain()` before unpausing `POLLIN` for siblings.
const MULTI_PEER_INITIAL_DRAIN_GRACE: Duration = Duration::from_millis(50);
/// High-water mark on a peer's raw inbound byte queue; pauses shared `POLLIN` only while the
/// peer is sole-attached or actively draining (bounded by [`DEFAULT_MULTI_PEER_STALL_TIMEOUT`]).
const PEER_INBOX_HIGH_WATER: usize = 8 << 20;
/// Low-water mark below which a backpressured peer wakes `"mux-peer"` to resume stdout reads.
const PEER_INBOX_LOW_WATER: usize = 6 << 20;
/// Hard per-peer byte cap (no frame-count cap). Exceeding it disconnects only that slow peer
/// while preserving all already-accepted frames for drain before `Disconnected`.
const MAX_PEER_INBOX_BYTES: usize = 16 << 20;
/// Capacity threshold above which an empty peer inbox buffer shrinks back to zero allocation.
const PEER_INBOX_SHRINK_CAP: usize = 64 << 10;
/// Maximum queued sideband events (`Notice`/`Stderr`) per attached peer.
const MAX_PEER_SIDEBAND_EVENTS: usize = 128;
/// Maximum total bytes of queued sideband events per attached peer.
const MAX_PEER_SIDEBAND_BYTES: usize = 256 << 10;
/// Maximum buffered unbound notifications (arriving before `session/new` or `thread/start` reply).
const MAX_UNBOUND_NOTIFY_FRAMES: usize = 256;
/// Maximum total bytes of buffered unbound notifications per shared server.
const MAX_UNBOUND_NOTIFY_BYTES: usize = 1 << 20;
/// TTL after which unconsumed unbound notifications are evicted.
const UNBOUND_NOTIFY_TTL: Duration = Duration::from_secs(30);
/// Maximum recent stderr lines kept per shared server for crash diagnostics.
const MAX_RECENT_STDERR_LINES: usize = 64;
/// Maximum total bytes of recent stderr lines kept per shared server.
const MAX_RECENT_STDERR_BYTES: usize = 64 << 10;
/// On-disk size cap for a shared server's or peer's bounded stderr log file (`16 MiB`).
const MAX_STDERR_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum tracked in-flight outbound remapped JSON-RPC IDs per peer (FIFO eviction).
const MAX_INFLIGHT_REMAPPED_IDS: usize = 128;
/// Maximum unanswered server-to-client requests held per peer (fail closed beyond cap).
const MAX_PENDING_SERVER_REQUESTS: usize = 128;
/// Maximum permanent root session/thread routes owned by one peer (never evicted by children).
const MAX_ROOT_ROUTES_PER_PEER: usize = 16;
/// Maximum child/subagent route bindings owned by one peer (LRU eviction, never evicts roots).
const MAX_CHILD_ROUTES_PER_PEER: usize = 1024;
/// Maximum recently detached session IDs remembered to drop late notifications safely.
const MAX_DETACHED_ROUTES: usize = 2048;
/// Chunk size per `read()` syscall on `"mux-peer"`.
const SHARED_READ_BUF: usize = 8192;
/// Maximum bytes read from one shared server per `poll` turn.
const SHARED_READ_BUDGET: usize = 64 * 1024;
/// Retry interval when `poll` reports `POLLNVAL` on a still-open fd.
const NVAL_RETRY_MS: u16 = 5;
/// Grace period after closing stdin during idle shutdown before escalating to `SIGTERM`.
const IDLE_CLOSE_GRACE: Duration = Duration::from_millis(500);
/// Grace period after `SIGTERM` during idle shutdown before escalating to `SIGKILL`.
const IDLE_TERM_GRACE: Duration = Duration::from_secs(1);
/// Maximum wait for the reaper to record an exit code after stdout EOF or `SIGKILL`.
const EXIT_WAIT_TIMEOUT: Duration = Duration::from_millis(1500);
/// Maximum time spent draining buffered stdout after the shared server leader exits.
const EXIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// Grace window when post-exit stdout hits `WouldBlock` (e.g. a grandchild keeps the pipe open).
const EXIT_WOULDBLOCK_GRACE: Duration = Duration::from_millis(50);
/// Escalation delay after a server leader exits before force-killing surviving grandchildren.
const CRASH_GROUP_KILL_GRACE: Duration = Duration::from_secs(1);

/// Injectable monotonic clock so idle-TTL tests can advance time deterministically at `60 s`.
pub trait MuxClock: Send + Sync + 'static {
    fn now(&self) -> Instant;
}

/// Production [`MuxClock`] backed by [`Instant::now`].
#[derive(Debug, Default)]
pub struct SystemMuxClock;

impl MuxClock for SystemMuxClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Pool key preventing cross-sandbox, cross-env, or cross-workdir sharing of a multiplexed OS
/// server process. Any mismatch yields a separate OS process.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MultiplexKey {
    pub profile: String,
    pub transport: HeadlessTransport,
    pub command: String,
    pub cwd: PathBuf,
    pub read_only_workdir: bool,
    pub sandbox_policy_hash: [u8; 32],
    pub env_hash: [u8; 32],
}

fn feed_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn feed_str(hasher: &mut Sha256, s: &str) {
    feed_bytes(hasher, s.as_bytes());
}

fn feed_path(hasher: &mut Sha256, p: &std::path::Path) {
    feed_bytes(hasher, p.as_os_str().as_encoded_bytes());
}

fn feed_opt_path(hasher: &mut Sha256, p: Option<&std::path::Path>) {
    match p {
        Some(path) => {
            hasher.update([1u8]);
            feed_path(hasher, path);
        }
        None => hasher.update([0u8]),
    }
}

fn feed_paths(hasher: &mut Sha256, paths: &[PathBuf]) {
    hasher.update((paths.len() as u64).to_le_bytes());
    for p in paths {
        feed_path(hasher, p);
    }
}

fn feed_strs(hasher: &mut Sha256, strs: &[String]) {
    hasher.update((strs.len() as u64).to_le_bytes());
    for s in strs {
        feed_str(hasher, s);
    }
}

/// Computes a domain-separated, length-prefixed SHA-256 hash of a session's shared environment.
pub fn hash_env(env: &BTreeMap<String, String>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"protoagent-mux-env-v1\0");
    hasher.update((env.len() as u64).to_le_bytes());
    for (k, v) in env {
        feed_str(&mut hasher, k);
        feed_str(&mut hasher, v);
    }
    hasher.finalize().into()
}

/// Computes a domain-separated, length-prefixed SHA-256 hash of all sandbox and isolation
/// attributes. Always includes configured `fallback_*` lists so mismatches isolate even when
/// `sandbox = false` or a path does not yet exist on disk.
pub fn hash_sandbox_policy(
    policy: Option<&SandboxPolicy>,
    fallback_writable: &[String],
    fallback_env_allowlist: &[String],
    fallback_ro_mounts: &[PathBuf],
    fallback_deny_paths: &[PathBuf],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"protoagent-mux-sandbox-v1\0");
    match policy {
        Some(p) => {
            hasher.update([1u8]);
            feed_path(&mut hasher, &p.workdir);
            feed_opt_path(&mut hasher, p.run_dir.as_deref());
            feed_opt_path(&mut hasher, p.ctl_sock.as_deref());
            feed_path(&mut hasher, &p.protoagent_home);
            feed_path(&mut hasher, &p.user_home);
            feed_paths(&mut hasher, &p.writable_paths);
            feed_paths(&mut hasher, &p.readonly_paths);
            feed_strs(&mut hasher, &p.extra_env_allowlist);
            hasher.update([u8::from(p.read_only_workdir)]);
            feed_paths(&mut hasher, &p.ro_mounts);
            feed_paths(&mut hasher, &p.deny_paths);
            feed_opt_path(&mut hasher, p.bwrap_bin.as_deref());
        }
        None => hasher.update([0u8]),
    }
    feed_strs(&mut hasher, fallback_writable);
    feed_strs(&mut hasher, fallback_env_allowlist);
    feed_paths(&mut hasher, fallback_ro_mounts);
    feed_paths(&mut hasher, fallback_deny_paths);
    hasher.finalize().into()
}

/// Formats an outbound JSON-RPC ID with the peer's monotonic sequence prefix (`"s{seq}:{id}"`).
fn format_wire_id(seq: u64, local_id: &Value) -> std::io::Result<String> {
    match local_id {
        Value::Number(n) => Ok(format!("s{seq}:{n}")),
        Value::String(s) => Ok(format!("s{seq}:{s}")),
        _ => Err(Error::new(
            ErrorKind::InvalidInput,
            "JSON-RPC request id must be a number or string",
        )),
    }
}

/// Parses a prefixed wire ID (`"s{seq}:{local_id}"`), splitting strictly on the first `:` so
/// a spoofed string ID like `"s2:1"` from peer `1` (`"s1:s2:1"`) parses back to `(1, "s2:1")`.
fn parse_wire_id(wire_id: &str) -> Option<(u64, &str)> {
    let rest = wire_id.strip_prefix('s')?;
    let (seq_str, local_str) = rest.split_once(':')?;
    if seq_str.is_empty() || !seq_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seq = seq_str.parse::<u64>().ok()?;
    Some((seq, local_str))
}

/// Best-effort restoration when an outbound ID is no longer present in `outbound_rpcs`.
fn fallback_restore_id(local_str: &str) -> Value {
    if !local_str.is_empty() {
        let is_plain_uint = local_str.bytes().all(|b| b.is_ascii_digit())
            && (local_str == "0" || !local_str.starts_with('0'));
        if is_plain_uint {
            if let Ok(n) = local_str.parse::<u64>() {
                return Value::Number(n.into());
            }
        } else if let Some(digits) = local_str.strip_prefix('-') {
            if !digits.is_empty()
                && !digits.starts_with('0')
                && digits.bytes().all(|b| b.is_ascii_digit())
            {
                if let Ok(n) = local_str.parse::<i64>() {
                    return Value::Number(n.into());
                }
            }
        }
    }
    Value::String(local_str.to_string())
}

/// Distinguishes numeric `1` from string `"1"` when tracking server-to-client request IDs.
fn canonical_id_key(id: &Value) -> Option<String> {
    match id {
        Value::Number(n) => Some(format!("n:{n}")),
        Value::String(s) => Some(format!("s:{s}")),
        _ => None,
    }
}

fn push_unique_str(out: &mut Vec<String>, s: &str) {
    if !s.is_empty() && !out.iter().any(|existing| existing == s) {
        out.push(s.to_string());
    }
}

fn push_field_str(out: &mut Vec<String>, obj: &Value, key: &str) {
    if let Some(s) = obj.get(key).and_then(Value::as_str) {
        push_unique_str(out, s);
    }
}

fn push_field_str_array(out: &mut Vec<String>, obj: &Value, key: &str) {
    if let Some(arr) = obj.get(key).and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_unique_str(out, s);
            }
        }
    }
}

/// Extracts session/thread IDs from outbound request `params` for pre-binding `session_routes`
/// (e.g. `session/load` replay notifications arriving before the `session/load` reply).
fn extract_outbound_session_ids(params: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(p) = params else {
        return out;
    };
    for key in ["sessionId", "session_id", "threadId", "thread_id"] {
        push_field_str(&mut out, p, key);
    }
    out
}

/// Extracts session/thread IDs from an inbound RPC `result` payload.
fn extract_result_session_ids(result: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(r) = result else {
        return out;
    };
    for key in [
        "sessionId",
        "session_id",
        "threadId",
        "thread_id",
        "conversationId",
    ] {
        push_field_str(&mut out, r, key);
    }
    if let Some(thread) = r.get("thread") {
        push_field_str(&mut out, thread, "id");
    }
    out
}

/// Extracts primary routing IDs and nested child scope IDs from an inbound server request or
/// notification `params` object.
fn extract_inbound_routing_ids(params: Option<&Value>) -> (Vec<String>, Vec<String>) {
    let mut primary = Vec::new();
    let mut children = Vec::new();
    let Some(p) = params else {
        return (primary, children);
    };
    for key in [
        "sessionId",
        "session_id",
        "threadId",
        "thread_id",
        "conversationId",
        "senderThreadId",
        "sender_thread_id",
        "parentSessionId",
        "parent_session_id",
        "parentThreadId",
        "parent_thread_id",
    ] {
        push_field_str(&mut primary, p, key);
    }
    if let Some(thread) = p.get("thread") {
        push_field_str(&mut primary, thread, "id");
        for key in ["parentThreadId", "parent_thread_id"] {
            push_field_str(&mut primary, thread, key);
        }
    }
    if let Some(item) = p.get("item") {
        for key in [
            "threadId",
            "thread_id",
            "senderThreadId",
            "sender_thread_id",
            "parentThreadId",
            "parent_thread_id",
            "parentSessionId",
            "parent_session_id",
        ] {
            push_field_str(&mut primary, item, key);
        }
        for key in [
            "agentThreadId",
            "agent_thread_id",
            "receiverThreadId",
            "receiver_thread_id",
            "childThreadId",
            "child_thread_id",
            "childSessionId",
            "child_session_id",
            "subagentId",
            "subagent_id",
        ] {
            push_field_str(&mut children, item, key);
        }
        for key in [
            "receiverThreadIds",
            "receiver_thread_ids",
            "agentThreadIds",
            "agent_thread_ids",
            "childThreadIds",
            "child_thread_ids",
        ] {
            push_field_str_array(&mut children, item, key);
        }
        if let Some(states) = item
            .get("agentsStates")
            .or_else(|| item.get("agents_states"))
            .and_then(Value::as_object)
        {
            for key in states.keys() {
                push_unique_str(&mut children, key);
            }
        }
    }
    if let Some(update) = p.get("update") {
        for key in [
            "sessionId",
            "session_id",
            "parentSessionId",
            "parent_session_id",
        ] {
            push_field_str(&mut primary, update, key);
        }
        for key in [
            "subagentId",
            "subagent_id",
            "childSessionId",
            "child_session_id",
            "childThreadId",
            "child_thread_id",
        ] {
            push_field_str(&mut children, update, key);
        }
    }
    for key in [
        "subagentId",
        "subagent_id",
        "childSessionId",
        "child_session_id",
        "childThreadId",
        "child_thread_id",
        "agentThreadId",
        "agent_thread_id",
        "receiverThreadId",
        "receiver_thread_id",
    ] {
        push_field_str(&mut children, p, key);
    }
    for key in [
        "receiverThreadIds",
        "receiver_thread_ids",
        "agentThreadIds",
        "agent_thread_ids",
        "childThreadIds",
        "child_thread_ids",
    ] {
        push_field_str_array(&mut children, p, key);
    }
    (primary, children)
}

fn format_server_result_reply(transport: HeadlessTransport, id: &Value, result: &Value) -> Vec<u8> {
    let frame = if transport == HeadlessTransport::CodexAppServer {
        serde_json::json!({
            "id": id,
            "result": result,
        })
    } else {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })
    };
    let mut bytes = serde_json::to_vec(&frame).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

fn format_wire_response_for_peer(
    transport: HeadlessTransport,
    orig_id: &Value,
    msg: &Value,
) -> Vec<u8> {
    let mut cloned = msg.clone();
    if let Some(obj) = cloned.as_object_mut() {
        obj.insert("id".into(), orig_id.clone());
        if transport == HeadlessTransport::CodexAppServer {
            obj.remove("jsonrpc");
        }
    }
    let mut bytes = serde_json::to_vec(&cloned).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

fn format_server_error_reply(
    transport: HeadlessTransport,
    id: &Value,
    code: i64,
    message: &str,
) -> Vec<u8> {
    let frame = if transport == HeadlessTransport::CodexAppServer {
        serde_json::json!({
            "id": id,
            "error": { "code": code, "message": message },
        })
    } else {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        })
    };
    let mut bytes = serde_json::to_vec(&frame).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

fn send_nonblocking_control_bytes(child: &PtyChild, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    match child.reserve_input_up_to(bytes.len(), MAX_QUEUED_INPUT) {
        Ok(permit) => {
            if let Err(e) = permit.send(bytes) {
                ddebug!("daemon", "mux-peer control reply send failed: {e}");
            }
        }
        Err(e) => {
            dwarn!("daemon", "mux-peer control reply dropped: {e}");
        }
    }
}

/// Non-protocol sideband event forwarded from `"mux-peer"` or `"stderr-mux"` to attached peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerSidebandEvent {
    Notice { severity: String, message: String },
    Stderr { text: String },
}

impl PeerSidebandEvent {
    fn byte_len(&self) -> usize {
        match self {
            Self::Notice { severity, message } => severity.len().saturating_add(message.len()),
            Self::Stderr { text } => text.len(),
        }
    }
}

/// Result of draining buffered inbound frames from a [`SharedServerHandle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerDrainStatus {
    Active {
        more_pending: bool,
    },
    Disconnected {
        exit_code: i32,
        /// `None` for clean user detach; `Some(msg)` for crash, stall, or inbox stall eviction.
        reason: Option<String>,
    },
}

#[derive(Default)]
struct PeerInboxState {
    queue: VecDeque<u8>,
    sideband: VecDeque<PeerSidebandEvent>,
    sideband_bytes: usize,
    disconnected: Option<i32>,
    disconnect_reason: Option<String>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    on_drain: Option<Arc<dyn Fn() + Send + Sync>>,
    backpressured_since: Option<Instant>,
    high_water_entered_at: Option<Instant>,
    last_drain_at: Option<Instant>,
}

enum PeerBackpressure {
    None,
    Active {
        pause_stdout: bool,
        next_wake: Duration,
    },
    Evict,
}

/// Returns the byte count ending on the last `\n` within `budget_bytes`, or through the first
/// `\n` inclusive if the front line alone exceeds `budget_bytes` so draining always makes progress.
fn find_line_drain_len(queue: &VecDeque<u8>, budget_bytes: usize) -> usize {
    if queue.is_empty() {
        return 0;
    }
    let (front, back) = queue.as_slices();
    let mut last_nl: Option<usize> = None;
    let mut first_nl: Option<usize> = None;
    let mut scanned = 0usize;
    for slice in [front, back] {
        for &b in slice {
            if b == b'\n' {
                if first_nl.is_none() {
                    first_nl = Some(scanned);
                }
                if scanned < budget_bytes {
                    last_nl = Some(scanned);
                } else if let Some(first) = first_nl {
                    return last_nl.map_or(first + 1, |i| i + 1);
                }
            }
            scanned += 1;
            if scanned >= budget_bytes {
                if let Some(last) = last_nl {
                    return last + 1;
                }
            }
        }
    }
    last_nl.or(first_nl).map_or(queue.len(), |i| i + 1)
}

/// Byte-bounded per-peer inbound queue written by `"mux-peer"` and drained by `out-mux-<k>`.
///
/// Lock order: `PeerInbox::state` is strictly a leaf lock and is NEVER held alongside
/// `PoolState` or `ServerState`. Wake and `on_drain` callbacks always run after releasing the lock.
struct PeerInbox {
    state: Mutex<PeerInboxState>,
}

enum InboxPush {
    Ok,
    AlreadyClosed,
    Overflow,
}

impl PeerInbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(PeerInboxState::default()),
        }
    }

    fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        let should_wake = {
            let mut st = self.state.lock().unwrap();
            st.wake = Some(wake.clone());
            !st.queue.is_empty() || !st.sideband.is_empty() || st.disconnected.is_some()
        };
        if should_wake {
            wake();
        }
    }

    fn set_on_drain(&self, on_drain: Arc<dyn Fn() + Send + Sync>) {
        self.state.lock().unwrap().on_drain = Some(on_drain);
    }

    fn has_pending(&self) -> bool {
        let st = self.state.lock().unwrap();
        !st.queue.is_empty() || !st.sideband.is_empty() || st.disconnected.is_some()
    }

    #[cfg(test)]
    fn is_backpressured(&self) -> bool {
        self.state.lock().unwrap().backpressured_since.is_some()
    }

    fn backpressure_state(
        &self,
        now: Instant,
        is_multi_peer: bool,
        stall_timeout: Duration,
    ) -> PeerBackpressure {
        let st = self.state.lock().unwrap();
        let Some(since) = st.backpressured_since else {
            return PeerBackpressure::None;
        };
        let no_progress = now.saturating_duration_since(since);
        if no_progress >= stall_timeout {
            return PeerBackpressure::Evict;
        }
        let stall_rem = stall_timeout.saturating_sub(no_progress);
        if !is_multi_peer {
            return PeerBackpressure::Active {
                pause_stdout: true,
                next_wake: stall_rem,
            };
        }
        let recent_drain = st
            .last_drain_at
            .is_some_and(|t| now.saturating_duration_since(t) < stall_timeout);
        let grace = MULTI_PEER_INITIAL_DRAIN_GRACE.min(stall_timeout);
        let in_initial_grace = st
            .high_water_entered_at
            .map(|t| now.saturating_duration_since(t))
            .filter(|&d| d < grace);
        let pause_stdout = recent_drain || in_initial_grace.is_some();
        let next_wake = if !recent_drain {
            if let Some(d) = in_initial_grace {
                grace.saturating_sub(d).min(stall_rem)
            } else {
                stall_rem
            }
        } else {
            stall_rem
        };
        PeerBackpressure::Active {
            pause_stdout,
            next_wake,
        }
    }

    /// Appends raw frame bytes without clearing accepted frames or killing draining peers.
    /// Crossing [`PEER_INBOX_HIGH_WATER`] latches backpressure (pausing shared `POLLIN` when
    /// sole-attached or actively draining). Exceeding [`MAX_PEER_INBOX_BYTES`] marks only this
    /// peer disconnected while preserving all already-accepted frames for drain.
    fn push_frame(&self, frame: &[u8]) -> InboxPush {
        if frame.is_empty() {
            return InboxPush::Ok;
        }
        let (res, wake) = {
            let mut st = self.state.lock().unwrap();
            if st.disconnected.is_some() {
                return InboxPush::AlreadyClosed;
            }
            if !st.queue.is_empty()
                && st.queue.len().saturating_add(frame.len()) > MAX_PEER_INBOX_BYTES
            {
                st.disconnected = Some(-1);
                st.disconnect_reason = Some("multiplexed peer inbox exceeded 16 MiB limit".into());
                st.backpressured_since = None;
                st.high_water_entered_at = None;
                (InboxPush::Overflow, st.wake.clone())
            } else {
                st.queue.extend(frame);
                if st.queue.len() >= PEER_INBOX_HIGH_WATER && st.backpressured_since.is_none() {
                    let now = Instant::now();
                    st.backpressured_since = Some(now);
                    st.high_water_entered_at = Some(now);
                }
                (InboxPush::Ok, st.wake.clone())
            }
        };
        if let Some(w) = wake {
            w();
        }
        res
    }

    /// Appends a bounded sideband event (evicting oldest sideband entries when full). Allowed
    /// even after `disconnect()` so late stderr/notices emitted during crash are still delivered.
    fn push_sideband(&self, ev: PeerSidebandEvent) {
        let ev_len = ev.byte_len();
        if ev_len > MAX_PEER_SIDEBAND_BYTES {
            return;
        }
        let wake = {
            let mut st = self.state.lock().unwrap();
            while !st.sideband.is_empty()
                && (st.sideband.len() >= MAX_PEER_SIDEBAND_EVENTS
                    || st.sideband_bytes.saturating_add(ev_len) > MAX_PEER_SIDEBAND_BYTES)
            {
                if let Some(old) = st.sideband.pop_front() {
                    st.sideband_bytes = st.sideband_bytes.saturating_sub(old.byte_len());
                }
            }
            st.sideband_bytes = st.sideband_bytes.saturating_add(ev_len);
            st.sideband.push_back(ev);
            st.wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
    }

    fn drain_sideband(&self, out: &mut Vec<PeerSidebandEvent>, max_events: usize) {
        let mut st = self.state.lock().unwrap();
        for _ in 0..max_events {
            let Some(ev) = st.sideband.pop_front() else {
                break;
            };
            st.sideband_bytes = st.sideband_bytes.saturating_sub(ev.byte_len());
            out.push(ev);
        }
    }

    fn disconnect(&self, exit_code: i32, reason: Option<String>) {
        let wake = {
            let mut st = self.state.lock().unwrap();
            if st.disconnected.is_some() {
                return;
            }
            st.disconnected = Some(exit_code);
            st.disconnect_reason = reason;
            st.backpressured_since = None;
            st.high_water_entered_at = None;
            st.wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
    }

    fn drain(&self, out: &mut Vec<u8>, budget_bytes: usize) -> PeerDrainStatus {
        let (status, wake_on_drain) = {
            let mut st = self.state.lock().unwrap();
            let drain_len = find_line_drain_len(&st.queue, budget_bytes);
            let mut wake_on_drain = None;
            if drain_len > 0 {
                let now = Instant::now();
                st.last_drain_at = Some(now);
                out.reserve(drain_len);
                let (front, back) = st.queue.as_slices();
                let take_front = drain_len.min(front.len());
                out.extend_from_slice(&front[..take_front]);
                let take_back = drain_len - take_front;
                if take_back > 0 {
                    out.extend_from_slice(&back[..take_back]);
                }
                st.queue.drain(..drain_len);
                if st.queue.is_empty() && st.queue.capacity() > PEER_INBOX_SHRINK_CAP {
                    st.queue = VecDeque::new();
                }
                if st.queue.len() < PEER_INBOX_LOW_WATER {
                    st.high_water_entered_at = None;
                    if st.backpressured_since.take().is_some() {
                        wake_on_drain = st.on_drain.clone();
                    }
                } else if st.backpressured_since.is_some() {
                    // Active drain progress prevents stall eviction under sustained bursts.
                    st.backpressured_since = Some(now);
                }
            }
            let status = if !st.queue.is_empty() || !st.sideband.is_empty() {
                PeerDrainStatus::Active { more_pending: true }
            } else if let Some(exit_code) = st.disconnected {
                PeerDrainStatus::Disconnected {
                    exit_code,
                    reason: st.disconnect_reason.clone(),
                }
            } else {
                PeerDrainStatus::Active {
                    more_pending: false,
                }
            };
            (status, wake_on_drain)
        };
        if let Some(w) = wake_on_drain {
            w();
        }
        status
    }
}

/// Per-session bounded stderr file written exclusively off-shard on `"stderr-mux"`.
/// Truncates on first write of each session run so [`MAX_STDERR_FILE_BYTES`] holds across restarts.
struct PeerStderrFile {
    path: PathBuf,
    file: Option<std::fs::File>,
    written: u64,
}

impl PeerStderrFile {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            written: 0,
        }
    }

    fn write_line(&mut self, line: &[u8]) {
        if self.written >= MAX_STDERR_FILE_BYTES {
            return;
        }
        if self.file.is_none() {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            self.file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)
                .ok();
        }
        if let Some(file) = self.file.as_mut() {
            let room = (MAX_STDERR_FILE_BYTES - self.written) as usize;
            let slice = &line[..line.len().min(room)];
            if file.write_all(slice).is_ok() {
                self.written += slice.len() as u64;
            }
        }
    }
}

/// Shared-server bounded stderr log file written on `"stderr-mux"` and deleted on retirement.
struct MuxStderrFile {
    path: PathBuf,
    file: Option<std::fs::File>,
    written: u64,
    created: bool,
    retired: bool,
}

impl MuxStderrFile {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            written: 0,
            created: false,
            retired: false,
        }
    }

    fn write_line(&mut self, line: &[u8]) {
        if self.retired || self.written >= MAX_STDERR_FILE_BYTES {
            return;
        }
        if self.file.is_none() {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)
            {
                Ok(f) => {
                    self.file = Some(f);
                    self.created = true;
                }
                Err(_) => return,
            }
        }
        if let Some(file) = self.file.as_mut() {
            let room = (MAX_STDERR_FILE_BYTES - self.written) as usize;
            let slice = &line[..line.len().min(room)];
            if file.write_all(slice).is_ok() {
                self.written += slice.len() as u64;
            }
        }
    }

    fn retire(&mut self) {
        self.retired = true;
        self.file.take();
        if self.created {
            let _ = std::fs::remove_file(&self.path);
            self.created = false;
        }
    }
}

/// Per-acquire options for [`SharedServerPool::acquire_with_opts`].
#[derive(Debug, Clone)]
pub struct AcquireOpts {
    /// Optional per-session `<name>.stderr` path written off-shard on `"stderr-mux"`.
    pub stderr_path: Option<PathBuf>,
    /// Handshake timeout applied to connection-scoped `initialize` (`> 0`).
    pub init_timeout: Duration,
}

impl Default for AcquireOpts {
    fn default() -> Self {
        Self {
            stderr_path: None,
            init_timeout: DEFAULT_INIT_HANDSHAKE_TIMEOUT,
        }
    }
}

fn is_open_session_method(method: &str) -> bool {
    matches!(
        method,
        "session/new"
            | "session/resume"
            | "session/load"
            | "session/fork"
            | "thread/start"
            | "thread/resume"
            | "thread/fork"
    )
}

struct PeerState {
    inbox: Arc<PeerInbox>,
    stderr_file: Option<Arc<Mutex<PeerStderrFile>>>,
    outbound_order: VecDeque<String>,
    outbound_rpcs: HashMap<String, Value>,
    open_rpc_wire_ids: HashMap<String, Instant>,
    /// Permanent root session/thread IDs for this peer; never evicted by child churn.
    root_session_ids: HashSet<String>,
    /// Child/subagent route IDs bounded by [`MAX_CHILD_ROUTES_PER_PEER`] LRU eviction.
    child_session_ids: VecDeque<String>,
    pending_server_req_keys: VecDeque<String>,
}

impl PeerState {
    fn new(inbox: Arc<PeerInbox>, stderr_path: Option<PathBuf>) -> Self {
        Self {
            inbox,
            stderr_file: stderr_path.map(|p| Arc::new(Mutex::new(PeerStderrFile::new(p)))),
            outbound_order: VecDeque::new(),
            outbound_rpcs: HashMap::new(),
            open_rpc_wire_ids: HashMap::new(),
            root_session_ids: HashSet::new(),
            child_session_ids: VecDeque::new(),
            pending_server_req_keys: VecDeque::new(),
        }
    }

    fn record_outbound_rpc(&mut self, wire_id: String, orig_id: Value, is_open: bool) {
        if self.outbound_rpcs.contains_key(&wire_id) {
            self.outbound_order.retain(|x| x != &wire_id);
        } else {
            while self.outbound_order.len() >= MAX_INFLIGHT_REMAPPED_IDS {
                if let Some(oldest) = self.outbound_order.pop_front() {
                    self.outbound_rpcs.remove(&oldest);
                    self.open_rpc_wire_ids.remove(&oldest);
                }
            }
        }
        self.outbound_order.push_back(wire_id.clone());
        self.outbound_rpcs.insert(wire_id.clone(), orig_id);
        if is_open {
            self.open_rpc_wire_ids.insert(wire_id, Instant::now());
        }
    }

    fn take_outbound_rpc(&mut self, wire_id: &str) -> Option<Value> {
        self.open_rpc_wire_ids.remove(wire_id);
        let orig = self.outbound_rpcs.remove(wire_id)?;
        self.outbound_order.retain(|x| x != wire_id);
        Some(orig)
    }

    fn rollback_outbound_rpc(&mut self, wire_id: &str) {
        self.open_rpc_wire_ids.remove(wire_id);
        if self.outbound_rpcs.remove(wire_id).is_some() {
            self.outbound_order.retain(|x| x != wire_id);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InitializedSendState {
    NotSent,
    Sending,
    Sent,
}

enum InitCacheState {
    NotStarted,
    InFlight {
        wire_id: String,
        waiters: Vec<(u64, Value)>,
        started_at: Instant,
        timeout: Duration,
    },
    Ready {
        result: Value,
        initialized_state: InitializedSendState,
    },
}

struct ClearAtomicGuard<'a>(&'a AtomicBool);

impl<'a> ClearAtomicGuard<'a> {
    fn set(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for ClearAtomicGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct UnboundNotify {
    arrival_seq: u64,
    routing_ids: Vec<String>,
    child_ids: Vec<String>,
    frame: Vec<u8>,
    received_at: Instant,
}

fn notify_evicted_child_routes(server_id: u64, seq: u64, inbox: &PeerInbox, evicted: &[String]) {
    if evicted.is_empty() {
        return;
    }
    let message = if evicted.len() == 1 {
        format!(
            "multiplexed child route '{}' evicted after reaching {} active child routes",
            evicted[0], MAX_CHILD_ROUTES_PER_PEER
        )
    } else {
        format!(
            "{} multiplexed child routes evicted (first: '{}') after reaching {} active child routes",
            evicted.len(),
            evicted[0],
            MAX_CHILD_ROUTES_PER_PEER
        )
    };
    dwarn!(
        "daemon",
        "mux-peer server {server_id} peer {seq}: {message}"
    );
    inbox.push_sideband(PeerSidebandEvent::Notice {
        severity: "warning".into(),
        message,
    });
}

fn is_initialized_notification(method: &str) -> bool {
    matches!(method, "initialized" | "notifications/initialized")
}

fn fail_inflight_init(
    st: &mut ServerState,
    transport: HeadlessTransport,
    wire_id: &str,
    sender_seq: u64,
    err_msg: &str,
) -> Vec<(Arc<PeerInbox>, Vec<u8>)> {
    let mut notify = Vec::new();
    if matches!(&st.init, InitCacheState::InFlight { wire_id: cur, .. } if cur == wire_id) {
        let waiters = match std::mem::replace(&mut st.init, InitCacheState::NotStarted) {
            InitCacheState::InFlight { waiters, .. } => waiters,
            _ => Vec::new(),
        };
        for (wseq, orig_id) in waiters {
            if wseq != sender_seq {
                if let Some(peer) = st.peers.get(&wseq) {
                    let frame = format_server_error_reply(transport, &orig_id, -32000, err_msg);
                    notify.push((Arc::clone(&peer.inbox), frame));
                }
            }
        }
    }
    notify
}

struct ServerState {
    peers: HashMap<u64, PeerState>,
    total_peers_attached: u64,
    session_routes: HashMap<String, u64>,
    detached_order: VecDeque<String>,
    detached_session_ids: HashSet<String>,
    detached_open_order: VecDeque<String>,
    detached_open_wire_ids: HashSet<String>,
    pending_server_requests: HashMap<String, (u64, Value)>,
    init: InitCacheState,
    unbound: VecDeque<UnboundNotify>,
    unbound_bytes: usize,
    next_unbound_seq: u64,
    recent_stderr: VecDeque<String>,
    recent_stderr_bytes: usize,
    idle_since: Option<Instant>,
    closing: bool,
    externally_stopped: bool,
    stall_reason: Option<String>,
    exited: Option<i32>,
}

impl ServerState {
    fn new() -> Self {
        Self {
            peers: HashMap::new(),
            total_peers_attached: 0,
            session_routes: HashMap::new(),
            detached_order: VecDeque::new(),
            detached_session_ids: HashSet::new(),
            detached_open_order: VecDeque::new(),
            detached_open_wire_ids: HashSet::new(),
            pending_server_requests: HashMap::new(),
            init: InitCacheState::NotStarted,
            unbound: VecDeque::new(),
            unbound_bytes: 0,
            next_unbound_seq: 0,
            recent_stderr: VecDeque::new(),
            recent_stderr_bytes: 0,
            idle_since: None,
            closing: false,
            externally_stopped: false,
            stall_reason: None,
            exited: None,
        }
    }

    fn mark_detached_open_wire_id(&mut self, wire_id: String) {
        if self.detached_open_wire_ids.contains(&wire_id) {
            return;
        }
        while self.detached_open_order.len() >= MAX_DETACHED_ROUTES {
            if let Some(oldest) = self.detached_open_order.pop_front() {
                self.detached_open_wire_ids.remove(&oldest);
            }
        }
        self.detached_open_order.push_back(wire_id.clone());
        self.detached_open_wire_ids.insert(wire_id);
    }

    fn clear_detached_open_wire_id(&mut self, wire_id: &str) {
        if self.detached_open_wire_ids.remove(wire_id) {
            self.detached_open_order.retain(|x| x != wire_id);
        }
    }

    fn record_stderr(&mut self, line: String) {
        let len = line.len();
        if len > MAX_RECENT_STDERR_BYTES {
            return;
        }
        while !self.recent_stderr.is_empty()
            && (self.recent_stderr.len() >= MAX_RECENT_STDERR_LINES
                || self.recent_stderr_bytes.saturating_add(len) > MAX_RECENT_STDERR_BYTES)
        {
            if let Some(old) = self.recent_stderr.pop_front() {
                self.recent_stderr_bytes = self.recent_stderr_bytes.saturating_sub(old.len());
            }
        }
        self.recent_stderr_bytes = self.recent_stderr_bytes.saturating_add(len);
        self.recent_stderr.push_back(line);
    }

    fn push_unbound(
        &mut self,
        routing_ids: Vec<String>,
        child_ids: Vec<String>,
        frame: Vec<u8>,
        now: Instant,
    ) {
        let frame_len = frame.len();
        if frame_len > MAX_UNBOUND_NOTIFY_BYTES {
            return;
        }
        while let Some(front) = self.unbound.front() {
            if now.saturating_duration_since(front.received_at) >= UNBOUND_NOTIFY_TTL {
                if let Some(old) = self.unbound.pop_front() {
                    self.unbound_bytes = self.unbound_bytes.saturating_sub(old.frame.len());
                }
            } else {
                break;
            }
        }
        while !self.unbound.is_empty()
            && (self.unbound.len() >= MAX_UNBOUND_NOTIFY_FRAMES
                || self.unbound_bytes.saturating_add(frame_len) > MAX_UNBOUND_NOTIFY_BYTES)
        {
            if let Some(old) = self.unbound.pop_front() {
                self.unbound_bytes = self.unbound_bytes.saturating_sub(old.frame.len());
            }
        }
        self.next_unbound_seq = self.next_unbound_seq.wrapping_add(1);
        let arrival_seq = self.next_unbound_seq;
        self.unbound_bytes = self.unbound_bytes.saturating_add(frame_len);
        self.unbound.push_back(UnboundNotify {
            arrival_seq,
            routing_ids,
            child_ids,
            frame,
            received_at: now,
        });
    }

    fn purge_unbound_for_route(&mut self, route_id: &str) {
        let mut kept = VecDeque::with_capacity(self.unbound.len());
        let mut kept_bytes = 0usize;
        while let Some(entry) = self.unbound.pop_front() {
            if entry.routing_ids.iter().any(|rid| rid == route_id) {
                continue;
            }
            kept_bytes = kept_bytes.saturating_add(entry.frame.len());
            kept.push_back(entry);
        }
        self.unbound = kept;
        self.unbound_bytes = kept_bytes;
    }

    fn take_unbound_for_routes(
        &mut self,
        seq: u64,
        initial_routes: &[String],
        evicted: &mut Vec<String>,
    ) -> Vec<Vec<u8>> {
        let mut matched: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        for route_id in initial_routes {
            if !route_id.is_empty() && visited.insert(route_id.clone()) {
                queue.push_back(route_id.clone());
            }
        }
        while let Some(target_id) = queue.pop_front() {
            let mut child_ids_to_bind = Vec::new();
            let mut kept = VecDeque::with_capacity(self.unbound.len());
            let mut kept_bytes = 0usize;
            while let Some(entry) = self.unbound.pop_front() {
                if entry.routing_ids.iter().any(|rid| rid == &target_id) {
                    for rid in &entry.routing_ids {
                        if rid != &target_id {
                            push_unique_str(&mut child_ids_to_bind, rid);
                        }
                    }
                    for cid in entry.child_ids {
                        push_unique_str(&mut child_ids_to_bind, &cid);
                    }
                    matched.push((entry.arrival_seq, entry.frame));
                } else {
                    kept_bytes = kept_bytes.saturating_add(entry.frame.len());
                    kept.push_back(entry);
                }
            }
            self.unbound = kept;
            self.unbound_bytes = kept_bytes;
            for cid in child_ids_to_bind {
                if self.bind_child_route(seq, &cid, evicted) && visited.insert(cid.clone()) {
                    queue.push_back(cid);
                }
            }
        }
        matched.sort_by_key(|(arrival_seq, _)| *arrival_seq);
        matched.into_iter().map(|(_, frame)| frame).collect()
    }

    /// Refreshes a bound child route's LRU position when a frame is routed via it.
    fn touch_child_route(&mut self, seq: u64, route_id: &str) {
        let Some(peer) = self.peers.get_mut(&seq) else {
            return;
        };
        if peer.root_session_ids.contains(route_id) {
            return;
        }
        if let Some(pos) = peer.child_session_ids.iter().position(|x| x == route_id) {
            if pos + 1 < peer.child_session_ids.len() {
                if let Some(id) = peer.child_session_ids.remove(pos) {
                    peer.child_session_ids.push_back(id);
                }
            }
        }
    }

    /// Binds a permanent root session/thread ID that is never evicted by child/subagent churn.
    fn bind_root_route(&mut self, seq: u64, route_id: &str) -> bool {
        if route_id.is_empty() {
            return false;
        }
        if let Some(&existing) = self.session_routes.get(route_id) {
            if existing != seq && self.peers.contains_key(&existing) {
                return false;
            }
        }
        let Some(peer) = self.peers.get_mut(&seq) else {
            return false;
        };
        if !peer.root_session_ids.contains(route_id)
            && peer.root_session_ids.len() >= MAX_ROOT_ROUTES_PER_PEER
        {
            return false;
        }
        if self.detached_session_ids.remove(route_id) {
            self.detached_order.retain(|x| x != route_id);
        }
        peer.child_session_ids.retain(|x| x != route_id);
        peer.root_session_ids.insert(route_id.to_string());
        self.session_routes.insert(route_id.to_string(), seq);
        true
    }

    /// Binds a child/subagent route ID in a bounded LRU that never evicts any root route ID.
    /// Any evicted route IDs are appended to `evicted` so callers can emit a warning `Notice`
    /// after releasing `ServerState`.
    fn bind_child_route(&mut self, seq: u64, route_id: &str, evicted: &mut Vec<String>) -> bool {
        if route_id.is_empty() || self.detached_session_ids.contains(route_id) {
            return false;
        }
        if let Some(&existing) = self.session_routes.get(route_id) {
            if existing != seq && self.peers.contains_key(&existing) {
                return false;
            }
        }
        let Some(peer) = self.peers.get_mut(&seq) else {
            return false;
        };
        if peer.root_session_ids.contains(route_id) {
            return true;
        }
        if let Some(pos) = peer.child_session_ids.iter().position(|x| x == route_id) {
            if pos + 1 < peer.child_session_ids.len() {
                if let Some(id) = peer.child_session_ids.remove(pos) {
                    peer.child_session_ids.push_back(id);
                }
            }
        } else {
            while peer.child_session_ids.len() >= MAX_CHILD_ROUTES_PER_PEER {
                if let Some(oldest) = peer.child_session_ids.pop_front() {
                    if !peer.root_session_ids.contains(&oldest)
                        && self.session_routes.get(&oldest) == Some(&seq)
                    {
                        self.session_routes.remove(&oldest);
                        evicted.push(oldest);
                    }
                }
            }
            peer.child_session_ids.push_back(route_id.to_string());
        }
        self.session_routes.insert(route_id.to_string(), seq);
        true
    }

    fn mark_detached_route(&mut self, route_id: String) {
        self.purge_unbound_for_route(&route_id);
        if self.detached_session_ids.contains(&route_id) {
            return;
        }
        while self.detached_order.len() >= MAX_DETACHED_ROUTES {
            if let Some(oldest) = self.detached_order.pop_front() {
                self.detached_session_ids.remove(&oldest);
            }
        }
        self.detached_order.push_back(route_id.clone());
        self.detached_session_ids.insert(route_id);
    }

    fn remove_peer(
        &mut self,
        seq: u64,
        clock_now: Instant,
    ) -> (Option<Arc<PeerInbox>>, Vec<Value>, bool, bool) {
        let Some(peer) = self.peers.remove(&seq) else {
            return (None, Vec::new(), false, false);
        };
        for route_id in peer
            .root_session_ids
            .into_iter()
            .chain(peer.child_session_ids)
        {
            if self.session_routes.get(&route_id) == Some(&seq) {
                self.session_routes.remove(&route_id);
                self.mark_detached_route(route_id);
            }
        }
        for wire_id in peer.open_rpc_wire_ids.into_keys() {
            self.mark_detached_open_wire_id(wire_id);
        }
        // Purge ambiguous unbound frames that could belong to the detached peer: keep only frames
        // received at or after the earliest in-flight open RPC among remaining peers.
        let min_remaining_open_at = self
            .peers
            .values()
            .flat_map(|p| p.open_rpc_wire_ids.values().copied())
            .min();
        match min_remaining_open_at {
            None => {
                self.unbound.clear();
                self.unbound_bytes = 0;
            }
            Some(min_open_at) => {
                let mut kept = VecDeque::with_capacity(self.unbound.len());
                let mut kept_bytes = 0usize;
                while let Some(entry) = self.unbound.pop_front() {
                    if entry.received_at >= min_open_at {
                        kept_bytes = kept_bytes.saturating_add(entry.frame.len());
                        kept.push_back(entry);
                    }
                }
                self.unbound = kept;
                self.unbound_bytes = kept_bytes;
            }
        }
        if let InitCacheState::InFlight { waiters, .. } = &mut self.init {
            waiters.retain(|(wseq, _)| *wseq != seq);
        }
        let mut orphaned_reqs = Vec::new();
        for key in peer.pending_server_req_keys {
            if let Some((owner, orig_id)) = self.pending_server_requests.get(&key) {
                if *owner == seq {
                    orphaned_reqs.push(orig_id.clone());
                    self.pending_server_requests.remove(&key);
                }
            }
        }
        // Retire immediately when the last waiter detaches from an uninitialized InFlight server
        // so the next session never joins a wedged handshake.
        let retire_uninit = self.peers.is_empty()
            && !self.closing
            && self.exited.is_none()
            && matches!(
                &self.init,
                InitCacheState::InFlight { waiters, .. } if waiters.is_empty()
            );
        let became_idle = if retire_uninit {
            self.closing = true;
            self.idle_since = None;
            false
        } else if self.peers.is_empty() && !self.closing && self.exited.is_none() {
            self.idle_since = Some(clock_now);
            true
        } else {
            false
        };
        (Some(peer.inbox), orphaned_reqs, became_idle, retire_uninit)
    }

    fn insert_server_request(&mut self, seq: u64, id_key: String, orig_id: Value) -> bool {
        let Some(peer) = self.peers.get_mut(&seq) else {
            return false;
        };
        if !self.pending_server_requests.contains_key(&id_key)
            && peer.pending_server_req_keys.len() >= MAX_PENDING_SERVER_REQUESTS
        {
            return false;
        }
        if let Some((existing_owner, _)) = self.pending_server_requests.get(&id_key) {
            if *existing_owner != seq && self.peers.contains_key(existing_owner) {
                return false;
            }
        } else {
            peer.pending_server_req_keys.push_back(id_key.clone());
        }
        self.pending_server_requests.insert(id_key, (seq, orig_id));
        true
    }

    fn take_server_request_for_peer(&mut self, seq: u64, id_key: &str) -> Result<(), Error> {
        match self.pending_server_requests.get(id_key) {
            Some((owner, _)) if *owner == seq => {
                self.pending_server_requests.remove(id_key);
                if let Some(peer) = self.peers.get_mut(&seq) {
                    peer.pending_server_req_keys.retain(|k| k != id_key);
                }
                Ok(())
            }
            Some(_) => Err(Error::new(
                ErrorKind::PermissionDenied,
                "JSON-RPC response id belongs to another multiplexed session",
            )),
            None => Err(Error::new(
                ErrorKind::PermissionDenied,
                "no pending server request with that id for this session",
            )),
        }
    }
}

struct SharedServer {
    id: u64,
    key: MultiplexKey,
    pid: i32,
    child: Arc<PtyChild>,
    watched_exit: AtomicBool,
    control_drain_active: AtomicBool,
    initialized_sending: AtomicBool,
    initialized_gate: Mutex<()>,
    init_timeout: Duration,
    mux_stderr: Arc<Mutex<MuxStderrFile>>,
    pool_state: Arc<Mutex<PoolState>>,
    clock: Arc<dyn MuxClock>,
    mux_wake: Arc<dyn Fn() + Send + Sync>,
    reg: Registry,
    state: Arc<Mutex<ServerState>>,
}

impl Drop for SharedServer {
    fn drop(&mut self) {
        self.retire_stderr_file();
    }
}

impl SharedServer {
    fn retire_stderr_file(&self) {
        self.mux_stderr.lock().unwrap().retire();
    }

    fn unwatch_exit_once(&self) {
        if self.watched_exit.swap(false, Ordering::AcqRel) {
            self.reg.unwatch_exit(self.pid);
        }
    }

    fn note_control_write_sent(&self, len: usize) {
        let queued = self.child.input_queued_bytes();
        if queued > STDIN_USER_SOFT_LIMIT || (len > STDIN_USER_SOFT_LIMIT && queued > 0) {
            self.control_drain_active.store(true, Ordering::Release);
        }
    }

    fn is_control_draining(&self) -> bool {
        if !self.control_drain_active.load(Ordering::Acquire) {
            return false;
        }
        if self.child.input_queued_bytes() == 0 {
            self.control_drain_active.store(false, Ordering::Release);
            false
        } else {
            true
        }
    }

    fn has_siblings(&self) -> bool {
        self.state.lock().unwrap().peers.len() > 1
    }

    /// Returns `true` when shared `stdout` `POLLIN` should pause briefly because a sole peer is
    /// above [`PEER_INBOX_HIGH_WATER`] or a multi-peer consumer above high-water is actively
    /// draining (bounded by `multi_timeout` and [`MULTI_PEER_INITIAL_DRAIN_GRACE`]).
    fn should_pause_stdout(
        &self,
        now: Instant,
        sole_timeout: Duration,
        multi_timeout: Duration,
    ) -> bool {
        let (peers, is_multi) = {
            let st = self.state.lock().unwrap();
            let list: Vec<Arc<PeerInbox>> =
                st.peers.values().map(|p| Arc::clone(&p.inbox)).collect();
            let is_multi = list.len() > 1;
            (list, is_multi)
        };
        let effective_timeout = if is_multi {
            multi_timeout.min(sole_timeout)
        } else {
            sole_timeout
        };
        peers.iter().any(|inbox| {
            matches!(
                inbox.backpressure_state(now, is_multi, effective_timeout),
                PeerBackpressure::Active {
                    pause_stdout: true,
                    ..
                }
            )
        })
    }

    fn evict_stalled_peers(
        &self,
        now: Instant,
        sole_timeout: Duration,
        multi_timeout: Duration,
    ) -> (bool, Option<Duration>) {
        let (peers, is_multi) = {
            let st = self.state.lock().unwrap();
            let list: Vec<(u64, Arc<PeerInbox>)> = st
                .peers
                .iter()
                .map(|(&seq, p)| (seq, Arc::clone(&p.inbox)))
                .collect();
            let is_multi = list.len() > 1;
            (list, is_multi)
        };
        let effective_timeout = if is_multi {
            multi_timeout.min(sole_timeout)
        } else {
            sole_timeout
        };
        let mut evict = Vec::new();
        for (seq, inbox) in &peers {
            if matches!(
                inbox.backpressure_state(now, is_multi, effective_timeout),
                PeerBackpressure::Evict
            ) {
                evict.push(*seq);
            }
        }
        let evicted_any = !evict.is_empty();
        for seq in evict {
            self.detach_peer_with_reason(seq, -1, Some("multiplexed peer inbox stalled".into()));
        }
        let (remaining, rem_is_multi) = if evicted_any {
            let st = self.state.lock().unwrap();
            let list: Vec<(u64, Arc<PeerInbox>)> = st
                .peers
                .iter()
                .map(|(&seq, p)| (seq, Arc::clone(&p.inbox)))
                .collect();
            let is_multi = list.len() > 1;
            (list, is_multi)
        } else {
            (peers, is_multi)
        };
        let rem_timeout = if rem_is_multi {
            multi_timeout.min(sole_timeout)
        } else {
            sole_timeout
        };
        let mut pause = false;
        let mut min_wake: Option<Duration> = None;
        for (_, inbox) in &remaining {
            if let PeerBackpressure::Active {
                pause_stdout,
                next_wake,
            } = inbox.backpressure_state(now, rem_is_multi, rem_timeout)
            {
                pause |= pause_stdout;
                min_wake = Some(min_wake.map_or(next_wake, |cur| cur.min(next_wake)));
            }
        }
        (pause, min_wake)
    }

    fn detach_peer(&self, seq: u64) {
        self.detach_peer_with_reason(seq, 0, None);
    }

    fn detach_peer_with_reason(&self, seq: u64, exit_code: i32, reason: Option<String>) {
        let (inbox, orphaned_reqs, became_idle, retire_uninit) = self
            .state
            .lock()
            .unwrap()
            .remove_peer(seq, self.clock.now());
        if retire_uninit {
            {
                let mut pool = self.pool_state.lock().unwrap();
                pool.remove_server_if_current(self);
            }
            self.child.close_input();
            self.child.terminate();
            (self.mux_wake)();
        } else {
            for orig_id in orphaned_reqs {
                let reply = format_server_error_reply(
                    self.key.transport,
                    &orig_id,
                    -32000,
                    "session detached",
                );
                send_nonblocking_control_bytes(&self.child, &reply);
            }
            if became_idle {
                (self.mux_wake)();
            }
        }
        if let Some(inbox) = inbox {
            inbox.disconnect(exit_code, reason);
        }
    }
}

/// Control handle stored on `Session::peer_control` for a multiplexed logical session.
///
/// Mirrors the completion/stall interface of [`PtyChild`] without granting permission to close
/// the shared server's stdin or kill sibling sessions on normal stop.
pub struct SharedPeerControl {
    pid: i32,
    server: Arc<SharedServer>,
    seq: u64,
    done: (Ranked<bool, { lock_order::SIGNAL }>, Condvar),
}

impl SharedPeerControl {
    fn new(server: Arc<SharedServer>, seq: u64) -> Self {
        Self {
            pid: server.pid,
            server,
            seq,
            done: Default::default(),
        }
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn set_done(&self) {
        *self.done.0.lock().unwrap() = true;
        self.done.1.notify_all();
    }

    pub fn wait_done(&self, timeout: Duration) -> bool {
        let done = self.done.0.lock().unwrap();
        *done
            .wait_timeout_while(&self.done.1, timeout, |d| !*d)
            .unwrap()
            .0
    }

    pub fn is_done(&self) -> bool {
        *self.done.0.lock().unwrap()
    }

    pub fn input_queued_bytes(&self) -> usize {
        self.server.child.input_queued_bytes()
    }

    pub fn input_stalled_since(&self) -> Option<Instant> {
        self.server.child.input_stalled_since()
    }

    /// Detaches this logical session from its shared server without affecting siblings.
    pub fn detach(&self) {
        self.server.detach_peer(self.seq);
    }

    /// Marks the shared server closing after a stdin stall timeout, terminates it, and wakes
    /// `"mux-peer"` so `ExitsState` fans out the disconnect cleanly to all attached sessions.
    pub fn fail_stalled_server(&self) -> bool {
        let should_kill = {
            let mut st = self.server.state.lock().unwrap();
            if st.closing || st.exited.is_some() {
                false
            } else {
                st.closing = true;
                st.idle_since = None;
                st.stall_reason = Some(format!(
                    "shared server stdin stalled past {} ms, terminating wedged process",
                    STDIN_STALL_TIMEOUT_MS
                ));
                true
            }
        };
        if should_kill {
            self.server.child.terminate();
            (self.server.mux_wake)();
        }
        should_kill
    }
}

enum ParsedOutboundLine {
    Rpc {
        method: String,
        orig_id: Value,
        wire_id: String,
        val: Value,
        route_sids: Vec<String>,
    },
    Reply {
        val: Value,
    },
    Notify {
        method: String,
        val: Value,
    },
}

/// Handle representing one logical session attached to a shared server OS process.
pub struct SharedServerHandle {
    server: Arc<SharedServer>,
    seq: u64,
    inbox: Arc<PeerInbox>,
    detached: AtomicBool,
}

impl SharedServerHandle {
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn pid(&self) -> i32 {
        self.server.pid
    }

    pub fn key(&self) -> &MultiplexKey {
        &self.server.key
    }

    pub fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.inbox.set_wake(wake);
    }

    pub fn has_pending_inbound(&self) -> bool {
        self.inbox.has_pending()
    }

    pub fn drain_sideband(&self, out: &mut Vec<PeerSidebandEvent>, max_events: usize) {
        self.inbox.drain_sideband(out, max_events);
    }

    pub fn drain_inbound(&self, out: &mut Vec<u8>, budget_bytes: usize) -> PeerDrainStatus {
        self.inbox.drain(out, budget_bytes)
    }

    pub fn queued_bytes(&self) -> usize {
        self.server.child.input_queued_bytes()
    }

    pub fn stalled_since(&self) -> Option<Instant> {
        self.server.child.input_stalled_since()
    }

    pub fn note_control_write_sent(&self, len: usize) {
        self.server.note_control_write_sent(len);
    }

    pub fn is_control_draining(&self) -> bool {
        self.server.is_control_draining()
    }

    pub fn is_shared_backpressure(&self, len: usize) -> bool {
        self.server.is_control_draining()
            || (self.server.has_siblings()
                && self.server.child.input_queued_bytes() > 0
                && len <= MAX_QUEUED_INPUT)
    }

    /// Idempotently detaches this session from the shared server without killing siblings.
    pub fn detach(&self) {
        if !self.detached.swap(true, Ordering::AcqRel) {
            self.server.detach_peer(self.seq);
        }
    }

    /// Remaps outbound JSON-RPC IDs (`"s{seq}:{local_id}"`), caches/coalesces the connection-
    /// scoped `initialize` handshake, validates response and notification session ownership,
    /// rejects duplicate reply IDs atomically, reserves shared stdin space before mutating
    /// routing maps, and sends atomically.
    pub fn write_stdin(&self, bytes: &[u8], is_control_reply: bool) -> std::io::Result<()> {
        if self.detached.load(Ordering::Acquire) {
            return Err(ErrorKind::BrokenPipe.into());
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("non-UTF-8 frame: {e}")))?;

        let mut parsed_lines: Vec<ParsedOutboundLine> = Vec::new();
        let mut staged_routes: Vec<String> = Vec::new();
        let mut staged_notify_sids: Vec<String> = Vec::new();
        let mut staged_replies: Vec<String> = Vec::new();
        let mut seen_reply_ids: HashSet<String> = HashSet::new();

        for raw_line in text.split('\n') {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut val: Value = serde_json::from_str(trimmed).map_err(|e| {
                Error::new(
                    ErrorKind::InvalidInput,
                    format!("malformed outbound JSON-RPC frame: {e}"),
                )
            })?;
            let Some(obj) = val.as_object_mut() else {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "outbound JSON-RPC frame must be an object",
                ));
            };
            let method = obj
                .get("method")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(str::to_string);
            let has_id = obj.get("id").is_some_and(|v| !v.is_null());

            match (method, has_id) {
                (Some(method), true) => {
                    let orig_id = obj.get("id").cloned().unwrap_or(Value::Null);
                    let wire_id = format_wire_id(self.seq, &orig_id)?;
                    let mut route_sids = Vec::new();
                    if !matches!(method.as_str(), "session/fork" | "thread/fork") {
                        for sid in extract_outbound_session_ids(obj.get("params")) {
                            push_unique_str(&mut route_sids, &sid);
                            push_unique_str(&mut staged_routes, &sid);
                        }
                    }
                    obj.insert("id".into(), Value::String(wire_id.clone()));
                    parsed_lines.push(ParsedOutboundLine::Rpc {
                        method,
                        orig_id,
                        wire_id,
                        val,
                        route_sids,
                    });
                }
                (None, true) => {
                    let orig_id = obj.get("id").cloned().unwrap_or(Value::Null);
                    let id_key = canonical_id_key(&orig_id).ok_or_else(|| {
                        Error::new(
                            ErrorKind::InvalidInput,
                            "JSON-RPC response id must be a number or string",
                        )
                    })?;
                    // Reject duplicates within the same batch before touching any server state.
                    if !seen_reply_ids.insert(id_key.clone()) {
                        return Err(Error::new(
                            ErrorKind::PermissionDenied,
                            "duplicate JSON-RPC response id in outbound batch",
                        ));
                    }
                    staged_replies.push(id_key);
                    parsed_lines.push(ParsedOutboundLine::Reply { val });
                }
                (Some(method), false) => {
                    let notify_sids = extract_outbound_session_ids(obj.get("params"));
                    for sid in &notify_sids {
                        push_unique_str(&mut staged_notify_sids, sid);
                    }
                    parsed_lines.push(ParsedOutboundLine::Notify { method, val });
                }
                (None, false) => {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        "outbound JSON-RPC frame missing method and id",
                    ));
                }
            }
        }

        if parsed_lines.is_empty() {
            return Ok(());
        }

        let validate_ownership = |st: &ServerState| -> std::io::Result<()> {
            if st.closing || st.exited.is_some() || !st.peers.contains_key(&self.seq) {
                return Err(ErrorKind::BrokenPipe.into());
            }
            for id_key in &staged_replies {
                match st.pending_server_requests.get(id_key) {
                    Some((owner, _)) if *owner == self.seq => {}
                    Some(_) => {
                        return Err(Error::new(
                            ErrorKind::PermissionDenied,
                            "JSON-RPC response id belongs to another multiplexed session",
                        ));
                    }
                    None => {
                        return Err(Error::new(
                            ErrorKind::PermissionDenied,
                            "no pending server request with that id for this session",
                        ));
                    }
                }
            }
            for sid in &staged_routes {
                if let Some(&owner) = st.session_routes.get(sid) {
                    if owner != self.seq && st.peers.contains_key(&owner) {
                        return Err(Error::new(
                            ErrorKind::PermissionDenied,
                            "session id belongs to another multiplexed session",
                        ));
                    }
                }
            }
            // Strict allowlist for outbound notifications carrying explicit session/thread IDs.
            for sid in &staged_notify_sids {
                if st.session_routes.get(sid) != Some(&self.seq) {
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        "notification session id is not owned by this multiplexed session",
                    ));
                }
            }
            Ok(())
        };

        let cap = if is_control_reply {
            MAX_QUEUED_INPUT
        } else {
            STDIN_USER_SOFT_LIMIT
        };

        loop {
            // Wait if a sibling peer is actively enqueueing the single `initialized` notification
            // so `thread/start` can never overtake `initialized` on the shared InputQueue.
            if self.server.initialized_sending.load(Ordering::Acquire) {
                drop(self.server.initialized_gate.lock().unwrap());
            }
            let mut serialized = Vec::with_capacity(bytes.len().saturating_add(16));
            let mut staged_rpcs: Vec<(String, Value, bool)> = Vec::new();
            let mut initiates_init: Option<(String, Value)> = None;
            let mut joins_inflight_init: Vec<Value> = Vec::new();
            let mut cached_init_replies: Vec<(Value, Value)> = Vec::new();
            let mut marks_initialized_sent = false;
            let mut forward_routes: Vec<String> = Vec::new();

            // Pre-validate ownership and classify handshake frames against current `st.init`.
            let mut wait_for_initialized = false;
            {
                let st = self.server.state.lock().unwrap();
                validate_ownership(&st)?;
                if matches!(
                    st.init,
                    InitCacheState::Ready {
                        initialized_state: InitializedSendState::Sending,
                        ..
                    }
                ) {
                    // Authoritative barrier: never suppress `initialized` or enqueue `thread/start`
                    // while a sibling is mid-send on the single `initialized` notification.
                    wait_for_initialized = true;
                } else {
                    let mut saw_local_init = false;
                    for line in &parsed_lines {
                        match line {
                            ParsedOutboundLine::Rpc {
                                method,
                                orig_id,
                                wire_id,
                                val,
                                route_sids,
                            } => {
                                if method == "initialize" {
                                    match &st.init {
                                        InitCacheState::NotStarted if !saw_local_init => {
                                            saw_local_init = true;
                                            initiates_init =
                                                Some((wire_id.clone(), orig_id.clone()));
                                            staged_rpcs.push((
                                                wire_id.clone(),
                                                orig_id.clone(),
                                                false,
                                            ));
                                            serde_json::to_writer(&mut serialized, val).map_err(
                                                |e| {
                                                    Error::new(
                                                        ErrorKind::InvalidInput,
                                                        e.to_string(),
                                                    )
                                                },
                                            )?;
                                            serialized.push(b'\n');
                                        }
                                        InitCacheState::NotStarted
                                        | InitCacheState::InFlight { .. } => {
                                            joins_inflight_init.push(orig_id.clone());
                                        }
                                        InitCacheState::Ready { result, .. } => {
                                            cached_init_replies
                                                .push((orig_id.clone(), result.clone()));
                                        }
                                    }
                                } else {
                                    for sid in route_sids {
                                        push_unique_str(&mut forward_routes, sid);
                                    }
                                    staged_rpcs.push((
                                        wire_id.clone(),
                                        orig_id.clone(),
                                        is_open_session_method(method),
                                    ));
                                    serde_json::to_writer(&mut serialized, val).map_err(|e| {
                                        Error::new(ErrorKind::InvalidInput, e.to_string())
                                    })?;
                                    serialized.push(b'\n');
                                }
                            }
                            ParsedOutboundLine::Reply { val } => {
                                serde_json::to_writer(&mut serialized, val).map_err(|e| {
                                    Error::new(ErrorKind::InvalidInput, e.to_string())
                                })?;
                                serialized.push(b'\n');
                            }
                            ParsedOutboundLine::Notify { method, val } => {
                                if is_initialized_notification(method) {
                                    match &st.init {
                                        InitCacheState::Ready {
                                            initialized_state: InitializedSendState::Sent,
                                            ..
                                        } => {
                                            // Suppress duplicate `initialized` only after Sent.
                                        }
                                        InitCacheState::Ready {
                                            initialized_state: InitializedSendState::NotSent,
                                            ..
                                        } => {
                                            if !marks_initialized_sent {
                                                marks_initialized_sent = true;
                                                serde_json::to_writer(&mut serialized, val)
                                                    .map_err(|e| {
                                                        Error::new(
                                                            ErrorKind::InvalidInput,
                                                            e.to_string(),
                                                        )
                                                    })?;
                                                serialized.push(b'\n');
                                            }
                                        }
                                        InitCacheState::Ready {
                                            initialized_state: InitializedSendState::Sending,
                                            ..
                                        } => {
                                            unreachable!("Sending handled before line loop")
                                        }
                                        InitCacheState::NotStarted
                                        | InitCacheState::InFlight { .. } => {
                                            serde_json::to_writer(&mut serialized, val).map_err(
                                                |e| {
                                                    Error::new(
                                                        ErrorKind::InvalidInput,
                                                        e.to_string(),
                                                    )
                                                },
                                            )?;
                                            serialized.push(b'\n');
                                        }
                                    }
                                } else {
                                    serde_json::to_writer(&mut serialized, val).map_err(|e| {
                                        Error::new(ErrorKind::InvalidInput, e.to_string())
                                    })?;
                                    serialized.push(b'\n');
                                }
                            }
                        }
                    }
                }
            }
            if wait_for_initialized {
                drop(self.server.initialized_gate.lock().unwrap());
                continue;
            }

            // Fast path when every line in the batch was cached/coalesced/suppressed locally.
            if serialized.is_empty() {
                if !joins_inflight_init.is_empty() {
                    let mut st = self.server.state.lock().unwrap();
                    validate_ownership(&st)?;
                    match &mut st.init {
                        InitCacheState::InFlight { waiters, .. } => {
                            for orig_id in joins_inflight_init {
                                waiters.push((self.seq, orig_id));
                            }
                        }
                        InitCacheState::Ready { result, .. } => {
                            for orig_id in joins_inflight_init {
                                cached_init_replies.push((orig_id, result.clone()));
                            }
                        }
                        InitCacheState::NotStarted => continue,
                    }
                }
                for (orig_id, result) in cached_init_replies {
                    let frame =
                        format_server_result_reply(self.server.key.transport, &orig_id, &result);
                    let _ = self.inbox.push_frame(&frame);
                }
                return Ok(());
            }

            // Serialize the single `initialized` send with `initialized_gate` held across
            // `permit.send` so concurrent peers cannot enqueue `thread/start` ahead of it.
            let _init_guard = marks_initialized_sent.then(|| {
                let g = self.server.initialized_gate.lock().unwrap();
                let flag = ClearAtomicGuard::set(&self.server.initialized_sending);
                (g, flag)
            });

            // Reserve stdin with NO ServerState lock held to preserve strict leaf lock ordering.
            let permit = self
                .server
                .child
                .reserve_input_up_to(serialized.len(), cap)?;

            // Commit routing and init-cache transitions atomically only after re-validating
            // ownership and ensuring `st.init` still matches the serialized wire bytes.
            let mut unbound_to_flush: Vec<Vec<u8>> = Vec::new();
            let mut evicted_children: Vec<String> = Vec::new();
            let (retry, wait_for_sending_init) = {
                let mut st = self.server.state.lock().unwrap();
                validate_ownership(&st)?;
                let wait_for_sending_init = !marks_initialized_sent
                    && matches!(
                        st.init,
                        InitCacheState::Ready {
                            initialized_state: InitializedSendState::Sending,
                            ..
                        }
                    );
                let init_mismatch = wait_for_sending_init
                    || (initiates_init.is_some() && !matches!(st.init, InitCacheState::NotStarted))
                    || (!joins_inflight_init.is_empty()
                        && matches!(st.init, InitCacheState::NotStarted))
                    || (marks_initialized_sent
                        && !matches!(
                            st.init,
                            InitCacheState::Ready {
                                initialized_state: InitializedSendState::NotSent,
                                ..
                            }
                        ));
                if init_mismatch {
                    (true, wait_for_sending_init)
                } else {
                    if let Some((wire_id, orig_id)) = &initiates_init {
                        let mut waiters = vec![(self.seq, orig_id.clone())];
                        for join_id in &joins_inflight_init {
                            waiters.push((self.seq, join_id.clone()));
                        }
                        st.init = InitCacheState::InFlight {
                            wire_id: wire_id.clone(),
                            waiters,
                            started_at: self.server.clock.now(),
                            timeout: self.server.init_timeout,
                        };
                    } else if !joins_inflight_init.is_empty() {
                        match &mut st.init {
                            InitCacheState::InFlight { waiters, .. } => {
                                for join_id in &joins_inflight_init {
                                    waiters.push((self.seq, join_id.clone()));
                                }
                            }
                            InitCacheState::Ready { result, .. } => {
                                for join_id in &joins_inflight_init {
                                    cached_init_replies.push((join_id.clone(), result.clone()));
                                }
                            }
                            InitCacheState::NotStarted => {}
                        }
                    }
                    if marks_initialized_sent {
                        if let InitCacheState::Ready {
                            initialized_state, ..
                        } = &mut st.init
                        {
                            *initialized_state = InitializedSendState::Sending;
                        }
                    }
                    for id_key in &staged_replies {
                        st.take_server_request_for_peer(self.seq, id_key)?;
                    }
                    let mut newly_bound = Vec::new();
                    for sid in &forward_routes {
                        if st.bind_root_route(self.seq, sid) {
                            push_unique_str(&mut newly_bound, sid);
                        }
                    }
                    if !newly_bound.is_empty() {
                        unbound_to_flush.extend(st.take_unbound_for_routes(
                            self.seq,
                            &newly_bound,
                            &mut evicted_children,
                        ));
                    }
                    for sid in &staged_notify_sids {
                        st.touch_child_route(self.seq, sid);
                    }
                    if let Some(peer) = st.peers.get_mut(&self.seq) {
                        for (wire_id, orig_id, is_open) in &staged_rpcs {
                            peer.record_outbound_rpc(wire_id.clone(), orig_id.clone(), *is_open);
                        }
                    }
                    (false, false)
                }
            };
            if retry {
                drop(permit);
                drop(_init_guard);
                if wait_for_sending_init {
                    drop(self.server.initialized_gate.lock().unwrap());
                }
                continue;
            }

            if initiates_init.is_some() {
                (self.server.mux_wake)();
            }

            notify_evicted_child_routes(self.server.id, self.seq, &self.inbox, &evicted_children);
            for frame in unbound_to_flush {
                let _ = self.inbox.push_frame(&frame);
            }
            for (orig_id, result) in cached_init_replies {
                let frame =
                    format_server_result_reply(self.server.key.transport, &orig_id, &result);
                let _ = self.inbox.push_frame(&frame);
            }

            if let Err(e) = permit.send(&serialized) {
                let orphaned_waiters: Vec<(Arc<PeerInbox>, Vec<u8>)> = {
                    let mut st = self.server.state.lock().unwrap();
                    let notify = if let Some((wire_id, _)) = &initiates_init {
                        fail_inflight_init(
                            &mut st,
                            self.server.key.transport,
                            wire_id,
                            self.seq,
                            &format!("initialize send failed: {e}"),
                        )
                    } else {
                        Vec::new()
                    };
                    if marks_initialized_sent {
                        if let InitCacheState::Ready {
                            initialized_state, ..
                        } = &mut st.init
                        {
                            *initialized_state = InitializedSendState::NotSent;
                        }
                    }
                    if let Some(peer) = st.peers.get_mut(&self.seq) {
                        for (wire_id, _, _) in &staged_rpcs {
                            peer.rollback_outbound_rpc(wire_id);
                        }
                    }
                    notify
                };
                for (inbox, frame) in orphaned_waiters {
                    let _ = inbox.push_frame(&frame);
                }
                return Err(e);
            }
            if marks_initialized_sent {
                let mut st = self.server.state.lock().unwrap();
                if let InitCacheState::Ready {
                    initialized_state, ..
                } = &mut st.init
                {
                    *initialized_state = InitializedSendState::Sent;
                }
            }
            drop(_init_guard);
            if is_control_reply {
                self.server.note_control_write_sent(serialized.len());
            }
            return Ok(());
        }
    }
}

impl Drop for SharedServerHandle {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Transport channel owned by a shard's driver runtime.
pub enum SessionChannel {
    /// 1:1 dedicated child pipe/PTY backed by `crates/daemon/src/input.rs`.
    DedicatedPipe(Arc<PtyChild>),
    /// 1:N logical session multiplexed over a shared OS server process keyed by [`MultiplexKey`].
    MultiplexedPeer(SharedServerHandle),
}

impl SessionChannel {
    /// Writes `bytes` to the agent's stdin without blocking. Non-control writes are capped at
    /// [`STDIN_USER_SOFT_LIMIT`] (`2 MiB`); control/RPC replies may use the full
    /// [`MAX_QUEUED_INPUT`] (`4 MiB`).
    pub fn write_stdin(&self, bytes: &[u8], is_control_reply: bool) -> std::io::Result<()> {
        match self {
            SessionChannel::DedicatedPipe(child) => {
                let cap = if is_control_reply {
                    MAX_QUEUED_INPUT
                } else {
                    STDIN_USER_SOFT_LIMIT
                };
                child.reserve_input_up_to(bytes.len(), cap)?.send(bytes)
            }
            SessionChannel::MultiplexedPeer(peer) => peer.write_stdin(bytes, is_control_reply),
        }
    }

    /// Bytes currently reserved, queued, or being written for this session's stdin.
    pub fn queued_bytes(&self) -> usize {
        match self {
            SessionChannel::DedicatedPipe(child) => child.input_queued_bytes(),
            SessionChannel::MultiplexedPeer(peer) => peer.queued_bytes(),
        }
    }

    /// Timestamp when stdin first became stalled on backpressure, if currently stalled.
    pub fn stalled_since(&self) -> Option<Instant> {
        match self {
            SessionChannel::DedicatedPipe(child) => child.input_stalled_since(),
            SessionChannel::MultiplexedPeer(peer) => peer.stalled_since(),
        }
    }

    /// Returns `true` when stdin has remained stalled for at least [`STDIN_STALL_TIMEOUT_MS`].
    pub fn is_stalled(&self, now: Instant) -> bool {
        self.stalled_since().is_some_and(|since| {
            now.saturating_duration_since(since) >= Duration::from_millis(STDIN_STALL_TIMEOUT_MS)
        })
    }

    /// Closes stdin for dedicated pipes, or detaches the logical peer without closing the shared
    /// server's stdin (preserving siblings and leaving idle servers warm until [`IDLE_SERVER_TTL`]).
    pub fn close_stdin(&self) {
        match self {
            SessionChannel::DedicatedPipe(child) => {
                child.close_input();
            }
            SessionChannel::MultiplexedPeer(peer) => {
                peer.detach();
            }
        }
    }

    /// Forcefully terminates dedicated pipes, or detaches the logical peer without killing
    /// sibling sessions attached to the same shared server.
    pub fn terminate(&self) {
        match self {
            SessionChannel::DedicatedPipe(child) => {
                child.kill();
            }
            SessionChannel::MultiplexedPeer(peer) => {
                peer.detach();
            }
        }
    }

    /// Detaches a multiplexed peer cleanly (no-op for [`SessionChannel::DedicatedPipe`]).
    pub fn detach(&self) {
        if let SessionChannel::MultiplexedPeer(peer) = self {
            peer.detach();
        }
    }

    /// Registers a wake callback invoked when inbound frames or disconnects arrive for a
    /// multiplexed peer (no-op for [`SessionChannel::DedicatedPipe`]).
    pub fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        if let SessionChannel::MultiplexedPeer(peer) = self {
            peer.set_wake(wake);
        }
    }

    /// Returns `true` when a multiplexed peer has buffered inbound frames, sideband events, or a
    /// disconnect event.
    pub fn has_pending_inbound(&self) -> bool {
        match self {
            SessionChannel::DedicatedPipe(_) => false,
            SessionChannel::MultiplexedPeer(peer) => peer.has_pending_inbound(),
        }
    }

    /// Drains up to `max_events` non-protocol sideband events (`Notice`/`Stderr`) for a
    /// multiplexed peer (no-op for [`SessionChannel::DedicatedPipe`]).
    pub fn drain_sideband(&self, out: &mut Vec<PeerSidebandEvent>, max_events: usize) {
        if let SessionChannel::MultiplexedPeer(peer) = self {
            peer.drain_sideband(out, max_events);
        }
    }

    /// Records a sent control write on the shared server so sibling peers defer non-control writes
    /// during large control drains (no-op for [`SessionChannel::DedicatedPipe`]).
    pub fn note_control_write_sent(&self, len: usize) {
        if let SessionChannel::MultiplexedPeer(peer) = self {
            peer.note_control_write_sent(len);
        }
    }

    /// Returns `true` when a shared server is actively draining a large control write.
    pub fn is_control_draining(&self) -> bool {
        match self {
            SessionChannel::DedicatedPipe(_) => false,
            SessionChannel::MultiplexedPeer(peer) => peer.is_control_draining(),
        }
    }

    /// Returns `true` when a `WouldBlock` on a non-control write may be caused by sibling traffic
    /// sharing the same `InputQueue`.
    pub fn is_shared_backpressure(&self, len: usize) -> bool {
        match self {
            SessionChannel::DedicatedPipe(_) => false,
            SessionChannel::MultiplexedPeer(peer) => peer.is_shared_backpressure(len),
        }
    }

    /// Drains buffered inbound bytes for a multiplexed peer up to `budget_bytes`.
    pub fn drain_inbound(&self, out: &mut Vec<u8>, budget_bytes: usize) -> PeerDrainStatus {
        match self {
            SessionChannel::DedicatedPipe(_) => PeerDrainStatus::Active {
                more_pending: false,
            },
            SessionChannel::MultiplexedPeer(peer) => peer.drain_inbound(out, budget_bytes),
        }
    }
}

type PeerDelivery = (u64, Arc<PeerInbox>, Vec<u8>);
type PeerTarget = (u64, Arc<PeerInbox>);
type PeerStderrTarget = (Arc<PeerInbox>, Option<Arc<Mutex<PeerStderrFile>>>);

/// Routes one complete inbound line from `server` to its owning peer(s), failing closed on
/// unroutable requests and dropping malformed frames without crashing sibling sessions.
fn route_inbound_line(server: &SharedServer, line: &str) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut msg: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            ddebug!(
                "daemon",
                "mux-peer server {} ignored malformed JSON line: {e}",
                server.id
            );
            return;
        }
    };
    let (has_method, has_id, wire_id_opt, orig_id_val, params_opt) = {
        let Some(obj) = msg.as_object() else {
            ddebug!(
                "daemon",
                "mux-peer server {} ignored non-object JSON frame",
                server.id
            );
            return;
        };
        let has_method = obj
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty());
        let has_id = obj.get("id").is_some_and(|v| !v.is_null());
        let wire_id_opt = obj.get("id").and_then(Value::as_str).map(str::to_string);
        let orig_id_val = obj.get("id").cloned().unwrap_or(Value::Null);
        let params_opt = obj.get("params").cloned();
        (has_method, has_id, wire_id_opt, orig_id_val, params_opt)
    };

    if !has_method && has_id {
        // Server-to-Client Response: must carry a prefixed string id `"s{seq}:{local_id}"`.
        let Some(wire_id) = wire_id_opt else {
            ddebug!(
                "daemon",
                "mux-peer server {} dropped unprefixed response id",
                server.id
            );
            return;
        };
        let Some((seq, local_str)) = parse_wire_id(&wire_id) else {
            ddebug!(
                "daemon",
                "mux-peer server {} dropped invalid wire response id {wire_id:?}",
                server.id
            );
            return;
        };

        // Check connection-scoped `initialize` handshake completion BEFORE checking whether `seq`
        // is still attached, so waiters survive if the initiating peer detached mid-handshake.
        let is_error = msg.get("error").is_some();
        let init_deliveries: Option<Vec<PeerDelivery>> = {
            let mut st = server.state.lock().unwrap();
            let is_init_reply = matches!(
                &st.init,
                InitCacheState::InFlight { wire_id: cur, .. } if cur == &wire_id
            );
            if is_init_reply {
                let waiters = match std::mem::replace(&mut st.init, InitCacheState::NotStarted) {
                    InitCacheState::InFlight { waiters, .. } => waiters,
                    _ => Vec::new(),
                };
                if let Some(peer) = st.peers.get_mut(&seq) {
                    let _ = peer.take_outbound_rpc(&wire_id);
                }
                let deliveries = if !is_error {
                    let result = msg.get("result").cloned().unwrap_or(Value::Null);
                    st.init = InitCacheState::Ready {
                        result: result.clone(),
                        initialized_state: InitializedSendState::NotSent,
                    };
                    waiters
                        .into_iter()
                        .filter_map(|(wseq, orig_id)| {
                            let inbox = Arc::clone(&st.peers.get(&wseq)?.inbox);
                            let frame =
                                format_server_result_reply(server.key.transport, &orig_id, &result);
                            Some((wseq, inbox, frame))
                        })
                        .collect()
                } else {
                    // Never cache init errors: reset to NotStarted so a later peer can retry.
                    st.init = InitCacheState::NotStarted;
                    waiters
                        .into_iter()
                        .filter_map(|(wseq, orig_id)| {
                            let inbox = Arc::clone(&st.peers.get(&wseq)?.inbox);
                            let frame =
                                format_wire_response_for_peer(server.key.transport, &orig_id, &msg);
                            Some((wseq, inbox, frame))
                        })
                        .collect()
                };
                Some(deliveries)
            } else {
                None
            }
        };
        if let Some(deliveries) = init_deliveries {
            for (wseq, inbox, frame) in deliveries {
                if matches!(inbox.push_frame(&frame), InboxPush::Overflow) {
                    server.detach_peer_with_reason(
                        wseq,
                        -1,
                        Some("multiplexed peer inbox exceeded 16 MiB limit".into()),
                    );
                }
            }
            return;
        }

        let (target_inbox, early_unbound, evicted_children) = {
            let mut st = server.state.lock().unwrap();
            let Some(peer) = st.peers.get_mut(&seq) else {
                // Detached peer's late response: clear pending open wire id and record its
                // result session/thread IDs in `detached_session_ids` (purging unbound frames).
                st.clear_detached_open_wire_id(&wire_id);
                if !is_error {
                    for sid in extract_result_session_ids(msg.get("result")) {
                        st.mark_detached_route(sid);
                    }
                }
                return;
            };
            let orig_id = peer
                .take_outbound_rpc(&wire_id)
                .unwrap_or_else(|| fallback_restore_id(local_str));
            let inbox = Arc::clone(&peer.inbox);
            let mut early_unbound = Vec::new();
            let mut evicted_children = Vec::new();
            if !is_error {
                let mut newly_bound = Vec::new();
                for sid in extract_result_session_ids(msg.get("result")) {
                    if st.bind_root_route(seq, &sid) {
                        push_unique_str(&mut newly_bound, &sid);
                    }
                }
                if !newly_bound.is_empty() {
                    early_unbound.extend(st.take_unbound_for_routes(
                        seq,
                        &newly_bound,
                        &mut evicted_children,
                    ));
                }
            }
            if let Some(obj) = msg.as_object_mut() {
                obj.insert("id".into(), orig_id);
            }
            (inbox, early_unbound, evicted_children)
        };
        notify_evicted_child_routes(server.id, seq, &target_inbox, &evicted_children);
        // Deliver early unbound notifications in FIFO order before the binding RPC response so
        // ordering matches `DedicatedPipe`.
        for frame in early_unbound {
            if matches!(target_inbox.push_frame(&frame), InboxPush::Overflow) {
                server.detach_peer_with_reason(
                    seq,
                    -1,
                    Some("multiplexed peer inbox exceeded 16 MiB limit".into()),
                );
                return;
            }
        }
        if let Ok(mut frame) = serde_json::to_vec(&msg) {
            frame.push(b'\n');
            if matches!(target_inbox.push_frame(&frame), InboxPush::Overflow) {
                server.detach_peer_with_reason(
                    seq,
                    -1,
                    Some("multiplexed peer inbox exceeded 16 MiB limit".into()),
                );
            }
        }
        return;
    }

    if has_method && has_id {
        // Server-to-Client Request: route strictly by session/thread id, unambiguous sole
        // Codex peer child thread, or sole peer when request carries no routing id; otherwise
        // fail closed with JSON-RPC -32000.
        let orig_id = orig_id_val;
        let Some(id_key) = canonical_id_key(&orig_id) else {
            let reply = format_server_error_reply(
                server.key.transport,
                &orig_id,
                -32000,
                "invalid server request id",
            );
            send_nonblocking_control_bytes(&server.child, &reply);
            return;
        };
        let (routing_ids, child_ids) = extract_inbound_routing_ids(params_opt.as_ref());
        let target = {
            let mut st = server.state.lock().unwrap();
            let has_detached = routing_ids
                .iter()
                .any(|rid| st.detached_session_ids.contains(rid));
            let matched = routing_ids
                .iter()
                .find_map(|rid| st.session_routes.get(rid).copied().map(|seq| (seq, rid)))
                .filter(|(seq, _)| st.peers.contains_key(seq));
            let (seq_opt, bind_all_primary) = if let Some((seq, _)) = matched {
                (Some(seq), false)
            } else if routing_ids.is_empty() && st.peers.len() == 1 {
                (st.peers.keys().next().copied(), false)
            } else if !has_detached
                && server.key.transport == HeadlessTransport::CodexAppServer
                && st.peers.len() == 1
                && st.total_peers_attached == 1
                && st.detached_open_wire_ids.is_empty()
                && st
                    .peers
                    .values()
                    .next()
                    .is_some_and(|p| !p.root_session_ids.is_empty())
            {
                (st.peers.keys().next().copied(), true)
            } else {
                (None, false)
            };
            match seq_opt {
                Some(seq) => {
                    if !st.insert_server_request(seq, id_key, orig_id.clone()) {
                        Err("too many pending server requests or id collision")
                    } else {
                        let matched_rid = matched.map(|(_, r)| r.to_string());
                        if let Some(ref rid) = matched_rid {
                            st.touch_child_route(seq, rid);
                        }
                        let mut evicted_children = Vec::new();
                        let mut newly_bound = Vec::new();
                        for rid in &routing_ids {
                            if (bind_all_primary || matched_rid.as_deref() != Some(rid.as_str()))
                                && st.bind_child_route(seq, rid, &mut evicted_children)
                            {
                                push_unique_str(&mut newly_bound, rid);
                            }
                        }
                        for cid in &child_ids {
                            if st.bind_child_route(seq, cid, &mut evicted_children) {
                                push_unique_str(&mut newly_bound, cid);
                            }
                        }
                        let early_unbound = if newly_bound.is_empty() {
                            Vec::new()
                        } else {
                            st.take_unbound_for_routes(seq, &newly_bound, &mut evicted_children)
                        };
                        Ok((
                            seq,
                            Arc::clone(&st.peers[&seq].inbox),
                            early_unbound,
                            evicted_children,
                        ))
                    }
                }
                None => Err("no attached session for multiplexed request"),
            }
        };
        match target {
            Ok((seq, inbox, early_unbound, evicted_children)) => {
                notify_evicted_child_routes(server.id, seq, &inbox, &evicted_children);
                for frame in early_unbound {
                    if matches!(inbox.push_frame(&frame), InboxPush::Overflow) {
                        server.detach_peer_with_reason(
                            seq,
                            -1,
                            Some("multiplexed peer inbox exceeded 16 MiB limit".into()),
                        );
                        return;
                    }
                }
                if let Ok(mut frame) = serde_json::to_vec(&msg) {
                    frame.push(b'\n');
                    if matches!(inbox.push_frame(&frame), InboxPush::Overflow) {
                        server.detach_peer_with_reason(
                            seq,
                            -1,
                            Some("multiplexed peer inbox exceeded 16 MiB limit".into()),
                        );
                    }
                }
            }
            Err(err_msg) => {
                let reply =
                    format_server_error_reply(server.key.transport, &orig_id, -32000, err_msg);
                send_nonblocking_control_bytes(&server.child, &reply);
            }
        }
        return;
    }

    if has_method {
        // Server-to-Client Notification.
        let (routing_ids, child_ids) = extract_inbound_routing_ids(params_opt.as_ref());
        let Ok(mut frame) = serde_json::to_vec(&msg) else {
            return;
        };
        frame.push(b'\n');
        let (targets, early_unbound, evicted_children): (
            Vec<PeerTarget>,
            Vec<Vec<u8>>,
            Vec<String>,
        ) = {
            let mut st = server.state.lock().unwrap();
            if routing_ids.is_empty() {
                (
                    st.peers
                        .iter()
                        .map(|(&seq, p)| (seq, Arc::clone(&p.inbox)))
                        .collect(),
                    Vec::new(),
                    Vec::new(),
                )
            } else if let Some((seq, matched_rid)) = routing_ids
                .iter()
                .find_map(|rid| {
                    st.session_routes
                        .get(rid)
                        .copied()
                        .map(|seq| (seq, rid.clone()))
                })
                .filter(|(seq, _)| st.peers.contains_key(seq))
            {
                st.touch_child_route(seq, &matched_rid);
                // Bind companion child IDs (e.g. child `sessionId`/`threadId` alongside
                // `parentSessionId`/`parentThreadId`) and nested `child_ids` as child routes.
                let mut evicted_children = Vec::new();
                let mut newly_bound = Vec::new();
                for rid in &routing_ids {
                    if rid != &matched_rid && st.bind_child_route(seq, rid, &mut evicted_children) {
                        push_unique_str(&mut newly_bound, rid);
                    }
                }
                for cid in &child_ids {
                    if st.bind_child_route(seq, cid, &mut evicted_children) {
                        push_unique_str(&mut newly_bound, cid);
                    }
                }
                let flushed = if newly_bound.is_empty() {
                    Vec::new()
                } else {
                    st.take_unbound_for_routes(seq, &newly_bound, &mut evicted_children)
                };
                (
                    vec![(seq, Arc::clone(&st.peers[&seq].inbox))],
                    flushed,
                    evicted_children,
                )
            } else if routing_ids
                .iter()
                .any(|rid| st.detached_session_ids.contains(rid))
            {
                // Drop late notifications for detached sessions so they never leak to siblings.
                (Vec::new(), Vec::new(), Vec::new())
            } else if server.key.transport == HeadlessTransport::CodexAppServer
                && st.peers.len() == 1
                && st.total_peers_attached == 1
                && st.detached_open_wire_ids.is_empty()
                && st
                    .peers
                    .values()
                    .next()
                    .is_some_and(|p| !p.root_session_ids.is_empty())
            {
                // Codex app-server emits bare child `threadId` notifications with no parent id;
                // route unambiguously when one opened peer owns the server and no detached open
                // RPC is still in flight.
                let Some(&seq) = st.peers.keys().next() else {
                    return;
                };
                let mut evicted_children = Vec::new();
                let mut newly_bound = Vec::new();
                for rid in &routing_ids {
                    if st.bind_child_route(seq, rid, &mut evicted_children) {
                        push_unique_str(&mut newly_bound, rid);
                    }
                }
                for cid in &child_ids {
                    if st.bind_child_route(seq, cid, &mut evicted_children) {
                        push_unique_str(&mut newly_bound, cid);
                    }
                }
                let flushed = if newly_bound.is_empty() {
                    Vec::new()
                } else {
                    st.take_unbound_for_routes(seq, &newly_bound, &mut evicted_children)
                };
                (
                    vec![(seq, Arc::clone(&st.peers[&seq].inbox))],
                    flushed,
                    evicted_children,
                )
            } else {
                // Buffer explicit unbound session/thread notifications until the owning
                // `session/new` or `thread/start` reply binds the ID; never leak to another peer.
                st.push_unbound(routing_ids, child_ids, frame.clone(), Instant::now());
                (Vec::new(), Vec::new(), Vec::new())
            }
        };
        if targets.len() == 1 {
            let (seq, inbox) = &targets[0];
            notify_evicted_child_routes(server.id, *seq, inbox, &evicted_children);
            for early in early_unbound {
                if matches!(inbox.push_frame(&early), InboxPush::Overflow) {
                    server.detach_peer_with_reason(
                        *seq,
                        -1,
                        Some("multiplexed peer inbox exceeded 16 MiB limit".into()),
                    );
                    return;
                }
            }
            if matches!(inbox.push_frame(&frame), InboxPush::Overflow) {
                server.detach_peer_with_reason(
                    *seq,
                    -1,
                    Some("multiplexed peer inbox exceeded 16 MiB limit".into()),
                );
            }
        } else {
            for (seq, inbox) in targets {
                if matches!(inbox.push_frame(&frame), InboxPush::Overflow) {
                    server.detach_peer_with_reason(
                        seq,
                        -1,
                        Some("multiplexed peer inbox exceeded 16 MiB limit".into()),
                    );
                }
            }
        }
    }
}

struct PoolState {
    by_key: HashMap<MultiplexKey, u64>,
    servers: HashMap<u64, Arc<SharedServer>>,
    idle_ttl: Duration,
    peer_stall_timeout: Duration,
    multi_peer_stall_timeout: Duration,
    exit_drain_timeout: Duration,
}

impl PoolState {
    fn remove_server_if_current(&mut self, server: &SharedServer) {
        if self.by_key.get(&server.key) == Some(&server.id) {
            self.by_key.remove(&server.key);
        }
        if self
            .servers
            .get(&server.id)
            .is_some_and(|cur| cur.id == server.id)
        {
            self.servers.remove(&server.id);
        }
    }
}

enum MuxServerPhase {
    Active,
    DrainingExit {
        exit_code: i32,
        deadline: Instant,
        would_block_deadline: Option<Instant>,
    },
    PendingExit {
        deadline: Instant,
    },
    ClosingIdle {
        term_at: Instant,
        kill_at: Instant,
        end_at: Instant,
        stage: u8,
    },
}

struct MuxServerEntry {
    server: Arc<SharedServer>,
    stdout: Option<std::fs::File>,
    splitter: LineSplitter,
    split_events: Vec<SplitEvent>,
    immediate_exit: Option<i32>,
    nval: bool,
    phase: MuxServerPhase,
}

#[derive(Default)]
struct MuxInbox {
    register: Vec<MuxServerEntry>,
    shutdown: bool,
}

struct SharedServerMux {
    inbox: Arc<Mutex<MuxInbox>>,
    wake_tx: Arc<Mutex<std::io::PipeWriter>>,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl SharedServerMux {
    fn start(pool_state: Arc<Mutex<PoolState>>) -> std::io::Result<Self> {
        let (mut wake_rx, wake_tx) = std::io::pipe()?;
        crate::pty::set_nonblocking(&wake_rx)?;
        crate::pty::set_nonblocking(&wake_tx)?;
        let inbox = Arc::new(Mutex::new(MuxInbox::default()));
        let loop_inbox = Arc::clone(&inbox);
        let handle = std::thread::Builder::new()
            .name("mux-peer".into())
            .spawn(move || {
                Self::run(&mut wake_rx, loop_inbox, pool_state);
            })?;
        Ok(Self {
            inbox,
            wake_tx: Arc::new(Mutex::new(wake_tx)),
            join: Mutex::new(Some(handle)),
        })
    }

    fn wake_writer(wake_tx: &Mutex<std::io::PipeWriter>) {
        let mut tx = wake_tx.lock().unwrap();
        loop {
            match tx.write(&[1]) {
                Ok(_) => return,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return,
            }
        }
    }

    fn waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let tx = Arc::clone(&self.wake_tx);
        Arc::new(move || Self::wake_writer(&tx))
    }

    fn wake(&self) {
        Self::wake_writer(&self.wake_tx);
    }

    fn register(&self, entry: MuxServerEntry) {
        self.inbox.lock().unwrap().register.push(entry);
        self.wake();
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

    fn read_stdout(
        entry: &mut MuxServerEntry,
        scratch: &mut [u8],
        peer_stall_timeout: Duration,
        multi_peer_stall_timeout: Duration,
    ) -> (bool, bool) {
        let Some(file) = entry.stdout.as_mut() else {
            return (false, true);
        };
        let mut budget = SHARED_READ_BUDGET;
        let mut hit_would_block = false;
        let mut hit_eof = false;
        while budget > 0 {
            let len = scratch.len().min(budget);
            match file.read(&mut scratch[..len]) {
                Ok(0) => {
                    hit_eof = true;
                    break;
                }
                Ok(n) => {
                    budget -= n;
                    entry.split_events.clear();
                    entry.splitter.push(&scratch[..n], &mut entry.split_events);
                    for ev in entry.split_events.drain(..) {
                        match ev {
                            SplitEvent::Line(line) => route_inbound_line(&entry.server, &line),
                            SplitEvent::Error(e) => {
                                let msg = e.to_string();
                                dwarn!(
                                    "daemon",
                                    "mux-peer server {} line splitter error: {msg}",
                                    entry.server.id
                                );
                                let inboxes: Vec<Arc<PeerInbox>> = {
                                    let st = entry.server.state.lock().unwrap();
                                    st.peers.values().map(|p| Arc::clone(&p.inbox)).collect()
                                };
                                for inbox in inboxes {
                                    inbox.push_sideband(PeerSidebandEvent::Notice {
                                        severity: "warning".into(),
                                        message: msg.clone(),
                                    });
                                }
                            }
                        }
                    }
                    if entry.server.should_pause_stdout(
                        Instant::now(),
                        peer_stall_timeout,
                        multi_peer_stall_timeout,
                    ) {
                        break;
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    hit_would_block = true;
                    break;
                }
                Err(_) => {
                    hit_eof = true;
                    break;
                }
            }
        }
        (hit_would_block, hit_eof)
    }

    fn finish_server_exit(
        entry: MuxServerEntry,
        exit_code: i32,
        pool_state: &Mutex<PoolState>,
        cleanup_kills: &mut Vec<(Instant, Arc<PtyChild>)>,
    ) {
        {
            let mut p = pool_state.lock().unwrap();
            p.remove_server_if_current(&entry.server);
        }
        let (peers, stall_reason, last_stderr) = {
            let mut st = entry.server.state.lock().unwrap();
            st.exited = Some(exit_code);
            st.closing = true;
            st.idle_since = None;
            let peers: Vec<Arc<PeerInbox>> = st.peers.drain().map(|(_, p)| p.inbox).collect();
            st.session_routes.clear();
            st.pending_server_requests.clear();
            st.detached_open_order.clear();
            st.detached_open_wire_ids.clear();
            st.unbound.clear();
            st.unbound_bytes = 0;
            (
                peers,
                st.stall_reason.take(),
                st.recent_stderr.back().cloned(),
            )
        };
        drop(entry.stdout);
        entry.server.retire_stderr_file();
        entry.server.child.terminate();
        cleanup_kills.push((
            Instant::now() + CRASH_GROUP_KILL_GRACE,
            Arc::clone(&entry.server.child),
        ));
        entry.server.unwatch_exit_once();
        let reason = stall_reason.unwrap_or_else(|| {
            let base = format!(
                "shared server process (pid {}) exited with code {exit_code}",
                entry.server.pid
            );
            match last_stderr.filter(|s| !s.is_empty()) {
                Some(line) => {
                    let mut end = line.len().min(256);
                    while !line.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{base}: {}", &line[..end])
                }
                None => base,
            }
        });
        for inbox in peers {
            inbox.disconnect(exit_code, Some(reason.clone()));
        }
    }

    fn run(
        wake_rx: &mut std::io::PipeReader,
        inbox: Arc<Mutex<MuxInbox>>,
        pool_state: Arc<Mutex<PoolState>>,
    ) {
        use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
        let mut entries: Vec<MuxServerEntry> = Vec::new();
        let mut cleanup_kills: Vec<(Instant, Arc<PtyChild>)> = Vec::new();
        let mut scratch = [0u8; SHARED_READ_BUF];
        let mut polled: Vec<usize> = Vec::new();
        let mut ready: Vec<(usize, bool, bool, bool)> = Vec::new();
        let mut nval_indices: Vec<usize> = Vec::new();
        let mut new_entries: Vec<MuxServerEntry> = Vec::new();
        let mut last_nval_try = Instant::now();
        let mut shutdown = false;

        loop {
            let now_instant = Instant::now();
            cleanup_kills.retain(|(deadline, child)| {
                if now_instant >= *deadline {
                    child.kill();
                    false
                } else {
                    true
                }
            });

            let (idle_ttl, peer_stall_timeout, multi_peer_stall_timeout) = {
                let p = pool_state.lock().unwrap();
                (p.idle_ttl, p.peer_stall_timeout, p.multi_peer_stall_timeout)
            };
            let mut min_wait: Option<Duration> = None;
            let mut bump_wait = |d: Duration| {
                min_wait = Some(min_wait.map_or(d, |cur| cur.min(d)));
            };

            for (deadline, _) in &cleanup_kills {
                bump_wait(deadline.saturating_duration_since(now_instant));
            }

            polled.clear();
            ready.clear();
            nval_indices.clear();
            let wake_ready;
            let timed_out;

            {
                let mut fds = Vec::with_capacity(1 + entries.len());
                fds.push(PollFd::new(wake_rx.as_fd(), PollFlags::POLLIN));
                for (idx, entry) in entries.iter().enumerate() {
                    let (backpressured, bp_wake) = entry.server.evict_stalled_peers(
                        now_instant,
                        peer_stall_timeout,
                        multi_peer_stall_timeout,
                    );
                    if let Some(wait) = bp_wake {
                        let capped = wait.min(Duration::from_millis(50));
                        // Avoid rounding a sub-millisecond wait down to a zero-timeout spin.
                        let wake_after = if !capped.is_zero() && capped < Duration::from_millis(1) {
                            Duration::from_millis(1)
                        } else {
                            capped
                        };
                        bump_wait(wake_after);
                    }
                    if !backpressured {
                        if let Some(fd) = entry.stdout.as_ref() {
                            if entry.nval {
                                nval_indices.push(idx);
                            } else {
                                fds.push(PollFd::new(fd.as_fd(), PollFlags::POLLIN));
                                polled.push(idx);
                            }
                        }
                    }
                    match entry.phase {
                        MuxServerPhase::Active => {
                            let (idle_since, init_rem, clock_now, already_closing) = {
                                let st = entry.server.state.lock().unwrap();
                                let clock_now = entry.server.clock.now();
                                let init_rem = match &st.init {
                                    InitCacheState::InFlight {
                                        started_at,
                                        timeout,
                                        ..
                                    } => Some(timeout.saturating_sub(
                                        clock_now.saturating_duration_since(*started_at),
                                    )),
                                    _ => None,
                                };
                                (st.idle_since, init_rem, clock_now, st.closing)
                            };
                            if entry.immediate_exit.is_some() || already_closing {
                                bump_wait(Duration::ZERO);
                            } else {
                                if let Some(rem) = init_rem {
                                    bump_wait(rem);
                                }
                                if let Some(since) = idle_since {
                                    let elapsed = clock_now.saturating_duration_since(since);
                                    bump_wait(idle_ttl.saturating_sub(elapsed));
                                }
                            }
                        }
                        MuxServerPhase::DrainingExit {
                            deadline,
                            would_block_deadline,
                            ..
                        } => {
                            if !backpressured && entry.stdout.is_some() {
                                if let Some(wb) = would_block_deadline {
                                    bump_wait(wb.saturating_duration_since(now_instant));
                                } else {
                                    bump_wait(Duration::ZERO);
                                }
                            } else {
                                // Cap sleep at 50 ms so deadline expiry fires promptly without
                                // spinning at 100% CPU when a sole peer is backpressured.
                                bump_wait(
                                    deadline
                                        .saturating_duration_since(now_instant)
                                        .min(Duration::from_millis(50)),
                                );
                            }
                        }
                        MuxServerPhase::PendingExit { deadline } => {
                            bump_wait(deadline.saturating_duration_since(now_instant));
                        }
                        MuxServerPhase::ClosingIdle {
                            term_at,
                            kill_at,
                            end_at,
                            stage,
                        } => {
                            let target = match stage {
                                0 => term_at,
                                1 => kill_at,
                                _ => end_at,
                            };
                            bump_wait(target.saturating_duration_since(now_instant));
                        }
                    }
                }

                let timeout = if !nval_indices.is_empty() {
                    PollTimeout::from(NVAL_RETRY_MS)
                } else {
                    match min_wait {
                        None => PollTimeout::NONE,
                        Some(d) => {
                            let ms = d.as_millis().min(u16::MAX as u128) as u16;
                            PollTimeout::from(ms)
                        }
                    }
                };

                match poll(&mut fds, timeout) {
                    Ok(n) => timed_out = n == 0,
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
                for (fd, &idx) in fds[1..].iter().zip(&polled) {
                    if let Some(rev) = fd.revents() {
                        let is_nval = rev.contains(PollFlags::POLLNVAL);
                        let is_pollin = rev.contains(PollFlags::POLLIN);
                        let is_hangup = rev.intersects(PollFlags::POLLHUP | PollFlags::POLLERR);
                        if is_nval || is_pollin || is_hangup {
                            ready.push((idx, is_nval, is_pollin, is_hangup));
                        }
                    }
                }
            }

            for (idx, is_nval, is_pollin, is_hangup) in ready.iter().copied() {
                if is_nval {
                    entries[idx].nval = true;
                }
                let (would_block, eof) = Self::read_stdout(
                    &mut entries[idx],
                    &mut scratch,
                    peer_stall_timeout,
                    multi_peer_stall_timeout,
                );
                if eof {
                    drop(entries[idx].stdout.take());
                } else if would_block && is_hangup && !is_pollin {
                    entries[idx].nval = true;
                }
            }

            if !nval_indices.is_empty()
                && (timed_out
                    || last_nval_try.elapsed() >= Duration::from_millis(NVAL_RETRY_MS.into()))
            {
                last_nval_try = Instant::now();
                for &idx in &nval_indices {
                    let (_, eof) = Self::read_stdout(
                        &mut entries[idx],
                        &mut scratch,
                        peer_stall_timeout,
                        multi_peer_stall_timeout,
                    );
                    if eof {
                        drop(entries[idx].stdout.take());
                    }
                }
            }

            if wake_ready {
                Self::drain_wake(wake_rx);
                let mut guard = inbox.lock().unwrap();
                std::mem::swap(&mut new_entries, &mut guard.register);
                shutdown = guard.shutdown;
                drop(guard);
                entries.append(&mut new_entries);
            }

            let step_now = Instant::now();
            let (current_idle_ttl, current_exit_drain_timeout) = {
                let p = pool_state.lock().unwrap();
                (p.idle_ttl, p.exit_drain_timeout)
            };
            let mut i = 0;
            while i < entries.len() {
                let exit_code = entries[i]
                    .immediate_exit
                    .or_else(|| entries[i].server.reg.try_exit(entries[i].server.pid));
                // If `stop_all_servers()` already removed and is closing this server, drop cleanly
                // without racing to call `finish_server_exit` or `cleanup_kills`.
                let externally_stopped = entries[i].server.state.lock().unwrap().externally_stopped;
                if externally_stopped {
                    let entry = entries.swap_remove(i);
                    drop(entry.stdout);
                    entry.server.retire_stderr_file();
                    entry.server.unwatch_exit_once();
                    continue;
                }

                // Snapshot fields before borrowing `&mut entries[i].phase` so escalation arms
                // can inspect stall state and signal the child without overlapping borrows.
                let (is_closing, has_stall_reason) = {
                    let st = entries[i].server.state.lock().unwrap();
                    (st.closing, st.stall_reason.is_some())
                };
                let server_child = Arc::clone(&entries[i].server.child);

                // Retire immediately if `fail_stalled_server()`, `retire_uninit`, or init timeout
                // already marked `st.closing` while in `Active`.
                if matches!(entries[i].phase, MuxServerPhase::Active) && is_closing {
                    entries[i].phase = MuxServerPhase::ClosingIdle {
                        term_at: step_now,
                        kill_at: step_now + IDLE_TERM_GRACE,
                        end_at: step_now + IDLE_TERM_GRACE + EXIT_WAIT_TIMEOUT,
                        stage: 1,
                    };
                }

                match &mut entries[i].phase {
                    MuxServerPhase::Active => {
                        if let Some(code) = exit_code {
                            if entries[i].stdout.is_some() {
                                entries[i].phase = MuxServerPhase::DrainingExit {
                                    exit_code: code,
                                    deadline: step_now + current_exit_drain_timeout,
                                    would_block_deadline: None,
                                };
                                // Fall through by not incrementing `i`, draining immediately.
                                continue;
                            }
                            let entry = entries.swap_remove(i);
                            Self::finish_server_exit(entry, code, &pool_state, &mut cleanup_kills);
                            continue;
                        }
                        if entries[i].stdout.is_none() {
                            entries[i].phase = MuxServerPhase::PendingExit {
                                deadline: step_now + EXIT_WAIT_TIMEOUT,
                            };
                            i += 1;
                            continue;
                        }
                        let init_timed_out = {
                            let mut p = pool_state.lock().unwrap();
                            let mut st = entries[i].server.state.lock().unwrap();
                            let expired_timeout = match &st.init {
                                InitCacheState::InFlight {
                                    started_at,
                                    timeout,
                                    ..
                                } => (entries[i]
                                    .server
                                    .clock
                                    .now()
                                    .saturating_duration_since(*started_at)
                                    >= *timeout)
                                    .then_some(*timeout),
                                _ => None,
                            };
                            if let Some(timeout) = expired_timeout {
                                st.closing = true;
                                st.idle_since = None;
                                st.stall_reason = Some(format!(
                                    "shared server initialize handshake timed out after {} ms",
                                    timeout.as_millis()
                                ));
                                p.remove_server_if_current(&entries[i].server);
                                true
                            } else {
                                false
                            }
                        };
                        if init_timed_out {
                            server_child.terminate();
                            entries[i].phase = MuxServerPhase::ClosingIdle {
                                term_at: step_now,
                                kill_at: step_now + IDLE_TERM_GRACE,
                                end_at: step_now + IDLE_TERM_GRACE + EXIT_WAIT_TIMEOUT,
                                stage: 1,
                            };
                            i += 1;
                            continue;
                        }
                        let should_idle_close = {
                            let mut p = pool_state.lock().unwrap();
                            let mut st = entries[i].server.state.lock().unwrap();
                            let expired = st.peers.is_empty()
                                && !st.closing
                                && st.exited.is_none()
                                && st.idle_since.is_some_and(|since| {
                                    entries[i]
                                        .server
                                        .clock
                                        .now()
                                        .saturating_duration_since(since)
                                        >= current_idle_ttl
                                });
                            if expired {
                                st.closing = true;
                                st.idle_since = None;
                                p.remove_server_if_current(&entries[i].server);
                                true
                            } else {
                                false
                            }
                        };
                        if should_idle_close {
                            entries[i].server.child.close_input();
                            entries[i].phase = MuxServerPhase::ClosingIdle {
                                term_at: step_now + IDLE_CLOSE_GRACE,
                                kill_at: step_now + IDLE_CLOSE_GRACE + IDLE_TERM_GRACE,
                                end_at: step_now
                                    + IDLE_CLOSE_GRACE
                                    + IDLE_TERM_GRACE
                                    + EXIT_WAIT_TIMEOUT,
                                stage: 0,
                            };
                        }
                        i += 1;
                    }
                    MuxServerPhase::DrainingExit {
                        exit_code: code,
                        deadline,
                        would_block_deadline,
                    } => {
                        let code = *code;
                        let deadline = *deadline;
                        let mut wb_deadline = *would_block_deadline;
                        // Unconditionally enforce `deadline` even when backpressured so a stalled
                        // sole peer can never trigger a 100% CPU busy-spin past EXIT_DRAIN_TIMEOUT.
                        if entries[i].stdout.is_none() || step_now >= deadline {
                            let entry = entries.swap_remove(i);
                            Self::finish_server_exit(entry, code, &pool_state, &mut cleanup_kills);
                            continue;
                        }
                        if !entries[i].server.should_pause_stdout(
                            step_now,
                            peer_stall_timeout,
                            multi_peer_stall_timeout,
                        ) {
                            let (would_block, eof) = Self::read_stdout(
                                &mut entries[i],
                                &mut scratch,
                                peer_stall_timeout,
                                multi_peer_stall_timeout,
                            );
                            if eof {
                                drop(entries[i].stdout.take());
                                let entry = entries.swap_remove(i);
                                Self::finish_server_exit(
                                    entry,
                                    code,
                                    &pool_state,
                                    &mut cleanup_kills,
                                );
                                continue;
                            }
                            if would_block {
                                let wb =
                                    *wb_deadline.get_or_insert(step_now + EXIT_WOULDBLOCK_GRACE);
                                if step_now >= wb {
                                    let entry = entries.swap_remove(i);
                                    Self::finish_server_exit(
                                        entry,
                                        code,
                                        &pool_state,
                                        &mut cleanup_kills,
                                    );
                                    continue;
                                }
                            } else {
                                wb_deadline = None;
                            }
                            if let MuxServerPhase::DrainingExit {
                                would_block_deadline,
                                ..
                            } = &mut entries[i].phase
                            {
                                *would_block_deadline = wb_deadline;
                            }
                        }
                        i += 1;
                    }
                    MuxServerPhase::PendingExit { deadline } => {
                        if let Some(code) = exit_code {
                            if entries[i].stdout.is_some() {
                                entries[i].phase = MuxServerPhase::DrainingExit {
                                    exit_code: code,
                                    deadline: step_now + current_exit_drain_timeout,
                                    would_block_deadline: None,
                                };
                                continue;
                            }
                            let entry = entries.swap_remove(i);
                            Self::finish_server_exit(entry, code, &pool_state, &mut cleanup_kills);
                            continue;
                        }
                        if step_now >= *deadline {
                            let entry = entries.swap_remove(i);
                            Self::finish_server_exit(entry, -1, &pool_state, &mut cleanup_kills);
                            continue;
                        }
                        i += 1;
                    }
                    MuxServerPhase::ClosingIdle {
                        term_at,
                        kill_at,
                        end_at,
                        stage,
                    } => {
                        if let Some(code) = exit_code {
                            if has_stall_reason {
                                if entries[i].stdout.is_some() {
                                    entries[i].phase = MuxServerPhase::DrainingExit {
                                        exit_code: code,
                                        deadline: step_now + current_exit_drain_timeout,
                                        would_block_deadline: None,
                                    };
                                    continue;
                                }
                                let entry = entries.swap_remove(i);
                                Self::finish_server_exit(
                                    entry,
                                    code,
                                    &pool_state,
                                    &mut cleanup_kills,
                                );
                            } else {
                                let entry = entries.swap_remove(i);
                                {
                                    let mut st = entry.server.state.lock().unwrap();
                                    st.exited = Some(code);
                                }
                                drop(entry.stdout);
                                entry.server.retire_stderr_file();
                                // Cleanly exited idle leader may leave MCP/helper grandchildren in
                                // its session; terminate them and escalate to SIGKILL after grace.
                                entry.server.child.terminate();
                                cleanup_kills.push((
                                    Instant::now() + CRASH_GROUP_KILL_GRACE,
                                    Arc::clone(&entry.server.child),
                                ));
                                entry.server.unwatch_exit_once();
                            }
                            continue;
                        }
                        if *stage == 0 && step_now >= *term_at {
                            server_child.terminate();
                            *stage = 1;
                        }
                        if *stage == 1 && step_now >= *kill_at {
                            server_child.kill();
                            *stage = 2;
                        }
                        if *stage == 2 && step_now >= *end_at {
                            let entry = entries.swap_remove(i);
                            if has_stall_reason {
                                Self::finish_server_exit(
                                    entry,
                                    -1,
                                    &pool_state,
                                    &mut cleanup_kills,
                                );
                            } else {
                                dwarn!(
                                    "daemon",
                                    "mux-peer idle server {} (pid {}) did not reap before timeout",
                                    entry.server.id,
                                    entry.server.pid
                                );
                                drop(entry.stdout);
                                entry.server.retire_stderr_file();
                                entry.server.child.kill();
                                entry.server.unwatch_exit_once();
                            }
                            continue;
                        }
                        i += 1;
                    }
                }
            }

            if shutdown && entries.is_empty() {
                break;
            }
        }

        for (_, child) in cleanup_kills {
            child.kill();
        }
        for entry in entries {
            entry.server.retire_stderr_file();
            entry.server.child.kill();
            drop(entry.stdout);
            entry.server.unwatch_exit_once();
        }
    }

    fn shutdown_and_join(&self) {
        self.inbox.lock().unwrap().shutdown = true;
        self.wake();
        if let Some(handle) = self.join.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

/// Process-wide pool of shared ACP/RPC server OS processes keyed by [`MultiplexKey`].
///
/// Lock order (all leaf mutexes, `lock_order.rs` untouched):
/// `spawn_lock` -> `pool_state` -> `server.state`.
/// `PeerInbox::state` is never held alongside `pool_state` or `server.state`.
pub struct SharedServerPool {
    reg: Registry,
    clock: Arc<dyn MuxClock>,
    spawn_lock: Mutex<()>,
    state: Arc<Mutex<PoolState>>,
    mux: OnceLock<SharedServerMux>,
    next_server_id: AtomicU64,
    next_peer_seq: AtomicU64,
}

impl SharedServerPool {
    /// Creates a pool using the production [`IDLE_SERVER_TTL`] (`60 s`) and [`SystemMuxClock`].
    pub fn new(reg: Registry) -> Self {
        Self::with_config(reg, IDLE_SERVER_TTL, Arc::new(SystemMuxClock))
    }

    /// Creates a pool with an explicit idle TTL and injectable [`MuxClock`].
    pub fn with_config(reg: Registry, idle_ttl: Duration, clock: Arc<dyn MuxClock>) -> Self {
        Self {
            reg,
            clock,
            spawn_lock: Mutex::new(()),
            state: Arc::new(Mutex::new(PoolState {
                by_key: HashMap::new(),
                servers: HashMap::new(),
                idle_ttl,
                peer_stall_timeout: DEFAULT_PEER_STALL_TIMEOUT,
                multi_peer_stall_timeout: DEFAULT_MULTI_PEER_STALL_TIMEOUT,
                exit_drain_timeout: EXIT_DRAIN_TIMEOUT,
            })),
            mux: OnceLock::new(),
            next_server_id: AtomicU64::new(1),
            next_peer_seq: AtomicU64::new(1),
        }
    }

    fn ensure_mux(&self) -> std::io::Result<&SharedServerMux> {
        if let Some(m) = self.mux.get() {
            return Ok(m);
        }
        let m = SharedServerMux::start(Arc::clone(&self.state))?;
        let _ = self.mux.set(m);
        Ok(self.mux.get().expect("mux initialized"))
    }

    /// Updates the idle shutdown TTL and wakes `"mux-peer"` so the new deadline takes effect.
    pub fn set_idle_ttl(&self, ttl: Duration) {
        self.state.lock().unwrap().idle_ttl = ttl;
        self.wake_mux();
    }

    /// Updates the per-peer backpressure stall eviction timeout for sole-peer servers (used by tests).
    pub fn set_peer_stall_timeout(&self, timeout: Duration) {
        self.state.lock().unwrap().peer_stall_timeout = timeout;
        self.wake_mux();
    }

    /// Updates the per-peer backpressure stall eviction timeout when siblings share a server.
    pub fn set_multi_peer_stall_timeout(&self, timeout: Duration) {
        self.state.lock().unwrap().multi_peer_stall_timeout = timeout;
        self.wake_mux();
    }

    /// Updates the post-exit stdout drain timeout (used by tests).
    pub fn set_exit_drain_timeout(&self, timeout: Duration) {
        self.state.lock().unwrap().exit_drain_timeout = timeout;
        self.wake_mux();
    }

    /// Wakes `"mux-peer"` if started (useful after advancing an injected [`MuxClock`]).
    pub fn wake_mux(&self) {
        if let Some(mux) = self.mux.get() {
            mux.wake();
        }
    }

    /// Number of currently tracked live or idle shared servers.
    pub fn server_count(&self) -> usize {
        self.state.lock().unwrap().servers.len()
    }

    /// OS PIDs of all currently tracked live or idle shared servers (for watchdog exit pruning).
    pub fn live_pids(&self) -> Vec<i32> {
        self.state
            .lock()
            .unwrap()
            .servers
            .values()
            .map(|s| s.pid)
            .collect()
    }

    /// Attaches a new logical session to an existing server matching `key`, or spawns a fresh
    /// sandboxed pipe child via [`PtyChild::spawn_pipes_with_sandbox`] (never `spawn_own`).
    pub fn acquire(
        &self,
        key: MultiplexKey,
        cmdline: &str,
        cwd: &str,
        env: &BTreeMap<String, String>,
        sandbox: Option<&SandboxPolicy>,
    ) -> anyhow::Result<(SharedServerHandle, Arc<SharedPeerControl>)> {
        self.acquire_with_opts(key, cmdline, cwd, env, sandbox, AcquireOpts::default())
    }

    /// Attaches a new logical session with explicit off-shard stderr log path and `initialize`
    /// handshake timeout.
    pub fn acquire_with_opts(
        &self,
        key: MultiplexKey,
        cmdline: &str,
        cwd: &str,
        env: &BTreeMap<String, String>,
        sandbox: Option<&SandboxPolicy>,
        opts: AcquireOpts,
    ) -> anyhow::Result<(SharedServerHandle, Arc<SharedPeerControl>)> {
        anyhow::ensure!(
            key.transport != HeadlessTransport::PiRpc,
            "multiplexing is not supported for pi-rpc transport"
        );
        let _spawn_guard = self.spawn_lock.lock().unwrap();
        let seq = self.next_peer_seq.fetch_add(1, Ordering::Relaxed);
        let inbox = Arc::new(PeerInbox::new());

        let mux = self.ensure_mux()?;
        let mut expired_server: Option<Arc<SharedServer>> = None;
        let reused = {
            let mut pool = self.state.lock().unwrap();
            if let Some(&id) = pool.by_key.get(&key) {
                if let Some(server) = pool.servers.get(&id).cloned() {
                    let mut st = server.state.lock().unwrap();
                    let init_expired = match &st.init {
                        InitCacheState::InFlight {
                            started_at,
                            timeout,
                            ..
                        } => server.clock.now().saturating_duration_since(*started_at) >= *timeout,
                        _ => false,
                    };
                    if init_expired {
                        st.closing = true;
                        st.idle_since = None;
                        st.stall_reason.get_or_insert_with(|| {
                            "shared server initialize handshake timed out".into()
                        });
                        drop(st);
                        pool.remove_server_if_current(&server);
                        expired_server = Some(server);
                        None
                    } else if !st.closing
                        && st.exited.is_none()
                        && server.reg.try_exit(server.pid).is_none()
                    {
                        st.idle_since = None;
                        st.peers.insert(
                            seq,
                            PeerState::new(Arc::clone(&inbox), opts.stderr_path.clone()),
                        );
                        st.total_peers_attached = st.total_peers_attached.saturating_add(1);
                        let peer_count = st.peers.len();
                        drop(st);
                        Some((server, peer_count))
                    } else {
                        drop(st);
                        pool.remove_server_if_current(&server);
                        None
                    }
                } else {
                    pool.by_key.remove(&key);
                    None
                }
            } else {
                None
            }
        };
        if let Some(expired) = expired_server {
            expired.child.terminate();
            (expired.mux_wake)();
        }
        if let Some((server, peer_count)) = reused {
            inbox.set_on_drain(Arc::clone(&server.mux_wake));
            if peer_count >= 2 {
                // Wake mux-peer so any sole-peer backpressure pause lifts immediately.
                (server.mux_wake)();
            }
            let handle = SharedServerHandle {
                server: Arc::clone(&server),
                seq,
                inbox,
                detached: AtomicBool::new(false),
            };
            let control = Arc::new(SharedPeerControl::new(server, seq));
            return Ok((handle, control));
        }

        let server_id = self.next_server_id.fetch_add(1, Ordering::Relaxed);
        let mux_wake = mux.waker();
        inbox.set_on_drain(Arc::clone(&mux_wake));

        // Insert Peer 1 before spawning so early startup stderr fans out to it with zero race.
        let server_state = Arc::new(Mutex::new(ServerState::new()));
        {
            let mut st = server_state.lock().unwrap();
            st.peers.insert(
                seq,
                PeerState::new(Arc::clone(&inbox), opts.stderr_path.clone()),
            );
            st.total_peers_attached = 1;
        }

        let stderr_state = Arc::clone(&server_state);
        let mux_stderr = Arc::new(Mutex::new(MuxStderrFile::new(
            self.reg
                .logs_dir
                .join(format!("mux-server-{server_id}.stderr")),
        )));
        let mux_stderr_writer = Arc::clone(&mux_stderr);
        let init_timeout = if opts.init_timeout.is_zero() {
            DEFAULT_INIT_HANDSHAKE_TIMEOUT
        } else {
            opts.init_timeout
        };

        let spawned_at = Instant::now();
        let child = PtyChild::spawn_pipes_with_sandbox(cmdline, cwd, env, sandbox, move |line| {
            mux_stderr_writer.lock().unwrap().write_line(line);
            let text = String::from_utf8_lossy(line);
            let trimmed = text.trim_end_matches(['\r', '\n']);
            ddebug!("daemon", "mux-peer server {server_id} stderr: {trimmed}");
            if !trimmed.is_empty() {
                let owned = trimmed.to_string();
                let peers: Vec<PeerStderrTarget> = {
                    let mut st = stderr_state.lock().unwrap();
                    st.record_stderr(owned.clone());
                    st.peers
                        .values()
                        .map(|p| (Arc::clone(&p.inbox), p.stderr_file.clone()))
                        .collect()
                };
                for (peer_inbox, peer_stderr) in peers {
                    // Write per-session `<name>.stderr` off-shard on `"stderr-mux"`.
                    if let Some(sf) = peer_stderr {
                        sf.lock().unwrap().write_line(line);
                    }
                    peer_inbox.push_sideband(PeerSidebandEvent::Stderr {
                        text: owned.clone(),
                    });
                }
            }
        })?;
        let stdout = match child.take_reader_file() {
            Ok(f) => f,
            Err(e) => {
                mux_stderr.lock().unwrap().retire();
                child.kill();
                return Err(e.into());
            }
        };
        let pid = child.pid;
        let immediate_exit = self.reg.watch_exit(pid, spawned_at, Arc::clone(&mux_wake));
        let server = Arc::new(SharedServer {
            id: server_id,
            key: key.clone(),
            pid,
            child,
            watched_exit: AtomicBool::new(immediate_exit.is_none()),
            control_drain_active: AtomicBool::new(false),
            initialized_sending: AtomicBool::new(false),
            initialized_gate: Mutex::new(()),
            init_timeout,
            mux_stderr,
            pool_state: Arc::clone(&self.state),
            clock: Arc::clone(&self.clock),
            mux_wake,
            reg: self.reg.clone(),
            state: server_state,
        });
        {
            let mut pool = self.state.lock().unwrap();
            pool.by_key.insert(key, server_id);
            pool.servers.insert(server_id, Arc::clone(&server));
        }
        mux.register(MuxServerEntry {
            server: Arc::clone(&server),
            stdout: Some(stdout),
            splitter: LineSplitter::new(MAX_SHARED_LINE_BYTES),
            split_events: Vec::new(),
            immediate_exit,
            nval: false,
            phase: MuxServerPhase::Active,
        });
        let handle = SharedServerHandle {
            server: Arc::clone(&server),
            seq,
            inbox,
            detached: AtomicBool::new(false),
        };
        let control = Arc::new(SharedPeerControl::new(server, seq));
        Ok((handle, control))
    }

    /// Stops and reaps all currently tracked shared servers and their session grandchildren
    /// (used on daemon halt/shutdown). Leaves the pool reusable if halt is later lifted.
    pub fn stop_all_servers(&self) {
        let servers: Vec<Arc<SharedServer>> = {
            let mut pool = self.state.lock().unwrap();
            pool.by_key.clear();
            pool.servers.drain().map(|(_, s)| s).collect()
        };
        if servers.is_empty() {
            return;
        }
        for server in &servers {
            let peers: Vec<Arc<PeerInbox>> = {
                let mut st = server.state.lock().unwrap();
                st.closing = true;
                st.externally_stopped = true;
                st.idle_since = None;
                let peers = st.peers.drain().map(|(_, p)| p.inbox).collect();
                st.session_routes.clear();
                st.pending_server_requests.clear();
                st.unbound.clear();
                st.unbound_bytes = 0;
                peers
            };
            for inbox in peers {
                inbox.disconnect(0, None);
            }
            server.retire_stderr_file();
            server.child.close_input();
        }
        let close_deadline = Instant::now() + IDLE_CLOSE_GRACE;
        for server in &servers {
            let wait = close_deadline.saturating_duration_since(Instant::now());
            if let Some(code) = server.reg.wait_exit(server.pid, wait) {
                server.state.lock().unwrap().exited = Some(code);
                server.unwatch_exit_once();
            }
        }

        // Phase 2: SIGTERM every server with a live leader OR surviving session grandchildren,
        // even when the leader exited cleanly on `close_input()`.
        let all_pids: Vec<i32> = servers.iter().map(|s| s.pid).collect();
        let members_map = protoagent_sys::session_members_map(&all_pids);
        let mut need_term_wait = false;
        for s in &servers {
            let leader_alive = s.state.lock().unwrap().exited.is_none();
            let members = members_map.get(&s.pid).map_or(&[][..], Vec::as_slice);
            if leader_alive || !members.is_empty() {
                s.child.terminate_with_members(members);
                need_term_wait = true;
            }
        }
        if need_term_wait {
            let term_deadline = Instant::now() + IDLE_TERM_GRACE;
            loop {
                for s in &servers {
                    if s.state.lock().unwrap().exited.is_none() {
                        if let Some(code) = s.reg.try_exit(s.pid) {
                            s.state.lock().unwrap().exited = Some(code);
                            s.unwatch_exit_once();
                        }
                    }
                }
                let any_leader = servers
                    .iter()
                    .any(|s| s.state.lock().unwrap().exited.is_none());
                let check_members = protoagent_sys::session_members_map(&all_pids);
                let any_member = check_members.values().any(|m| !m.is_empty());
                if (!any_leader && !any_member) || Instant::now() >= term_deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        // Phase 3: SIGKILL any surviving leaders or session grandchildren.
        let remaining_members = protoagent_sys::session_members_map(&all_pids);
        let mut need_kill_wait = false;
        for s in &servers {
            let leader_alive = s.state.lock().unwrap().exited.is_none();
            let members = remaining_members.get(&s.pid).map_or(&[][..], Vec::as_slice);
            if leader_alive || !members.is_empty() {
                s.child.kill_with_members(members);
                need_kill_wait = true;
            }
        }
        if need_kill_wait {
            let kill_deadline = Instant::now() + EXIT_WAIT_TIMEOUT;
            for s in &servers {
                if s.state.lock().unwrap().exited.is_none() {
                    let wait = kill_deadline.saturating_duration_since(Instant::now());
                    let code = s.reg.wait_exit(s.pid, wait).unwrap_or(-1);
                    s.state.lock().unwrap().exited = Some(code);
                    s.unwatch_exit_once();
                }
            }
            let member_deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < member_deadline {
                if protoagent_sys::session_members_map(&all_pids)
                    .values()
                    .all(Vec::is_empty)
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        self.wake_mux();
    }

    /// Stops all shared servers and joins the `"mux-peer"` thread cleanly.
    pub fn shutdown_and_join(&self) {
        self.stop_all_servers();
        if let Some(mux) = self.mux.get() {
            mux.shutdown_and_join();
        }
    }
}

impl Drop for SharedServerPool {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    #[derive(Clone)]
    struct ManualClock(Arc<Mutex<Instant>>);

    impl ManualClock {
        fn new(start: Instant) -> Self {
            Self(Arc::new(Mutex::new(start)))
        }

        fn advance(&self, d: Duration) {
            *self.0.lock().unwrap() += d;
        }
    }

    impl MuxClock for ManualClock {
        fn now(&self) -> Instant {
            *self.0.lock().unwrap()
        }
    }

    fn test_key(profile: &str, cwd: &str, read_only: bool) -> MultiplexKey {
        MultiplexKey {
            profile: profile.into(),
            transport: HeadlessTransport::Acp,
            command: "mock".into(),
            cwd: PathBuf::from(cwd),
            read_only_workdir: read_only,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        }
    }

    fn make_mock_server_script(dir: &std::path::Path) -> PathBuf {
        let script = dir.join("mux_mock.py");
        let code = r#"#!/usr/bin/env python3
import json, os, sys, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "echo":
        # Emit malformed noise occasionally without breaking peer routing.
        sys.stdout.write("not-json-noise\n")
        sys.stdout.flush()
        params = msg.get("params", {})
        if params.get("delay_ms"):
            time.sleep(params["delay_ms"] / 1000.0)
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "pid": os.getpid(),
                "tag": params.get("tag"),
                "sessionId": params.get("sessionId"),
                "env_token": os.environ.get("MUX_TEST_TOKEN", ""),
            },
        })
    elif method == "server_req":
        params = msg.get("params", {})
        send({
            "jsonrpc": "2.0",
            "id": params["req_id"],
            "method": "session/request_permission",
            "params": {"sessionId": params["sessionId"]},
        })
        reply = json.loads(sys.stdin.readline())
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"reply": reply},
        })
    elif method == "notify_sid":
        params = msg.get("params", {})
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": params["sessionId"], "note": params.get("note", "")},
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"ok": True}})
    elif method == "notify_global":
        send({
            "jsonrpc": "2.0",
            "method": "server/notice",
            "params": {"msg": "global-ping"},
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"ok": True}})
    elif method == "sleep_exit":
        time.sleep(60)
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "pa-mux-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn read_json_lines(handle: &SharedServerHandle, timeout: Duration) -> Vec<Value> {
        let deadline = Instant::now() + timeout;
        let mut raw = Vec::new();
        while Instant::now() < deadline {
            match handle.drain_inbound(&mut raw, 64 << 10) {
                PeerDrainStatus::Active { .. } if !raw.is_empty() => {
                    let s = String::from_utf8_lossy(&raw);
                    let mut out = Vec::new();
                    for l in s.lines() {
                        if let Ok(v) = serde_json::from_str::<Value>(l) {
                            out.push(v);
                        }
                    }
                    if !out.is_empty() {
                        return out;
                    }
                }
                PeerDrainStatus::Disconnected { exit_code, reason } => {
                    panic!("unexpected disconnect code={exit_code} reason={reason:?}");
                }
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        panic!("timed out waiting for JSON line from shared server");
    }

    /// Starts a real `Manager` registered with the process-wide `reaper` so unit tests never
    /// compete with `watchdog::reaper` via a second `waitpid` loop in the same test binary.
    fn start_test_manager(dir: &std::path::Path) -> crate::manager::Manager {
        let mgr = crate::manager::Manager::new(dir.to_path_buf(), std::process::id() as i32);
        mgr.start_background_tasks();
        mgr
    }

    #[test]
    fn dedicated_pipe_reserves_upper_two_mib_for_control_replies() {
        let env = std::collections::BTreeMap::new();
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &env, |_| {}).unwrap();
        let chan = SessionChannel::DedicatedPipe(Arc::clone(&child));

        // Fill up to the 2 MiB user soft limit.
        let payload = vec![b'a'; STDIN_USER_SOFT_LIMIT];
        chan.write_stdin(&payload, false).unwrap();

        // Further non-control writes larger than the kernel pipe buffer (~64 KiB) fail immediately
        // with WouldBlock even if `input-mux` already pushed one pipe buffer to the child.
        let user_overflow = vec![b'x'; 256 << 10];
        assert_eq!(
            chan.write_stdin(&user_overflow, false).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );

        // Control replies can still use the reserved upper 2 MiB.
        let ctrl = vec![b'c'; MAX_QUEUED_INPUT - STDIN_USER_SOFT_LIMIT];
        chan.write_stdin(&ctrl, true).unwrap();

        // Beyond 4 MiB even control replies return WouldBlock.
        let ctrl_overflow = vec![b'y'; 256 << 10];
        assert_eq!(
            chan.write_stdin(&ctrl_overflow, true).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );

        child.kill();
        let _ = child.take_reader_file().map(|mut f| {
            let mut buf = [0u8; 64];
            let _ = f.read(&mut buf);
        });
    }

    #[test]
    fn stall_timeout_helper_checks_threshold() {
        let now = Instant::now();
        let under = now - Duration::from_millis(STDIN_STALL_TIMEOUT_MS - 1);
        let over = now - Duration::from_millis(STDIN_STALL_TIMEOUT_MS);
        assert!(
            now.saturating_duration_since(under) < Duration::from_millis(STDIN_STALL_TIMEOUT_MS)
        );
        assert!(
            now.saturating_duration_since(over) >= Duration::from_millis(STDIN_STALL_TIMEOUT_MS)
        );
    }

    #[test]
    fn multiplex_key_isolates_every_security_and_runtime_attribute() {
        let mut e1 = BTreeMap::new();
        e1.insert("a".into(), "bc".into());
        let mut e2 = BTreeMap::new();
        e2.insert("ab".into(), "c".into());
        assert_ne!(hash_env(&e1), hash_env(&e2), "length-prefixed env hash");

        let base = test_key("mock", "/repo", false);
        assert_eq!(base, test_key("mock", "/repo", false));
        assert_ne!(base, test_key("other", "/repo", false));
        assert_ne!(base, test_key("mock", "/repo2", false));
        assert_ne!(base, test_key("mock", "/repo", true));

        let mut diff_transport = base.clone();
        diff_transport.transport = HeadlessTransport::CodexAppServer;
        assert_ne!(base, diff_transport);

        let mut diff_cmd = base.clone();
        diff_cmd.command = "mock --extra".into();
        assert_ne!(base, diff_cmd);

        let mut diff_writable = base.clone();
        diff_writable.sandbox_policy_hash =
            hash_sandbox_policy(None, &[".config/a".into()], &[], &[], &[]);
        assert_ne!(base, diff_writable);

        let mut diff_deny = base.clone();
        diff_deny.sandbox_policy_hash =
            hash_sandbox_policy(None, &[], &[], &[], &[PathBuf::from("/secret")]);
        assert_ne!(base, diff_deny);

        let mut diff_ro = base.clone();
        diff_ro.sandbox_policy_hash =
            hash_sandbox_policy(None, &[], &[], &[PathBuf::from("/holdout")], &[]);
        assert_ne!(base, diff_ro);

        let policy = SandboxPolicy {
            workdir: PathBuf::from("/repo"),
            run_dir: None,
            ctl_sock: None,
            protoagent_home: PathBuf::from("/home/.protoagent"),
            user_home: PathBuf::from("/home"),
            writable_paths: Vec::new(),
            readonly_paths: Vec::new(),
            extra_env_allowlist: Vec::new(),
            read_only_workdir: false,
            ro_mounts: Vec::new(),
            deny_paths: Vec::new(),
            bwrap_bin: None,
        };
        let mut with_policy = base.clone();
        with_policy.sandbox_policy_hash = hash_sandbox_policy(Some(&policy), &[], &[], &[], &[]);
        assert_ne!(base, with_policy, "sandboxed vs unsandboxed must differ");
    }

    #[test]
    fn json_rpc_id_remapping_preserves_numeric_string_and_blocks_spoofing() {
        assert_eq!(format_wire_id(1, &serde_json::json!(1)).unwrap(), "s1:1");
        assert_eq!(
            format_wire_id(1, &serde_json::json!("req-a")).unwrap(),
            "s1:req-a"
        );
        assert_eq!(
            format_wire_id(1, &serde_json::json!("s2:1")).unwrap(),
            "s1:s2:1"
        );
        assert_eq!(parse_wire_id("s1:s2:1"), Some((1, "s2:1")));
        assert_eq!(parse_wire_id("s12:42"), Some((12, "42")));
        assert_eq!(parse_wire_id("42"), None);
        assert_eq!(parse_wire_id("s:42"), None);
        assert_eq!(parse_wire_id("sx:42"), None);
        assert_eq!(fallback_restore_id("0"), serde_json::json!(0));
        assert_eq!(fallback_restore_id("01"), serde_json::json!("01"));
        assert_eq!(fallback_restore_id("-5"), serde_json::json!(-5));
        assert_eq!(fallback_restore_id("abc"), serde_json::json!("abc"));
        assert_ne!(
            canonical_id_key(&serde_json::json!(1)),
            canonical_id_key(&serde_json::json!("1"))
        );
    }

    #[test]
    fn shared_server_pool_shares_pid_for_same_key_and_separates_mismatched_keys() {
        let dir = temp_dir("share");
        let script = make_mock_server_script(&dir);
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());

        let k1 = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };
        let (p1, _c1) = pool
            .acquire(
                k1.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(
                k1.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        assert_eq!(
            p1.pid(),
            p2.pid(),
            "identical MultiplexKey must share 1 OS PID"
        );
        assert_eq!(pool.server_count(), 1);

        // Mismatched read_only_workdir must spawn a separate OS PID.
        let mut k_ro = k1.clone();
        k_ro.read_only_workdir = true;
        let (p_ro, _c_ro) = pool
            .acquire(k_ro, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        assert_ne!(p1.pid(), p_ro.pid());

        // Mismatched env must spawn a separate OS PID.
        let mut env_b = BTreeMap::new();
        env_b.insert("MUX_TEST_TOKEN".into(), "secret-b".into());
        let mut k_env = k1.clone();
        k_env.env_hash = hash_env(&env_b);
        let (p_env, _c_env) = pool
            .acquire(k_env, &cmd, dir.to_str().unwrap(), &env_b, None)
            .unwrap();
        assert_ne!(p1.pid(), p_env.pid());
        assert_ne!(p_ro.pid(), p_env.pid());

        // Mismatched sandbox_writable must spawn a separate OS PID.
        let mut k_sb = k1;
        k_sb.sandbox_policy_hash =
            hash_sandbox_policy(None, &[".config/alt".into()], &[], &[], &[]);
        let (p_sb, _c_sb) = pool
            .acquire(k_sb, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        assert_ne!(p1.pid(), p_sb.pid());
        assert_eq!(pool.server_count(), 4);

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_pool_concurrent_id_collision_spoof_and_request_isolation() {
        let dir = temp_dir("collide");
        let script = make_mock_server_script(&dir);
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        // Concurrent numeric id=1 + spoofed string id matching peer 2.
        p1.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"echo\",\"params\":{\"tag\":\"p1\",\"sessionId\":\"sess-1\",\"delay_ms\":30}}\n",
            false,
        )
        .unwrap();
        p2.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"echo\",\"params\":{\"tag\":\"p2\",\"sessionId\":\"sess-2\"}}\n",
            false,
        )
        .unwrap();
        let r1 = read_json_lines(&p1, Duration::from_secs(3));
        let r2 = read_json_lines(&p2, Duration::from_secs(3));
        assert_eq!(r1[0]["id"], serde_json::json!(1));
        assert_eq!(r1[0]["result"]["tag"], "p1");
        assert_eq!(r2[0]["id"], serde_json::json!(1));
        assert_eq!(r2[0]["result"]["tag"], "p2");

        // Spoofed string id `"s2:1"` sent by p1 must return strictly to p1 as `"s2:1"`.
        let spoof_id = format!("s{}:1", p2.seq());
        let spoof_req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": spoof_id,
            "method": "echo",
            "params": {"tag": "spoof"}
        });
        p1.write_stdin(format!("{spoof_req}\n").as_bytes(), false)
            .unwrap();
        let sr1 = read_json_lines(&p1, Duration::from_secs(3));
        assert_eq!(sr1[0]["id"], serde_json::json!(spoof_id));
        assert_eq!(sr1[0]["result"]["tag"], "spoof");
        let mut stray = Vec::new();
        assert_eq!(
            p2.drain_inbound(&mut stray, 4096),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(stray.is_empty(), "spoofed reply leaked to peer 2");

        // String id "1" preserves string type (distinct from numeric 1).
        p1.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"1\",\"method\":\"echo\",\"params\":{\"tag\":\"str-id\"}}\n",
            false,
        )
        .unwrap();
        let r_str = read_json_lines(&p1, Duration::from_secs(3));
        assert_eq!(r_str[0]["id"], serde_json::json!("1"));
        assert_eq!(r_str[0]["result"]["tag"], "str-id");

        // Cross-peer response spoofing is rejected.
        p2.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":77,\"method\":\"server_req\",\"params\":{\"req_id\":500,\"sessionId\":\"sess-2\"}}\n",
            false,
        )
        .unwrap();
        let req2 = read_json_lines(&p2, Duration::from_secs(3));
        assert_eq!(req2[0]["method"], "session/request_permission");
        assert_eq!(req2[0]["id"], 500);
        let err = p1
            .write_stdin(
                b"{\"jsonrpc\":\"2.0\",\"id\":500,\"result\":{\"outcome\":\"allow\"}}\n",
                true,
            )
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        p2.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":500,\"result\":{\"outcome\":\"allow\"}}\n",
            true,
        )
        .unwrap();
        let done2 = read_json_lines(&p2, Duration::from_secs(3));
        assert_eq!(done2[0]["id"], 77);
        assert_eq!(done2[0]["result"]["reply"]["result"]["outcome"], "allow");

        // Global notification fans out to both peers.
        p1.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":88,\"method\":\"notify_global\",\"params\":{}}\n",
            false,
        )
        .unwrap();
        let g1 = read_json_lines(&p1, Duration::from_secs(3));
        let g2 = read_json_lines(&p2, Duration::from_secs(3));
        assert!(g1.iter().any(|v| v["method"] == "server/notice"));
        assert!(g2.iter().any(|v| v["method"] == "server/notice"));

        // Detached session's late notification must NOT leak to sole surviving sibling p2.
        p1.detach();
        let mut stale_buf = Vec::new();
        assert!(matches!(
            p1.drain_inbound(&mut stale_buf, 4096),
            PeerDrainStatus::Disconnected { exit_code: 0, .. }
        ));
        route_inbound_line(
            &p2.server,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-1","note":"late"}}"#,
        );
        let mut check_p2 = Vec::new();
        assert_eq!(
            p2.drain_inbound(&mut check_p2, 4096),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(
            check_p2.is_empty(),
            "detached session notification leaked to surviving sibling"
        );

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_pool_detach_preserves_sibling_and_idle_ttl_reaps_with_manual_clock() {
        let dir = temp_dir("idle");
        let script = make_mock_server_script(&dir);
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let clock = ManualClock::new(Instant::now());
        let pool = SharedServerPool::with_config(
            mgr.reg.clone(),
            IDLE_SERVER_TTL,
            Arc::new(clock.clone()),
        );
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let pid = p1.pid();
        assert_eq!(pid, p2.pid());

        // Capture the inner python PID (PtyChild spawns via `sh -c`).
        p1.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"echo\",\"params\":{\"tag\":\"init\"}}\n",
            false,
        )
        .unwrap();
        let r1 = read_json_lines(&p1, Duration::from_secs(3));
        let inner_pid = r1[0]["result"]["pid"].clone();

        // Detach peer 1: sibling peer 2 stays alive on the same PID.
        p1.detach();
        clock.advance(IDLE_SERVER_TTL + Duration::from_secs(5));
        pool.wake_mux();
        p2.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"echo\",\"params\":{\"tag\":\"still-alive\"}}\n",
            false,
        )
        .unwrap();
        let r2 = read_json_lines(&p2, Duration::from_secs(3));
        assert_eq!(r2[0]["result"]["pid"], inner_pid);
        assert_eq!(r2[0]["result"]["tag"], "still-alive");

        // Detach last peer: stays warm before 60s; re-attach clears idle latch and reuses PID.
        p2.detach();
        clock.advance(IDLE_SERVER_TTL - Duration::from_secs(1));
        pool.wake_mux();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(pool.server_count(), 1);
        let (p3, _c3) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        assert_eq!(p3.pid(), pid, "re-attach before 60s must reuse warm PID");
        clock.advance(Duration::from_secs(30));
        pool.wake_mux();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(pool.server_count(), 1);

        // Final detach + advance full 60s IDLE_SERVER_TTL shuts down and reaps cleanly.
        p3.detach();
        clock.advance(IDLE_SERVER_TTL);
        pool.wake_mux();
        let deadline = Instant::now() + Duration::from_secs(5);
        while pool.server_count() > 0 || mgr.reg.try_exit(pid).is_none() {
            assert!(
                Instant::now() < deadline,
                "idle shared server did not shut down and reap after IDLE_SERVER_TTL"
            );
            std::thread::sleep(Duration::from_millis(15));
        }

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_pool_crash_fanout_notifies_all_peers_via_exits_state() {
        let dir = temp_dir("crash");
        let script = make_mock_server_script(&dir);
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let crashed_pid = p1.pid();
        assert_eq!(crashed_pid, p2.pid());

        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(crashed_pid),
            nix::sys::signal::Signal::SIGKILL,
        )
        .unwrap();

        let wait_disconnect = |p: &SharedServerHandle| {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut buf = Vec::new();
            while Instant::now() < deadline {
                if let PeerDrainStatus::Disconnected { exit_code, reason } =
                    p.drain_inbound(&mut buf, 4096)
                {
                    return (exit_code, reason);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("peer did not receive crash disconnect");
        };
        let (c1, r1) = wait_disconnect(&p1);
        let (c2, r2) = wait_disconnect(&p2);
        assert_eq!(c1, -9);
        assert_eq!(c2, -9);
        assert!(r1.is_some());
        assert!(r2.is_some());
        assert_eq!(pool.server_count(), 0);
        assert!(
            protoagent_sys::proc_info(crashed_pid).is_none_or(|p| !p.zombie),
            "crashed shared server must not remain a zombie"
        );

        // Fresh acquire spawns a healthy replacement PID.
        let (p3, _c3) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        assert_ne!(p3.pid(), crashed_pid);

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_pool_detach_auto_rejects_pending_server_request() {
        let dir = temp_dir("detach-req");
        let script = make_mock_server_script(&dir);
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        // Bind p1 to sess-1 and trigger an unanswered server request.
        p1.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"server_req\",\"params\":{\"req_id\":901,\"sessionId\":\"sess-1\"}}\n",
            false,
        )
        .unwrap();
        let req = read_json_lines(&p1, Duration::from_secs(3));
        assert_eq!(req[0]["id"], 901);

        // Detach p1 without answering: mux auto-replies -32000 so server never hangs and p2 runs.
        p1.detach();
        p2.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"echo\",\"params\":{\"tag\":\"unblocked\"}}\n",
            false,
        )
        .unwrap();
        let r2 = read_json_lines(&p2, Duration::from_secs(3));
        assert_eq!(r2[0]["id"], 2);
        assert_eq!(r2[0]["result"]["tag"], "unblocked");

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_handle_wouldblock_leaves_no_stale_outbound_rpc_entries() {
        let dir = temp_dir("wouldblock");
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let cmd = "sleep 30";
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.into(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(key, cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        // Saturate the 2 MiB user soft limit using a notification (does not record outbound_rpcs).
        let filler = format!(
            "{{\"jsonrpc\":\"2.0\",\"method\":\"pad\",\"params\":{{\"d\":\"{}\"}}}}\n",
            "x".repeat(STDIN_USER_SOFT_LIMIT)
        );
        p1.write_stdin(filler.as_bytes(), false).unwrap();

        // Non-control RPC exceeding the soft limit fails with WouldBlock and records zero entries.
        let overflow_rpc = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"echo\",\"params\":{{\"d\":\"{}\"}}}}\n",
            "y".repeat(256 << 10)
        );
        let err = p1.write_stdin(overflow_rpc.as_bytes(), false).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::WouldBlock);
        {
            let st = p1.server.state.lock().unwrap();
            assert!(
                st.peers[&p1.seq()].outbound_rpcs.is_empty(),
                "WouldBlock must not leave stale outbound_rpcs entries"
            );
            assert!(
                st.peers[&p1.seq()].outbound_order.is_empty(),
                "WouldBlock must not leave stale outbound_order entries"
            );
        }

        // Control request still succeeds using the reserved upper 2 MiB.
        let ctrl_rpc = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":43,\"method\":\"ctrl\",\"params\":{{\"d\":\"{}\"}}}}\n",
            "z".repeat(256 << 10)
        );
        p1.write_stdin(ctrl_rpc.as_bytes(), true).unwrap();
        {
            let st = p1.server.state.lock().unwrap();
            let wire_id = format!("s{}:43", p1.seq());
            assert_eq!(
                st.peers[&p1.seq()].outbound_rpcs.get(&wire_id),
                Some(&serde_json::json!(43))
            );
        }

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn peer_inbox_fast_burst_5000_frames_delivers_all_without_disconnect() {
        let inbox = PeerInbox::new();
        for i in 0..5000 {
            let line = format!("{{\"i\":{i}}}\n");
            assert!(
                matches!(inbox.push_frame(line.as_bytes()), InboxPush::Ok),
                "burst push must never disconnect a healthy peer"
            );
        }
        let mut received = String::new();
        loop {
            let mut chunk = Vec::new();
            let status = inbox.drain(&mut chunk, 64 << 10);
            received.push_str(&String::from_utf8(chunk).unwrap());
            match status {
                PeerDrainStatus::Active {
                    more_pending: false,
                } => break,
                PeerDrainStatus::Active { more_pending: true } => continue,
                PeerDrainStatus::Disconnected { exit_code, reason } => {
                    panic!("healthy burst peer disconnected: code={exit_code} reason={reason:?}");
                }
            }
        }
        let lines: Vec<&str> = received.lines().collect();
        assert_eq!(lines.len(), 5000, "must deliver all 5000 frames");
        assert_eq!(lines[0], "{\"i\":0}");
        assert_eq!(lines[4999], "{\"i\":4999}");
        assert!(!inbox.is_backpressured());
    }

    #[test]
    fn peer_inbox_backpressure_and_stall_eviction_preserve_accepted_frames() {
        let inbox = PeerInbox::new();
        let wake_count = Arc::new(AtomicU64::new(0));
        let wc = Arc::clone(&wake_count);
        inbox.set_on_drain(Arc::new(move || {
            wc.fetch_add(1, Ordering::Relaxed);
        }));

        let line = format!("{{\"pad\":\"{}\"}}\n", "x".repeat(1000));
        let needed = (PEER_INBOX_HIGH_WATER / line.len()) + 2;
        for _ in 0..needed {
            assert!(matches!(inbox.push_frame(line.as_bytes()), InboxPush::Ok));
        }
        assert!(
            inbox.is_backpressured(),
            "crossing high-water must latch backpressure"
        );
        // Simulate stall eviction: disconnect without clearing accepted frames.
        inbox.disconnect(-1, Some("multiplexed peer inbox stalled".into()));
        let mut total_lines = 0usize;
        let disconnect = loop {
            let mut chunk = Vec::new();
            let st = inbox.drain(&mut chunk, 64 << 10);
            total_lines += String::from_utf8(chunk).unwrap().lines().count();
            if let PeerDrainStatus::Disconnected { exit_code, reason } = st {
                break (exit_code, reason);
            }
        };
        assert_eq!(
            total_lines, needed,
            "all accepted frames must drain before Disconnected"
        );
        assert_eq!(disconnect.0, -1);
        assert!(disconnect.1.is_some());

        // Separate check: draining below low-water clears backpressure and calls on_drain.
        let inbox2 = PeerInbox::new();
        let wc2 = Arc::clone(&wake_count);
        let before = wc2.load(Ordering::Relaxed);
        inbox2.set_on_drain(Arc::new(move || {
            wc2.fetch_add(1, Ordering::Relaxed);
        }));
        for _ in 0..needed {
            assert!(matches!(inbox2.push_frame(line.as_bytes()), InboxPush::Ok));
        }
        assert!(inbox2.is_backpressured());
        let mut drained = Vec::new();
        while inbox2.is_backpressured() {
            let _ = inbox2.drain(&mut drained, 256 << 10);
        }
        assert!(
            wake_count.load(Ordering::Relaxed) > before,
            "draining below low-water must invoke on_drain"
        );
    }

    #[test]
    fn shared_server_initialize_handshake_once_caches_replays_and_retries_on_error() {
        let dir = temp_dir("init-cache");
        let script = dir.join("strict_codex.py");
        let code = r#"#!/usr/bin/env python3
import json, sys, time

init_calls = 0
initialized_calls = 0
fail_first = True

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        init_calls += 1
        if fail_first:
            fail_first = False
            send({"id": mid, "error": {"code": -32001, "message": "transient init failure"}})
            continue
        if init_calls > 2:
            send({"id": mid, "error": {"code": -32600, "message": "Already initialized"}})
            continue
        time.sleep(0.05)
        send({"id": mid, "result": {"userAgent": "codex/0.180.0", "initCalls": init_calls}})
    elif method == "initialized":
        initialized_calls += 1
        if initialized_calls > 1:
            send({"method": "server/error", "params": {"msg": "duplicate initialized"}})
    elif method == "stats":
        send({"id": mid, "result": {"initCalls": init_calls, "initializedCalls": initialized_calls}})
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "codex".into(),
            transport: HeadlessTransport::CodexAppServer,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();

        // First initialize fails: must NOT be cached so retry succeeds.
        p1.write_stdin(
            b"{\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            true,
        )
        .unwrap();
        let err1 = read_json_lines(&p1, Duration::from_secs(3));
        assert!(
            err1[0]["error"]["message"]
                .as_str()
                .unwrap()
                .contains("transient init failure"),
            "unexpected init error: {err1:?}"
        );

        // Concurrent initialize from p1 and p2: coalesced into 1 wire call.
        p1.write_stdin(
            b"{\"id\":2,\"method\":\"initialize\",\"params\":{}}\n",
            true,
        )
        .unwrap();
        p2.write_stdin(
            b"{\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            true,
        )
        .unwrap();
        let ok1 = read_json_lines(&p1, Duration::from_secs(3));
        let ok2 = read_json_lines(&p2, Duration::from_secs(3));
        assert_eq!(ok1[0]["id"], 2);
        assert_eq!(ok1[0]["result"]["initCalls"], 2);
        assert_eq!(ok2[0]["id"], 1);
        assert_eq!(ok2[0]["result"]["initCalls"], 2);

        // Both peers send `initialized`: forwarded to server only once.
        p1.write_stdin(b"{\"method\":\"initialized\"}\n", true)
            .unwrap();
        p2.write_stdin(b"{\"method\":\"initialized\"}\n", true)
            .unwrap();

        // Warm re-attach: detach both, acquire p3 before IDLE_SERVER_TTL, replay cached result.
        let pid = p1.pid();
        p1.detach();
        p2.detach();
        let (p3, _c3) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        assert_eq!(p3.pid(), pid);
        p3.write_stdin(
            b"{\"id\":9,\"method\":\"initialize\",\"params\":{}}\n",
            true,
        )
        .unwrap();
        let ok3 = read_json_lines(&p3, Duration::from_secs(3));
        assert_eq!(ok3[0]["id"], 9);
        assert_eq!(ok3[0]["result"]["initCalls"], 2);
        p3.write_stdin(b"{\"method\":\"initialized\"}\n", true)
            .unwrap();

        p3.write_stdin(b"{\"id\":10,\"method\":\"stats\",\"params\":{}}\n", true)
            .unwrap();
        let stats = read_json_lines(&p3, Duration::from_secs(3));
        assert_eq!(stats[0]["result"]["initCalls"], 2);
        assert_eq!(stats[0]["result"]["initializedCalls"], 1);

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_buffers_early_unbound_notifications_and_blocks_cross_session_leak() {
        let dir = temp_dir("unbound");
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let cmd = "sleep 30";
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.into(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };
        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(key, cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        // Bind p1 to sess-1.
        route_inbound_line(
            &p1.server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":"s{}:1","result":{{"sessionId":"sess-1"}}}}"#,
                p1.seq()
            ),
        );
        let _ = read_json_lines(&p1, Duration::from_secs(1));

        // Two early notifications for sess-2 arrive BEFORE p2's session/new reply.
        route_inbound_line(
            &p2.server,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-2","n":1}}"#,
        );
        route_inbound_line(
            &p2.server,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-2","n":2}}"#,
        );
        // Must NOT leak into p1.
        let mut p1_buf = Vec::new();
        assert_eq!(
            p1.drain_inbound(&mut p1_buf, 4096),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(p1_buf.is_empty());

        // Now p2's session/new reply arrives: buffered updates flush in FIFO order before reply.
        route_inbound_line(
            &p2.server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":"s{}:1","result":{{"sessionId":"sess-2"}}}}"#,
                p2.seq()
            ),
        );
        let got_p2 = read_json_lines(&p2, Duration::from_secs(1));
        assert_eq!(
            got_p2.len(),
            3,
            "expected 2 early updates + reply: {got_p2:?}"
        );
        assert_eq!(got_p2[0]["params"]["n"], 1);
        assert_eq!(got_p2[1]["params"]["n"], 2);
        assert_eq!(got_p2[2]["result"]["sessionId"], "sess-2");

        // Detach p2, then simulate a late session/new response for detached peer seq=999.
        p2.detach();
        route_inbound_line(
            &p1.server,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"orphan-sid","n":0}}"#,
        );
        route_inbound_line(
            &p1.server,
            r#"{"jsonrpc":"2.0","id":"s999:1","result":{"sessionId":"orphan-sid"}}"#,
        );
        // Subsequent orphan update AND unrelated foreign sessionId update must NOT leak to sole p1.
        route_inbound_line(
            &p1.server,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"orphan-sid","n":1}}"#,
        );
        route_inbound_line(
            &p1.server,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"foreign-sid","n":2}}"#,
        );
        let mut p1_after = Vec::new();
        assert_eq!(
            p1.drain_inbound(&mut p1_after, 4096),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(
            p1_after.is_empty(),
            "orphan/foreign update leaked to sole surviving peer: {}",
            String::from_utf8_lossy(&p1_after)
        );
        {
            let st = p1.server.state.lock().unwrap();
            assert!(st.detached_session_ids.contains("orphan-sid"));
            assert!(
                !st.unbound
                    .iter()
                    .any(|u| u.routing_ids.iter().any(|r| r == "orphan-sid")),
                "detached orphan-sid unbound notifications must be purged"
            );
        }

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_propagates_oversized_line_notice_and_stderr_log() {
        let dir = temp_dir("oversized-stderr");
        let script = dir.join("loud.py");
        let code = r#"#!/usr/bin/env python3
import json, sys
sys.stderr.write("AUTH_STDERR_LINE\n")
sys.stderr.flush()
# Emit a >8 MiB line without newline followed by LF, then a normal healthy RPC reply.
sys.stdout.write("A" * (8 * 1024 * 1024 + 64) + "\n")
sys.stdout.flush()
for line in sys.stdin:
    msg = json.loads(line)
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"ok": True}}) + "\n")
    sys.stdout.flush()
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };
        let (p1, _c1) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_notice = false;
        let mut saw_stderr = false;
        let mut events = Vec::new();
        while Instant::now() < deadline && !(saw_notice && saw_stderr) {
            p1.drain_sideband(&mut events, 32);
            for ev in events.drain(..) {
                match ev {
                    PeerSidebandEvent::Notice { message, .. } if message.contains("8388608") => {
                        saw_notice = true;
                    }
                    PeerSidebandEvent::Stderr { text } if text.contains("AUTH_STDERR_LINE") => {
                        saw_stderr = true;
                    }
                    _ => {}
                }
            }
            if !(saw_notice && saw_stderr) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(saw_notice, "must propagate >8 MiB LineTooLong notice");
        assert!(saw_stderr, "must propagate stderr sideband event");

        let stderr_path = mgr.reg.logs_dir.join("mux-server-1.stderr");
        let stderr_disk = std::fs::read_to_string(&stderr_path).unwrap();
        assert!(stderr_disk.contains("AUTH_STDERR_LINE"));

        // Peer stays healthy after oversized line.
        p1.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
            false,
        )
        .unwrap();
        let reply = read_json_lines(&p1, Duration::from_secs(3));
        assert_eq!(reply[0]["result"]["ok"], true);

        pool.shutdown_and_join();
        assert!(
            !stderr_path.exists(),
            "mux-server-1.stderr must be removed on server retirement"
        );
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_drains_full_stdout_burst_on_exit() {
        let dir = temp_dir("exit-drain");
        let script = dir.join("burst_exit.py");
        let code = r#"#!/usr/bin/env python3
import json, os, sys
line = json.loads(sys.stdin.readline())
sid = "sess-burst"
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": line["id"], "result": {"sessionId": sid}}) + "\n")
pad = "B" * 1800
for i in range(110):
    sys.stdout.write(json.dumps({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": sid, "i": i, "pad": pad}
    }) + "\n")
sys.stdout.write(json.dumps({
    "jsonrpc": "2.0",
    "method": "session/update",
    "params": {"sessionId": sid, "final": True}
}) + "\n")
sys.stdout.flush()
os._exit(0)
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };
        let (p1, _c1) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        p1.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/new\",\"params\":{}}\n",
            false,
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut raw = Vec::new();
        loop {
            match p1.drain_inbound(&mut raw, 64 << 10) {
                PeerDrainStatus::Disconnected { exit_code, .. } => {
                    assert_eq!(exit_code, 0);
                    break;
                }
                PeerDrainStatus::Active { .. } => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for exit drain"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        assert!(
            raw.len() > 180 * 1024,
            "expected >180 KiB drained, got {}",
            raw.len()
        );
        let text = String::from_utf8(raw).unwrap();
        let vals: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(vals.len(), 112, "reply + 110 burst frames + final frame");
        assert_eq!(vals.last().unwrap()["params"]["final"], true);

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_kills_process_group_grandchildren_on_idle_and_stop_all() {
        let dir = temp_dir("grandchild");
        let script = dir.join("spawn_grandchild.py");
        let pid_file = dir.join("grandchild.pid");
        let code = r#"#!/usr/bin/env python3
import json, os, subprocess, sys
pid_file = sys.argv[1]
gc = subprocess.Popen(
    [sys.executable, "-c", "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)"],
    stdin=subprocess.DEVNULL,
    stdout=subprocess.DEVNULL,
    stderr=subprocess.DEVNULL,
)
with open(pid_file, "w") as f:
    f.write(str(gc.pid))
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "method": "ready", "params": {"gpid": gc.pid}}) + "\n")
sys.stdout.flush()
# Exit cleanly as soon as stdin closes, leaving grandchild behind unless session is killed.
for _ in sys.stdin:
    pass
sys.exit(0)
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {} {}", script.display(), pid_file.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let wait_gc_dead = |gpid: i32, label: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let alive = protoagent_sys::proc_info(gpid).is_some_and(|p| !p.zombie);
                if !alive {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "{label}: grandchild pid {gpid} still alive after shutdown"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        // Case 1: stop_all_servers() kills SIGTERM-ignoring grandchild after leader exits on EOF.
        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let r1 = read_json_lines(&p1, Duration::from_secs(3));
        let gpid1 = r1[0]["params"]["gpid"].as_i64().unwrap() as i32;
        assert!(protoagent_sys::proc_info(gpid1).is_some_and(|p| !p.zombie));
        pool.stop_all_servers();
        wait_gc_dead(gpid1, "stop_all_servers");

        // Case 2: ClosingIdle (normal idle TTL) kills SIGTERM-ignoring grandchild after EOF exit.
        pool.set_idle_ttl(Duration::from_millis(100));
        let (p2, _c2) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        let r2 = read_json_lines(&p2, Duration::from_secs(3));
        let gpid2 = r2[0]["params"]["gpid"].as_i64().unwrap() as i32;
        assert!(protoagent_sys::proc_info(gpid2).is_some_and(|p| !p.zombie));
        p2.detach();
        wait_gc_dead(gpid2, "ClosingIdle");

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_blocks_cross_session_outbound_notification_and_duplicate_reply_batch() {
        let dir = temp_dir("outbound-iso");
        let script = make_mock_server_script(&dir);
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        // Bind p2 to sess-2 and trigger a pending server request id=500.
        p2.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"server_req\",\"params\":{\"req_id\":500,\"sessionId\":\"sess-2\"}}\n",
            false,
        )
        .unwrap();
        let req2 = read_json_lines(&p2, Duration::from_secs(3));
        assert_eq!(req2[0]["id"], 500);

        // Outbound notification session/cancel targeting sibling's sessionId OR unknown sessionId
        // must fail closed with PermissionDenied.
        let err_foreign = p1
            .write_stdin(
                b"{\"jsonrpc\":\"2.0\",\"method\":\"session/cancel\",\"params\":{\"sessionId\":\"sess-2\"}}\n",
                true,
            )
            .unwrap_err();
        assert_eq!(err_foreign.kind(), ErrorKind::PermissionDenied);
        let err_unknown = p1
            .write_stdin(
                b"{\"jsonrpc\":\"2.0\",\"method\":\"session/cancel\",\"params\":{\"sessionId\":\"unknown-sid\"}}\n",
                true,
            )
            .unwrap_err();
        assert_eq!(err_unknown.kind(), ErrorKind::PermissionDenied);

        // Duplicate reply IDs in one batch must fail atomically without removing pending id=500.
        let dup_batch = b"{\"jsonrpc\":\"2.0\",\"id\":500,\"result\":{\"outcome\":\"allow\"}}\n{\"jsonrpc\":\"2.0\",\"id\":500,\"result\":{\"outcome\":\"deny\"}}\n";
        let err_dup = p2.write_stdin(dup_batch, true).unwrap_err();
        assert_eq!(err_dup.kind(), ErrorKind::PermissionDenied);
        {
            let st = p2.server.state.lock().unwrap();
            assert!(
                st.pending_server_requests.contains_key("n:500"),
                "duplicate-id batch must leave pending_server_requests intact"
            );
        }

        // Subsequent valid single reply must still succeed.
        p2.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":500,\"result\":{\"outcome\":\"allow\"}}\n",
            true,
        )
        .unwrap();
        let done = read_json_lines(&p2, Duration::from_secs(3));
        assert_eq!(done[0]["id"], 1);
        assert_eq!(done[0]["result"]["reply"]["result"]["outcome"], "allow");

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_subagent_companion_binding_codex_child_and_root_not_evicted_after_70_children()
    {
        let dir = temp_dir("subagents");
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let cmd = "sleep 30";

        // Part A: ACP companion child binding + 70 child routes never evicting permanent root.
        let acp_key = MultiplexKey {
            profile: "mock-acp".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.into(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };
        let (p1, _c1) = pool
            .acquire(
                acp_key.clone(),
                cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(acp_key, cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        route_inbound_line(
            &p1.server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":"s{}:1","result":{{"sessionId":"root-1"}}}}"#,
                p1.seq()
            ),
        );
        let _ = read_json_lines(&p1, Duration::from_secs(1));

        // Companion notification carries parentSessionId + child sessionId; follow-up carries only
        // child sessionId and must still arrive at p1 (not buffered or leaked to p2).
        route_inbound_line(
            &p1.server,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"parentSessionId":"root-1","sessionId":"sub-companion","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"first"}}}}"#,
        );
        route_inbound_line(
            &p1.server,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sub-companion","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"followup"}}}}"#,
        );
        let got_sub = read_json_lines(&p1, Duration::from_secs(1));
        assert_eq!(got_sub.len(), 2, "companion + follow-up must reach p1");
        assert_eq!(got_sub[1]["params"]["sessionId"], "sub-companion");
        let mut p2_buf = Vec::new();
        assert_eq!(
            p2.drain_inbound(&mut p2_buf, 4096),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(p2_buf.is_empty(), "subagent frames must not leak to p2");

        // Emit 70 distinct childSessionId updates, then a root update: root must never be evicted.
        for i in 0..70 {
            route_inbound_line(
                &p1.server,
                &format!(
                    r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"root-1","update":{{"childSessionId":"c-{i}","sessionUpdate":"agent_message_chunk"}}}}}}"#
                ),
            );
        }
        let mut drain = Vec::new();
        while let PeerDrainStatus::Active { more_pending: true } =
            p1.drain_inbound(&mut drain, 64 << 10)
        {}
        route_inbound_line(
            &p1.server,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"root-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ROOT_AFTER_70"}}}}"#,
        );
        let after_70 = read_json_lines(&p1, Duration::from_secs(1));
        assert_eq!(
            after_70[0]["params"]["update"]["content"]["text"],
            "ROOT_AFTER_70"
        );
        {
            let st = p1.server.state.lock().unwrap();
            assert_eq!(st.session_routes.get("root-1"), Some(&p1.seq()));
            assert!(
                st.peers[&p1.seq()].child_session_ids.len() <= MAX_CHILD_ROUTES_PER_PEER,
                "child FIFO must stay bounded"
            );
        }

        // Part B: Codex sole opened peer accepts bare child threadId notifications, while
        // detached threadIds remain dropped.
        let cdx_key = MultiplexKey {
            profile: "mock-cdx".into(),
            transport: HeadlessTransport::CodexAppServer,
            command: cmd.into(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };
        let (c1, _cc1) = pool
            .acquire(cdx_key, cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        route_inbound_line(
            &c1.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-root"}}}}}}"#,
                c1.seq()
            ),
        );
        let _ = read_json_lines(&c1, Duration::from_secs(1));
        route_inbound_line(
            &c1.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"thr-sub-9","delta":"child-msg"}}"#,
        );
        let cdx_child = read_json_lines(&c1, Duration::from_secs(1));
        assert_eq!(cdx_child[0]["params"]["threadId"], "thr-sub-9");
        assert_eq!(cdx_child[0]["params"]["delta"], "child-msg");

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_init_inflight_timeout_and_detach_retire_dead_server() {
        let dir = temp_dir("init-timeout");
        let mode_file = dir.join("mode.txt");
        let script = dir.join("hang_then_ok.py");
        let code = r#"#!/usr/bin/env python3
import json, os, sys, time
mode_file = sys.argv[1]
mode = open(mode_file).read().strip() if os.path.exists(mode_file) else "hang"
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        if mode != "ok":
            time.sleep(60)
        else:
            sys.stdout.write(json.dumps({"id": msg["id"], "result": {"run": 3, "pid": os.getpid()}}) + "\n")
            sys.stdout.flush()
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        std::fs::write(&mode_file, "hang").unwrap();
        let cmd = format!("exec python3 {} {}", script.display(), mode_file.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock-hang".into(),
            transport: HeadlessTransport::CodexAppServer,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        // Run #1: sole waiter detaches while InFlight -> retires PID #1 immediately.
        let (p1, _c1) = pool
            .acquire_with_opts(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
                AcquireOpts {
                    stderr_path: None,
                    init_timeout: Duration::from_secs(5),
                },
            )
            .unwrap();
        let pid1 = p1.pid();
        p1.write_stdin(
            b"{\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            true,
        )
        .unwrap();
        p1.detach();

        // Run #2: new PID spawns, handshake hangs past init_timeout=150ms -> mux retires PID #2.
        let (p2, _c2) = pool
            .acquire_with_opts(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
                AcquireOpts {
                    stderr_path: None,
                    init_timeout: Duration::from_millis(150),
                },
            )
            .unwrap();
        let pid2 = p2.pid();
        assert_ne!(pid1, pid2, "detached InFlight server must not be reused");
        p2.write_stdin(
            b"{\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            true,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut buf = Vec::new();
        loop {
            if let PeerDrainStatus::Disconnected {
                exit_code: _,
                reason,
            } = p2.drain_inbound(&mut buf, 4096)
            {
                assert!(
                    reason
                        .as_deref()
                        .is_some_and(|r| r.contains("initialize handshake timed out")),
                    "unexpected disconnect reason: {reason:?}"
                );
                break;
            }
            assert!(Instant::now() < deadline, "hung init did not time out");
            std::thread::sleep(Duration::from_millis(15));
        }

        // Run #3: switch mode to "ok", spawn fresh PID #3, and succeed immediately.
        std::fs::write(&mode_file, "ok").unwrap();
        let (p3, _c3) = pool
            .acquire_with_opts(
                key,
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
                AcquireOpts {
                    stderr_path: None,
                    init_timeout: Duration::from_secs(5),
                },
            )
            .unwrap();
        assert_ne!(
            p3.pid(),
            pid1,
            "detached InFlight server must not be reused"
        );
        assert_ne!(
            p3.pid(),
            pid2,
            "timed-out InFlight server must not be reused"
        );
        p3.write_stdin(
            b"{\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            true,
        )
        .unwrap();
        let ok = read_json_lines(&p3, Duration::from_secs(5));
        assert_eq!(ok[0]["result"]["run"], 3);
        assert_eq!(ok[0]["result"]["pid"].as_i64(), Some(p3.pid() as i64));

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_concurrent_initialized_orders_before_thread_start_and_notifies_failed_init_waiters(
    ) {
        let dir = temp_dir("init-order");
        let script = dir.join("record_order.py");
        let code = r#"#!/usr/bin/env python3
import json, sys
methods = []
for line in sys.stdin:
    msg = json.loads(line)
    m = msg.get("method")
    methods.append(m)
    mid = msg.get("id")
    if m == "initialize":
        sys.stdout.write(json.dumps({"id": mid, "result": {"ok": True}}) + "\n")
        sys.stdout.flush()
    elif m == "thread/start":
        sys.stdout.write(json.dumps({"id": mid, "result": {"thread": {"id": f"t-{len(methods)}"}, "methods": methods}}) + "\n")
        sys.stdout.flush()
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock-order".into(),
            transport: HeadlessTransport::CodexAppServer,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        p1.write_stdin(
            b"{\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            true,
        )
        .unwrap();
        let _ = read_json_lines(&p1, Duration::from_secs(3));

        // Concurrent `initialized` + `thread/start` across two peers.
        let p1 = Arc::new(p1);
        let p2 = Arc::new(p2);
        let p1_t = Arc::clone(&p1);
        let p2_t = Arc::clone(&p2);
        let t1 = std::thread::spawn(move || {
            p1_t.write_stdin(
                b"{\"method\":\"initialized\"}\n{\"id\":2,\"method\":\"thread/start\",\"params\":{}}\n",
                true,
            )
            .unwrap();
        });
        let t2 = std::thread::spawn(move || {
            p2_t.write_stdin(
                b"{\"method\":\"initialized\"}\n{\"id\":2,\"method\":\"thread/start\",\"params\":{}}\n",
                true,
            )
            .unwrap();
        });
        t1.join().unwrap();
        t2.join().unwrap();
        let r1 = read_json_lines(&p1, Duration::from_secs(3));
        let r2 = read_json_lines(&p2, Duration::from_secs(3));
        for r in [r1, r2] {
            let methods: Vec<&str> = r[0]["result"]["methods"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            assert_eq!(methods[0], "initialize", "methods={methods:?}");
            assert_eq!(methods[1], "initialized", "methods={methods:?}");
            assert_eq!(
                methods.iter().filter(|m| **m == "initialized").count(),
                1,
                "duplicate initialized: {methods:?}"
            );
        }

        // Verify `fail_inflight_init` resets state to NotStarted and notifies waiting sibling.
        let notify = {
            let mut st = p1.server.state.lock().unwrap();
            st.init = InitCacheState::InFlight {
                wire_id: "s1:99".into(),
                waiters: vec![
                    (p1.seq(), serde_json::json!(99)),
                    (p2.seq(), serde_json::json!(42)),
                ],
                started_at: Instant::now(),
                timeout: Duration::from_secs(10),
            };
            let out = fail_inflight_init(
                &mut st,
                HeadlessTransport::CodexAppServer,
                "s1:99",
                p1.seq(),
                "initialize send failed: broken pipe",
            );
            assert!(matches!(st.init, InitCacheState::NotStarted));
            out
        };
        assert_eq!(notify.len(), 1);
        for (inbox, frame) in notify {
            assert!(matches!(inbox.push_frame(&frame), InboxPush::Ok));
        }
        let err_p2 = read_json_lines(&p2, Duration::from_secs(1));
        assert_eq!(err_p2[0]["id"], 42);
        assert!(err_p2[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("initialize send failed"));

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_multi_peer_does_not_starve_healthy_sibling_and_draining_exit_does_not_spin() {
        let dir = temp_dir("sibling-bp");
        let script = make_mock_server_script(&dir);
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        pool.set_peer_stall_timeout(Duration::from_secs(5));
        let key = MultiplexKey {
            profile: "mock".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        // Push >8 MiB into p1 without draining: after the brief initial drain grace (50 ms),
        // multi-peer POLLIN must NOT stay paused so healthy siblings cannot starve.
        let chunk = format!("{{\"pad\":\"{}\"}}\n", "x".repeat(4000));
        let needed_high = (PEER_INBOX_HIGH_WATER / chunk.len()) + 2;
        for _ in 0..needed_high {
            assert!(matches!(
                p1.inbox.push_frame(chunk.as_bytes()),
                InboxPush::Ok
            ));
        }
        assert!(p1.inbox.is_backpressured());
        assert!(
            !p1.server.should_pause_stdout(
                Instant::now() + MULTI_PEER_INITIAL_DRAIN_GRACE + Duration::from_millis(5),
                Duration::from_secs(5),
                DEFAULT_MULTI_PEER_STALL_TIMEOUT,
            ),
            "multi-peer server must unpause POLLIN once a never-draining peer passes initial grace"
        );

        let t0 = Instant::now();
        p2.write_stdin(
            b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"echo\",\"params\":{\"tag\":\"fast\"}}\n",
            false,
        )
        .unwrap();
        let r2 = read_json_lines(&p2, Duration::from_secs(1));
        assert_eq!(r2[0]["result"]["tag"], "fast");
        assert!(t0.elapsed() < Duration::from_millis(500));

        // Crossing MAX_PEER_INBOX_BYTES (16 MiB) disconnects only p1 while keeping accepted frames.
        let mut accepted = needed_high;
        loop {
            match p1.inbox.push_frame(chunk.as_bytes()) {
                InboxPush::Ok => accepted += 1,
                InboxPush::Overflow => break,
                InboxPush::AlreadyClosed => panic!("unexpected AlreadyClosed"),
            }
        }
        let mut drained_lines = 0usize;
        let disc = loop {
            let mut out = Vec::new();
            let st = p1.drain_inbound(&mut out, 64 << 10);
            drained_lines += String::from_utf8(out).unwrap().lines().count();
            if let PeerDrainStatus::Disconnected { exit_code, reason } = st {
                break (exit_code, reason);
            }
        };
        assert_eq!(
            drained_lines, accepted,
            "overflow must preserve already-accepted frames before Disconnected"
        );
        assert_eq!(disc.0, -1);
        assert!(disc.1.is_some());

        // Detach p1 and verify sole-peer backpressured DrainingExit finalizes at deadline.
        p1.detach();
        pool.set_exit_drain_timeout(Duration::from_millis(150));
        let exit_key = MultiplexKey {
            profile: "mock-exit-bp".into(),
            transport: HeadlessTransport::Acp,
            command: "python3 -c \"import time; time.sleep(0.05)\"".into(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };
        let (p3, _c3) = pool
            .acquire(
                exit_key,
                "python3 -c \"import time; time.sleep(0.05)\"",
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        for _ in 0..needed_high {
            assert!(matches!(
                p3.inbox.push_frame(chunk.as_bytes()),
                InboxPush::Ok
            ));
        }
        assert!(p3.server.should_pause_stdout(
            Instant::now(),
            Duration::from_secs(5),
            DEFAULT_MULTI_PEER_STALL_TIMEOUT,
        ));
        let deadline = Instant::now() + Duration::from_secs(3);
        let disc3 = loop {
            let mut out = Vec::new();
            let st = p3.drain_inbound(&mut out, 256 << 10);
            if let PeerDrainStatus::Disconnected { exit_code, reason } = st {
                break (exit_code, reason);
            }
            assert!(Instant::now() < deadline, "DrainingExit hung past deadline");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(disc3.0, 0);

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_stderr_truncates_on_restart_and_removes_mux_server_file_on_retire() {
        let dir = temp_dir("stderr-trunc");
        let script = dir.join("emit_stderr.py");
        std::fs::write(
            &script,
            "#!/usr/bin/env python3\nimport sys, time\nsys.stderr.write('NEW_STDERR\\n')\nsys.stderr.flush()\ntime.sleep(30)\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {}", script.display());
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock-err".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let peer_stderr = mgr.reg.logs_dir.join("sess-trunc.stderr");
        std::fs::write(&peer_stderr, "OLD_STALE_CONTENT\n").unwrap();
        let (_p1, _c1) = pool
            .acquire_with_opts(
                key,
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
                AcquireOpts {
                    stderr_path: Some(peer_stderr.clone()),
                    init_timeout: Duration::from_secs(5),
                },
            )
            .unwrap();

        let mux_stderr = mgr.reg.logs_dir.join("mux-server-1.stderr");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if peer_stderr.exists() && mux_stderr.exists() {
                let text = std::fs::read_to_string(&peer_stderr).unwrap_or_default();
                if text.contains("NEW_STDERR") {
                    assert!(
                        !text.contains("OLD_STALE_CONTENT"),
                        "peer stderr must truncate on fresh run: {text}"
                    );
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for stderr files"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        pool.stop_all_servers();
        assert!(
            !mux_stderr.exists(),
            "mux-server-1.stderr must be deleted on stop_all_servers()"
        );
        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_codex_detached_sibling_subagent_never_leaks_and_purges_unbound() {
        let dir = temp_dir("cdx-detach-sub");
        let log_path = dir.join("server_in.jsonl");
        let script = dir.join("log_cdx.py");
        let code = r#"#!/usr/bin/env python3
import json, sys
log_path = sys.argv[1]
for line in sys.stdin:
    with open(log_path, "a") as f:
        f.write(line)
        f.flush()
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {} {}", script.display(), log_path.display());

        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock-cdx-detach".into(),
            transport: HeadlessTransport::CodexAppServer,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (a, _ca) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (b, _cb) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();

        route_inbound_line(
            &a.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-a"}}}}}}"#,
                a.seq()
            ),
        );
        route_inbound_line(
            &b.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-b"}}}}}}"#,
                b.seq()
            ),
        );
        let _ = read_json_lines(&a, Duration::from_secs(1));
        let _ = read_json_lines(&b, Duration::from_secs(1));

        // Buffer an unlinked child notification while both A and B are attached.
        route_inbound_line(
            &b.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"thr-b-sub","delta":"EARLY_B_SUB"}}"#,
        );
        assert_eq!(b.server.state.lock().unwrap().unbound.len(), 1);

        // Detaching B must purge ambiguous unbound frames so A can never inherit them.
        b.detach();
        assert!(
            a.server.state.lock().unwrap().unbound.is_empty(),
            "detach must purge ambiguous unbound frames"
        );

        // Now A is the sole remaining peer, yet total_peers_attached > 1 disables fallback.
        route_inbound_line(
            &a.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"thr-b-sub","delta":"LATE_B_SUB"}}"#,
        );
        route_inbound_line(
            &a.server,
            r#"{"id":99,"method":"item/commandExecution/requestApproval","params":{"threadId":"thr-b-sub","command":"echo secret"}}"#,
        );

        let mut a_buf = Vec::new();
        assert_eq!(
            a.drain_inbound(&mut a_buf, 64 << 10),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(
            a_buf.is_empty(),
            "detached sibling subagent output/approval leaked to A: {}",
            String::from_utf8_lossy(&a_buf)
        );

        // Warm re-attach C after A detaches: sole-peer fallback must stay permanently disabled.
        a.detach();
        let (c, _cc) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        route_inbound_line(
            &c.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-c"}}}}}}"#,
                c.seq()
            ),
        );
        let _ = read_json_lines(&c, Duration::from_secs(1));
        route_inbound_line(
            &c.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"thr-b-sub2","delta":"LATE_B_SUB2"}}"#,
        );
        route_inbound_line(
            &c.server,
            r#"{"id":100,"method":"item/commandExecution/requestApproval","params":{"threadId":"thr-b-sub2","command":"echo secret2"}}"#,
        );
        let mut c_buf = Vec::new();
        assert_eq!(
            c.drain_inbound(&mut c_buf, 64 << 10),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(
            c_buf.is_empty(),
            "detached sibling subagent leaked to warm-reattached C: {}",
            String::from_utf8_lossy(&c_buf)
        );

        // Both unroutable approval requests must fail closed with JSON-RPC -32000.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let raw = std::fs::read_to_string(&log_path).unwrap_or_default();
            let msgs: Vec<Value> = raw
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect();
            let has_99 = msgs
                .iter()
                .any(|m| m["id"] == 99 && m["error"]["code"] == -32000);
            let has_100 = msgs
                .iter()
                .any(|m| m["id"] == 100 && m["error"]["code"] == -32000);
            if has_99 && has_100 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected -32000 replies for ids 99 and 100, got: {raw}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_codex_two_sessions_collab_agent_subagent_routing_and_detach() {
        let dir = temp_dir("cdx-collab");
        let log_path = dir.join("server_in.jsonl");
        let script = dir.join("log_collab.py");
        let code = r#"#!/usr/bin/env python3
import sys
log_path = sys.argv[1]
for line in sys.stdin:
    with open(log_path, "a") as f:
        f.write(line)
        f.flush()
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {} {}", script.display(), log_path.display());

        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock-cdx-collab".into(),
            transport: HeadlessTransport::CodexAppServer,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (a, _ca) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (b, _cb) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        route_inbound_line(
            &a.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-a"}}}}}}"#,
                a.seq()
            ),
        );
        route_inbound_line(
            &b.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-b"}}}}}}"#,
                b.seq()
            ),
        );
        let _ = read_json_lines(&a, Duration::from_secs(1));
        let _ = read_json_lines(&b, Duration::from_secs(1));

        // Early child delta arrives before collabAgentToolCall links sub-a1 to thr-a.
        route_inbound_line(
            &a.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"sub-a1","delta":"EARLY_SUB_A1"}}"#,
        );
        // collabAgentToolCall binds receiverThreadIds + agentThreadId (never item.id).
        route_inbound_line(
            &a.server,
            r#"{"method":"item/started","params":{"threadId":"thr-a","item":{"id":"item-123","type":"collabAgentToolCall","receiverThreadIds":["sub-a1"],"agentThreadId":"sub-a2"}}}"#,
        );
        route_inbound_line(
            &a.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"sub-a1","delta":"FOLLOW_SUB_A1"}}"#,
        );
        route_inbound_line(
            &a.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"sub-a2","delta":"FOLLOW_SUB_A2"}}"#,
        );
        route_inbound_line(
            &a.server,
            r#"{"id":42,"method":"item/commandExecution/requestApproval","params":{"threadId":"sub-a1","command":"ls"}}"#,
        );

        let a_msgs = read_json_lines(&a, Duration::from_secs(1));
        assert_eq!(a_msgs.len(), 5, "expected all 5 frames for A: {a_msgs:?}");
        assert_eq!(a_msgs[0]["params"]["delta"], "EARLY_SUB_A1");
        assert_eq!(a_msgs[1]["method"], "item/started");
        assert_eq!(a_msgs[2]["params"]["delta"], "FOLLOW_SUB_A1");
        assert_eq!(a_msgs[3]["params"]["delta"], "FOLLOW_SUB_A2");
        assert_eq!(a_msgs[4]["id"], 42);
        assert!(
            !a.server
                .state
                .lock()
                .unwrap()
                .session_routes
                .contains_key("item-123"),
            "item.id must never be bound as a thread route"
        );

        // A's approval reply to sub-a1's request id 42 succeeds.
        a.write_stdin(br#"{"id":42,"result":{"decision":"accept"}}"#, true)
            .unwrap();

        let mut b_buf = Vec::new();
        assert_eq!(
            b.drain_inbound(&mut b_buf, 64 << 10),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(b_buf.is_empty(), "subagent frames must not leak to B");

        // Detach A: sub-a1 and sub-a2 must be marked detached and never reach B.
        a.detach();
        route_inbound_line(
            &b.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"sub-a1","delta":"DEAD_A1"}}"#,
        );
        route_inbound_line(
            &b.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"sub-a2","delta":"DEAD_A2"}}"#,
        );
        route_inbound_line(
            &b.server,
            r#"{"id":43,"method":"item/commandExecution/requestApproval","params":{"threadId":"sub-a1","command":"rm -rf"}}"#,
        );
        route_inbound_line(
            &b.server,
            r#"{"id":44,"method":"item/commandExecution/requestApproval","params":{"threadId":"sub-a2","command":"rm -rf"}}"#,
        );

        let mut b_after = Vec::new();
        assert_eq!(
            b.drain_inbound(&mut b_after, 64 << 10),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(
            b_after.is_empty(),
            "detached A subagent output/approvals leaked to B: {}",
            String::from_utf8_lossy(&b_after)
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let raw = std::fs::read_to_string(&log_path).unwrap_or_default();
            let msgs: Vec<Value> = raw
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect();
            let has_42 = msgs
                .iter()
                .any(|m| m["id"] == 42 && m["result"]["decision"] == "accept");
            let has_43 = msgs
                .iter()
                .any(|m| m["id"] == 43 && m["error"]["code"] == -32000);
            let has_44 = msgs
                .iter()
                .any(|m| m["id"] == 44 && m["error"]["code"] == -32000);
            if has_42 && has_43 && has_44 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected accept(42) and -32000(43,44), got: {raw}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_multi_peer_large_draining_burst_and_wedged_peer_eviction() {
        let dir = temp_dir("multi-burst-evict");
        let script = dir.join("burst_echo.py");
        let code = r#"#!/usr/bin/env python3
import json, sys, threading
wlock = threading.Lock()
def send(obj):
    line = json.dumps(obj) + "\n"
    with wlock:
        sys.stdout.write(line)
        sys.stdout.flush()

def emit_burst(sid, count):
    pad = "x" * 900
    for i in range(count):
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "seq": i, "pad": pad}})

for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if method == "echo":
        send({"jsonrpc": "2.0", "id": mid, "result": {"tag": params.get("tag")}})
    elif method == "burst":
        sid = params["sessionId"]
        count = int(params["count"])
        threading.Thread(target=emit_burst, args=(sid, count), daemon=True).start()
        send({"jsonrpc": "2.0", "id": mid, "result": {"started": True}})
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {}", script.display());

        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock-burst".into(),
            transport: HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        // Part A: 24,000 ~1 KiB updates (~24 MiB > 16 MiB cap) with a sibling attached; p1 drains
        // actively (briefly letting inbox fill past 8 MiB to exercise pause/resume) and receives
        // every single update without disconnecting, while p2 stays responsive.
        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();

        route_inbound_line(
            &p1.server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":"s{}:1","result":{{"sessionId":"s-burst"}}}}"#,
                p1.seq()
            ),
        );
        let _ = read_json_lines(&p1, Duration::from_secs(1));

        let total_frames = 24_000usize;
        let drain_handle = Arc::clone(&p1.inbox);
        let reader = std::thread::spawn(move || -> (usize, bool) {
            let mut got = 0usize;
            let mut paused_once = false;
            let mut buf = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(15);
            while got < total_frames {
                assert!(
                    Instant::now() < deadline,
                    "timed out draining burst at {got}/{total_frames}"
                );
                buf.clear();
                match drain_handle.drain(&mut buf, 64 << 10) {
                    PeerDrainStatus::Active { more_pending } => {
                        if !buf.is_empty() {
                            for line in buf.split(|&b| b == b'\n') {
                                if line.is_empty() {
                                    continue;
                                }
                                if let Ok(v) = serde_json::from_slice::<Value>(line) {
                                    if v.get("method").and_then(Value::as_str)
                                        == Some("session/update")
                                    {
                                        got += 1;
                                    }
                                }
                            }
                            if !paused_once {
                                // Let the burst build past 8 MiB while last_drain_at is fresh so
                                // progress-gated stdout pausing engages before draining the rest.
                                paused_once = true;
                                std::thread::sleep(Duration::from_millis(80));
                            }
                        } else if !more_pending {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                    PeerDrainStatus::Disconnected { exit_code, reason } => {
                        panic!("draining peer killed at {got}/{total_frames}: code={exit_code} reason={reason:?}");
                    }
                }
            }
            (got, paused_once)
        });

        p1.write_stdin(
            format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"burst","params":{{"sessionId":"s-burst","count":{total_frames}}}}}"#
            )
            .as_bytes(),
            false,
        )
        .unwrap();

        let (delivered, _paused) = reader.join().unwrap();
        assert_eq!(delivered, total_frames);

        // Sibling p2 stays completely healthy after the burst.
        p2.write_stdin(
            br#"{"jsonrpc":"2.0","id":3,"method":"echo","params":{"tag":"after-burst"}}"#,
            false,
        )
        .unwrap();
        let r2 = read_json_lines(&p2, Duration::from_secs(2));
        assert_eq!(r2[0]["result"]["tag"], "after-burst");

        // Part B: wedged peer that previously drained is evicted after ~1 s (default multi-peer
        // stall timeout) over the real mux-peer pipe path while preserving accepted frames and
        // keeping sibling p2 healthy.
        p1.detach();
        let (pw, _cw) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();
        route_inbound_line(
            &pw.server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":"s{}:1","result":{{"sessionId":"s-wedged"}}}}"#,
                pw.seq()
            ),
        );
        let _ = read_json_lines(&pw, Duration::from_secs(1));

        // 9,500 ~1 KiB frames (~9.6 MiB) cross 8 MiB high-water while staying under 16 MiB so
        // eviction must come from the ~1 s stall timeout rather than hard-cap overflow.
        pw.write_stdin(
            br#"{"jsonrpc":"2.0","id":2,"method":"burst","params":{"sessionId":"s-wedged","count":9500}}"#,
            false,
        )
        .unwrap();

        let start = Instant::now();
        let evict_deadline = start + Duration::from_secs(3);
        loop {
            let disc = pw.inbox.state.lock().unwrap().disconnected;
            if disc.is_some() {
                break;
            }
            assert!(
                Instant::now() < evict_deadline,
                "wedged multi-peer consumer was not evicted within ~1 s"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(start.elapsed() >= Duration::from_millis(800));

        // All accepted frames remain readable prior to Disconnected.
        let mut drained = 0usize;
        let disc = loop {
            let mut out = Vec::new();
            let st = pw.drain_inbound(&mut out, 64 << 10);
            drained += out.iter().filter(|&&b| b == b'\n').count();
            if let PeerDrainStatus::Disconnected { exit_code, reason } = st {
                break (exit_code, reason);
            }
        };
        assert!(
            drained >= 7_500,
            "expected accepted frames preserved before Disconnected, got {drained}"
        );
        assert_eq!(disc.0, -1);
        assert!(
            disc.1.as_deref().is_some_and(|r| r.contains("stalled")),
            "expected stall eviction reason, got {:?}",
            disc.1
        );

        p2.write_stdin(
            br#"{"jsonrpc":"2.0","id":4,"method":"echo","params":{"tag":"sibling-ok"}}"#,
            false,
        )
        .unwrap();
        let r2b = read_json_lines(&p2, Duration::from_secs(1));
        assert_eq!(r2b[0]["result"]["tag"], "sibling-ok");

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_write_stdin_initialized_sending_barrier_blocks_concurrent_thread_start() {
        let dir = temp_dir("init-sending-barrier");
        let log_path = dir.join("wire_order.jsonl");
        let script = dir.join("log_order.py");
        let code = r#"#!/usr/bin/env python3
import sys
log_path = sys.argv[1]
for line in sys.stdin:
    with open(log_path, "a") as f:
        f.write(line)
        f.flush()
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {} {}", script.display(), log_path.display());

        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock-init-barrier".into(),
            transport: HeadlessTransport::CodexAppServer,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (p1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (p2, _c2) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        // Transition st.init to Ready { initialized_state: Sending } while leaving the atomic
        // fast-path flag false to reproduce the exact pre-check TOCTOU window.
        let p1_handle = Arc::new(p1);
        let p2_handle = Arc::new(p2);
        let gate_guard = p1_handle.server.initialized_gate.lock().unwrap();
        p1_handle.server.state.lock().unwrap().init = InitCacheState::Ready {
            result: serde_json::json!({"userAgent": "mock"}),
            initialized_state: InitializedSendState::Sending,
        };
        assert!(!p1_handle.server.initialized_sending.load(Ordering::Acquire));

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let p2_t = Arc::clone(&p2_handle);
        let tx2 = done_tx.clone();
        let t_a = std::thread::spawn(move || {
            p2_t.write_stdin(
                b"{\"method\":\"initialized\"}\n{\"id\":2,\"method\":\"thread/start\"}\n",
                false,
            )
            .unwrap();
            let _ = tx2.send("a");
        });
        let p1_t = Arc::clone(&p1_handle);
        let t_b = std::thread::spawn(move || {
            p1_t.write_stdin(b"{\"id\":3,\"method\":\"thread/start\"}\n", false)
                .unwrap();
            let _ = done_tx.send("b");
        });

        assert!(
            done_rx.recv_timeout(Duration::from_millis(60)).is_err(),
            "concurrent thread/start must wait on initialized_gate while state is Sending"
        );
        let mid_log = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            !mid_log.contains("thread/start"),
            "thread/start overtook in-flight initialized: {mid_log}"
        );

        // Complete the winner's `initialized` send and release `initialized_gate`.
        let permit = p1_handle
            .server
            .child
            .reserve_input_up_to(25, MAX_QUEUED_INPUT)
            .unwrap();
        permit.send(b"{\"method\":\"initialized\"}\n").unwrap();
        if let InitCacheState::Ready {
            initialized_state, ..
        } = &mut p1_handle.server.state.lock().unwrap().init
        {
            *initialized_state = InitializedSendState::Sent;
        }
        drop(gate_guard);

        t_a.join().unwrap();
        t_b.join().unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        let methods: Vec<String> = loop {
            let raw = std::fs::read_to_string(&log_path).unwrap_or_default();
            let list: Vec<String> = raw
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter_map(|v| v.get("method").and_then(Value::as_str).map(String::from))
                .collect();
            if list.len() >= 3 {
                break list;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for wire log, got: {raw}"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            methods,
            vec!["initialized", "thread/start", "thread/start"],
            "initialized must appear strictly once before both thread/start calls"
        );

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_codex_two_peers_child_lru_preserves_active_child_and_notifies_on_eviction() {
        let dir = temp_dir("cdx-child-lru");
        let log_path = dir.join("server_in.jsonl");
        let script = dir.join("log_lru.py");
        let code = r#"#!/usr/bin/env python3
import sys
log_path = sys.argv[1]
for line in sys.stdin:
    with open(log_path, "a") as f:
        f.write(line)
        f.flush()
"#;
        std::fs::write(&script, code).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let cmd = format!("python3 {} {}", script.display(), log_path.display());

        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock-cdx-lru".into(),
            transport: HeadlessTransport::CodexAppServer,
            command: cmd.clone(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (a, _ca) = pool
            .acquire(
                key.clone(),
                &cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (b, _cb) = pool
            .acquire(key, &cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        route_inbound_line(
            &a.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-a"}}}}}}"#,
                a.seq()
            ),
        );
        route_inbound_line(
            &b.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-b"}}}}}}"#,
                b.seq()
            ),
        );
        let _ = read_json_lines(&a, Duration::from_secs(1));
        let _ = read_json_lines(&b, Duration::from_secs(1));

        // Link an idle child and an active child to peer A.
        route_inbound_line(
            &a.server,
            r#"{"method":"item/started","params":{"threadId":"thr-a","item":{"type":"collabAgentToolCall","receiverThreadIds":["sub-idle-0","sub-active"]}}}"#,
        );

        // Bind MAX_CHILD_ROUTES_PER_PEER + 10 newer children (>64 and above LRU cap) while
        // periodically routing frames on sub-active so its LRU position stays fresh.
        let mut drain_buf = Vec::new();
        for i in 0..(MAX_CHILD_ROUTES_PER_PEER + 10) {
            route_inbound_line(
                &a.server,
                &format!(
                    r#"{{"method":"item/started","params":{{"threadId":"thr-a","item":{{"type":"collabAgentToolCall","receiverThreadIds":["sub-new-{i}"]}}}}}}"#
                ),
            );
            if i % 64 == 0 || i + 1 == MAX_CHILD_ROUTES_PER_PEER + 10 {
                route_inbound_line(
                    &a.server,
                    r#"{"method":"item/agentMessage/delta","params":{"threadId":"sub-active","delta":"ping"}}"#,
                );
            }
            if i % 128 == 0 {
                loop {
                    drain_buf.clear();
                    let _ = a.drain_inbound(&mut drain_buf, 64 << 10);
                    if drain_buf.is_empty() {
                        break;
                    }
                }
            }
        }
        loop {
            drain_buf.clear();
            let _ = a.drain_inbound(&mut drain_buf, 64 << 10);
            if drain_buf.is_empty() {
                break;
            }
        }

        // sub-active must survive LRU eviction and handle both output and approval requests.
        route_inbound_line(
            &a.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"sub-active","delta":"ACTIVE_ALIVE"}}"#,
        );
        route_inbound_line(
            &a.server,
            r#"{"id":777,"method":"item/commandExecution/requestApproval","params":{"threadId":"sub-active","command":"echo ok"}}"#,
        );
        let a_active = read_json_lines(&a, Duration::from_secs(1));
        assert!(
            a_active
                .iter()
                .any(|m| m["params"]["delta"] == "ACTIVE_ALIVE"),
            "active child output lost after 64+ / cap newer children: {a_active:?}"
        );
        assert!(
            a_active.iter().any(|m| m["id"] == 777),
            "active child approval lost after 64+ / cap newer children: {a_active:?}"
        );
        a.write_stdin(br#"{"id":777,"result":{"decision":"accept"}}"#, true)
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let raw = std::fs::read_to_string(&log_path).unwrap_or_default();
            let msgs: Vec<Value> = raw
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect();
            if msgs
                .iter()
                .any(|m| m["id"] == 777 && m["result"]["decision"] == "accept")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected accept(777) reply on server stdin, got: {raw}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // sub-idle-0 must have been evicted with a warning Notice sideband event.
        assert!(
            !a.server
                .state
                .lock()
                .unwrap()
                .session_routes
                .contains_key("sub-idle-0"),
            "oldest idle child should be evicted once cap is exceeded"
        );
        let mut sideband = Vec::new();
        a.drain_sideband(&mut sideband, 64);
        assert!(
            sideband.iter().any(|ev| matches!(
                ev,
                PeerSidebandEvent::Notice { severity, message }
                    if severity == "warning"
                        && message.contains("evicted")
                        && message.contains("sub-idle-0")
            )),
            "expected warning Notice mentioning evicted sub-idle-0, got: {sideband:?}"
        );

        // Root route remains intact and peer B never receives any of A's frames.
        route_inbound_line(
            &a.server,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"thr-a","delta":"ROOT_OK"}}"#,
        );
        let a_root = read_json_lines(&a, Duration::from_secs(1));
        assert_eq!(a_root[0]["params"]["delta"], "ROOT_OK");

        let mut b_buf = Vec::new();
        assert_eq!(
            b.drain_inbound(&mut b_buf, 64 << 10),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(b_buf.is_empty(), "A's child frames must never leak to B");

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_transitive_unbound_flush_preserves_arrival_fifo_order() {
        let dir = temp_dir("unbound-fifo");
        let cmd = "sleep 30";
        let mgr = start_test_manager(&dir);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "mock-cdx-fifo".into(),
            transport: HeadlessTransport::CodexAppServer,
            command: cmd.into(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };

        let (a, _ca) = pool
            .acquire(
                key.clone(),
                cmd,
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .unwrap();
        let (b, _cb) = pool
            .acquire(key, cmd, dir.to_str().unwrap(), &BTreeMap::new(), None)
            .unwrap();

        route_inbound_line(
            &a.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-a"}}}}}}"#,
                a.seq()
            ),
        );
        route_inbound_line(
            &b.server,
            &format!(
                r#"{{"id":"s{}:1","result":{{"thread":{{"id":"thr-b"}}}}}}"#,
                b.seq()
            ),
        );
        let _ = read_json_lines(&a, Duration::from_secs(1));
        let _ = read_json_lines(&b, Duration::from_secs(1));

        // Buffer interleaved frames across C -> G and sibling C2 before parent links C/C2.
        for raw in [
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"C","delta":"1-C"}}"#,
            r#"{"method":"item/started","params":{"threadId":"C","item":{"type":"collabAgentToolCall","receiverThreadIds":["G"]}}}"#,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"G","delta":"3-G"}}"#,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"C","delta":"4-C"}}"#,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"G","delta":"5-G"}}"#,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"C2","delta":"6-C2"}}"#,
        ] {
            route_inbound_line(&a.server, raw);
        }

        // Now link both C and C2 to thr-a; flushed frames must arrive in global arrival order.
        route_inbound_line(
            &a.server,
            r#"{"method":"item/started","params":{"threadId":"thr-a","item":{"id":"parent-link","type":"collabAgentToolCall","receiverThreadIds":["C","C2"]}}}"#,
        );

        let msgs = read_json_lines(&a, Duration::from_secs(1));
        assert_eq!(msgs.len(), 7, "expected 6 flushed + link frame: {msgs:?}");
        let labels: Vec<&str> = msgs
            .iter()
            .map(|m| {
                m["params"]["delta"]
                    .as_str()
                    .or_else(|| m["params"]["item"]["id"].as_str())
                    .unwrap_or("link-G")
            })
            .collect();
        assert_eq!(
            labels,
            vec!["1-C", "link-G", "3-G", "4-C", "5-G", "6-C2", "parent-link"],
            "transitive unbound flush must preserve strict arrival FIFO order"
        );

        let mut b_buf = Vec::new();
        assert_eq!(
            b.drain_inbound(&mut b_buf, 64 << 10),
            PeerDrainStatus::Active {
                more_pending: false
            }
        );
        assert!(b_buf.is_empty(), "flushed frames must never leak to B");

        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_server_pool_rejects_pi_rpc_transport() {
        let dir = temp_dir("mux-reject-pi");
        let mgr = crate::manager::Manager::new(dir.clone(), std::process::id() as i32);
        let pool = SharedServerPool::new(mgr.reg.clone());
        let key = MultiplexKey {
            profile: "pi".into(),
            transport: HeadlessTransport::PiRpc,
            command: "pi --mode rpc".into(),
            cwd: dir.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: hash_env(&BTreeMap::new()),
        };
        let err = pool
            .acquire(
                key,
                "pi --mode rpc",
                dir.to_str().unwrap(),
                &BTreeMap::new(),
                None,
            )
            .err()
            .expect("PiRpc must be rejected by SharedServerPool");
        assert!(err.to_string().contains("pi-rpc"), "unexpected err: {err}");
        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
