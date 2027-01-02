//! Single-owner shard runtime and priority-separated [`DriverMailbox`] for ACP/RPC sessions.
//!
//! Each [`SessionDriver`] is owned exclusively by its assigned `out-mux-<k>` shard thread
//! (zero driver `Mutex`, `lock_order.rs` untouched). External callers enqueue signals through
//! [`DriverMailbox`], which separates `shutdown` / `pending_tick_ms` (coalesced atomics),
//! `host_replies` (capped at [`MAX_INFLIGHT_HOST_CALLS`]), and `commands` (capped at
//! [`MAX_PENDING_COMMANDS`]), so user command bursts can never starve host replies or shutdown.
//!
//! Hot-path commits coalesce adjacent deltas via [`DeltaCoalescer`], stamp a single `ts_ms` per
//! burst, evaluate allowlist-first [`PermissionPolicy`], track cost against `max_usd` via
//! [`PricingCatalog`] + [`UsageAggregator`], run TDD-safe [`LoopDetector`], append to
//! `session.log` under a single lock (`log.flush()` only on semantic boundaries), apply events
//! directly to `Feed::apply_event` (zero double JSON parse), broadcast once to `Hub`, and mark
//! [`TurnRecoveryState`] dirty for coalesced off-shard persistence on `registry-persist`
//! (zero `atomic_write`/`fsync` on `out-mux-<k>`).

use crate::channel::{PeerSidebandEvent, SessionChannel};
use crate::fs_workers::{BlobSpillJob, FsCallbackJob, FsPathPolicy, FsWorkers, WireFlushJob};
use crate::lock_order::{self, Ranked};
use crate::manager::AssignLocks;
use crate::registry::{Registry, Session, FEED_ITEMS};
use crate::turn::{Asker, Event};
use protoagent_core::acp::TurnRecoveryState;
use protoagent_core::driver::common::{DeltaCoalescer, TurnFingerprinter};
use protoagent_core::driver::guard::{LoopDetector, LoopVerdict};
use protoagent_core::driver::{
    DriverAction, DriverCommand, HostCall, HostCallResult, HostReply, SessionDriver, SpillId,
    StartContext, TurnSignal, MAX_TURN_FINGERPRINTS,
};
use protoagent_core::policy::{PermissionPolicy, PolicyContext, PolicyVerdict};
use protoagent_core::pricing::{PricingCatalog, UsageAggregator};
use protoagent_protocol::events::{
    CanonicalEnvelope, CanonicalEvent, SessionCapabilities, TokenUsage, TurnErrorKind,
};
use protoagent_protocol::{PermissionDecision, SessionControl};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum queued host replies (`fs`, `terminal`) in [`DriverMailbox`].
pub const MAX_INFLIGHT_HOST_CALLS: usize = 32;
/// Maximum queued async `terminal/create` completions in [`DriverMailbox`].
pub const MAX_INFLIGHT_TERMINAL_CREATES: usize =
    crate::host_callbacks::MAX_TERMINALS_PER_SESSION * 2;
/// Maximum queued control/RPC replies (and deferred writes behind them) on `out-mux-<k>`.
pub const MAX_PENDING_CONTROL_WRITES: usize = 64;
/// Maximum buffered bytes across [`MAX_PENDING_CONTROL_WRITES`] (36 MiB: fits 8 full 4 MiB
/// `terminal/output` replies plus envelope/control headroom without dropping healthy sessions).
pub const MAX_PENDING_CONTROL_WRITE_BYTES: usize = crate::host_callbacks::MAX_TERMINALS_PER_SESSION
    * crate::host_callbacks::MAX_TERMINAL_OUTPUT_BYTES
    + (4 << 20);
/// Maximum queued blob spill replies in [`DriverMailbox`] (isolated from `fs` replies).
pub const MAX_INFLIGHT_BLOB_REPLIES: usize = MAX_CONCURRENT_SPILLS * 2;
/// Maximum concurrent in-flight `fs/*` callbacks per session.
pub const MAX_CONCURRENT_FS_CALLS: usize = 16;
/// Maximum queued user commands in [`DriverMailbox`]; the only queue that returns `ERR_BUSY`.
pub const MAX_PENDING_COMMANDS: usize = 16;
/// Maximum buffered `EmitFeed` events held per session while blob spills are in flight.
pub const MAX_PENDING_SPILL_EVENTS: usize = 256;
/// Maximum estimated RAM held by one session's pending spill FIFO (4 MiB).
pub const MAX_PENDING_SPILL_BYTES: usize = 4 << 20;
/// Maximum concurrent in-flight blob spills per session.
pub const MAX_CONCURRENT_SPILLS: usize = 8;
/// Maximum raw/redacted bytes retained in RAM per session [`WireRing`] (256 KiB).
pub const WIRE_RING_MAX_BYTES: usize = 256 << 10;
/// Estimated per-entry heap overhead charged to [`WireRing`] so tiny frames cannot amplify RAM.
const WIRE_FRAME_OVERHEAD_BYTES: usize = std::mem::size_of::<WireFrame>() + 32;
/// Maximum persisted size of `{name}.wire.jsonl` on disk (2 MiB).
pub const WIRE_DISK_MAX_BYTES: u64 = 2 << 20;
/// Upper bound on tracked in-flight tool metadata entries for `LoopDetector` correlation.
const MAX_TRACKED_TOOLS: usize = 64;
/// Upper bound on re-entrant guard action passes per shard step.
const MAX_REENTRANT_PASSES: usize = 8;
/// Upper bound on the wire-ring stdout line accumulator.
const WIRE_LINE_ACCUM_CAP: usize = 256 << 10;

const SECRET_KEYS: [&[u8]; 17] = [
    b"authenticate",
    b"token",
    b"secret",
    b"api_key",
    b"apikey",
    b"authorization",
    b"bearer",
    b"cookie",
    b"answers",
    b"password",
    b"passwd",
    b"private_key",
    b"private key",
    b"credential",
    b"auth_",
    b"_auth",
    b"x-auth",
];

fn contains_ascii_ci(buf: &[u8], needle: &[u8]) -> bool {
    let nlen = needle.len();
    buf.len() >= nlen && buf.windows(nlen).any(|w| w.eq_ignore_ascii_case(needle))
}

/// Zero-allocation ASCII case-insensitive byte-window scan for auth/secret keys.
pub fn contains_secret_key_ascii(buf: &[u8]) -> bool {
    SECRET_KEYS.iter().any(|key| contains_ascii_ci(buf, key))
}

fn should_redact_wire_frame(buf: &[u8]) -> bool {
    contains_secret_key_ascii(buf)
        || contains_ascii_ci(buf, b"auth")
        || contains_ascii_ci(buf, b"extension_ui_response")
        || contains_ascii_ci(buf, b"extension_ui_request")
}

fn contains_bearer_ascii(buf: &[u8]) -> bool {
    contains_ascii_ci(buf, b"bearer ")
}

/// Direction of a frame recorded in [`WireRing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireDir {
    In,
    Out,
}

impl WireDir {
    fn as_str(self) -> &'static str {
        match self {
            WireDir::In => "in",
            WireDir::Out => "out",
        }
    }
}

/// One redacted wire frame stored in [`WireRing`].
#[derive(Debug, Clone)]
pub struct WireFrame {
    pub seq: u64,
    pub ts_ms: u64,
    pub dir: WireDir,
    pub payload: Vec<u8>,
}

/// Per-session bounded ring buffer (`256 KiB` RAM) storing raw non-secret frames with zero JSON
/// parsing and redacting any frame matching [`contains_secret_key_ascii`] before insertion.
#[derive(Debug)]
pub struct WireRing {
    frames: VecDeque<WireFrame>,
    total_bytes: usize,
    max_bytes: usize,
    disk_max_bytes: u64,
    next_seq: u64,
    last_flushed_seq: u64,
}

impl Default for WireRing {
    fn default() -> Self {
        Self::new(WIRE_RING_MAX_BYTES, WIRE_DISK_MAX_BYTES)
    }
}

impl WireRing {
    pub fn new(max_bytes: usize, disk_max_bytes: u64) -> Self {
        Self {
            frames: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
            disk_max_bytes,
            next_seq: 1,
            last_flushed_seq: 0,
        }
    }

    /// Total payload bytes currently retained in RAM.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Number of frames currently retained in RAM.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn frames(&self) -> &VecDeque<WireFrame> {
        &self.frames
    }

    /// Records one wire frame, short-circuiting oversized frames before scanning or JSON parsing.
    pub fn push(&mut self, dir: WireDir, raw: &[u8], ts_ms: u64) {
        let trimmed = trim_trailing_crlf(raw);
        if trimmed.is_empty() {
            return;
        }
        let payload = if trimmed.len().saturating_add(WIRE_FRAME_OVERHEAD_BYTES) > self.max_bytes {
            // Skip cloning, scanning, and JSON parsing for frames larger than the ring cap.
            format!("[truncated frame: {} bytes]", trimmed.len()).into_bytes()
        } else {
            let candidate = if should_redact_wire_frame(trimmed) {
                redact_wire_frame(trimmed)
            } else {
                trimmed.to_vec()
            };
            if candidate.len().saturating_add(WIRE_FRAME_OVERHEAD_BYTES) > self.max_bytes {
                format!("[truncated frame: {} bytes]", candidate.len()).into_bytes()
            } else {
                candidate
            }
        };
        let entry_cost = payload.len().saturating_add(WIRE_FRAME_OVERHEAD_BYTES);
        while self.total_bytes.saturating_add(entry_cost) > self.max_bytes {
            let Some(old) = self.frames.pop_front() else {
                break;
            };
            let old_cost = old.payload.len().saturating_add(WIRE_FRAME_OVERHEAD_BYTES);
            self.total_bytes = self.total_bytes.saturating_sub(old_cost);
        }
        self.total_bytes = self.total_bytes.saturating_add(entry_cost);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.frames.push_back(WireFrame {
            seq,
            ts_ms,
            dir,
            payload,
        });
    }

    /// Configured on-disk cap in bytes.
    pub fn disk_max_bytes(&self) -> u64 {
        self.disk_max_bytes
    }

    /// Serializes unflushed redacted frames into an in-memory JSONL chunk without any fs I/O.
    /// Returns `None` when there are no unflushed frames.
    pub fn take_unflushed_chunk(&mut self) -> Option<Vec<u8>> {
        let mut chunk = Vec::new();
        let mut count = 0usize;
        let mut max_seq = self.last_flushed_seq;

        for frame in &self.frames {
            if frame.seq <= self.last_flushed_seq {
                continue;
            }
            let dir = frame.dir.as_str();
            let text = String::from_utf8_lossy(&frame.payload);
            let record = serde_json::json!({
                "ts_ms": frame.ts_ms,
                "dir": dir,
                "frame": text,
            });
            if serde_json::to_writer(&mut chunk, &record).is_ok() {
                chunk.push(b'\n');
                count += 1;
                max_seq = frame.seq;
            }
        }
        if count == 0 {
            return None;
        }
        self.last_flushed_seq = max_seq;
        Some(chunk)
    }

    /// Flushes unflushed redacted frames to `path` as JSONL, capping the file at
    /// `self.disk_max_bytes` (default `2 MiB`) by dropping oldest lines on a newline boundary.
    pub fn flush_to_disk(&mut self, path: &Path) -> std::io::Result<usize> {
        let Some(chunk) = self.take_unflushed_chunk() else {
            return Ok(0);
        };
        let count = chunk.iter().filter(|&&b| b == b'\n').count();
        write_wire_chunk_capped(path, &chunk, self.disk_max_bytes)?;
        Ok(count)
    }
}

/// Appends or compacts a serialized JSONL wire chunk at `path`, keeping at most `disk_max_bytes`
/// on a newline boundary. Executed on `"blob-io"` in production (never on `out-mux-<k>`).
pub fn write_wire_chunk_capped(
    path: &Path,
    chunk: &[u8],
    disk_max_bytes: u64,
) -> std::io::Result<()> {
    if chunk.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let existing_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if existing_len.saturating_add(chunk.len() as u64) <= disk_max_bytes {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        file.write_all(chunk)?;
        file.flush()?;
    } else {
        // Merge existing tail + new chunk, keeping at most `disk_max_bytes` on a line boundary.
        let mut combined = std::fs::read(path).unwrap_or_default();
        combined.extend_from_slice(chunk);
        let cap = disk_max_bytes as usize;
        let kept = if combined.len() > cap {
            let start = combined.len() - cap;
            let tail = &combined[start..];
            if let Some(pos) = tail.iter().position(|&b| b == b'\n') {
                &tail[pos + 1..]
            } else {
                tail
            }
        } else {
            &combined[..]
        };
        let tmp = path.with_extension(format!("wire.tmp.{}", std::process::id()));
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(kept)?;
        f.flush()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
    }
    Ok(())
}

fn trim_trailing_crlf(raw: &[u8]) -> &[u8] {
    let mut end = raw.len();
    while end > 0 && matches!(raw[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    &raw[..end]
}

fn redact_wire_frame(raw: &[u8]) -> Vec<u8> {
    if let Ok(mut val) = serde_json::from_slice::<Value>(raw) {
        redact_json_value(&mut val);
        if let Ok(bytes) = serde_json::to_vec(&val) {
            return bytes;
        }
    }
    // Non-JSON or malformed frame containing a secret key: never emit raw bytes.
    format!(
        "[REDACTED non-JSON frame containing secret key, {} bytes]",
        raw.len()
    )
    .into_bytes()
}

fn redact_json_value(val: &mut Value) {
    match val {
        Value::Object(map) => {
            let is_auth_method = map
                .get("method")
                .and_then(Value::as_str)
                .is_some_and(|m| m.eq_ignore_ascii_case("authenticate"));
            let is_extension_ui_response = map
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case("extension_ui_response"));
            let is_extension_ui_request = map
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case("extension_ui_request"));
            // Redact `{name|key: "<secret>", value: "..."}` env/header pair shapes.
            let secret_pair = map
                .get("name")
                .or_else(|| map.get("key"))
                .and_then(Value::as_str)
                .is_some_and(|n| {
                    contains_secret_key_ascii(n.as_bytes())
                        || contains_ascii_ci(n.as_bytes(), b"auth")
                });
            for (k, v) in map.iter_mut() {
                if is_auth_method && k == "method" {
                    continue;
                }
                if (is_auth_method && k == "params")
                    || (is_extension_ui_response && k == "value")
                    || (is_extension_ui_request && k == "prefill")
                    || (secret_pair && k == "value")
                    || contains_secret_key_ascii(k.as_bytes())
                    || k.eq_ignore_ascii_case("auth")
                {
                    *v = Value::String("[REDACTED]".into());
                } else {
                    redact_json_value(v);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                redact_json_value(item);
            }
        }
        Value::String(s)
            if contains_secret_key_ascii(s.as_bytes()) || contains_bearer_ascii(s.as_bytes()) =>
        {
            *s = "[REDACTED]".into();
        }
        _ => {}
    }
}

fn line_triggers_wire_flush(line: &[u8]) -> bool {
    if line.windows(6).any(|w| w == b"-32603" || w == b"-32700") {
        return true;
    }
    if line.first().is_some_and(|b| *b == b'{') {
        return serde_json::from_slice::<serde::de::IgnoredAny>(line).is_err();
    }
    false
}

fn estimate_event_bytes(scope_id: &Option<String>, ev: &CanonicalEvent) -> usize {
    let scope_len = scope_id.as_ref().map_or(0, String::len);
    let body = match ev {
        CanonicalEvent::TextDelta { message_id, text }
        | CanonicalEvent::ThoughtDelta { message_id, text } => {
            message_id.as_ref().map_or(0, String::len) + text.len()
        }
        CanonicalEvent::User { text, attachments } => {
            text.len()
                + attachments
                    .iter()
                    .map(|b| b.preview.len() + 96)
                    .sum::<usize>()
        }
        CanonicalEvent::ToolCall {
            id,
            kind,
            title,
            input,
            patch,
            ..
        } => {
            id.len()
                + kind.len()
                + title.len()
                + input.to_string().len()
                + patch.as_ref().map_or(0, String::len)
        }
        CanonicalEvent::ToolUpdate {
            id,
            output,
            status,
            patch,
            ..
        } => {
            id.len()
                + output.as_ref().map_or(0, String::len)
                + status.as_ref().map_or(0, String::len)
                + patch.as_ref().map_or(0, String::len)
        }
        CanonicalEvent::Notice { severity, message } => severity.len() + message.len(),
        CanonicalEvent::Ext {
            namespace,
            kind,
            payload,
        } => namespace.len() + kind.len() + payload.get().len(),
        _ => 256,
    };
    64usize.saturating_add(scope_len).saturating_add(body)
}

/// Error returned when a bounded [`DriverMailbox`] queue is full (mapped to `ERR_BUSY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("driver mailbox {queue} queue is full")]
pub struct DriverBusy {
    pub queue: &'static str,
}

/// Priority-separated mailbox connecting external callers to a shard-owned [`SessionDriver`].
///
/// Lock-protected queue of completed async `terminal/create` outcomes with a `closed` latch
/// so late `"fs-callbacks"` completions after shutdown/EOF drop immediately instead of leaking.
pub struct TerminalCreateQueue {
    pub queue: VecDeque<crate::host_callbacks::TerminalCreateOutcome>,
    pub closed: bool,
}

impl Default for TerminalCreateQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalCreateQueue {
    pub fn new() -> Self {
        Self {
            queue: VecDeque::with_capacity(MAX_INFLIGHT_TERMINAL_CREATES),
            closed: false,
        }
    }
}

/// Waiters notified when an explicit live wire flush completes on `"blob-io"`, with a `closed`
/// latch so callers arriving after `DriverRuntime::drop` return immediately instead of hanging.
#[derive(Default)]
struct FlushWireQueue {
    waiters: Vec<crossbeam_channel::Sender<std::io::Result<()>>>,
    closed: bool,
}

/// Lock order: `blob_replies`, `terminal_creates`, `host_replies`, `flush_wire_acks`, and
/// `commands` are `lock_order::LEAF` and are never nested.
pub struct DriverMailbox {
    /// Coalesced highest-priority shutdown signal (0 queue slots, never dropped).
    pub shutdown: AtomicBool,
    /// Coalesced latest monotonic/epoch timestamp in milliseconds (0 = none pending).
    pub pending_tick_ms: AtomicU64,
    /// Coalesced request to flush the live redacted wire ring off-shard (`protoagent doctor`).
    pub flush_wire: AtomicBool,
    /// Isolated bounded queue for `"blob-io"` replies so `fs-callbacks` cannot starve spills.
    pub blob_replies: Ranked<VecDeque<HostReply>, { lock_order::LEAF }>,
    /// Isolated bounded queue for async `terminal/create` completions from `"fs-callbacks"`.
    pub terminal_creates: Ranked<TerminalCreateQueue, { lock_order::LEAF }>,
    /// Bounded host callback replies (`MAX_INFLIGHT_HOST_CALLS = 32`).
    pub host_replies: Ranked<VecDeque<HostReply>, { lock_order::LEAF }>,
    /// Waiters notified when an explicit live wire flush completes on `"blob-io"`.
    flush_wire_acks: Ranked<FlushWireQueue, { lock_order::LEAF }>,
    /// Bounded user commands (`MAX_PENDING_COMMANDS = 16`); returns [`DriverBusy`] when full.
    pub commands: Ranked<VecDeque<DriverCommand>, { lock_order::LEAF }>,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Default for DriverMailbox {
    fn default() -> Self {
        Self::new()
    }
}

impl DriverMailbox {
    pub fn new() -> Self {
        Self {
            shutdown: AtomicBool::new(false),
            pending_tick_ms: AtomicU64::new(0),
            flush_wire: AtomicBool::new(false),
            blob_replies: Ranked::new(VecDeque::with_capacity(MAX_INFLIGHT_BLOB_REPLIES)),
            terminal_creates: Ranked::new(TerminalCreateQueue::new()),
            host_replies: Ranked::new(VecDeque::with_capacity(MAX_INFLIGHT_HOST_CALLS)),
            flush_wire_acks: Ranked::new(FlushWireQueue::default()),
            commands: Ranked::new(VecDeque::with_capacity(MAX_PENDING_COMMANDS)),
            wake: Mutex::new(None),
        }
    }

    /// Installs the owning shard's wake callback so enqueues poke `out-mux-<k>` immediately.
    pub fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self.wake.lock().unwrap() = Some(wake);
        // If anything was enqueued before registration completed, wake once right away.
        if self.has_pending() {
            self.wake();
        }
    }

    pub(crate) fn wake(&self) {
        let cb = self.wake.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    /// Returns `true` if any signal, reply, tick, or command is waiting to be drained.
    pub fn has_pending(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
            || self.pending_tick_ms.load(Ordering::Acquire) != 0
            || self.flush_wire.load(Ordering::Acquire)
            || !self.blob_replies.lock().unwrap().is_empty()
            || !self.terminal_creates.lock().unwrap().queue.is_empty()
            || !self.host_replies.lock().unwrap().is_empty()
            || !self.commands.lock().unwrap().is_empty()
    }

    /// Enqueues a completed async `terminal/create` outcome; returns `Err(outcome)` if closed or
    /// full so the caller drops any `SpawnedTerminal` outside mailbox locks.
    pub fn push_terminal_create(
        &self,
        outcome: crate::host_callbacks::TerminalCreateOutcome,
    ) -> Result<(), Box<crate::host_callbacks::TerminalCreateOutcome>> {
        {
            let mut st = self.terminal_creates.lock().unwrap();
            if st.closed || st.queue.len() >= MAX_INFLIGHT_TERMINAL_CREATES {
                return Err(Box::new(outcome));
            }
            st.queue.push_back(outcome);
        }
        self.wake();
        Ok(())
    }

    /// Drains all currently queued async `terminal/create` completions without closing the queue.
    pub fn drain_terminal_creates(&self) -> Vec<crate::host_callbacks::TerminalCreateOutcome> {
        self.terminal_creates
            .lock()
            .unwrap()
            .queue
            .drain(..)
            .collect()
    }

    /// Marks `terminal_creates` closed and drains all queued completions under the same lock so
    /// no late `"fs-callbacks"` push can be stranded after shutdown/EOF.
    pub fn close_and_drain_terminal_creates(
        &self,
    ) -> Vec<crate::host_callbacks::TerminalCreateOutcome> {
        let mut st = self.terminal_creates.lock().unwrap();
        st.closed = true;
        st.queue.drain(..).collect()
    }

    /// Requests graceful driver shutdown (coalesced atomic, never blocked by full `commands`).
    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.wake();
    }

    /// Requests an off-shard wire-ring flush and notifies `done` when finished.
    /// If the runtime has already closed this mailbox, resolves immediately with `Ok(())`.
    pub fn request_wire_flush_ack(&self, done: crossbeam_channel::Sender<std::io::Result<()>>) {
        {
            let mut q = self.flush_wire_acks.lock().unwrap();
            if q.closed {
                drop(q);
                let _ = done.send(Ok(()));
                return;
            }
            q.waiters.push(done);
            self.flush_wire.store(true, Ordering::Release);
        }
        self.wake();
    }

    #[cfg(test)]
    pub(crate) fn take_wire_flush_acks(
        &self,
    ) -> Vec<crossbeam_channel::Sender<std::io::Result<()>>> {
        self.drain_flush_wire_acks()
    }

    fn drain_flush_wire_acks(&self) -> Vec<crossbeam_channel::Sender<std::io::Result<()>>> {
        std::mem::take(&mut self.flush_wire_acks.lock().unwrap().waiters)
    }

    fn close_and_drain_flush_wire_acks(
        &self,
    ) -> Vec<crossbeam_channel::Sender<std::io::Result<()>>> {
        let mut q = self.flush_wire_acks.lock().unwrap();
        q.closed = true;
        self.flush_wire.store(false, Ordering::Release);
        std::mem::take(&mut q.waiters)
    }

    /// Schedules a timer tick at `now_ms` (coalesced atomic, never blocked by full `commands`).
    pub fn request_tick(&self, now_ms: u64) {
        self.pending_tick_ms.store(now_ms.max(1), Ordering::Release);
        self.wake();
    }

    /// Enqueues a blob reply into the isolated `blob_replies` queue (`MAX_INFLIGHT_BLOB_REPLIES`).
    pub fn push_blob_reply(&self, reply: HostReply) -> Result<(), DriverBusy> {
        {
            let mut q = self.blob_replies.lock().unwrap();
            if q.len() >= MAX_INFLIGHT_BLOB_REPLIES {
                return Err(DriverBusy {
                    queue: "blob_replies",
                });
            }
            q.push_back(reply);
        }
        self.wake();
        Ok(())
    }

    /// Enqueues a host reply into the reserved `host_replies` queue (`MAX_INFLIGHT_HOST_CALLS`).
    pub fn push_host_reply(&self, reply: HostReply) -> Result<(), DriverBusy> {
        {
            let mut q = self.host_replies.lock().unwrap();
            if q.len() >= MAX_INFLIGHT_HOST_CALLS {
                return Err(DriverBusy {
                    queue: "host_replies",
                });
            }
            q.push_back(reply);
        }
        self.wake();
        Ok(())
    }

    /// Enqueues a user command into the bounded `commands` queue (`MAX_PENDING_COMMANDS`).
    pub fn push_command(&self, cmd: DriverCommand) -> Result<(), DriverBusy> {
        {
            let mut q = self.commands.lock().unwrap();
            if q.len() >= MAX_PENDING_COMMANDS {
                return Err(DriverBusy { queue: "commands" });
            }
            q.push_back(cmd);
        }
        self.wake();
        Ok(())
    }
}

/// Returns current Unix epoch time in milliseconds.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Returns `true` for canonical events that flush `RotatingLog`'s page-cache buffer immediately.
pub fn is_semantic_boundary(event: &CanonicalEvent) -> bool {
    matches!(
        event,
        CanonicalEvent::Init { .. }
            | CanonicalEvent::PermissionRequest { .. }
            | CanonicalEvent::Compaction { .. }
            | CanonicalEvent::TurnEnd { .. }
            | CanonicalEvent::TurnReplace { .. }
            | CanonicalEvent::FeedReset { .. }
    )
}

#[derive(Debug, Clone)]
struct TrackedTool {
    kind: String,
    normalized_input: String,
}

/// Ordered entry in the per-session spill barrier FIFO.
///
/// Holds each in-flight `SpillBlob` at its exact original stream position alongside subsequent
/// `Feed` and `Turn` items so multi-spill reordering and premature `Turn` signals cannot happen.
enum PendingSpillItem {
    SpillBarrier {
        spill_id: SpillId,
        resolved: Option<Vec<(Option<String>, CanonicalEvent)>>,
    },
    Feed {
        scope_id: Option<String>,
        event: Box<CanonicalEvent>,
    },
    Turn(TurnSignal),
}

#[derive(Default)]
struct EvalOut {
    followup_cmds: Vec<DriverCommand>,
    prompt_events: Vec<String>,
    synthetic_events: Vec<(Option<String>, CanonicalEvent)>,
    recovery_dirty: bool,
    flush_log: bool,
    flush_wire: bool,
}

struct PendingStdinWrite {
    bytes: Vec<u8>,
    is_control_reply: bool,
}

/// Single-owner runtime wrapping a [`SessionDriver`] and its [`SessionChannel`] on `out-mux-<k>`.
pub struct DriverRuntime {
    driver: Box<dyn SessionDriver>,
    channel: SessionChannel,
    mailbox: Arc<DriverMailbox>,
    coalescer: DeltaCoalescer,
    policy_ctx: PolicyContext,
    pricing: PricingCatalog,
    usage_agg: UsageAggregator,
    loop_detector: LoopDetector,
    max_usd: Option<f64>,
    budget_exceeded: bool,
    loop_aborted: bool,
    model_name: String,
    capabilities: SessionCapabilities,
    recovery: TurnRecoveryState,
    tracked_tools: HashMap<String, TrackedTool>,
    tracked_order: VecDeque<String>,
    pending_turn_text: String,
    pending_turn_tools: Vec<String>,
    scratch: Vec<u8>,
    actions_buf: Vec<DriverAction>,
    coalesced_buf: Vec<(Option<String>, CanonicalEvent)>,
    fs_workers: Option<Arc<FsWorkers>>,
    fs_policy: Option<FsPathPolicy>,
    enable_terminal_callbacks: bool,
    terminals: Option<crate::host_callbacks::TerminalManager>,
    in_flight_fs_calls: usize,
    in_flight_spills: HashSet<SpillId>,
    pending_spill_fifo: VecDeque<PendingSpillItem>,
    pending_spill_bytes: usize,
    pending_stdin_writes: VecDeque<PendingStdinWrite>,
    pending_stdin_write_bytes: usize,
    pending_close_stdin: bool,
    control_drain_active: bool,
    wire_ring: WireRing,
    wire_log_path: Option<PathBuf>,
    wire_line_buf: Vec<u8>,
    wire_discard_line: bool,
    start_ctx: StartContext,
    started: bool,
    shutdown_done: bool,
    recovery_unflushed: bool,
}

impl Drop for DriverRuntime {
    fn drop(&mut self) {
        // Cancel TerminalManager first so workers stop before closing/draining `terminal_creates`.
        drop(self.terminals.take());
        let dropped = self.mailbox.close_and_drain_terminal_creates();
        drop(dropped);
        // Detach any multiplexed peer without affecting sibling sessions.
        self.channel.detach();
        for tx in self.mailbox.close_and_drain_flush_wire_acks() {
            let _ = tx.send(Ok(()));
        }
    }
}

/// Construction parameters for [`DriverRuntime`].
pub struct DriverRuntimeInit {
    pub driver: Box<dyn SessionDriver>,
    pub channel: SessionChannel,
    pub mailbox: Arc<DriverMailbox>,
    pub start_ctx: StartContext,
    pub policy_ctx: PolicyContext,
    pub pricing: PricingCatalog,
    pub max_usd: Option<f64>,
    pub model_name: String,
    pub fs_workers: Option<Arc<FsWorkers>>,
    pub fs_policy: Option<FsPathPolicy>,
    pub enable_terminal_callbacks: bool,
    pub sandbox_policy: Option<protoagent_sys::sandbox::SandboxPolicy>,
    pub wire_log_path: Option<PathBuf>,
}

impl DriverRuntime {
    pub fn new(init: DriverRuntimeInit) -> Self {
        let recovery = init.start_ctx.recovery.clone();
        let terminals = init
            .enable_terminal_callbacks
            .then(|| {
                init.fs_policy.as_ref().map(|fp| {
                    crate::host_callbacks::TerminalManager::new(
                        fp.clone(),
                        init.sandbox_policy.clone(),
                    )
                })
            })
            .flatten();
        Self {
            driver: init.driver,
            channel: init.channel,
            mailbox: init.mailbox,
            coalescer: DeltaCoalescer::default(),
            policy_ctx: init.policy_ctx,
            pricing: init.pricing,
            usage_agg: UsageAggregator::default(),
            loop_detector: LoopDetector::new(),
            max_usd: init.max_usd,
            budget_exceeded: false,
            loop_aborted: false,
            model_name: init.model_name,
            capabilities: SessionCapabilities::default(),
            recovery,
            tracked_tools: HashMap::new(),
            tracked_order: VecDeque::new(),
            pending_turn_text: String::new(),
            pending_turn_tools: Vec::new(),
            scratch: Vec::with_capacity(8 * 1024),
            actions_buf: Vec::new(),
            coalesced_buf: Vec::new(),
            fs_workers: init.fs_workers,
            fs_policy: init.fs_policy,
            enable_terminal_callbacks: init.enable_terminal_callbacks,
            terminals,
            in_flight_fs_calls: 0,
            in_flight_spills: HashSet::new(),
            pending_spill_fifo: VecDeque::new(),
            pending_spill_bytes: 0,
            pending_stdin_writes: VecDeque::new(),
            pending_stdin_write_bytes: 0,
            pending_close_stdin: false,
            control_drain_active: false,
            wire_ring: WireRing::default(),
            wire_log_path: init.wire_log_path,
            wire_line_buf: Vec::new(),
            wire_discard_line: false,
            start_ctx: init.start_ctx,
            started: false,
            shutdown_done: false,
            recovery_unflushed: false,
        }
    }

    fn mark_recovery_dirty(&mut self, session: &Arc<Session>, reg: &Registry, immediate: bool) {
        *session.turn_recovery.lock().unwrap() = self.recovery.clone();
        // Turn start (`in_progress_turn == true`) must hit disk immediately so a kill -9 mid-turn
        // triggers `TurnReplace` on `session/load`; only clean turn ends are debounced.
        if immediate || self.shutdown_done || self.recovery.in_progress_turn {
            self.recovery_unflushed = false;
            reg.persist();
        } else {
            self.recovery_unflushed = true;
            reg.persist_debounced();
        }
    }

    /// Flushes redacted [`WireRing`] frames to `self.wire_log_path` when configured.
    pub fn flush_wire_ring(&mut self) -> std::io::Result<usize> {
        let Some(path) = self.wire_log_path.as_deref() else {
            return Ok(0);
        };
        self.wire_ring.flush_to_disk(path)
    }

    /// Extracts `(wire_log_path, WireRing, fs_workers)` so a deferred exit reaper can flush
    /// off-shard on crash exit without blocking `out-mux-<k>`.
    pub(crate) fn take_wire_ring(&mut self) -> Option<(PathBuf, WireRing, Option<Arc<FsWorkers>>)> {
        let path = self.wire_log_path.take()?;
        let ring = std::mem::take(&mut self.wire_ring);
        Some((path, ring, self.fs_workers.clone()))
    }

    /// Submits any unflushed wire-ring bytes to `"blob-io"` (zero blocking fs I/O on shard).
    /// Falls back to inline write only when `fs_workers` is `None` (unit tests).
    fn submit_wire_flush(&mut self, acks: Vec<crossbeam_channel::Sender<std::io::Result<()>>>) {
        let Some(path) = self.wire_log_path.clone() else {
            for tx in acks {
                let _ = tx.send(Ok(()));
            }
            return;
        };
        let Some(chunk) = self.wire_ring.take_unflushed_chunk() else {
            for tx in acks {
                let _ = tx.send(Ok(()));
            }
            return;
        };
        let disk_max_bytes = self.wire_ring.disk_max_bytes();
        if let Some(workers) = self.fs_workers.as_ref() {
            let err_acks = acks.clone();
            if let Err(e) = workers.blob_io.try_submit_wire_flush(WireFlushJob {
                path,
                chunk,
                disk_max_bytes,
                done: acks,
            }) {
                dwarn!("daemon", "wire ring off-shard flush submit failed: {e}");
                for tx in err_acks {
                    let _ = tx.send(Err(std::io::Error::other(e.to_string())));
                }
            }
        } else {
            let res = write_wire_chunk_capped(&path, &chunk, disk_max_bytes);
            if let Err(ref e) = res {
                dwarn!("daemon", "wire ring flush failed: {e}");
            }
            for tx in acks {
                let err_res = res
                    .as_ref()
                    .map(|&()| ())
                    .map_err(|e| std::io::Error::new(e.kind(), e.to_string()));
                let _ = tx.send(err_res);
            }
        }
    }

    /// Records a process exit code, flushing [`WireRing`] to disk on non-zero crash exits.
    pub fn on_exit(&mut self, exit_code: i32) {
        if exit_code != 0 {
            if let Err(e) = self.flush_wire_ring() {
                dwarn!("daemon", "wire ring flush on exit {exit_code} failed: {e}");
            }
        }
    }

    #[cfg(test)]
    pub fn wire_ring(&self) -> &WireRing {
        &self.wire_ring
    }

    #[cfg(test)]
    pub fn pending_spill_len(&self) -> usize {
        self.pending_spill_fifo.len()
    }

    #[cfg(test)]
    pub fn in_flight_spill_len(&self) -> usize {
        self.in_flight_spills.len()
    }

    pub fn mailbox(&self) -> &Arc<DriverMailbox> {
        &self.mailbox
    }

    /// Installs the shard wake callback on a multiplexed peer channel (no-op for dedicated pipes).
    pub(crate) fn set_channel_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.channel.set_wake(wake);
    }

    /// Returns `true` when a multiplexed peer has buffered inbound frames or a disconnect event.
    pub(crate) fn has_pending_peer_inbound(&self) -> bool {
        self.channel.has_pending_inbound()
    }

    fn emit_sideband_events(
        &mut self,
        events: Vec<PeerSidebandEvent>,
        session: &Arc<Session>,
        reg: &Registry,
    ) {
        if events.is_empty() {
            return;
        }
        let ts_ms = now_unix_ms();
        let mut buf = Vec::new();
        let mut canonical = Vec::with_capacity(events.len());
        for ev in events {
            let ce = match ev {
                PeerSidebandEvent::Notice { severity, message } => {
                    CanonicalEvent::Notice { severity, message }
                }
                // `<name>.stderr` persistence runs strictly off-shard on `"stderr-mux"`.
                PeerSidebandEvent::Stderr { text } => CanonicalEvent::Stderr { text },
            };
            let env = CanonicalEnvelope {
                v: 1,
                proto: "acp".into(),
                ts_ms,
                scope_id: None,
                event: ce.clone(),
            };
            if serde_json::to_writer(&mut buf, &env).is_ok() {
                buf.push(b'\n');
            }
            canonical.push(ce);
        }
        {
            let mut log = session.log.lock().unwrap();
            log.append(&buf);
            log.flush();
            let mut feed = session.feed.lock().unwrap();
            if let Some(stream) = feed.as_mut() {
                for ce in &canonical {
                    protoagent_core::feed::acp::apply_event(&mut stream.feed, None, ce);
                }
                if stream.feed.items.len() > 2 * FEED_ITEMS {
                    stream.feed.keep_last(FEED_ITEMS);
                }
            }
            drop(feed);
            session.hub.broadcast_output(&buf);
            session.at_line_start.store(true, Ordering::Relaxed);
        }
        reg.notify();
    }

    /// Drains buffered sideband events and inbound bytes from a multiplexed peer up to
    /// `budget_bytes`. Returns `Some(exit_code)` once the peer is disconnected and drained.
    pub(crate) fn drain_peer_inbound(
        &mut self,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
        budget_bytes: usize,
    ) -> Option<i32> {
        let mut sideband = Vec::new();
        self.channel.drain_sideband(&mut sideband, 64);
        if !sideband.is_empty() {
            self.emit_sideband_events(sideband, session, reg);
        }
        let mut buf = Vec::new();
        let status = self.channel.drain_inbound(&mut buf, budget_bytes);
        if !buf.is_empty() {
            session
                .out_bytes
                .fetch_add(buf.len() as u64, Ordering::Relaxed);
            self.on_stdout(&buf, session, reg, assign_lock);
        }
        match status {
            crate::channel::PeerDrainStatus::Active { .. } => None,
            crate::channel::PeerDrainStatus::Disconnected { exit_code, reason } => {
                // Flush any remaining sideband stderr/notices queued right before disconnect.
                let mut trailing = Vec::new();
                self.channel.drain_sideband(&mut trailing, 128);
                if !trailing.is_empty() {
                    self.emit_sideband_events(trailing, session, reg);
                }
                self.on_peer_disconnect(reason, session, reg, assign_lock);
                Some(exit_code)
            }
        }
    }

    fn on_peer_disconnect(
        &mut self,
        reason: Option<String>,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        if !self.in_flight_spills.is_empty() {
            self.fail_all_in_flight_spills(
                "session disconnected before blob persisted",
                session,
                reg,
                assign_lock,
            );
        }
        let _ = self.shutdown_terminals(reg);
        let dropped = self.mailbox.close_and_drain_terminal_creates();
        drop(dropped);
        self.pending_stdin_writes.clear();
        self.pending_stdin_write_bytes = 0;
        self.pending_close_stdin = false;
        self.control_drain_active = false;
        let crashed = reason.is_some();
        if let Some(msg) = reason {
            let ts_ms = now_unix_ms();
            let notice = CanonicalEnvelope {
                v: 1,
                proto: "acp".into(),
                ts_ms,
                scope_id: None,
                event: CanonicalEvent::Notice {
                    severity: "error".into(),
                    message: msg.clone(),
                },
            };
            let turn_end = CanonicalEnvelope {
                v: 1,
                proto: "acp".into(),
                ts_ms,
                scope_id: None,
                event: CanonicalEvent::TurnEnd {
                    stop_reason: "disconnected".into(),
                    error: Some(msg.clone()),
                    error_kind: Some(TurnErrorKind::ProtocolFatal),
                    usage: None,
                },
            };
            let emit_turn_end = self.recovery.in_progress_turn;
            let mut buf = Vec::new();
            let _ = serde_json::to_writer(&mut buf, &notice);
            buf.push(b'\n');
            if emit_turn_end {
                let _ = serde_json::to_writer(&mut buf, &turn_end);
                buf.push(b'\n');
            }
            {
                let mut log = session.log.lock().unwrap();
                log.append(&buf);
                log.flush();
                let mut feed = session.feed.lock().unwrap();
                if let Some(stream) = feed.as_mut() {
                    protoagent_core::feed::acp::apply_event(&mut stream.feed, None, &notice.event);
                    if emit_turn_end {
                        protoagent_core::feed::acp::apply_event(
                            &mut stream.feed,
                            None,
                            &turn_end.event,
                        );
                    }
                    if stream.feed.items.len() > 2 * FEED_ITEMS {
                        stream.feed.keep_last(FEED_ITEMS);
                    }
                }
                drop(feed);
                session.hub.broadcast_output(&buf);
                session.at_line_start.store(true, Ordering::Relaxed);
            }
            if emit_turn_end {
                let _ = session.on_turn(Event::TurnEnd("disconnected".into()));
                {
                    let mut outcome = session.last_turn_outcome.lock().unwrap();
                    outcome.seq = outcome.seq.saturating_add(1);
                    outcome.stop_reason = "disconnected".into();
                    outcome.error = Some(msg);
                    outcome.error_kind = Some(TurnErrorKind::ProtocolFatal);
                }
                self.recovery.in_progress_turn = false;
                *session.turn_recovery.lock().unwrap() = self.recovery.clone();
                reg.persist();
            }
            reg.notify();
        }
        self.channel.detach();
        if !self.shutdown_done {
            self.shutdown_done = true;
            self.driver.on_shutdown(&mut self.actions_buf);
            if crashed {
                // Discard outbound writes on an already-dead shared server so we avoid spurious
                // broken-pipe errors or `fail_refused_write` notices after disconnect.
                self.actions_buf.retain(|a| {
                    !matches!(
                        a,
                        DriverAction::WriteStdin { .. } | DriverAction::CloseStdin
                    )
                });
            }
            self.process_actions(session, reg, assign_lock);
        }
    }

    pub fn is_shutdown_done(&self) -> bool {
        self.shutdown_done
    }

    fn note_control_write_sent(&mut self, len: usize) {
        self.channel.note_control_write_sent(len);
        let queued = self.channel.queued_bytes();
        if queued > crate::channel::STDIN_USER_SOFT_LIMIT
            || (len > crate::channel::STDIN_USER_SOFT_LIMIT && queued > 0)
        {
            self.control_drain_active = true;
        }
    }

    fn is_control_draining(&self) -> bool {
        self.control_drain_active || self.channel.is_control_draining()
    }

    fn refresh_control_drain(&mut self) {
        if self.control_drain_active && self.channel.queued_bytes() == 0 {
            self.control_drain_active = false;
        }
        let _ = self.channel.is_control_draining();
    }

    /// Returns `true` when stdin writes are queued awaiting backpressure retry or a large
    /// control reply is actively draining in `InputQueue` (including from a multiplexed sibling).
    pub(crate) fn has_pending_stdin_writes(&self) -> bool {
        !self.pending_stdin_writes.is_empty()
            || (self.is_control_draining() && self.channel.queued_bytes() > 0)
    }

    /// Retries queued control/RPC (and deferred non-control) stdin writes in strict FIFO order
    /// without blocking `out-mux-<k>`.
    pub(crate) fn flush_pending_stdin_writes(&mut self, session: &Arc<Session>, reg: &Registry) {
        self.refresh_control_drain();
        let mut failed_prompt: Option<String> = None;
        while let Some(front) = self.pending_stdin_writes.front() {
            match self
                .channel
                .write_stdin(&front.bytes, front.is_control_reply)
            {
                Ok(()) => {
                    if let Some(sent) = self.pending_stdin_writes.pop_front() {
                        self.pending_stdin_write_bytes = self
                            .pending_stdin_write_bytes
                            .saturating_sub(sent.bytes.len());
                        if sent.is_control_reply {
                            self.note_control_write_sent(sent.bytes.len());
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    let is_ctrl = front.is_control_reply;
                    dwarn!(
                        "daemon",
                        "{}: queued stdin write failed (control={is_ctrl}): {e}",
                        session.name
                    );
                    self.pending_stdin_writes.clear();
                    self.pending_stdin_write_bytes = 0;
                    self.control_drain_active = false;
                    if !is_ctrl {
                        failed_prompt = Some(e.to_string());
                    }
                    break;
                }
            }
        }
        if let Some(err_msg) = failed_prompt {
            self.fail_refused_write("prompt", err_msg, now_unix_ms(), session, reg);
            return;
        }
        if self.pending_stdin_writes.is_empty() && self.pending_close_stdin {
            self.pending_close_stdin = false;
            self.channel.close_stdin();
        }
        self.refresh_control_drain();
    }

    fn fail_refused_write(
        &mut self,
        kind: &str,
        err_msg: String,
        ts_ms: u64,
        session: &Arc<Session>,
        reg: &Registry,
    ) {
        self.pending_stdin_writes.clear();
        self.pending_stdin_write_bytes = 0;
        self.pending_close_stdin = false;
        self.control_drain_active = false;
        let notice = CanonicalEnvelope {
            v: 1,
            proto: "acp".into(),
            ts_ms,
            scope_id: None,
            event: CanonicalEvent::Notice {
                severity: "error".into(),
                message: format!("{kind} write refused: {err_msg}; terminating session"),
            },
        };
        let turn_end = CanonicalEnvelope {
            v: 1,
            proto: "acp".into(),
            ts_ms,
            scope_id: None,
            event: CanonicalEvent::TurnEnd {
                stop_reason: "write_refused".into(),
                error: Some(err_msg),
                error_kind: Some(TurnErrorKind::ProtocolFatal),
                usage: None,
            },
        };
        let mut buf = Vec::new();
        for env in [&notice, &turn_end] {
            if serde_json::to_writer(&mut buf, env).is_ok() {
                buf.push(b'\n');
            }
        }
        if !buf.is_empty() {
            let mut log = session.log.lock().unwrap();
            log.append(&buf);
            log.flush();
            session.hub.broadcast_output(&buf);
        }
        let _ = session.on_turn(Event::TurnEnd("write_refused".into()));
        {
            let mut outcome = session.last_turn_outcome.lock().unwrap();
            outcome.seq = outcome.seq.saturating_add(1);
            outcome.stop_reason = "write_refused".into();
            outcome.error = match &turn_end.event {
                CanonicalEvent::TurnEnd { error, .. } => error.clone(),
                _ => None,
            };
            outcome.error_kind = Some(TurnErrorKind::ProtocolFatal);
        }
        reg.notify();
        if self.recovery.in_progress_turn {
            self.recovery.in_progress_turn = false;
            self.mark_recovery_dirty(session, reg, true);
        }
        self.channel.close_stdin();
        self.channel.terminate();
    }

    /// Yields active host-callback terminal pipe fds for polling on `out-mux-<k>`.
    pub(crate) fn terminal_poll_fds(
        &self,
    ) -> impl Iterator<Item = (u64, std::os::fd::BorrowedFd<'_>)> + '_ {
        self.terminals.iter().flat_map(|tm| tm.poll_fds())
    }

    /// Returns `true` when any host-callback terminal has a kill escalation timer or pending reap.
    pub(crate) fn has_pending_terminal_timers(&self) -> bool {
        self.terminals
            .as_ref()
            .is_some_and(crate::host_callbacks::TerminalManager::has_pending_timers)
    }

    /// Drains ready output bytes from the host-callback terminal pipe identified by `key`.
    pub(crate) fn on_terminal_pipe_ready(&mut self, key: u64) {
        if let Some(tm) = self.terminals.as_mut() {
            tm.on_pipe_ready(key);
        }
    }

    /// Polls `ExitsState` and kill escalation timers for host-callback terminals.
    /// Enqueues resolved replies on `DriverMailbox::host_replies`; if saturated, delivers directly
    /// to the driver on the owning shard so no reply is ever silently dropped.
    pub(crate) fn poll_terminals(
        &mut self,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        let Some(tm) = self.terminals.as_mut() else {
            return;
        };
        let resolved = tm.poll_exits(reg, std::time::Instant::now());
        let mut direct_replies = Vec::new();
        for (id, res) in resolved {
            let reply = HostReply::Terminal { id, res };
            if self.mailbox.push_host_reply(reply.clone()).is_err() {
                direct_replies.push(reply);
            }
        }
        if !direct_replies.is_empty() {
            for reply in direct_replies {
                self.driver.on_host_reply(reply, &mut self.actions_buf);
            }
            self.process_actions(session, reg, assign_lock);
        }
    }

    fn shutdown_terminals(&mut self, reg: &Registry) -> Vec<HostReply> {
        let Some(tm) = self.terminals.as_mut() else {
            return Vec::new();
        };
        tm.shutdown_all(reg)
            .into_iter()
            .map(|(id, res)| HostReply::Terminal { id, res })
            .collect()
    }

    /// Runs `on_start` once on the owning shard thread immediately after registration.
    pub(crate) fn ensure_started(
        &mut self,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        if self.started {
            return;
        }
        self.started = true;
        self.driver.on_start(&self.start_ctx, &mut self.actions_buf);
        self.process_actions(session, reg, assign_lock);
    }

    /// Drains mailbox items in strict priority order:
    /// `shutdown` -> `host_replies` -> `pending_tick_ms` -> `commands`.
    ///
    /// Called on shard wake and around `stdout` reads (which always remain polled via `POLLIN`).
    pub(crate) fn drain_high_priority(
        &mut self,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        self.ensure_started(session, reg, assign_lock);

        // 1. Shutdown (highest priority, coalesced atomic).
        if self.mailbox.shutdown.swap(false, Ordering::AcqRel) && !self.shutdown_done {
            self.shutdown_done = true;
            self.pending_stdin_writes.clear();
            self.pending_stdin_write_bytes = 0;
            self.pending_close_stdin = false;
            self.control_drain_active = false;
            // Set cancel=true BEFORE closing and draining `terminal_creates` so no worker past
            // its final cancel check can push into an undrained queue.
            let term_replies = self.shutdown_terminals(reg);
            let dropped = self.mailbox.close_and_drain_terminal_creates();
            drop(dropped);
            for reply in term_replies {
                self.driver.on_host_reply(reply, &mut self.actions_buf);
            }
            self.driver.on_shutdown(&mut self.actions_buf);
            self.process_actions(session, reg, assign_lock);
            // Always detach multiplexed peers after shutdown (no-op for dedicated pipes).
            self.channel.detach();
            if self.recovery_unflushed {
                self.recovery_unflushed = false;
                reg.persist();
            }
        }

        // 2a. Isolated blob spill replies (never starved by fs-callbacks).
        let blob_replies: Vec<HostReply> = {
            let mut q = self.mailbox.blob_replies.lock().unwrap();
            q.drain(..).collect()
        };
        for reply in blob_replies {
            let spill_id = match &reply {
                HostReply::BlobPersisted { spill_id, .. }
                | HostReply::BlobFailed { spill_id, .. } => *spill_id,
                _ => continue,
            };
            if !self.in_flight_spills.remove(&spill_id) {
                continue;
            }
            let mut reply_actions = Vec::new();
            self.driver.on_host_reply(reply, &mut reply_actions);
            let mut resolved_events = Vec::new();
            let mut other_actions = Vec::new();
            for act in reply_actions {
                match act {
                    DriverAction::EmitFeed { scope_id, event } => {
                        resolved_events.push((scope_id, event));
                    }
                    other => other_actions.push(other),
                }
            }
            let mut placed = false;
            for item in &mut self.pending_spill_fifo {
                if let PendingSpillItem::SpillBarrier {
                    spill_id: bid,
                    resolved,
                } = item
                {
                    if *bid == spill_id && resolved.is_none() {
                        *resolved = Some(resolved_events.clone());
                        placed = true;
                        break;
                    }
                }
            }
            if !placed {
                for (scope_id, event) in resolved_events {
                    other_actions.push(DriverAction::EmitFeed { scope_id, event });
                }
            }
            self.drain_ready_spill_prefix(session, reg, assign_lock);
            if !other_actions.is_empty() {
                self.actions_buf.extend(other_actions);
                self.process_actions(session, reg, assign_lock);
            }
        }

        // 2a2. Async terminal/create completions from `"fs-callbacks"` (always drained so late
        // SpawnedTerminals after shutdown drop and kill their groups immediately).
        for outcome in self.mailbox.drain_terminal_creates() {
            let reply = self
                .terminals
                .as_mut()
                .and_then(|tm| tm.complete_create(outcome, reg));
            if let Some((id, res)) = reply {
                self.driver
                    .on_host_reply(HostReply::Terminal { id, res }, &mut self.actions_buf);
                self.process_actions(session, reg, assign_lock);
            }
        }

        // 2b. Host fs/terminal replies (never starved by full user commands).
        let replies: Vec<HostReply> = {
            let mut q = self.mailbox.host_replies.lock().unwrap();
            q.drain(..).collect()
        };
        for reply in replies {
            if matches!(reply, HostReply::Fs { .. }) {
                self.in_flight_fs_calls = self.in_flight_fs_calls.saturating_sub(1);
            }
            let skip_stale = match &reply {
                HostReply::BlobPersisted { spill_id, .. }
                | HostReply::BlobFailed { spill_id, .. } => !self.in_flight_spills.remove(spill_id),
                HostReply::Fs { .. } | HostReply::Terminal { .. } => false,
            };
            if skip_stale {
                continue;
            }
            self.driver.on_host_reply(reply, &mut self.actions_buf);
            self.process_actions(session, reg, assign_lock);
        }

        // 2c. Explicit live wire-ring flush requested by `protoagent doctor` / shutdown.
        if self.mailbox.flush_wire.swap(false, Ordering::AcqRel) {
            let acks = self.mailbox.drain_flush_wire_acks();
            self.submit_wire_flush(acks);
        }

        // 3. Coalesced timer tick.
        let tick_ms = self.mailbox.pending_tick_ms.swap(0, Ordering::AcqRel);
        if tick_ms != 0 {
            self.driver.on_tick(tick_ms, &mut self.actions_buf);
            self.process_actions(session, reg, assign_lock);
        }
    }

    /// Drains queued user commands (lowest priority, after `shutdown`, `host_replies`, `tick`,
    /// and `stdout` `POLLIN`).
    pub(crate) fn drain_commands(
        &mut self,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        self.refresh_control_drain();
        if self.shutdown_done || !self.pending_stdin_writes.is_empty() || self.is_control_draining()
        {
            return;
        }
        let cmds: Vec<DriverCommand> = {
            let mut q = self.mailbox.commands.lock().unwrap();
            q.drain(..).collect()
        };
        for cmd in cmds {
            self.driver.on_command(cmd, &mut self.actions_buf);
            self.process_actions(session, reg, assign_lock);
        }
    }

    /// Feeds one `stdout` chunk (capped externally at `OUT_READ_BUDGET = 64 KiB`).
    pub(crate) fn on_stdout(
        &mut self,
        data: &[u8],
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        self.ensure_started(session, reg, assign_lock);
        self.record_stdout_wire(data, now_unix_ms());
        self.driver.on_stdout(data, &mut self.actions_buf);
        self.process_actions(session, reg, assign_lock);
    }

    fn record_stdout_wire(&mut self, data: &[u8], ts_ms: u64) {
        let mut flush_needed = false;
        let mut start = 0usize;
        for (i, &b) in data.iter().enumerate() {
            if b == b'\n' {
                if self.wire_discard_line {
                    self.wire_discard_line = false;
                    self.wire_line_buf.clear();
                } else {
                    let seg = &data[start..i];
                    if self.wire_line_buf.len().saturating_add(seg.len()) <= WIRE_LINE_ACCUM_CAP {
                        self.wire_line_buf.extend_from_slice(seg);
                        if line_triggers_wire_flush(&self.wire_line_buf) {
                            flush_needed = true;
                        }
                        self.wire_ring.push(WireDir::In, &self.wire_line_buf, ts_ms);
                    } else {
                        // Valid oversized lines (e.g. normal blob spills) omit the ring frame
                        // without triggering a disk flush.
                        self.wire_ring
                            .push(WireDir::In, b"[oversized wire frame omitted]", ts_ms);
                    }
                    self.wire_line_buf.clear();
                }
                start = i + 1;
            }
        }
        if start < data.len() && !self.wire_discard_line {
            let rem = &data[start..];
            if self.wire_line_buf.len().saturating_add(rem.len()) <= WIRE_LINE_ACCUM_CAP {
                self.wire_line_buf.extend_from_slice(rem);
            } else {
                self.wire_line_buf.clear();
                self.wire_discard_line = true;
            }
        }
        if flush_needed {
            self.submit_wire_flush(Vec::new());
        }
    }

    /// Requests graceful shutdown on EOF / shard exit if not already run.
    pub(crate) fn on_eof(
        &mut self,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        if !self.in_flight_spills.is_empty() {
            self.fail_all_in_flight_spills(
                "session ended before blob persisted",
                session,
                reg,
                assign_lock,
            );
        }
        // Always cancel, close, and drain `terminal_creates` on EOF even if `shutdown_done` was
        // already set, so late worker completions can never leak live children or ExitsState.
        let _ = self.shutdown_terminals(reg);
        let dropped = self.mailbox.close_and_drain_terminal_creates();
        drop(dropped);
        if !self.shutdown_done {
            self.shutdown_done = true;
            self.pending_stdin_writes.clear();
            self.pending_stdin_write_bytes = 0;
            self.pending_close_stdin = false;
            self.control_drain_active = false;
            self.driver.on_shutdown(&mut self.actions_buf);
            // Stdout is already at EOF, so writing `session/cancel` to stdin would hit EPIPE.
            // Retain `CloseStdin` and any non-stdin cleanup actions emitted by `on_shutdown`.
            self.actions_buf
                .retain(|a| !matches!(a, DriverAction::WriteStdin { .. }));
            self.process_actions(session, reg, assign_lock);
        }
        self.channel.detach();
        if self.recovery_unflushed {
            self.recovery_unflushed = false;
            reg.persist();
        }
        if self.mailbox.flush_wire.swap(false, Ordering::AcqRel) {
            let acks = self.mailbox.drain_flush_wire_acks();
            self.submit_wire_flush(acks);
        }
    }

    fn push_pending_spill_event(
        &mut self,
        scope_id: Option<String>,
        event: CanonicalEvent,
    ) -> Result<(), Box<(Option<String>, CanonicalEvent)>> {
        // Coalesce adjacent TextDelta / ThoughtDelta with matching (scope_id, message_id).
        if let Some(PendingSpillItem::Feed {
            scope_id: last_scope,
            event: last_ev,
        }) = self.pending_spill_fifo.back_mut()
        {
            if *last_scope == scope_id {
                match (last_ev.as_mut(), &event) {
                    (
                        CanonicalEvent::TextDelta {
                            message_id: id_a,
                            text: text_a,
                        },
                        CanonicalEvent::TextDelta {
                            message_id: id_b,
                            text: text_b,
                        },
                    )
                    | (
                        CanonicalEvent::ThoughtDelta {
                            message_id: id_a,
                            text: text_a,
                        },
                        CanonicalEvent::ThoughtDelta {
                            message_id: id_b,
                            text: text_b,
                        },
                    ) if id_a == id_b => {
                        let added = text_b.len();
                        if self.pending_spill_bytes.saturating_add(added) <= MAX_PENDING_SPILL_BYTES
                        {
                            text_a.push_str(text_b);
                            self.pending_spill_bytes =
                                self.pending_spill_bytes.saturating_add(added);
                            return Ok(());
                        }
                        return Err(Box::new((scope_id, event)));
                    }
                    _ => {}
                }
            }
        }
        let est = estimate_event_bytes(&scope_id, &event);
        if self.pending_spill_fifo.len() >= MAX_PENDING_SPILL_EVENTS
            || self.pending_spill_bytes.saturating_add(est) > MAX_PENDING_SPILL_BYTES
        {
            return Err(Box::new((scope_id, event)));
        }
        self.pending_spill_bytes = self.pending_spill_bytes.saturating_add(est);
        self.pending_spill_fifo.push_back(PendingSpillItem::Feed {
            scope_id,
            event: Box::new(event),
        });
        Ok(())
    }

    fn apply_turn_signal(&mut self, sig: &TurnSignal, recovery_dirty: &mut bool) {
        match sig {
            TurnSignal::Started => {
                self.pending_turn_text.clear();
                self.pending_turn_tools.clear();
                self.loop_detector.on_turn_start();
                self.loop_aborted = false;
                self.budget_exceeded = false;
                self.recovery.in_progress_turn = true;
                *recovery_dirty = true;
            }
            TurnSignal::Ended { .. } => {
                if self.recovery.in_progress_turn
                    || !self.pending_turn_text.is_empty()
                    || !self.pending_turn_tools.is_empty()
                {
                    self.push_turn_fingerprint();
                    self.recovery.in_progress_turn = false;
                    *recovery_dirty = true;
                }
            }
        }
    }

    /// Drains the leading ready items from `pending_spill_fifo`, stopping at the first unresolved
    /// [`PendingSpillItem::SpillBarrier`] so multi-spill and `Turn` order stay exact.
    fn drain_ready_spill_prefix(
        &mut self,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        let mut ready = Vec::new();
        while let Some(front) = self.pending_spill_fifo.front() {
            match front {
                PendingSpillItem::SpillBarrier { resolved: None, .. } => break,
                _ => {
                    if let Some(item) = self.pending_spill_fifo.pop_front() {
                        ready.push(item);
                    }
                }
            }
        }
        if self.pending_spill_fifo.is_empty() {
            self.pending_spill_bytes = 0;
        }
        if ready.is_empty() {
            return;
        }

        let ts_ms = now_unix_ms();
        let mut eval = EvalOut::default();
        let mut turn_signals = Vec::new();

        self.coalescer.flush(&mut self.coalesced_buf);
        let mut batch = std::mem::take(&mut self.coalesced_buf);

        for item in ready {
            match item {
                PendingSpillItem::SpillBarrier {
                    resolved: Some(events),
                    ..
                } => {
                    for (scope, ev) in events {
                        self.coalescer.push(scope, ev, &mut batch);
                    }
                }
                PendingSpillItem::SpillBarrier { resolved: None, .. } => {}
                PendingSpillItem::Feed { scope_id, event } => {
                    self.coalescer.push(scope_id, *event, &mut batch);
                }
                PendingSpillItem::Turn(sig) => {
                    self.coalescer.flush(&mut batch);
                    if !batch.is_empty() {
                        self.evaluate_events(&mut batch, &mut eval);
                        batch.append(&mut eval.synthetic_events);
                        self.coalesced_buf = batch;
                        if self.commit_burst(session, ts_ms, eval.flush_log) {
                            reg.notify();
                        }
                        batch = Vec::new();
                        eval.flush_log = false;
                    }
                    if matches!(sig, TurnSignal::Started) {
                        let mut outcome = session.last_turn_outcome.lock().unwrap();
                        outcome.stop_reason.clear();
                        outcome.error = None;
                        outcome.error_kind = None;
                    }
                    self.apply_turn_signal(&sig, &mut eval.recovery_dirty);
                    turn_signals.push(sig);
                }
            }
        }
        self.coalescer.flush(&mut batch);

        if !batch.is_empty() {
            self.evaluate_events(&mut batch, &mut eval);
            batch.append(&mut eval.synthetic_events);
            self.coalesced_buf = batch;
            if self.commit_burst(session, ts_ms, eval.flush_log) {
                reg.notify();
            }
        }
        if eval.flush_wire {
            self.submit_wire_flush(Vec::new());
        }
        if eval.recovery_dirty {
            self.mark_recovery_dirty(session, reg, false);
        }
        for msg in eval.prompt_events {
            if session.on_turn(Event::Prompt(Asker::Main, msg)) {
                reg.notify();
            }
        }
        for sig in turn_signals {
            let changed = match sig {
                TurnSignal::Started => session.on_turn(Event::Submit),
                TurnSignal::Ended { stop_reason } => session.on_turn(Event::TurnEnd(stop_reason)),
            };
            if changed {
                reg.notify();
            }
        }
        if !eval.followup_cmds.is_empty() {
            for cmd in eval.followup_cmds {
                self.driver.on_command(cmd, &mut self.actions_buf);
            }
            self.process_actions(session, reg, assign_lock);
        }
    }

    fn fail_all_in_flight_spills(
        &mut self,
        reason: &str,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        let ids: Vec<SpillId> = self.in_flight_spills.drain().collect();
        let mut other_actions = Vec::new();
        for spill_id in ids {
            let mut reply_actions = Vec::new();
            self.driver.on_host_reply(
                HostReply::BlobFailed {
                    spill_id,
                    reason: reason.to_string(),
                },
                &mut reply_actions,
            );
            let mut resolved_events = Vec::new();
            for act in reply_actions {
                match act {
                    DriverAction::EmitFeed { scope_id, event } => {
                        resolved_events.push((scope_id, event));
                    }
                    other => other_actions.push(other),
                }
            }
            for item in &mut self.pending_spill_fifo {
                if let PendingSpillItem::SpillBarrier {
                    spill_id: bid,
                    resolved,
                } = item
                {
                    if *bid == spill_id && resolved.is_none() {
                        *resolved = Some(resolved_events);
                        break;
                    }
                }
            }
        }
        self.drain_ready_spill_prefix(session, reg, assign_lock);
        if !other_actions.is_empty() {
            self.actions_buf.extend(other_actions);
            self.process_actions(session, reg, assign_lock);
        }
    }

    fn record_tool_meta(&mut self, id: &str, kind: &str, input: &Value) {
        let normalized_input = serde_json::to_string(input).unwrap_or_default();
        if !self.tracked_tools.contains_key(id) {
            if self.tracked_order.len() >= MAX_TRACKED_TOOLS {
                if let Some(old) = self.tracked_order.pop_front() {
                    self.tracked_tools.remove(&old);
                }
            }
            self.tracked_order.push_back(id.to_string());
        }
        self.tracked_tools.insert(
            id.to_string(),
            TrackedTool {
                kind: kind.to_string(),
                normalized_input,
            },
        );
    }

    fn push_turn_fingerprint(&mut self) {
        let turn_idx = self
            .recovery
            .base_turn_idx
            .saturating_add(self.recovery.turn_fingerprints.len() as u64);
        let tool_refs: Vec<&str> = self.pending_turn_tools.iter().map(String::as_str).collect();
        let fp = TurnFingerprinter::fingerprint(
            turn_idx,
            "assistant",
            &self.pending_turn_text,
            &tool_refs,
        );
        if self.recovery.turn_fingerprints.len() >= MAX_TURN_FINGERPRINTS {
            self.recovery.turn_fingerprints.remove(0);
            self.recovery.base_turn_idx = self.recovery.base_turn_idx.saturating_add(1);
        }
        self.recovery.turn_fingerprints.push(fp);
        self.pending_turn_text.clear();
        self.pending_turn_tools.clear();
    }

    fn evaluate_events(
        &mut self,
        batch: &mut [(Option<String>, CanonicalEvent)],
        out: &mut EvalOut,
    ) {
        let followup_cmds = &mut out.followup_cmds;
        let prompt_events = &mut out.prompt_events;
        let synthetic_events = &mut out.synthetic_events;
        let recovery_dirty = &mut out.recovery_dirty;
        let flush_log = &mut out.flush_log;
        let flush_wire = &mut out.flush_wire;
        for (scope_id, ev) in batch.iter_mut() {
            if is_semantic_boundary(ev) {
                *flush_log = true;
            }
            match ev {
                CanonicalEvent::Init {
                    capabilities,
                    config_options,
                    ..
                } => {
                    self.capabilities = capabilities.clone();
                    if let Some(model) = config_options
                        .iter()
                        .find(|o| o.category == "model")
                        .and_then(|o| o.current_value.as_deref())
                    {
                        self.model_name = model.to_string();
                    }
                }
                CanonicalEvent::ConfigUpdate { config_options } => {
                    if let Some(model) = config_options
                        .iter()
                        .find(|o| o.category == "model")
                        .and_then(|o| o.current_value.as_deref())
                    {
                        self.model_name = model.to_string();
                    }
                }
                CanonicalEvent::TextDelta { text, .. } => {
                    if self.pending_turn_text.len() < 16 * 1024 {
                        let room = 16 * 1024 - self.pending_turn_text.len();
                        let take = text.len().min(room);
                        let mut end = take;
                        while end > 0 && !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        self.pending_turn_text.push_str(&text[..end]);
                    }
                }
                CanonicalEvent::ToolCall {
                    id, kind, input, ..
                } => {
                    self.pending_turn_tools.push(id.clone());
                    let (id_c, kind_c, input_c) = (id.clone(), kind.clone(), input.clone());
                    self.record_tool_meta(&id_c, &kind_c, &input_c);
                }
                CanonicalEvent::ToolUpdate {
                    id,
                    status,
                    output,
                    is_error,
                    ..
                } => {
                    let done = *is_error
                        || matches!(status.as_deref(), Some("completed" | "failed" | "error"));
                    if done {
                        let meta = self.tracked_tools.remove(id.as_str());
                        let (kind, norm_in) = match meta {
                            Some(m) => (m.kind, m.normalized_input),
                            None => ("unknown".into(), String::new()),
                        };
                        let err_text = if *is_error {
                            output.as_deref().unwrap_or("")
                        } else {
                            ""
                        };
                        match self.loop_detector.record_tool_outcome(
                            &kind,
                            &norm_in,
                            *is_error,
                            err_text,
                            self.capabilities.can_steer,
                        ) {
                            LoopVerdict::Continue => {}
                            LoopVerdict::SoftSteer { message, .. } => {
                                synthetic_events.push((
                                    None,
                                    CanonicalEvent::Notice {
                                        severity: "warning".into(),
                                        message: message.clone(),
                                    },
                                ));
                                followup_cmds.push(DriverCommand::Control {
                                    control: SessionControl::Steer { text: message },
                                });
                            }
                            LoopVerdict::SoftNotice { message, .. } => {
                                synthetic_events.push((
                                    None,
                                    CanonicalEvent::Notice {
                                        severity: "warning".into(),
                                        message,
                                    },
                                ));
                            }
                            LoopVerdict::HardAbort { kind, reason } => {
                                if !self.loop_aborted {
                                    self.loop_aborted = true;
                                    synthetic_events.push((
                                        None,
                                        CanonicalEvent::Notice {
                                            severity: "error".into(),
                                            message: format!("loop aborted: {reason}"),
                                        },
                                    ));
                                    followup_cmds.push(DriverCommand::Cancel);
                                    synthetic_events.push((
                                        None,
                                        CanonicalEvent::TurnEnd {
                                            stop_reason: "loop_aborted".into(),
                                            error: Some(reason),
                                            error_kind: Some(kind),
                                            usage: None,
                                        },
                                    ));
                                    *flush_log = true;
                                }
                            }
                        }
                    }
                }
                CanonicalEvent::PermissionRequest {
                    request_id,
                    title,
                    kind,
                    input,
                    options,
                    ..
                } => {
                    match PermissionPolicy::evaluate(kind, title, input, options, &self.policy_ctx)
                    {
                        PolicyVerdict::AutoAllow { option_id } => {
                            followup_cmds.push(DriverCommand::Permission {
                                request_id: request_id.clone(),
                                decision: PermissionDecision::SelectOption { option_id },
                            });
                        }
                        PolicyVerdict::AutoDeny { reason } => {
                            followup_cmds.push(DriverCommand::Permission {
                                request_id: request_id.clone(),
                                decision: PermissionDecision::Deny {
                                    message: reason.to_string(),
                                    interrupt: false,
                                },
                            });
                            synthetic_events.push((
                                None,
                                CanonicalEvent::Notice {
                                    severity: "warning".into(),
                                    message: format!("auto-denied {title}: {reason}"),
                                },
                            ));
                        }
                        PolicyVerdict::AskHuman => {
                            prompt_events.push(format!("Allow {title}?"));
                        }
                    }
                }
                CanonicalEvent::Usage(usage) => {
                    self.record_usage(
                        scope_id.as_deref(),
                        usage,
                        followup_cmds,
                        synthetic_events,
                        flush_log,
                    );
                }
                CanonicalEvent::TurnEnd {
                    usage: Some(usage), ..
                } => {
                    self.record_usage(
                        scope_id.as_deref(),
                        usage,
                        followup_cmds,
                        synthetic_events,
                        flush_log,
                    );
                    if self.recovery.in_progress_turn
                        || !self.pending_turn_text.is_empty()
                        || !self.pending_turn_tools.is_empty()
                    {
                        self.push_turn_fingerprint();
                        self.recovery.in_progress_turn = false;
                        *recovery_dirty = true;
                    }
                }
                CanonicalEvent::TurnEnd { usage: None, .. } => {
                    if self.recovery.in_progress_turn
                        || !self.pending_turn_text.is_empty()
                        || !self.pending_turn_tools.is_empty()
                    {
                        self.push_turn_fingerprint();
                        self.recovery.in_progress_turn = false;
                        *recovery_dirty = true;
                    }
                }
                CanonicalEvent::FeedReset { .. } | CanonicalEvent::TurnReplace { .. } => {
                    *recovery_dirty = true;
                }
                CanonicalEvent::Notice { message, .. } => {
                    let lower_parse = message
                        .as_bytes()
                        .windows(11)
                        .any(|w| w.eq_ignore_ascii_case(b"parse error"))
                        || message
                            .as_bytes()
                            .windows(9)
                            .any(|w| w.eq_ignore_ascii_case(b"malformed"));
                    if lower_parse {
                        *flush_wire = true;
                    }
                }
                _ => {}
            }
        }
    }

    fn process_actions(
        &mut self,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        let ts_ms = now_unix_ms();
        let mut stdin_writes: Vec<(Vec<u8>, bool)> = Vec::new();
        let mut turn_signals: Vec<TurnSignal> = Vec::new();
        let mut session_ids: Vec<String> = Vec::new();
        let mut close_stdin = false;
        let mut prompt_events: Vec<String> = Vec::new();
        let mut recovery_dirty = false;
        let mut flush_log = false;
        let mut flush_wire = false;

        self.coalesced_buf.clear();

        for _pass in 0..MAX_REENTRANT_PASSES {
            if self.actions_buf.is_empty() {
                break;
            }
            let actions = std::mem::take(&mut self.actions_buf);
            let mut followup_cmds: Vec<DriverCommand> = Vec::new();
            let mut followup_replies: Vec<HostReply> = Vec::new();
            let mut synthetic_events: Vec<(Option<String>, CanonicalEvent)> = Vec::new();
            let mut pass_events: Vec<(Option<String>, CanonicalEvent)> = Vec::new();

            for action in actions {
                match action {
                    DriverAction::WriteStdin {
                        bytes,
                        is_control_reply,
                    } => stdin_writes.push((bytes, is_control_reply)),
                    DriverAction::EmitFeed { scope_id, event } => {
                        if !self.pending_spill_fifo.is_empty() {
                            if let Err(rej) = self.push_pending_spill_event(scope_id, event) {
                                let (rej_scope, rej_event) = *rej;
                                // Lossless overflow: fail & drain queued items in order first,
                                // then process the triggering event instead of dropping it.
                                self.fail_all_in_flight_spills(
                                    "pending spill buffer limit exceeded",
                                    session,
                                    reg,
                                    assign_lock,
                                );
                                self.coalescer
                                    .push(rej_scope, rej_event, &mut self.coalesced_buf);
                            }
                        } else {
                            self.coalescer
                                .push(scope_id, event, &mut self.coalesced_buf);
                        }
                    }
                    DriverAction::Turn(sig) => {
                        if !self.pending_spill_fifo.is_empty() {
                            if self.pending_spill_fifo.len() >= MAX_PENDING_SPILL_EVENTS {
                                self.fail_all_in_flight_spills(
                                    "pending spill buffer limit exceeded",
                                    session,
                                    reg,
                                    assign_lock,
                                );
                                if matches!(sig, TurnSignal::Started) {
                                    let mut outcome = session.last_turn_outcome.lock().unwrap();
                                    outcome.stop_reason.clear();
                                    outcome.error = None;
                                    outcome.error_kind = None;
                                }
                                self.apply_turn_signal(&sig, &mut recovery_dirty);
                                turn_signals.push(sig);
                            } else {
                                self.pending_spill_bytes =
                                    self.pending_spill_bytes.saturating_add(64);
                                self.pending_spill_fifo
                                    .push_back(PendingSpillItem::Turn(sig));
                            }
                        } else {
                            // Flush and evaluate preceding feed events before applying Turn signals
                            // so replay events emitted before `Started` never leak into the new
                            // turn, and turn output emitted before `Ended` is recorded in its
                            // fingerprint.
                            self.coalescer.flush(&mut self.coalesced_buf);
                            if !self.coalesced_buf.is_empty() {
                                let mut batch = std::mem::take(&mut self.coalesced_buf);
                                let mut eval = EvalOut {
                                    recovery_dirty,
                                    flush_log,
                                    flush_wire,
                                    ..EvalOut::default()
                                };
                                self.evaluate_events(&mut batch, &mut eval);
                                followup_cmds.append(&mut eval.followup_cmds);
                                prompt_events.append(&mut eval.prompt_events);
                                synthetic_events.append(&mut eval.synthetic_events);
                                recovery_dirty = eval.recovery_dirty;
                                flush_log = eval.flush_log;
                                flush_wire = eval.flush_wire;
                                pass_events.extend(batch);
                            }
                            if matches!(sig, TurnSignal::Started) {
                                if !synthetic_events.is_empty() {
                                    pass_events.append(&mut synthetic_events);
                                }
                                if !pass_events.is_empty() {
                                    self.coalesced_buf = std::mem::take(&mut pass_events);
                                    if self.commit_burst(session, ts_ms, flush_log) {
                                        reg.notify();
                                    }
                                    flush_log = false;
                                }
                                let mut outcome = session.last_turn_outcome.lock().unwrap();
                                outcome.stop_reason.clear();
                                outcome.error = None;
                                outcome.error_kind = None;
                            }
                            self.apply_turn_signal(&sig, &mut recovery_dirty);
                            turn_signals.push(sig);
                        }
                    }
                    DriverAction::SessionId(sid) => session_ids.push(sid),
                    DriverAction::CloseStdin => close_stdin = true,
                    DriverAction::SpillBlob {
                        spill_id,
                        mime,
                        preview,
                        bytes,
                    } => {
                        // Commit any events emitted before this SpillBlob so the barrier sits at
                        // the exact stream position.
                        if self.pending_spill_fifo.is_empty() {
                            self.coalescer.flush(&mut self.coalesced_buf);
                            if !self.coalesced_buf.is_empty() {
                                let mut batch = std::mem::take(&mut self.coalesced_buf);
                                let mut eval = EvalOut {
                                    recovery_dirty,
                                    flush_log,
                                    flush_wire,
                                    ..EvalOut::default()
                                };
                                self.evaluate_events(&mut batch, &mut eval);
                                followup_cmds.append(&mut eval.followup_cmds);
                                prompt_events.append(&mut eval.prompt_events);
                                synthetic_events.append(&mut eval.synthetic_events);
                                recovery_dirty = eval.recovery_dirty;
                                flush_log = eval.flush_log;
                                flush_wire = eval.flush_wire;
                                pass_events.extend(batch);
                                self.coalesced_buf = std::mem::take(&mut pass_events);
                                if self.commit_burst(session, ts_ms, flush_log) {
                                    reg.notify();
                                }
                                flush_log = false;
                            }
                        }
                        if self.in_flight_spills.len() >= MAX_CONCURRENT_SPILLS {
                            let reply = HostReply::BlobFailed {
                                spill_id,
                                reason: format!(
                                    "too many concurrent blob spills (limit {MAX_CONCURRENT_SPILLS})"
                                ),
                            };
                            if self.pending_spill_fifo.is_empty() {
                                followup_replies.push(reply);
                            } else {
                                let mut ra = Vec::new();
                                self.driver.on_host_reply(reply, &mut ra);
                                let mut feed_evs = Vec::new();
                                for a in ra {
                                    match a {
                                        DriverAction::EmitFeed { scope_id, event } => {
                                            feed_evs.push((scope_id, event));
                                        }
                                        other => self.actions_buf.push(other),
                                    }
                                }
                                self.pending_spill_fifo
                                    .push_back(PendingSpillItem::SpillBarrier {
                                        spill_id,
                                        resolved: Some(feed_evs),
                                    });
                            }
                        } else if let Some(workers) = self.fs_workers.as_ref() {
                            let job = BlobSpillJob {
                                session: session.name.clone(),
                                spill_id,
                                mime,
                                preview,
                                bytes,
                                mailbox: Arc::clone(&self.mailbox),
                            };
                            match workers.blob_io.try_submit(job) {
                                Ok(()) => {
                                    self.in_flight_spills.insert(spill_id);
                                    self.pending_spill_bytes =
                                        self.pending_spill_bytes.saturating_add(64);
                                    self.pending_spill_fifo.push_back(
                                        PendingSpillItem::SpillBarrier {
                                            spill_id,
                                            resolved: None,
                                        },
                                    );
                                }
                                Err(e) => {
                                    followup_replies.push(HostReply::BlobFailed {
                                        spill_id,
                                        reason: e.to_string(),
                                    });
                                }
                            }
                        } else {
                            followup_replies.push(HostReply::BlobFailed {
                                spill_id,
                                reason: "blob store worker is not configured".into(),
                            });
                        }
                    }
                    DriverAction::HostCall { id, req } => match req {
                        HostCall::Terminal { method, params } => {
                            if !self.enable_terminal_callbacks {
                                followup_replies.push(HostReply::Terminal {
                                    id,
                                    res: HostCallResult::Err {
                                        code: -32601,
                                        message: "terminal callbacks are not enabled".into(),
                                    },
                                });
                            } else if self.shutdown_done {
                                followup_replies.push(HostReply::Terminal {
                                    id,
                                    res: HostCallResult::Err {
                                        code: -32001,
                                        message: "session is shutting down".into(),
                                    },
                                });
                            } else if let Some(tm) = self.terminals.as_mut() {
                                let res = tm.handle_call(
                                    id,
                                    &method,
                                    &params,
                                    reg,
                                    &self.mailbox,
                                    self.fs_workers.as_deref(),
                                );
                                if let Some(imm) = res.immediate {
                                    followup_replies.push(HostReply::Terminal { id, res: imm });
                                }
                                for (wid, wres) in res.resolved_waiters {
                                    followup_replies
                                        .push(HostReply::Terminal { id: wid, res: wres });
                                }
                            } else {
                                followup_replies.push(HostReply::Terminal {
                                    id,
                                    res: HostCallResult::Err {
                                        code: -32601,
                                        message: "terminal callbacks are not configured".into(),
                                    },
                                });
                            }
                        }
                        HostCall::FsReadTextFile { .. } | HostCall::FsWriteTextFile { .. } => {
                            if self.in_flight_fs_calls >= MAX_CONCURRENT_FS_CALLS {
                                followup_replies.push(HostReply::Fs {
                                    id,
                                    res: HostCallResult::Err {
                                        code: -32603,
                                        message: format!(
                                            "too many concurrent fs callbacks (limit {MAX_CONCURRENT_FS_CALLS})"
                                        ),
                                    },
                                });
                            } else if let (Some(workers), Some(policy)) =
                                (self.fs_workers.as_ref(), self.fs_policy.as_ref())
                            {
                                let job = FsCallbackJob {
                                    id,
                                    req,
                                    policy: policy.clone(),
                                    mailbox: Arc::clone(&self.mailbox),
                                };
                                match workers.fs_callbacks.try_submit(job) {
                                    Ok(()) => {
                                        self.in_flight_fs_calls =
                                            self.in_flight_fs_calls.saturating_add(1);
                                    }
                                    Err(e) => {
                                        followup_replies.push(HostReply::Fs {
                                            id,
                                            res: HostCallResult::Err {
                                                code: -32603,
                                                message: e.to_string(),
                                            },
                                        });
                                    }
                                }
                            } else {
                                followup_replies.push(HostReply::Fs {
                                    id,
                                    res: HostCallResult::Err {
                                        code: -32601,
                                        message: "host callbacks are not enabled yet".into(),
                                    },
                                });
                            }
                        }
                    },
                }
            }
            self.coalescer.flush(&mut self.coalesced_buf);
            if !self.coalesced_buf.is_empty() {
                let mut batch = std::mem::take(&mut self.coalesced_buf);
                let mut eval = EvalOut {
                    recovery_dirty,
                    flush_log,
                    flush_wire,
                    ..EvalOut::default()
                };
                self.evaluate_events(&mut batch, &mut eval);
                followup_cmds.append(&mut eval.followup_cmds);
                prompt_events.append(&mut eval.prompt_events);
                synthetic_events.append(&mut eval.synthetic_events);
                recovery_dirty = eval.recovery_dirty;
                flush_log = eval.flush_log;
                flush_wire = eval.flush_wire;
                pass_events.extend(batch);
            }

            if !synthetic_events.is_empty() {
                pass_events.extend(synthetic_events);
            }
            self.coalesced_buf = pass_events;

            for reply in followup_replies {
                self.driver.on_host_reply(reply, &mut self.actions_buf);
            }
            for cmd in followup_cmds {
                self.driver.on_command(cmd, &mut self.actions_buf);
            }
            if self.actions_buf.is_empty() {
                break;
            }
            // Flush this pass's events before re-running guards on follow-up actions so guards
            // never re-evaluate the same PermissionRequest or ToolUpdate twice.
            if self.commit_burst(session, ts_ms, flush_log) {
                reg.notify();
            }
            flush_log = false;
        }

        // Commit any remaining coalesced events in one log lock.
        if !self.coalesced_buf.is_empty() && self.commit_burst(session, ts_ms, flush_log) {
            reg.notify();
        }

        if flush_wire {
            self.submit_wire_flush(Vec::new());
        }

        // Coalesced debounced off-shard TurnRecoveryState persistence (zero atomic_write/fsync on shard).
        if recovery_dirty {
            self.mark_recovery_dirty(session, reg, false);
        }

        // Non-log side effects outside `session.log`.
        self.flush_pending_stdin_writes(session, reg);
        let mut refused_write_err: Option<(&'static str, String)> = None;
        for (bytes, is_control_reply) in stdin_writes {
            self.wire_ring.push(WireDir::Out, &bytes, ts_ms);
            if !self.pending_stdin_writes.is_empty() {
                if self.pending_stdin_writes.len() >= MAX_PENDING_CONTROL_WRITES
                    || self.pending_stdin_write_bytes.saturating_add(bytes.len())
                        > MAX_PENDING_CONTROL_WRITE_BYTES
                {
                    let kind = if is_control_reply {
                        "control reply"
                    } else {
                        "prompt"
                    };
                    refused_write_err =
                        Some((kind, "pending control reply queue limit exceeded".into()));
                    break;
                }
                self.pending_stdin_write_bytes =
                    self.pending_stdin_write_bytes.saturating_add(bytes.len());
                self.pending_stdin_writes.push_back(PendingStdinWrite {
                    bytes,
                    is_control_reply,
                });
            } else if is_control_reply {
                match self.channel.write_stdin(&bytes, true) {
                    Ok(()) => {
                        self.note_control_write_sent(bytes.len());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if bytes.len() > MAX_PENDING_CONTROL_WRITE_BYTES {
                            refused_write_err = Some((
                                "control reply",
                                format!("control reply exceeds queue limit: {e}"),
                            ));
                            break;
                        }
                        self.pending_stdin_write_bytes = bytes.len();
                        self.pending_stdin_writes.push_back(PendingStdinWrite {
                            bytes,
                            is_control_reply: true,
                        });
                    }
                    Err(e) => {
                        if self.shutdown_done && e.kind() == std::io::ErrorKind::BrokenPipe {
                            ddebug!(
                                "daemon",
                                "{}: driver stdin write failed during shutdown (control=true): {e}",
                                session.name
                            );
                        } else {
                            dwarn!(
                                "daemon",
                                "{}: driver stdin write failed (control=true): {e}",
                                session.name
                            );
                        }
                    }
                }
            } else {
                self.refresh_control_drain();
                match self.channel.write_stdin(&bytes, false) {
                    Ok(()) => {}
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && (self.is_control_draining()
                                || self.channel.is_shared_backpressure(bytes.len())) =>
                    {
                        if bytes.len() > MAX_PENDING_CONTROL_WRITE_BYTES {
                            refused_write_err = Some((
                                "prompt",
                                "pending control reply queue limit exceeded".into(),
                            ));
                            break;
                        }
                        self.pending_stdin_write_bytes = bytes.len();
                        self.pending_stdin_writes.push_back(PendingStdinWrite {
                            bytes,
                            is_control_reply: false,
                        });
                    }
                    Err(e) => {
                        dwarn!(
                            "daemon",
                            "{}: driver stdin write failed (control=false): {e}",
                            session.name
                        );
                        refused_write_err = Some(("prompt", e.to_string()));
                        break;
                    }
                }
            }
        }
        for msg in prompt_events {
            if session.on_turn(Event::Prompt(Asker::Main, msg)) {
                reg.notify();
            }
        }
        for sig in turn_signals {
            let changed = match sig {
                TurnSignal::Started => session.on_turn(Event::Submit),
                TurnSignal::Ended { stop_reason } => session.on_turn(Event::TurnEnd(stop_reason)),
            };
            if changed {
                reg.notify();
            }
        }
        if let Some((kind, err_msg)) = refused_write_err {
            self.fail_refused_write(kind, err_msg, ts_ms, session, reg);
        }
        for sid in session_ids {
            record_agent_session_id(session, reg, assign_lock, sid);
        }
        if close_stdin {
            if self.pending_stdin_writes.is_empty() {
                self.channel.close_stdin();
            } else {
                self.pending_close_stdin = true;
            }
        }
    }

    fn record_usage(
        &mut self,
        scope_id: Option<&str>,
        usage: &mut TokenUsage,
        followup_cmds: &mut Vec<DriverCommand>,
        synthetic_events: &mut Vec<(Option<String>, CanonicalEvent)>,
        flush_log: &mut bool,
    ) {
        self.pricing.apply_estimate(&self.model_name, usage);
        self.usage_agg.record_scoped(scope_id, usage);
        if let Some(max_usd) = self.max_usd {
            let spent = self.usage_agg.total().cost_usd.unwrap_or(0.0);
            if spent > max_usd && !self.budget_exceeded {
                self.budget_exceeded = true;
                let msg = format!("budget exceeded: ${spent:.4} > ${max_usd:.4}");
                synthetic_events.push((
                    None,
                    CanonicalEvent::Notice {
                        severity: "error".into(),
                        message: msg.clone(),
                    },
                ));
                followup_cmds.push(DriverCommand::Cancel);
                synthetic_events.push((
                    None,
                    CanonicalEvent::TurnEnd {
                        stop_reason: "budget_exceeded".into(),
                        error: Some(msg),
                        error_kind: Some(TurnErrorKind::BudgetExceeded),
                        usage: None,
                    },
                ));
                *flush_log = true;
            }
        }
    }

    /// Serializes coalesced envelopes into `self.scratch` and commits log append, optional
    /// page-cache flush, direct in-memory `Feed::apply_event`, and hub broadcast under one
    /// `session.log` lock acquisition (zero double JSON parse, zero `fsync`).
    /// Returns `true` when `session.last_turn_outcome.seq` advanced and the engine should wake.
    fn commit_burst(&mut self, session: &Arc<Session>, ts_ms: u64, flush_log: bool) -> bool {
        if self.coalesced_buf.is_empty() {
            return false;
        }
        self.scratch.clear();
        for (scope_id, event) in &self.coalesced_buf {
            let env = CanonicalEnvelope {
                v: 1,
                proto: "acp".into(),
                ts_ms,
                scope_id: scope_id.clone(),
                event: event.clone(),
            };
            if serde_json::to_writer(&mut self.scratch, &env).is_ok() {
                self.scratch.push(b'\n');
            }
        }

        let burst_has_auth_turn_end = self.coalesced_buf.iter().any(|(_, ev)| {
            matches!(
                ev,
                CanonicalEvent::TurnEnd {
                    error_kind: Some(TurnErrorKind::Auth),
                    ..
                }
            )
        });

        {
            let mut log = session.log.lock().unwrap();
            if !self.scratch.is_empty() {
                log.append(&self.scratch);
                if flush_log {
                    log.flush();
                }
            }
            {
                let mut feed = session.feed.lock().unwrap();
                if let Some(stream) = feed.as_mut() {
                    for (scope_id, event) in &self.coalesced_buf {
                        protoagent_core::feed::acp::apply_event(
                            &mut stream.feed,
                            scope_id.as_deref(),
                            event,
                        );
                    }
                    if stream.feed.items.len() > 2 * FEED_ITEMS {
                        stream.feed.keep_last(FEED_ITEMS);
                    }
                }
            }
            if !self.scratch.is_empty() {
                session.hub.broadcast_output(&self.scratch);
                session.at_line_start.store(true, Ordering::Relaxed);
            }
        }

        // Update `last_turn_outcome` strictly outside `session.log`, `session.feed`, and `session.turn`.
        let mut notify_engine = false;
        let has_outcome_event = self.coalesced_buf.iter().any(|(_, ev)| {
            matches!(
                ev,
                CanonicalEvent::Init { .. }
                    | CanonicalEvent::AuthRequired { .. }
                    | CanonicalEvent::Notice { .. }
                    | CanonicalEvent::TurnEnd { .. }
            )
        });
        if has_outcome_event {
            let mut outcome = session.last_turn_outcome.lock().unwrap();
            for (_, event) in &self.coalesced_buf {
                match event {
                    CanonicalEvent::Init { capabilities, .. } => {
                        outcome.can_compact = capabilities.can_compact;
                    }
                    CanonicalEvent::AuthRequired { message, .. } => {
                        if !burst_has_auth_turn_end {
                            outcome.seq = outcome.seq.saturating_add(1);
                            outcome.stop_reason = "auth_required".into();
                            outcome.error = Some(message.clone());
                            outcome.error_kind = Some(TurnErrorKind::Auth);
                            notify_engine = true;
                        }
                    }
                    CanonicalEvent::Notice { severity, message }
                        if severity == "internal" && message == "auth_resolved" =>
                    {
                        if outcome.error_kind == Some(TurnErrorKind::Auth) {
                            outcome.error_kind = None;
                            outcome.error = None;
                            outcome.stop_reason.clear();
                        }
                    }
                    CanonicalEvent::TurnEnd {
                        stop_reason,
                        error,
                        error_kind,
                        ..
                    } => {
                        let preserve_terminal = matches!(
                            outcome.error_kind,
                            Some(TurnErrorKind::LoopAborted | TurnErrorKind::BudgetExceeded)
                        );
                        if !preserve_terminal {
                            outcome.seq = outcome.seq.saturating_add(1);
                            outcome.stop_reason = stop_reason.clone();
                            outcome.error = error.clone();
                            outcome.error_kind = error_kind.clone();
                            notify_engine = true;
                        }
                    }
                    _ => {}
                }
            }
        }

        self.coalesced_buf.clear();
        if self.scratch.capacity() > 64 * 1024 {
            self.scratch.shrink_to(16 * 1024);
        }
        notify_engine
    }
}

fn record_agent_session_id(
    session: &Arc<Session>,
    reg: &Registry,
    assign_lock: &AssignLocks,
    sid: String,
) {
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
            "{}: ACP driver captured session_id {}",
            session.name,
            sid
        );
        reg.persist();
        reg.notify();
        // Offload the one-time assignment file update (`Store::save` uses atomic_write/fsync)
        // so `out-mux-<k>` never calls `atomic_write` or `fsync`.
        let home = reg.home.clone();
        let workdir = session.workdir.to_string_lossy().to_string();
        let name = session.name.clone();
        let reg = reg.clone();
        let assign_lock = assign_lock.clone();
        let _ = std::thread::Builder::new()
            .name("assign-sid".into())
            .spawn(move || {
                if let Ok(store) = protoagent_core::store::Store::open_in(&home, &workdir) {
                    let proj_lock = assign_lock.for_project(&store.workdir);
                    let mut changed = false;
                    {
                        let _guard = proj_lock.lock().unwrap();
                        if let Ok(mut a) = store.get(&name) {
                            if a.agent_session_id.is_empty() {
                                a.agent_session_id = sid;
                                let _ = store.save(&a);
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        reg.projects_changed();
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pty::PtyChild;
    use protoagent_protocol::events::{PermissionOption, UsageScope};
    use protoagent_protocol::{PermissionScope, SessionInfo};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    fn temp_home(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "pa-driver-rt-{tag}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    struct RecordingDriver {
        log: Arc<Mutex<Vec<String>>>,
        next_actions: Arc<Mutex<Vec<DriverAction>>>,
        started: bool,
    }

    impl SessionDriver for RecordingDriver {
        fn on_start(&mut self, _ctx: &StartContext, out: &mut Vec<DriverAction>) {
            self.started = true;
            self.log.lock().unwrap().push("start".into());
            out.append(&mut *self.next_actions.lock().unwrap());
        }
        fn on_stdout(&mut self, chunk: &[u8], out: &mut Vec<DriverAction>) {
            self.log
                .lock()
                .unwrap()
                .push(format!("stdout:{}", String::from_utf8_lossy(chunk)));
            out.append(&mut *self.next_actions.lock().unwrap());
        }
        fn on_tick(&mut self, now_ms: u64, out: &mut Vec<DriverAction>) {
            self.log.lock().unwrap().push(format!("tick:{now_ms}"));
            out.append(&mut *self.next_actions.lock().unwrap());
        }
        fn on_command(&mut self, cmd: DriverCommand, out: &mut Vec<DriverAction>) {
            let label = match cmd {
                DriverCommand::Prompt { text, .. } => format!("cmd:prompt:{text}"),
                DriverCommand::Permission {
                    request_id,
                    decision,
                } => format!("cmd:perm:{request_id}:{decision:?}"),
                DriverCommand::Control { control } => format!("cmd:ctrl:{}", control.label()),
                DriverCommand::Cancel => "cmd:cancel".into(),
            };
            self.log.lock().unwrap().push(label);
            out.append(&mut *self.next_actions.lock().unwrap());
        }
        fn on_host_reply(&mut self, reply: HostReply, out: &mut Vec<DriverAction>) {
            let label = match reply {
                HostReply::Fs { id, .. } => format!("reply:fs:{}", id.0),
                HostReply::Terminal { id, .. } => format!("reply:term:{}", id.0),
                HostReply::BlobPersisted { spill_id, .. } => {
                    format!("reply:blob_ok:{}", spill_id.0)
                }
                HostReply::BlobFailed { spill_id, .. } => format!("reply:blob_err:{}", spill_id.0),
            };
            self.log.lock().unwrap().push(label);
            out.append(&mut *self.next_actions.lock().unwrap());
        }
        fn on_shutdown(&mut self, out: &mut Vec<DriverAction>) {
            self.log.lock().unwrap().push("shutdown".into());
            out.push(DriverAction::CloseStdin);
        }
    }

    struct TestRuntime {
        rt: DriverRuntime,
        session: Arc<Session>,
        reg: Registry,
        log: Arc<Mutex<Vec<String>>>,
        next_actions: Arc<Mutex<Vec<DriverAction>>>,
    }

    fn make_runtime(
        home: &std::path::Path,
        max_usd: Option<f64>,
        policy_ctx: PolicyContext,
    ) -> TestRuntime {
        let reg = Registry::new(home.to_path_buf());
        let env = std::collections::BTreeMap::new();
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &env, |_| {}).unwrap();
        let info = SessionInfo {
            name: "s1".into(),
            workdir: home.display().to_string(),
            status: crate::registry::Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let session = Arc::new(Session {
            headless: true,
            ..Session::new(
                "s1",
                "acp",
                "sleep 10",
                info,
                Some(Arc::clone(&child)),
                home,
            )
        });
        let log = Arc::new(Mutex::new(Vec::new()));
        let next_actions = Arc::new(Mutex::new(Vec::new()));
        let driver = Box::new(RecordingDriver {
            log: Arc::clone(&log),
            next_actions: Arc::clone(&next_actions),
            started: false,
        });
        let mailbox = Arc::clone(
            &session
                .driver_mailbox
                .clone()
                .unwrap_or_else(|| Arc::new(DriverMailbox::new())),
        );
        let rt = DriverRuntime::new(DriverRuntimeInit {
            driver,
            channel: SessionChannel::DedicatedPipe(child),
            mailbox,
            start_ctx: StartContext::default(),
            policy_ctx,
            pricing: PricingCatalog::default(),
            max_usd,
            model_name: "gemini-2.5-pro".into(),
            fs_workers: None,
            fs_policy: None,
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: Some(home.join("s1.wire.jsonl")),
        });
        TestRuntime {
            rt,
            session,
            reg,
            log,
            next_actions,
        }
    }

    #[test]
    fn mailbox_never_starves_host_replies_tick_or_shutdown_when_commands_full() {
        let mb = DriverMailbox::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = Arc::clone(&wakes);
        mb.set_wake(Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }));

        for i in 0..MAX_PENDING_COMMANDS {
            mb.push_command(DriverCommand::Prompt {
                text: format!("p{i}"),
                images: vec![],
            })
            .unwrap();
        }
        assert_eq!(
            mb.push_command(DriverCommand::Prompt {
                text: "overflow".into(),
                images: vec![],
            })
            .unwrap_err(),
            DriverBusy { queue: "commands" }
        );

        // Even with commands completely full, host_replies, tick, and shutdown succeed.
        mb.push_host_reply(HostReply::Fs {
            id: protoagent_core::driver::HostCallId(7),
            res: HostCallResult::Ok(Value::Null),
        })
        .unwrap();
        mb.request_tick(42);
        mb.request_shutdown();

        let home = temp_home("priority");
        let reg = Registry::new(home.clone());
        let env = std::collections::BTreeMap::new();
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &env, |_| {}).unwrap();
        let pid = child.pid;
        let info = SessionInfo {
            name: "s1".into(),
            workdir: home.display().to_string(),
            status: crate::registry::Status::Running,
            pid,
            ..Default::default()
        };
        let session = Arc::new(Session {
            headless: true,
            ..Session::new(
                "s1",
                "acp",
                "sleep 10",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(RecordingDriver {
                log: Arc::clone(&log),
                next_actions: Arc::new(Mutex::new(Vec::new())),
                started: false,
            }),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::new(mb),
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: None,
            fs_policy: None,
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: None,
        });
        let assign_lock = AssignLocks::default();
        rt.drain_high_priority(&session, &reg, &assign_lock);
        rt.drain_commands(&session, &reg, &assign_lock);

        let seen = log.lock().unwrap().clone();
        assert_eq!(seen[0], "start");
        assert_eq!(seen[1], "shutdown");
        assert_eq!(seen[2], "reply:fs:7");
        assert_eq!(seen[3], "tick:42");
        assert_eq!(seen.len(), 4, "commands do not run after shutdown");

        child.kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn hot_path_coalesces_deltas_applies_feed_and_enforces_guards() {
        let home = temp_home("hotpath");
        let policy_ctx = PolicyContext {
            cwd: home.clone(),
            allowed_paths: vec![home.clone()],
            unattended: true,
            max_auto_scope: PermissionScope::Once,
            bypass: false,
        };
        let TestRuntime {
            mut rt,
            session,
            reg,
            log,
            next_actions,
        } = make_runtime(&home, Some(0.01), policy_ctx);
        // Enable in-memory feed so we verify direct Feed::apply_event.
        *session.feed.lock().unwrap() = Some(protoagent_core::feed::Stream::for_kind(
            protoagent_core::agent::AgentKind::Acp,
        ));
        let (_sub_id, rx) = session.hub.subscribe();
        let assign_lock = AssignLocks::default();

        next_actions.lock().unwrap().extend([
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TextDelta {
                    text: "hel".into(),
                    message_id: Some("m1".into()),
                },
            },
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TextDelta {
                    text: "lo".into(),
                    message_id: Some("m1".into()),
                },
            },
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::PermissionRequest {
                    request_id: "r1".into(),
                    tool_call_id: "t1".into(),
                    title: "Read file".into(),
                    kind: "read".into(),
                    input: serde_json::json!({"path": home.join("a.txt").to_string_lossy()}),
                    patch: None,
                    patch_blob: None,
                    options: vec![PermissionOption {
                        option_id: "allow-once".into(),
                        name: "Allow once".into(),
                        kind: "allow_once".into(),
                        scope: PermissionScope::Once,
                    }],
                },
            },
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::Usage(TokenUsage {
                    uncached_input_tokens: 1_000_000,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    reasoning_tokens: 0,
                    scope: UsageScope::TurnDelta,
                    context_used: None,
                    context_window: None,
                    cost_usd: None,
                    cost_estimated: false,
                }),
            },
        ]);

        rt.ensure_started(&session, &reg, &assign_lock);

        // Coalesced TextDelta ("hello") reached Feed directly in memory.
        let feed_guard = session.feed.lock().unwrap();
        let items = &feed_guard.as_ref().unwrap().feed.items;
        assert!(items.iter().any(
            |it| matches!(it, protoagent_core::feed::Item::Text { text, .. } if text == "hello")
        ));
        drop(feed_guard);

        // Hub received a single broadcast batch for the coalesced envelopes.
        let mut broadcast_bytes = Vec::new();
        while let Ok(crate::hub::HubEvent::Output(b)) = rx.try_recv() {
            broadcast_bytes.extend_from_slice(&b);
        }
        let text = String::from_utf8_lossy(&broadcast_bytes);
        assert!(
            text.contains("\"text\":\"hello\""),
            "deltas must coalesce: {text}"
        );
        assert!(
            text.contains("\"kind\":\"budget_exceeded\""),
            "max_usd stop emitted: {text}"
        );

        // PermissionPolicy auto-allowed r1 and max_usd sent Cancel.
        let seen = log.lock().unwrap().clone();
        assert!(
            seen.iter().any(|s| s.contains("cmd:perm:r1:SelectOption")),
            "expected auto-allow permission command, got {seen:?}"
        );
        assert!(
            seen.iter().any(|s| s == "cmd:cancel"),
            "expected max_usd cancel command, got {seen:?}"
        );

        session.child.lock().unwrap().as_ref().unwrap().kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn loop_detector_cancels_on_repeated_identical_errors() {
        let home = temp_home("loop");
        let TestRuntime {
            mut rt,
            session,
            reg,
            log,
            next_actions,
        } = make_runtime(&home, None, PolicyContext::default());
        let assign_lock = AssignLocks::default();

        for i in 0..4 {
            next_actions.lock().unwrap().extend([
                DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::ToolCall {
                        id: format!("t{i}"),
                        title: "Bash".into(),
                        kind: "execute".into(),
                        input: serde_json::json!({"command": "cargo test"}),
                        locations: vec![],
                        patch: None,
                        patch_blob: None,
                    },
                },
                DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::ToolUpdate {
                        id: format!("t{i}"),
                        status: Some("failed".into()),
                        output: Some("test failed: boom".into()),
                        output_blob: None,
                        is_error: true,
                        patch: None,
                        patch_blob: None,
                    },
                },
            ]);
            rt.on_stdout(b"{}\n", &session, &reg, &assign_lock);
        }

        let seen = log.lock().unwrap().clone();
        assert!(
            seen.iter().any(|s| s == "cmd:cancel"),
            "expected loop detector cancel on 4th identical error, got {seen:?}"
        );
        session.child.lock().unwrap().as_ref().unwrap().kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn turn_ended_fingerprints_same_burst_text_and_tools_without_leaking() {
        let home = temp_home("fp-order");
        let TestRuntime {
            mut rt,
            session,
            reg,
            next_actions,
            ..
        } = make_runtime(&home, None, PolicyContext::default());
        let assign_lock = AssignLocks::default();

        next_actions.lock().unwrap().extend([
            DriverAction::Turn(TurnSignal::Started),
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TextDelta {
                    text: "hello".into(),
                    message_id: Some("m1".into()),
                },
            },
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::ToolCall {
                    id: "t1".into(),
                    title: "Read".into(),
                    kind: "read".into(),
                    input: serde_json::json!({}),
                    locations: vec![],
                    patch: None,
                    patch_blob: None,
                },
            },
            DriverAction::Turn(TurnSignal::Ended {
                stop_reason: "end_turn".into(),
            }),
        ]);

        rt.ensure_started(&session, &reg, &assign_lock);

        let expected = TurnFingerprinter::fingerprint(0, "assistant", "hello", &["t1"]);
        let rec = session.turn_recovery.lock().unwrap().clone();
        assert!(!rec.in_progress_turn);
        assert_eq!(rec.turn_fingerprints, vec![expected]);
        assert!(rt.pending_turn_text.is_empty());
        assert!(rt.pending_turn_tools.is_empty());

        session.child.lock().unwrap().as_ref().unwrap().kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ended_then_started_in_one_burst_keeps_in_progress_turn() {
        let home = temp_home("ended-started");
        let TestRuntime {
            mut rt,
            session,
            reg,
            next_actions,
            ..
        } = make_runtime(&home, None, PolicyContext::default());
        let assign_lock = AssignLocks::default();

        // Turn 1 starts with text in burst 1.
        next_actions.lock().unwrap().extend([
            DriverAction::Turn(TurnSignal::Started),
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TextDelta {
                    text: "turn-one".into(),
                    message_id: Some("m1".into()),
                },
            },
        ]);
        rt.ensure_started(&session, &reg, &assign_lock);
        assert!(rt.recovery.in_progress_turn);

        // Turn 1 ends and queued Turn 2 starts in the same burst.
        next_actions.lock().unwrap().extend([
            DriverAction::Turn(TurnSignal::Ended {
                stop_reason: "end_turn".into(),
            }),
            DriverAction::Turn(TurnSignal::Started),
        ]);
        rt.on_stdout(b"{}\n", &session, &reg, &assign_lock);

        let expected = TurnFingerprinter::fingerprint(0, "assistant", "turn-one", &[]);
        let rec = session.turn_recovery.lock().unwrap().clone();
        assert_eq!(rec.turn_fingerprints, vec![expected]);
        assert!(
            rec.in_progress_turn,
            "in_progress_turn must stay true when turn 2 starts in the same burst"
        );

        session.child.lock().unwrap().as_ref().unwrap().kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn turn_started_clears_stale_replay_text_and_tools() {
        let home = temp_home("stale-replay");
        let TestRuntime {
            mut rt,
            session,
            reg,
            next_actions,
            ..
        } = make_runtime(&home, None, PolicyContext::default());
        let assign_lock = AssignLocks::default();

        // Simulate stale replay text/tools left over from session/load.
        next_actions.lock().unwrap().extend([
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TextDelta {
                    text: "replayed".into(),
                    message_id: Some("r1".into()),
                },
            },
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::ToolCall {
                    id: "stale-t".into(),
                    title: "Read".into(),
                    kind: "read".into(),
                    input: serde_json::json!({}),
                    locations: vec![],
                    patch: None,
                    patch_blob: None,
                },
            },
        ]);
        rt.ensure_started(&session, &reg, &assign_lock);
        assert!(!rt.pending_turn_text.is_empty());
        assert!(!rt.pending_turn_tools.is_empty());

        // New turn starts and completes with fresh text only.
        next_actions.lock().unwrap().extend([
            DriverAction::Turn(TurnSignal::Started),
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TextDelta {
                    text: "fresh".into(),
                    message_id: Some("m2".into()),
                },
            },
            DriverAction::Turn(TurnSignal::Ended {
                stop_reason: "end_turn".into(),
            }),
        ]);
        rt.on_stdout(b"{}\n", &session, &reg, &assign_lock);

        let expected = TurnFingerprinter::fingerprint(0, "assistant", "fresh", &[]);
        let rec = session.turn_recovery.lock().unwrap().clone();
        assert_eq!(
            rec.turn_fingerprints,
            vec![expected],
            "stale session/load replay text/tools must not leak into new turn fingerprint"
        );

        session.child.lock().unwrap().as_ref().unwrap().kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn same_burst_replay_before_turn_started_does_not_leak_into_fingerprint() {
        let home = temp_home("burst-replay");
        let TestRuntime {
            mut rt,
            session,
            reg,
            next_actions,
            ..
        } = make_runtime(&home, None, PolicyContext::default());
        let assign_lock = AssignLocks::default();

        next_actions.lock().unwrap().extend([
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TextDelta {
                    text: "replayed".into(),
                    message_id: Some("r1".into()),
                },
            },
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::ToolCall {
                    id: "stale-t".into(),
                    title: "Read".into(),
                    kind: "read".into(),
                    input: serde_json::json!({}),
                    locations: vec![],
                    patch: None,
                    patch_blob: None,
                },
            },
            DriverAction::Turn(TurnSignal::Started),
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TextDelta {
                    text: "fresh".into(),
                    message_id: Some("m1".into()),
                },
            },
            DriverAction::Turn(TurnSignal::Ended {
                stop_reason: "end_turn".into(),
            }),
        ]);
        rt.ensure_started(&session, &reg, &assign_lock);

        let expected = TurnFingerprinter::fingerprint(0, "assistant", "fresh", &[]);
        let rec = session.turn_recovery.lock().unwrap().clone();
        assert_eq!(
            rec.turn_fingerprints,
            vec![expected],
            "same-burst replay text/tools before TurnSignal::Started must not leak into fingerprint"
        );
        assert!(!rec.in_progress_turn);

        session.child.lock().unwrap().as_ref().unwrap().kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn refused_non_control_write_emits_notice_and_clears_busy_turn() {
        let home = temp_home("refused-write");
        let TestRuntime {
            mut rt,
            session,
            reg,
            next_actions,
            ..
        } = make_runtime(&home, None, PolicyContext::default());
        let assign_lock = AssignLocks::default();

        // Fill stdin above STDIN_USER_SOFT_LIMIT (+ pipe buffer slack).
        let child = session.child.lock().unwrap().clone().unwrap();
        child
            .write(&vec![
                b'x';
                crate::channel::STDIN_USER_SOFT_LIMIT + (256 << 10)
            ])
            .unwrap();

        next_actions.lock().unwrap().extend([
            DriverAction::Turn(TurnSignal::Started),
            DriverAction::WriteStdin {
                bytes: vec![b'p'; 256 << 10],
                is_control_reply: false,
            },
        ]);
        rt.ensure_started(&session, &reg, &assign_lock);

        assert!(
            session.snapshot().idle,
            "refused non-control write must clear busy turn state"
        );
        assert!(!session.turn_recovery.lock().unwrap().in_progress_turn);
        let log_text =
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(4096)).into_owned();
        assert!(
            log_text.contains("prompt write refused"),
            "expected error notice in log, got: {log_text}"
        );
        assert!(
            log_text.contains("write_refused"),
            "expected TurnEnd(write_refused) in log, got: {log_text}"
        );

        // Child must be terminated so the session cannot remain wedged with a stuck prompt id.
        let mut reader = child.take_reader_file().unwrap();
        let mut buf = [0u8; 64];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let saw_eof = loop {
            match std::io::Read::read(&mut reader, &mut buf) {
                Ok(0) => break true,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        break false;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("unexpected error reading child stdout: {e}"),
            }
        };
        assert!(
            saw_eof,
            "refused non-control write must terminate the child process"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn wire_ring_scans_all_secret_keys_case_insensitively_and_redacts() {
        for key in [
            "authenticate",
            "AUTHENTICATE",
            "AuThEnTiCaTe",
            "token",
            "accessToken",
            "SECRET",
            "api_key",
            "API_KEY",
            "apikey",
            "authorization",
            "Authorization",
            "bearer",
            "Bearer",
            "cookie",
            "Set-Cookie",
        ] {
            assert!(
                contains_secret_key_ascii(key.as_bytes()),
                "expected secret key detection for {key}"
            );
        }
        assert!(!contains_secret_key_ascii(
            br#"{"jsonrpc":"2.0","method":"session/update","params":{"text":"hello world"}}"#
        ));

        let mut ring = WireRing::new(WIRE_RING_MAX_BYTES, WIRE_DISK_MAX_BYTES);
        let plain = br#"{"jsonrpc":"2.0","method":"session/update","params":{"text":"plain"}}"#;
        ring.push(WireDir::In, plain, 100);
        assert_eq!(ring.frames()[0].payload, plain);

        let auth = br#"{"jsonrpc":"2.0","id":1,"method":"authenticate","params":{"methodId":"oauth","code":"super-secret-code"}}"#;
        ring.push(WireDir::Out, auth, 101);
        let auth_text = String::from_utf8_lossy(&ring.frames()[1].payload);
        assert!(
            !auth_text.contains("super-secret-code"),
            "leaked: {auth_text}"
        );
        assert!(auth_text.contains("[REDACTED]"));

        let nested = br#"{"headers":{"Authorization":"Bearer eyJhbGciOiJIUzI1NiJ9.secret"},"api_key":"sk-live-123","nested":{"cookie":"sid=xyz"}}"#;
        ring.push(WireDir::In, nested, 102);
        let nested_text = String::from_utf8_lossy(&ring.frames()[2].payload);
        assert!(
            !nested_text.contains("eyJhbGciOiJIUzI1NiJ9"),
            "leaked: {nested_text}"
        );
        assert!(
            !nested_text.contains("sk-live-123"),
            "leaked: {nested_text}"
        );
        assert!(!nested_text.contains("sid=xyz"), "leaked: {nested_text}");

        // Embedded Bearer substring inside a normal field name is still redacted.
        let bearer_msg = br#"{"msg":"failed with Bearer topsecret999"}"#;
        ring.push(WireDir::In, bearer_msg, 103);
        let bearer_text = String::from_utf8_lossy(&ring.frames()[3].payload);
        assert!(
            !bearer_text.contains("topsecret999"),
            "leaked: {bearer_text}"
        );
        assert!(bearer_text.contains("[REDACTED]"));

        // Malformed non-JSON frame with secret key never leaks raw secret bytes.
        let broken = br#"{broken "token": "raw-leak-value""#;
        ring.push(WireDir::In, broken, 104);
        let broken_text = String::from_utf8_lossy(&ring.frames()[4].payload);
        assert!(
            !broken_text.contains("raw-leak-value"),
            "leaked: {broken_text}"
        );
        assert!(broken_text.contains("[REDACTED"));

        // Env/header {name, value} pair, API_KEY=sk-.., nested JSON string, Cookie, Basic auth.
        for (raw, leak) in [
            (
                br#"{"env":[{"name":"GITHUB_TOKEN","value":"ghp_secretvalue123"}]}"#.as_slice(),
                "ghp_secretvalue123",
            ),
            (
                br#"{"output":"OPENAI_API_KEY=sk-proj-secret999"}"#.as_slice(),
                "sk-proj-secret999",
            ),
            (
                br#"{"payload":"{\"api_key\":\"nested-secret-42\"}"}"#.as_slice(),
                "nested-secret-42",
            ),
            (
                br#"{"headers":[{"name":"Cookie","value":"session=abc123"}]}"#.as_slice(),
                "session=abc123",
            ),
            (
                br#"{"header":"Authorization: Basic dXNlcjpwYXNz"}"#.as_slice(),
                "dXNlcjpwYXNz",
            ),
        ] {
            ring.push(WireDir::In, raw, 105);
            let txt = String::from_utf8_lossy(&ring.frames().back().unwrap().payload);
            assert!(!txt.contains(leak), "secret leaked in {txt}");
            assert!(txt.contains("[REDACTED]"), "missing marker in {txt}");
        }
    }

    #[test]
    fn wire_ring_redacts_user_input_answers_on_disk() {
        let home = temp_home("wire_answers");
        let path = home.join("s1.wire.jsonl");
        let mut ring = WireRing::new(WIRE_RING_MAX_BYTES, WIRE_DISK_MAX_BYTES);
        let raw = br#"{"id":10,"result":{"answers":{"q1":{"answers":["hunter2"]},"db_password":{"answers":["s3cr3t"]}}}}"#;
        ring.push(WireDir::Out, raw, 100);
        ring.flush_to_disk(&path).unwrap();
        let disk = std::fs::read_to_string(&path).unwrap();
        assert!(!disk.contains("hunter2"), "answer leaked to disk: {disk}");
        assert!(!disk.contains("s3cr3t"), "password leaked to disk: {disk}");
        assert!(
            disk.contains("[REDACTED]"),
            "missing redaction marker on disk: {disk}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn wire_ring_enforces_overhead_accounting_for_tiny_frames() {
        let mut ring = WireRing::new(WIRE_RING_MAX_BYTES, WIRE_DISK_MAX_BYTES);
        for i in 0..10_000u64 {
            ring.push(WireDir::In, b"x", i);
        }
        assert!(
            ring.total_bytes() <= WIRE_RING_MAX_BYTES,
            "total_bytes exceeded cap: {}",
            ring.total_bytes()
        );
        assert!(
            ring.len() < 4096,
            "tiny frames must be evicted with overhead accounting, got {} entries",
            ring.len()
        );
    }

    #[test]
    fn wire_ring_enforces_ram_cap_and_disk_cap_and_auto_flushes() {
        // RAM cap eviction (256 KiB, accounting for per-frame overhead).
        let mut ring = WireRing::new(WIRE_RING_MAX_BYTES, WIRE_DISK_MAX_BYTES);
        let chunk = vec![b'a'; 64 * 1024];
        for i in 0..8u64 {
            ring.push(WireDir::In, &chunk, i);
        }
        assert!(ring.total_bytes() <= WIRE_RING_MAX_BYTES);
        assert_eq!(ring.len(), 3);

        // Disk cap truncation (test with small cap = 1024 bytes, and verify real default = 2 MiB).
        assert_eq!(WIRE_DISK_MAX_BYTES, 2 << 20);
        let home = temp_home("wire_disk");
        let path = home.join("s1.wire.jsonl");
        let mut small = WireRing::new(4096, 1024);
        for i in 0..40u64 {
            let line = format!(r#"{{"n":{i},"pad":"xxxxxxxxxxxxxxxxxxxxxxxxxxxx"}}"#);
            small.push(WireDir::In, line.as_bytes(), i);
            small.flush_to_disk(&path).unwrap();
        }
        let disk_len = std::fs::metadata(&path).unwrap().len();
        assert!(disk_len <= 1024, "wire.jsonl exceeded cap: {disk_len}");
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            content.contains(r#"\"n\":39"#),
            "must keep newest frames: {content}"
        );
        assert!(
            !content.contains(r#"\"n\":0"#),
            "must drop oldest frames: {content}"
        );

        // Auto-flush on -32603, parse error, and crash exit via DriverRuntime.
        for (tag, line, exit_code) in [
            (
                "internal_err",
                br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"boom"}}
"#
                .as_slice(),
                0,
            ),
            (
                "parse_err",
                br#"{not valid json
"#
                .as_slice(),
                0,
            ),
            (
                "crash_exit",
                br#"{"jsonrpc":"2.0","method":"session/update","params":{}}
"#
                .as_slice(),
                137,
            ),
        ] {
            let h = temp_home(tag);
            let mut t = make_runtime(&h, None, PolicyContext::default());
            let assign_lock = AssignLocks::default();
            let wp = h.join("s1.wire.jsonl");
            assert!(!wp.exists());
            t.rt.on_stdout(line, &t.session, &t.reg, &assign_lock);
            if exit_code != 0 {
                assert!(!wp.exists(), "clean line must not flush before crash");
                t.rt.on_exit(exit_code);
            }
            assert!(wp.exists(), "{tag} must flush wire.jsonl");
            if let Some(child) = t.session.child.lock().unwrap().clone() {
                child.kill();
            }
            let _ = std::fs::remove_dir_all(&h);
        }

        // Valid oversized frame (> 256 KiB) must NOT trigger a wire.jsonl flush.
        {
            let h = temp_home("valid_oversized");
            let mut t = make_runtime(&h, None, PolicyContext::default());
            let assign_lock = AssignLocks::default();
            let wp = h.join("s1.wire.jsonl");
            let mut big = Vec::with_capacity(WIRE_LINE_ACCUM_CAP + 1024);
            big.extend_from_slice(br#"{"jsonrpc":"2.0","text":""#);
            big.resize(WIRE_LINE_ACCUM_CAP + 512, b'A');
            big.extend_from_slice(br#""}"#);
            big.push(b'\n');
            t.rt.on_stdout(&big, &t.session, &t.reg, &assign_lock);
            assert!(
                !wp.exists(),
                "valid oversized frame must not flush wire.jsonl"
            );
            if let Some(child) = t.session.child.lock().unwrap().clone() {
                child.kill();
            }
            let _ = std::fs::remove_dir_all(&h);
        }

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn fs_workers_pending_spill_fifo_orders_coalesces_and_unblocks_on_failure() {
        let home = temp_home("spill_fifo");
        let logs = home.join("logs");
        let cwd = home.join("work");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        let blobs = Arc::new(crate::blobs::BlobStore::new(logs));
        let workers =
            Arc::new(FsWorkers::spawn(Arc::clone(&blobs), Arc::new(HashSet::new)).unwrap());
        let reg = Registry::new(home.clone());
        let env = std::collections::BTreeMap::new();
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &env, |_| {}).unwrap();
        let info = SessionInfo {
            name: "s1".into(),
            workdir: cwd.display().to_string(),
            status: crate::registry::Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let mb = Arc::new(DriverMailbox::new());
        let session = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "s1",
                "acp",
                "sleep 10",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        let log = Arc::new(Mutex::new(Vec::new()));
        let next_actions = Arc::new(Mutex::new(Vec::new()));
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(RecordingDriver {
                log: Arc::clone(&log),
                next_actions: Arc::clone(&next_actions),
                started: false,
            }),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: Some(Arc::clone(&workers)),
            fs_policy: Some(FsPathPolicy::new(cwd, vec![], false)),
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: Some(home.join("s1.wire.jsonl")),
        });
        let assign_lock = AssignLocks::default();

        // 1. Emit SpillBlob + subsequent TextDeltas; deltas must be held and coalesced in FIFO.
        {
            let mut na = next_actions.lock().unwrap();
            na.push(DriverAction::SpillBlob {
                spill_id: SpillId(1),
                mime: "text/plain".into(),
                preview: "big-preview".into(),
                bytes: vec![b'B'; 4096],
            });
            for i in 0..10 {
                na.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::TextDelta {
                        message_id: Some("m1".into()),
                        text: format!("d{i}"),
                    },
                });
            }
        }
        rt.on_stdout(b"trigger\n", &session, &reg, &assign_lock);
        assert_eq!(rt.in_flight_spill_len(), 1);
        assert_eq!(
            rt.pending_spill_len(),
            2,
            "SpillBarrier + coalesced deltas must be held in FIFO"
        );

        // Wait for real blob-io worker to enqueue BlobPersisted in isolated blob_replies queue.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if !mb.blob_replies.lock().unwrap().is_empty() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for blob-io"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        rt.drain_high_priority(&session, &reg, &assign_lock);
        assert_eq!(rt.in_flight_spill_len(), 0);
        assert_eq!(rt.pending_spill_len(), 0);
        let log_text =
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(8192)).into_owned();
        assert!(
            log_text.contains("d0d1d2d3d4d5d6d7d8d9"),
            "coalesced FIFO events must flush after BlobPersisted: {log_text}"
        );

        // 2. Exceeding MAX_CONCURRENT_SPILLS (8) replies immediately with BlobFailed.
        {
            let mut na = next_actions.lock().unwrap();
            for i in 10..20u64 {
                na.push(DriverAction::SpillBlob {
                    spill_id: SpillId(i),
                    mime: "text/plain".into(),
                    preview: "p".into(),
                    bytes: b"x".to_vec(),
                });
            }
        }
        rt.on_stdout(b"burst\n", &session, &reg, &assign_lock);
        let seen = log.lock().unwrap().clone();
        assert!(
            seen.iter().any(|s| s.starts_with("reply:blob_err:18")),
            "9th concurrent spill must fail immediately: {seen:?}"
        );

        // 3. Overflowing MAX_PENDING_SPILL_EVENTS (256) fails in-flight spills, drains FIFO,
        //    AND processes all rejected events with zero drops.
        let total_notices = MAX_PENDING_SPILL_EVENTS + 5;
        {
            let mut na = next_actions.lock().unwrap();
            for i in 0..total_notices {
                na.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Notice {
                        severity: "info".into(),
                        message: format!("ovf_{i}_end"),
                    },
                });
            }
        }
        rt.on_stdout(b"overflow\n", &session, &reg, &assign_lock);
        assert_eq!(
            rt.in_flight_spill_len(),
            0,
            "overflow must fail in-flight spills"
        );
        assert_eq!(
            rt.pending_spill_len(),
            0,
            "overflow must drain pending FIFO"
        );
        let ovf_log =
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(64 * 1024)).into_owned();
        for i in 0..total_notices {
            let needle = format!("ovf_{i}_end");
            assert!(ovf_log.contains(&needle), "lost overflow event {needle}");
        }

        child.kill();
        drop(workers);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn spill_barriers_preserve_multi_spill_and_turn_order_and_isolate_blob_replies() {
        /// Driver that emits SpillBlob / EmitFeed / Turn actions and converts BlobPersisted
        /// replies into visible marker notices so exact log order is asserted.
        struct SpillOrderDriver {
            script: Vec<DriverAction>,
        }
        impl SessionDriver for SpillOrderDriver {
            fn on_start(&mut self, _: &StartContext, _: &mut Vec<DriverAction>) {}
            fn on_command(&mut self, _: DriverCommand, _: &mut Vec<DriverAction>) {}
            fn on_stdout(&mut self, _: &[u8], out: &mut Vec<DriverAction>) {
                out.append(&mut self.script);
            }
            fn on_host_reply(&mut self, reply: HostReply, out: &mut Vec<DriverAction>) {
                match reply {
                    HostReply::BlobPersisted { spill_id, .. } => {
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::Notice {
                                severity: "info".into(),
                                message: format!("SPILL_{}", spill_id.0),
                            },
                        });
                    }
                    HostReply::BlobFailed { spill_id, .. } => {
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::Notice {
                                severity: "warning".into(),
                                message: format!("SPILL_ERR_{}", spill_id.0),
                            },
                        });
                    }
                    _ => {}
                }
            }
            fn on_tick(&mut self, _: u64, _: &mut Vec<DriverAction>) {}
            fn on_shutdown(&mut self, _: &mut Vec<DriverAction>) {}
        }

        let home = temp_home("barrier_order");
        let logs = home.join("logs");
        let cwd = home.join("work");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        let blobs = Arc::new(crate::blobs::BlobStore::new(logs));
        let workers =
            Arc::new(FsWorkers::spawn(Arc::clone(&blobs), Arc::new(HashSet::new)).unwrap());
        let reg = Registry::new(home.clone());
        let env = std::collections::BTreeMap::new();
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &env, |_| {}).unwrap();
        let info = SessionInfo {
            name: "s1".into(),
            workdir: cwd.display().to_string(),
            status: crate::registry::Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let mb = Arc::new(DriverMailbox::new());
        let session = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "s1",
                "acp",
                "sleep 10",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(SpillOrderDriver {
                script: vec![
                    DriverAction::Turn(TurnSignal::Started),
                    DriverAction::SpillBlob {
                        spill_id: SpillId(1),
                        mime: "text/plain".into(),
                        preview: "p1".into(),
                        bytes: b"one".to_vec(),
                    },
                    DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TextDelta {
                            message_id: Some("m".into()),
                            text: "SEG_AAA".into(),
                        },
                    },
                    DriverAction::SpillBlob {
                        spill_id: SpillId(2),
                        mime: "text/plain".into(),
                        preview: "p2".into(),
                        bytes: b"two".to_vec(),
                    },
                    DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TextDelta {
                            message_id: Some("m".into()),
                            text: "SEG_BBB".into(),
                        },
                    },
                    DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: "end_turn".into(),
                    }),
                ],
            }),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: Some(Arc::clone(&workers)),
            fs_policy: Some(FsPathPolicy::new(cwd, vec![], false)),
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: Some(home.join("s1.wire.jsonl")),
        });
        let assign_lock = AssignLocks::default();

        // Saturate host_replies (32 fs replies) BEFORE spills finish: blob_replies must NOT drop!
        for i in 0..MAX_INFLIGHT_HOST_CALLS {
            mb.push_host_reply(HostReply::Fs {
                id: protoagent_core::driver::HostCallId(i as u64 + 1),
                res: HostCallResult::Ok(serde_json::json!({})),
            })
            .unwrap();
        }
        assert!(mb
            .push_host_reply(HostReply::Fs {
                id: protoagent_core::driver::HostCallId(999),
                res: HostCallResult::Ok(serde_json::json!({})),
            })
            .is_err());

        rt.on_stdout(b"go\n", &session, &reg, &assign_lock);
        assert_eq!(rt.in_flight_spill_len(), 2);

        // Wait for both blob-io replies to arrive in isolated blob_replies even while host_replies is full!
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while mb.blob_replies.lock().unwrap().len() < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "blob replies dropped or stalled when host_replies was full"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        // Reverse the two blob replies (resolve SpillId(2) BEFORE SpillId(1)).
        {
            let mut q = mb.blob_replies.lock().unwrap();
            let first = q.pop_front().unwrap();
            q.push_back(first);
        }

        // Drain: must emit SPILL_1 -> SEG_AAA -> SPILL_2 -> SEG_BBB, and finalize Turn fingerprint
        // with pending_turn_text cleared.
        rt.drain_high_priority(&session, &reg, &assign_lock);
        assert_eq!(rt.in_flight_spill_len(), 0);
        assert_eq!(rt.pending_spill_len(), 0);
        assert!(
            rt.pending_turn_text.is_empty(),
            "Turn(Ended) must clear pending_turn_text after draining FIFO"
        );
        assert_eq!(
            rt.recovery.turn_fingerprints.len(),
            1,
            "Turn(Ended) must record fingerprint after held feed events"
        );

        let log_text =
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(8192)).into_owned();
        let p1 = log_text.find("SPILL_1").expect("missing SPILL_1");
        let pa = log_text.find("SEG_AAA").expect("missing SEG_AAA");
        let p2 = log_text.find("SPILL_2").expect("missing SPILL_2");
        let pb = log_text.find("SEG_BBB").expect("missing SEG_BBB");
        assert!(
            p1 < pa && pa < p2 && p2 < pb,
            "out-of-order feed log: {log_text}"
        );

        child.kill();
        drop(workers);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn codex_app_server_driver_runtime_dedicated_pipe_handshake_turn_approval_and_usage() {
        if protoagent_sys::OwnCommand::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("python3 not installed, skipping codex driver_runtime pipe test");
            return;
        }
        let home = temp_home("codex_pipe");
        let cwd = home.join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let target_file = cwd.join("Cargo.toml");
        std::fs::write(&target_file, "[package]\nname = \"demo\"\n").unwrap();

        let script = r#"import json, sys

def send(obj):
    assert "jsonrpc" not in obj, obj
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    assert "jsonrpc" not in msg, f"unexpected jsonrpc field: {msg}"
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({"id": mid, "result": {"userAgent": "codex/0.180.0 (linux)"}})
    elif method == "initialized":
        continue
    elif method == "thread/start":
        p = msg.get("params") or {}
        assert "effort" not in p, msg
        ap = p.get("approvalPolicy")
        if ap is not None and ap not in ("untrusted", "on-request", "never"):
            send({"id": mid, "error": {"code": -32600, "message": f"unknown approvalPolicy variant: {ap!r}"}})
            continue
        send({"id": mid, "result": {"thread": {"id": "thr-pipe-1", "model": "gpt-5-codex"}}})
    elif method == "turn/interrupt":
        p = msg.get("params") or {}
        if not p.get("turnId"):
            send({"id": mid, "error": {"code": -32602, "message": "turnId required"}})
        else:
            send({"id": mid, "result": {}})
    elif method == "turn/start":
        p = msg.get("params") or {}
        ap = p.get("approvalPolicy")
        if ap is not None and ap not in ("untrusted", "on-request", "never"):
            send({"id": mid, "error": {"code": -32600, "message": f"unknown approvalPolicy variant: {ap!r}"}})
            continue
        sp = p.get("sandboxPolicy")
        if not isinstance(sp, dict) or sp.get("type") not in ("readOnly", "workspaceWrite", "dangerFullAccess"):
            send({"id": mid, "error": {"code": -32600, "message": f"invalid sandboxPolicy: {sp!r}"}})
            continue
        for item in p.get("input") or []:
            assert item.get("type") in ("text", "localImage"), item
        send({"id": mid, "result": {"turn": {"id": "turn-pipe-1"}}})
        send({"method": "turn/started", "params": {"threadId": "thr-pipe-1", "turn": {"id": "turn-pipe-1"}}})
        d1 = json.dumps({"method": "item/agentMessage/delta", "params": {"itemId": "m1", "delta": "hel"}})
        d2 = json.dumps({"method": "item/agentMessage/delta", "params": {"itemId": "m1", "delta": "lo"}})
        sys.stdout.write(d1 + "\n" + d2 + "\n")
        sys.stdout.flush()
        # Safe read-only command auto-allowed by PermissionPolicy.
        send({
            "id": 7001,
            "method": "item/commandExecution/requestApproval",
            "params": {"itemId": "c1", "command": ["git", "status"]}
        })
        r1 = json.loads(sys.stdin.readline())
        assert r1["id"] == 7001 and r1["result"]["decision"] == "accept", r1
        # Mutating command requires human decision.
        send({
            "id": 7002,
            "method": "item/commandExecution/requestApproval",
            "params": {"itemId": "c2", "command": ["sh", "-c", "rm -f tmp; echo ok"]}
        })
        r2 = json.loads(sys.stdin.readline())
        assert r2["id"] == 7002 and r2["result"]["decision"] == "accept", r2
        send({
            "method": "thread/tokenUsage/updated",
            "params": {
                "tokenUsage": {
                    "total": {"inputTokens": 1000, "cachedInputTokens": 500, "cacheWriteInputTokens": 100, "outputTokens": 100},
                    "modelContextWindow": 200000
                }
            }
        })
        send({"method": "turn/completed", "params": {"turn": {"id": "turn-pipe-1", "status": "completed"}}})
"#;
        let script_path = home.join("mock_codex.py");
        std::fs::write(&script_path, script).unwrap();
        let cmd = format!("python3 {}", script_path.display());
        let env = std::collections::BTreeMap::new();
        let child = PtyChild::spawn_pipes(&cmd, cwd.to_str().unwrap(), &env, |_| {}).unwrap();
        let mut reader = child.take_reader_file().unwrap();

        let reg = Registry::new(home.clone());
        let info = SessionInfo {
            name: "cx1".into(),
            workdir: cwd.display().to_string(),
            status: crate::registry::Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let mb = Arc::new(DriverMailbox::new());
        let session = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new("cx1", "codex", &cmd, info, Some(Arc::clone(&child)), &home)
        });
        let driver = protoagent_core::driver::create_driver(
            protoagent_protocol::agent::HeadlessTransport::CodexAppServer,
            &protoagent_core::acp::AcpProfileCfg::default(),
        );
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver,
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext {
                cwd: cwd.clone(),
                now_ms: now_unix_ms(),
                ..Default::default()
            },
            policy_ctx: PolicyContext {
                cwd: cwd.clone(),
                allowed_paths: vec![cwd],
                unattended: false,
                max_auto_scope: protoagent_protocol::PermissionScope::Once,
                bypass: false,
            },
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: "gpt-5-codex".into(),
            fs_workers: None,
            fs_policy: None,
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: Some(home.join("cx1.wire.jsonl")),
        });
        let assign_lock = AssignLocks::default();
        rt.ensure_started(&session, &reg, &assign_lock);

        let mut buf = [0u8; 8192];
        let mut sent_prompt = false;
        let mut sent_human = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match std::io::Read::read(&mut reader, &mut buf) {
                Ok(0) => break,
                Ok(n) => rt.on_stdout(&buf[..n], &session, &reg, &assign_lock),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(e) => panic!("read child stdout: {e}"),
            }
            if !sent_prompt && session.snapshot().agent_session_id == "thr-pipe-1" {
                sent_prompt = true;
                mb.push_command(DriverCommand::Prompt {
                    text: "run demo".into(),
                    images: Vec::new(),
                })
                .unwrap();
                rt.drain_commands(&session, &reg, &assign_lock);
            }
            let log_text =
                String::from_utf8_lossy(&session.log.lock().unwrap().tail(16384)).into_owned();
            if !sent_human && log_text.contains(r#""request_id":"7002""#) {
                sent_human = true;
                mb.push_command(DriverCommand::Permission {
                    request_id: "7002".into(),
                    decision: PermissionDecision::SelectOption {
                        option_id: "accept".into(),
                    },
                })
                .unwrap();
                rt.drain_commands(&session, &reg, &assign_lock);
            }
            if log_text.contains(r#""event":"turn_end""#) && log_text.contains("end_turn") {
                assert!(
                    log_text.contains("hello"),
                    "expected coalesced delta: {log_text}"
                );
                assert!(
                    log_text.contains(r#""uncached_input_tokens":400"#),
                    "expected uncached_input_tokens=400 (1000-600): {log_text}"
                );
                assert!(
                    log_text.contains(r#""cost_estimated":true"#),
                    "expected PricingCatalog estimate: {log_text}"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for codex pipe turn completion, log={log_text}"
            );
        }

        child.kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn codex_app_server_driver_runtime_burst_spill_ordering_and_transport_errors() {
        let home = temp_home("codex_burst_err");
        let logs = home.join("logs");
        let cwd = home.join("work");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        let blobs = Arc::new(crate::blobs::BlobStore::new(logs));
        let workers =
            Arc::new(FsWorkers::spawn(Arc::clone(&blobs), Arc::new(HashSet::new)).unwrap());
        let reg = Registry::new(home.clone());
        let env = std::collections::BTreeMap::new();
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &env, |_| {}).unwrap();
        let info = SessionInfo {
            name: "cx2".into(),
            workdir: cwd.display().to_string(),
            status: crate::registry::Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let mb = Arc::new(DriverMailbox::new());
        let session = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "cx2",
                "codex",
                "sleep 10",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        let wire_path = home.join("cx2.wire.jsonl");
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(
                protoagent_core::driver::codex_rpc::CodexAppServerDriver::new(
                    protoagent_core::acp::AcpProfileCfg::default(),
                ),
            ),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext {
                cwd: cwd.clone(),
                now_ms: 1000,
                ..Default::default()
            },
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: "gpt-5-codex".into(),
            fs_workers: Some(Arc::clone(&workers)),
            fs_policy: Some(FsPathPolicy::new(cwd, vec![], false)),
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: Some(wire_path.clone()),
        });
        let assign_lock = AssignLocks::default();
        rt.ensure_started(&session, &reg, &assign_lock);
        rt.on_stdout(
            b"{\"id\":1,\"result\":{\"userAgent\":\"codex/0.180.0\"}}\n{\"id\":2,\"result\":{\"thread\":{\"id\":\"thr-b\"}}}\n",
            &session,
            &reg,
            &assign_lock,
        );

        // Emit turn/started, two >256 KiB spills interleaved with deltas, and turn/completed
        // in one stdout burst (no "jsonrpc").
        let big_out = "O".repeat(260 * 1024);
        let big_diff = "D".repeat(260 * 1024);
        let mut burst = String::new();
        burst.push_str("{\"method\":\"turn/started\",\"params\":{\"turn\":{\"id\":\"tb1\"}}}\n");
        burst.push_str(&format!(
            "{{\"method\":\"item/completed\",\"params\":{{\"item\":{{\"id\":\"cmd-b\",\"type\":\"commandExecution\",\"status\":\"completed\",\"aggregatedOutput\":\"{big_out}\"}}}}}}\n"
        ));
        burst.push_str(
            "{\"method\":\"item/agentMessage/delta\",\"params\":{\"itemId\":\"mb1\",\"delta\":\"MID_MARK\"}}\n",
        );
        burst.push_str(&format!(
            "{{\"method\":\"turn/diff/updated\",\"params\":{{\"turnId\":\"tb1\",\"diff\":\"{big_diff}\"}}}}\n"
        ));
        burst.push_str(
            "{\"method\":\"item/agentMessage/delta\",\"params\":{\"itemId\":\"mb1\",\"delta\":\"END_MARK\"}}\n",
        );
        burst.push_str(
            "{\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"tb1\",\"status\":\"completed\"}}}\n",
        );
        rt.on_stdout(burst.as_bytes(), &session, &reg, &assign_lock);
        assert_eq!(rt.in_flight_spill_len(), 2);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while mb.blob_replies.lock().unwrap().len() < 2 {
            assert!(std::time::Instant::now() < deadline, "blob-io timed out");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // Reverse reply order to verify FIFO spill barrier preserves exact burst ordering.
        {
            let mut q = mb.blob_replies.lock().unwrap();
            let first = q.pop_front().unwrap();
            q.push_back(first);
        }
        rt.drain_high_priority(&session, &reg, &assign_lock);
        assert_eq!(rt.in_flight_spill_len(), 0);
        assert_eq!(rt.pending_spill_len(), 0);

        let log_text =
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(32 * 1024)).into_owned();
        let p_cmd = log_text.find("cmd-b").expect("cmd-b event");
        let p_mid = log_text.find("MID_MARK").expect("MID_MARK");
        let p_diff = log_text.find("turn-diff:tb1").expect("turn-diff:tb1");
        let p_end = log_text.find("END_MARK").expect("END_MARK");
        let p_done = log_text.find(r#""event":"turn_end""#).expect("turn_end");
        assert!(
            p_cmd < p_mid && p_mid < p_diff && p_diff < p_end && p_end < p_done,
            "burst ordering violated: {p_cmd} {p_mid} {p_diff} {p_end} {p_done}"
        );

        // Secret frame + malformed frame trigger redacted off-shard wire.jsonl flush.
        rt.on_stdout(
            br#"{"method":"remoteControl/status/changed","params":{"accessToken":"secret-tok-123","env":[{"name":"OPENAI_API_KEY","value":"sk-secret-456"}]}}
{malformed
"#,
            &session,
            &reg,
            &assign_lock,
        );
        let (tx, rx) = crossbeam_channel::bounded(1);
        mb.request_wire_flush_ack(tx);
        rt.drain_high_priority(&session, &reg, &assign_lock);
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let wire_text = loop {
            if let Ok(text) = std::fs::read_to_string(&wire_path) {
                if text.contains("[REDACTED]") {
                    break text;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for off-shard wire.jsonl flush"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(!wire_text.contains("secret-tok-123"), "leaked: {wire_text}");
        assert!(!wire_text.contains("sk-secret-456"), "leaked: {wire_text}");
        assert!(wire_text.contains("[REDACTED]"), "expected redaction");

        // on_eof fails any remaining in-flight spill cleanly without stalling.
        let spill3 = format!(
            "{{\"method\":\"turn/diff/updated\",\"params\":{{\"turnId\":\"tb2\",\"diff\":\"{big_diff}\"}}}}\n"
        );
        rt.on_stdout(spill3.as_bytes(), &session, &reg, &assign_lock);
        assert_eq!(rt.in_flight_spill_len(), 1);
        rt.on_eof(&session, &reg, &assign_lock);
        assert_eq!(rt.in_flight_spill_len(), 0);
        assert_eq!(rt.pending_spill_len(), 0);

        child.kill();
        drop(workers);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn codex_subagent_cumulative_usage_does_not_clobber_root_max_usd_and_argv_denylist() {
        let home = temp_home("codex_sub_budget");
        let cwd = home.join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let reg = Registry::new(home.clone());
        let env = std::collections::BTreeMap::new();
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &env, |_| {}).unwrap();
        let info = SessionInfo {
            name: "cx3".into(),
            workdir: cwd.display().to_string(),
            status: crate::registry::Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let mb = Arc::new(DriverMailbox::new());
        let session = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "cx3",
                "codex",
                "sleep 10",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(
                protoagent_core::driver::codex_rpc::CodexAppServerDriver::new(
                    protoagent_core::acp::AcpProfileCfg::default(),
                ),
            ),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext {
                cwd: cwd.clone(),
                now_ms: 1000,
                ..Default::default()
            },
            policy_ctx: PolicyContext {
                cwd,
                allowed_paths: Vec::new(),
                unattended: true,
                max_auto_scope: protoagent_protocol::PermissionScope::Once,
                bypass: false,
            },
            pricing: PricingCatalog::default(),
            max_usd: Some(0.15),
            model_name: "gpt-5-codex".into(),
            fs_workers: None,
            fs_policy: None,
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: None,
        });
        let assign_lock = AssignLocks::default();
        rt.ensure_started(&session, &reg, &assign_lock);
        rt.on_stdout(
            b"{\"id\":1,\"result\":{\"userAgent\":\"codex/0.180.0\"}}\n{\"id\":2,\"result\":{\"thread\":{\"id\":\"thr-root\"}}}\n",
            &session,
            &reg,
            &assign_lock,
        );
        // Root cumulative usage: 100k uncached input ($0.125) -> under $0.15 budget.
        // Subagent cumulative usage: 30k uncached input ($0.0375) -> combined $0.1625 > $0.15!
        // Also send a denylisted argv command with spaces -> must AutoDeny (never AskHuman).
        rt.on_stdout(
            concat!(
                "{\"method\":\"thread/tokenUsage/updated\",\"params\":{\"threadId\":\"thr-root\",\"tokenUsage\":{\"total\":{\"inputTokens\":100000,\"outputTokens\":0}}}}\n",
                "{\"method\":\"thread/tokenUsage/updated\",\"params\":{\"threadId\":\"sub-1\",\"tokenUsage\":{\"total\":{\"inputTokens\":30000,\"outputTokens\":0}}}}\n",
                "{\"id\":901,\"method\":\"item/commandExecution/requestApproval\",\"params\":{\"itemId\":\"c9\",\"command\":[\"rm\",\"-rf\",\"/tmp/my dir\"]}}\n",
            )
            .as_bytes(),
            &session,
            &reg,
            &assign_lock,
        );
        let log_text =
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(16384)).into_owned();
        assert!(
            log_text.contains("budget_exceeded"),
            "subagent cumulative usage must combine with root to trigger max_usd: {log_text}"
        );
        assert!(
            log_text.contains("denylisted recursive forced delete"),
            "unattended argv with spaces must AutoDeny: {log_text}"
        );
        child.kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn wire_ring_redacts_terminal_secrets_pem_and_skips_oversized_parse() {
        let mut ring = WireRing::new(WIRE_RING_MAX_BYTES, WIRE_DISK_MAX_BYTES);
        for (raw, leak) in [
            (
                br#"{"method":"terminal/create","params":{"env":[{"name":"PRIVATE_KEY","value":"pk-val-1"},{"name":"CREDENTIAL","value":"cred-val-2"},{"name":"AUTH_HEADER","value":"hdr-val-3"},{"name":"AUTH","value":"raw-auth-4"}]}}"#.as_slice(),
                &["pk-val-1", "cred-val-2", "hdr-val-3", "raw-auth-4"][..],
            ),
            (
                br#"{"AUTH_HEADER":"direct-auth-hdr","auth":"direct-auth-key","private_key":"direct-pk"}"#.as_slice(),
                &["direct-auth-hdr", "direct-auth-key", "direct-pk"][..],
            ),
            (
                br#"{"result":{"output":"-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAsecret\n-----END RSA PRIVATE KEY-----"}}"#.as_slice(),
                &["MIIEowIBAAKCAQEAsecret"][..],
            ),
            (
                br#"{"result":{"output":"-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEsecret\n-----END OPENSSH PRIVATE KEY-----"}}"#.as_slice(),
                &["b3BlbnNzaC1rZXktdjEsecret"][..],
            ),
        ] {
            ring.push(WireDir::In, raw, 100);
            let txt = String::from_utf8_lossy(&ring.frames().back().unwrap().payload);
            for secret in leak {
                assert!(!txt.contains(secret), "secret {secret} leaked in {txt}");
            }
            assert!(txt.contains("[REDACTED]"), "missing marker in {txt}");
        }

        // Preserve method="authenticate" while redacting params, and preserve "Author: Alice".
        ring.push(
            WireDir::Out,
            br#"{"method":"authenticate","params":{"token":"tok-9"}}"#,
            101,
        );
        let auth_txt = String::from_utf8_lossy(&ring.frames().back().unwrap().payload);
        assert!(
            auth_txt.contains(r#""method":"authenticate""#),
            "{auth_txt}"
        );
        assert!(!auth_txt.contains("tok-9"), "{auth_txt}");

        ring.push(
            WireDir::In,
            br#"{"result":{"output":"Author: Alice"}}"#,
            102,
        );
        let author_txt = String::from_utf8_lossy(&ring.frames().back().unwrap().payload);
        assert!(
            author_txt.contains("Author: Alice"),
            "ordinary prose must not be redacted: {author_txt}"
        );

        // Oversized (> 256 KiB) frames short-circuit before scanning/parsing/redacting.
        let mut huge = Vec::with_capacity(WIRE_RING_MAX_BYTES + 2048);
        huge.extend_from_slice(br#"{"PRIVATE_KEY":"supersecret-huge","pad":""#);
        huge.resize(WIRE_RING_MAX_BYTES + 1024, b'X');
        huge.extend_from_slice(br#""}"#);
        ring.push(WireDir::Out, &huge, 103);
        let huge_txt = String::from_utf8_lossy(&ring.frames().back().unwrap().payload);
        assert!(
            huge_txt.starts_with("[truncated frame: "),
            "expected truncated placeholder: {huge_txt}"
        );
        assert!(!huge_txt.contains("supersecret-huge"));
        assert!(!huge_txt.contains("[REDACTED]"));
    }

    #[test]
    fn driver_runtime_queues_and_flushes_refused_control_replies_in_fifo_order() {
        let home = temp_home("ctrl-fifo");
        let cwd = home.join("work");
        let out_file = home.join("received.log");
        std::fs::create_dir_all(&cwd).unwrap();
        let mgr = crate::manager::Manager::new(home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let reg = mgr.reg.clone();
        let assign_lock = AssignLocks::default();

        // 1. Non-reading child: refused control replies queue in FIFO order, and overflow fails
        // the session cleanly instead of silently dropping replies.
        let child = PtyChild::spawn_pipes(
            "sleep 60",
            &cwd.to_string_lossy(),
            &Default::default(),
            |_| {},
        )
        .unwrap();
        let mb = Arc::new(DriverMailbox::new());
        let sess = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "cf-over",
                "acp",
                "sleep 60",
                SessionInfo::default(),
                Some(Arc::clone(&child)),
                &home,
            )
        });
        struct NoopDriver;
        impl SessionDriver for NoopDriver {
            fn on_start(&mut self, _ctx: &StartContext, _out: &mut Vec<DriverAction>) {}
            fn on_stdout(&mut self, _chunk: &[u8], _out: &mut Vec<DriverAction>) {}
            fn on_tick(&mut self, _now_ms: u64, _out: &mut Vec<DriverAction>) {}
            fn on_command(&mut self, _cmd: DriverCommand, _out: &mut Vec<DriverAction>) {}
            fn on_host_reply(&mut self, _reply: HostReply, _out: &mut Vec<DriverAction>) {}
            fn on_shutdown(&mut self, _out: &mut Vec<DriverAction>) {}
        }
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(NoopDriver),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: None,
            fs_policy: None,
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: None,
        });
        // Use chunks larger than the kernel pipe buffer (~64 KiB) so `input-mux` cannot drain
        // enough room to absorb queued replies on the next pass.
        let filler = vec![b'F'; crate::input::MAX_QUEUED_INPUT];
        rt.actions_buf.push(DriverAction::WriteStdin {
            bytes: filler,
            is_control_reply: true,
        });
        let mut first = b"FIRST:".to_vec();
        first.resize(128 << 10, b'1');
        let mut second = b"SECOND:".to_vec();
        second.resize(128 << 10, b'2');
        rt.actions_buf.push(DriverAction::WriteStdin {
            bytes: first.clone(),
            is_control_reply: true,
        });
        rt.actions_buf.push(DriverAction::WriteStdin {
            bytes: second.clone(),
            is_control_reply: true,
        });
        rt.process_actions(&sess, &reg, &assign_lock);
        assert!(rt.has_pending_stdin_writes());
        assert_eq!(rt.pending_stdin_writes[0].bytes, first);
        assert_eq!(rt.pending_stdin_writes[1].bytes, second);

        for _ in 0..MAX_PENDING_CONTROL_WRITES {
            rt.actions_buf.push(DriverAction::WriteStdin {
                bytes: vec![b'X'; 128 << 10],
                is_control_reply: true,
            });
        }
        rt.process_actions(&sess, &reg, &assign_lock);
        assert!(!rt.has_pending_stdin_writes());
        let log_txt = String::from_utf8_lossy(&sess.log.lock().unwrap().tail(16384)).into_owned();
        assert!(
            log_txt.contains("control reply write refused"),
            "queue overflow must fail wedged session cleanly: {log_txt}"
        );
        child.kill();

        // 2. Delayed reader: initial tiny reply + 4 MiB+ reply + trailing release reply all arrive
        // in strict FIFO order after retrying backpressure.
        if protoagent_sys::OwnCommand::new("python3")
            .arg("--version")
            .output()
            .is_ok()
        {
            let cmd = format!(
                "python3 -c \"import sys, time; time.sleep(0.15); out=open('{}','wb'); [out.write((str(len(line))+':'+line[:12].decode()+':'+line[-6:].decode()).encode()) for line in sys.stdin.buffer]; out.close()\"",
                out_file.display()
            );
            let reader_child =
                PtyChild::spawn_pipes(&cmd, &cwd.to_string_lossy(), &Default::default(), |_| {})
                    .unwrap();
            let mb2 = Arc::new(DriverMailbox::new());
            let sess2 = Arc::new(Session {
                headless: true,
                driver_mailbox: Some(Arc::clone(&mb2)),
                ..Session::new(
                    "cf-drain",
                    "acp",
                    "python3",
                    SessionInfo::default(),
                    Some(Arc::clone(&reader_child)),
                    &home,
                )
            });
            let mut rt2 = DriverRuntime::new(DriverRuntimeInit {
                driver: Box::new(NoopDriver),
                channel: SessionChannel::DedicatedPipe(Arc::clone(&reader_child)),
                mailbox: Arc::clone(&mb2),
                start_ctx: StartContext::default(),
                policy_ctx: PolicyContext::default(),
                pricing: PricingCatalog::default(),
                max_usd: None,
                model_name: String::new(),
                fs_workers: None,
                fs_policy: None,
                enable_terminal_callbacks: false,
                sandbox_policy: None,
                wire_log_path: None,
            });
            let mut big = b"BIG:".to_vec();
            big.resize(crate::input::MAX_QUEUED_INPUT + 128, b'A');
            big.extend_from_slice(b":END!\n");
            let big_len = big.len();
            rt2.actions_buf.push(DriverAction::WriteStdin {
                bytes: b"TINY:FIRST!\n".to_vec(),
                is_control_reply: true,
            });
            rt2.actions_buf.push(DriverAction::WriteStdin {
                bytes: big,
                is_control_reply: true,
            });
            rt2.actions_buf.push(DriverAction::WriteStdin {
                bytes: b"REL:RELEASE\n".to_vec(),
                is_control_reply: true,
            });
            rt2.actions_buf.push(DriverAction::CloseStdin);
            rt2.process_actions(&sess2, &reg, &assign_lock);
            assert!(
                rt2.has_pending_stdin_writes(),
                "4 MiB+ reply after non-empty queue must be queued for retry"
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while rt2.has_pending_stdin_writes() {
                rt2.flush_pending_stdin_writes(&sess2, &reg);
                assert!(
                    std::time::Instant::now() < deadline,
                    "queued control replies did not drain"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(reg
                .wait_exit(reader_child.pid, std::time::Duration::from_secs(5))
                .is_some());
            let received = std::fs::read_to_string(&out_file).unwrap();
            let expected = format!(
                "12:TINY:FIRST!\n:IRST!\n{big_len}:BIG:AAAAAAAA::END!\n12:REL:RELEASE\n:LEASE\n"
            );
            assert_eq!(
                received, expected,
                "replies must arrive intact in FIFO order"
            );
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn driver_runtime_terminal_gating_saturation_fallback_and_shutdown() {
        use protoagent_core::driver::HostCallId;
        let home = temp_home("term-rt");
        let cwd = home.join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let mgr = crate::manager::Manager::new(home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let reg = mgr.reg.clone();
        let assign_lock = AssignLocks::default();

        // 1. Disabled gating returns -32601.
        let child_dis =
            PtyChild::spawn_pipes("cat", &cwd.to_string_lossy(), &Default::default(), |_| {})
                .unwrap();
        let mb_dis = Arc::new(DriverMailbox::new());
        let sess_dis = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb_dis)),
            ..Session::new(
                "t-dis",
                "acp",
                "cat",
                SessionInfo::default(),
                Some(Arc::clone(&child_dis)),
                &home,
            )
        });
        let seen_dis = Arc::new(Mutex::new(Vec::new()));
        struct CaptureReplies {
            seen: Arc<Mutex<Vec<HostReply>>>,
            init: Arc<Mutex<Vec<DriverAction>>>,
        }
        impl SessionDriver for CaptureReplies {
            fn on_start(&mut self, _ctx: &StartContext, out: &mut Vec<DriverAction>) {
                out.extend(self.init.lock().unwrap().drain(..));
            }
            fn on_stdout(&mut self, _chunk: &[u8], _out: &mut Vec<DriverAction>) {}
            fn on_tick(&mut self, _now_ms: u64, _out: &mut Vec<DriverAction>) {}
            fn on_command(&mut self, _cmd: DriverCommand, _out: &mut Vec<DriverAction>) {}
            fn on_host_reply(&mut self, reply: HostReply, _out: &mut Vec<DriverAction>) {
                self.seen.lock().unwrap().push(reply);
            }
            fn on_shutdown(&mut self, _out: &mut Vec<DriverAction>) {}
        }
        let mut rt_dis = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(CaptureReplies {
                seen: Arc::clone(&seen_dis),
                init: Arc::new(Mutex::new(vec![DriverAction::HostCall {
                    id: HostCallId(1),
                    req: HostCall::Terminal {
                        method: "terminal/create".into(),
                        params: serde_json::json!({ "command": "true" }),
                    },
                }])),
            }),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child_dis)),
            mailbox: Arc::clone(&mb_dis),
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: None,
            fs_policy: Some(FsPathPolicy::new(cwd.clone(), vec![], false)),
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: None,
        });
        rt_dis.ensure_started(&sess_dis, &reg, &assign_lock);
        assert!(matches!(
            seen_dis.lock().unwrap().as_slice(),
            [HostReply::Terminal {
                id: HostCallId(1),
                res: HostCallResult::Err { code: -32601, .. }
            }]
        ));
        child_dis.kill();

        // 2. Enabled: saturation of DriverMailbox::host_replies falls back to direct delivery
        // (zero silent drop), and shutdown cleans up running terminals.
        let child =
            PtyChild::spawn_pipes("cat", &cwd.to_string_lossy(), &Default::default(), |_| {})
                .unwrap();
        let mb = Arc::new(DriverMailbox::new());
        let sess = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "t-en",
                "acp",
                "cat",
                SessionInfo::default(),
                Some(Arc::clone(&child)),
                &home,
            )
        });
        let blobs = Arc::new(crate::blobs::BlobStore::new(home.join("logs")));
        let workers = Arc::new(FsWorkers::spawn(blobs, Arc::new(HashSet::new)).unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(CaptureReplies {
                seen: Arc::clone(&seen),
                init: Arc::new(Mutex::new(vec![DriverAction::HostCall {
                    id: HostCallId(10),
                    req: HostCall::Terminal {
                        method: "terminal/create".into(),
                        params: serde_json::json!({ "command": "sh", "args": ["-c", "exit 5"] }),
                    },
                }])),
            }),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: Some(workers),
            fs_policy: Some(FsPathPolicy::new(cwd, vec![], false)),
            enable_terminal_callbacks: true,
            sandbox_policy: None,
            wire_log_path: None,
        });
        rt.ensure_started(&sess, &reg, &assign_lock);
        let wait_create_reply = |rt: &mut DriverRuntime,
                                 seen: &Arc<Mutex<Vec<HostReply>>>,
                                 want: HostCallId|
         -> String {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                rt.drain_high_priority(&sess, &reg, &assign_lock);
                let found = {
                    let mut guard = seen.lock().unwrap();
                    guard
                        .iter()
                        .position(|r| matches!(r, HostReply::Terminal { id, .. } if *id == want))
                        .map(|idx| guard.remove(idx))
                };
                if let Some(reply) = found {
                    return match reply {
                        HostReply::Terminal {
                            id,
                            res: HostCallResult::Ok(v),
                        } if id == want => v["terminalId"].as_str().unwrap().to_string(),
                        other => panic!("unexpected create reply: {other:?}"),
                    };
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for async create reply {want:?}"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let tid = wait_create_reply(&mut rt, &seen, HostCallId(10));
        let pid = rt.terminals.as_ref().unwrap().terminal_pid(&tid).unwrap();
        rt.actions_buf.push(DriverAction::HostCall {
            id: HostCallId(11),
            req: HostCall::Terminal {
                method: "terminal/wait_for_exit".into(),
                params: serde_json::json!({ "terminalId": tid }),
            },
        });
        rt.process_actions(&sess, &reg, &assign_lock);

        // Fill host_replies to capacity before polling exit.
        for i in 0..MAX_INFLIGHT_HOST_CALLS {
            mb.push_host_reply(HostReply::Terminal {
                id: HostCallId(500 + i as u64),
                res: HostCallResult::Ok(serde_json::json!({})),
            })
            .unwrap();
        }
        assert!(reg
            .wait_exit(pid, std::time::Duration::from_secs(5))
            .is_some());
        rt.poll_terminals(&sess, &reg, &assign_lock);
        assert!(
            seen.lock().unwrap().iter().any(|r| matches!(
                r,
                HostReply::Terminal {
                    id: HostCallId(11),
                    res: HostCallResult::Ok(v)
                } if v["exitCode"] == 5
            )),
            "saturated host_replies must fall back to direct delivery without dropping exit"
        );
        // Drain dummy items and verify shutdown cleans up active terminal.
        mb.host_replies.lock().unwrap().clear();
        rt.actions_buf.push(DriverAction::HostCall {
            id: HostCallId(12),
            req: HostCall::Terminal {
                method: "terminal/create".into(),
                params: serde_json::json!({ "command": "sleep", "args": ["60"] }),
            },
        });
        rt.process_actions(&sess, &reg, &assign_lock);
        let tid2 = wait_create_reply(&mut rt, &seen, HostCallId(12));
        let pid2 = rt.terminals.as_ref().unwrap().terminal_pid(&tid2).unwrap();
        mb.request_shutdown();
        rt.drain_high_priority(&sess, &reg, &assign_lock);
        assert_eq!(rt.terminals.as_ref().unwrap().active_len(), 0);
        assert!(reg
            .wait_exit(pid2, std::time::Duration::from_secs(2))
            .is_some());
        child.kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn driver_runtime_eof_closes_terminal_creates_and_drops_late_spawned_process() {
        use protoagent_core::driver::HostCallId;
        let home = temp_home("eof-close");
        let cwd = home.join("work");
        let pid_file = cwd.join("late.pid");
        std::fs::create_dir_all(&cwd).unwrap();
        let mgr = crate::manager::Manager::new(home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let reg = mgr.reg.clone();
        let assign_lock = AssignLocks::default();

        struct NoopDriver;
        impl SessionDriver for NoopDriver {
            fn on_start(&mut self, _ctx: &StartContext, _out: &mut Vec<DriverAction>) {}
            fn on_stdout(&mut self, _chunk: &[u8], _out: &mut Vec<DriverAction>) {}
            fn on_tick(&mut self, _now_ms: u64, _out: &mut Vec<DriverAction>) {}
            fn on_command(&mut self, _cmd: DriverCommand, _out: &mut Vec<DriverAction>) {}
            fn on_host_reply(&mut self, _reply: HostReply, _out: &mut Vec<DriverAction>) {}
            fn on_shutdown(&mut self, _out: &mut Vec<DriverAction>) {}
        }

        // 1. After on_eof (including when shutdown_done was already true), terminal_creates is
        // closed so a late push returns Err and dropping it kills + reaps the child.
        let child =
            PtyChild::spawn_pipes("cat", &cwd.to_string_lossy(), &Default::default(), |_| {})
                .unwrap();
        let mb = Arc::new(DriverMailbox::new());
        let sess = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "eof-late",
                "acp",
                "cat",
                SessionInfo::default(),
                Some(Arc::clone(&child)),
                &home,
            )
        });
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(NoopDriver),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: None,
            fs_policy: Some(FsPathPolicy::new(cwd.clone(), vec![], false)),
            enable_terminal_callbacks: true,
            sandbox_policy: None,
            wire_log_path: None,
        });
        // Trigger shutdown_done first, then EOF, proving EOF still closes & drains unconditionally.
        mb.request_shutdown();
        rt.drain_high_priority(&sess, &reg, &assign_lock);
        assert!(rt.is_shutdown_done());
        rt.on_eof(&sess, &reg, &assign_lock);

        let temp_mb = Arc::new(DriverMailbox::new());
        let job = crate::host_callbacks::TerminalCreateJob {
            id: HostCallId(77),
            terminal_key: 1,
            params: serde_json::json!({
                "command": "sh",
                "args": ["-c", format!("echo $$ > '{}'; exec sleep 60", pid_file.display())],
            }),
            fs_policy: FsPathPolicy::new(cwd.clone(), vec![], false),
            sandbox_policy: None,
            reg: reg.clone(),
            mailbox: Arc::clone(&temp_mb),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        crate::host_callbacks::run_terminal_create_job(job);
        let outcome = temp_mb.drain_terminal_creates().pop().expect("spawned");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !pid_file.exists() {
            assert!(std::time::Instant::now() < deadline, "pid file not written");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let late_pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let rejected = mb
            .push_terminal_create(outcome)
            .expect_err("closed mailbox must reject late terminal/create");
        drop(rejected);
        assert!(reg
            .wait_exit(late_pid, std::time::Duration::from_secs(2))
            .is_some());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while protoagent_sys::proc_info(late_pid).is_some() {
            assert!(std::time::Instant::now() < deadline, "late pid leaked");
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        child.kill();

        // 2. Concurrent stress loop: racing real FsWorkers terminal/create against on_eof strands
        // zero processes.
        let pids_dir = cwd.join("race_pids");
        std::fs::create_dir_all(&pids_dir).unwrap();
        let blobs = Arc::new(crate::blobs::BlobStore::new(home.join("logs")));
        let workers = Arc::new(FsWorkers::spawn(blobs, Arc::new(HashSet::new)).unwrap());
        for i in 0..30 {
            let c =
                PtyChild::spawn_pipes("cat", &cwd.to_string_lossy(), &Default::default(), |_| {})
                    .unwrap();
            let mb_r = Arc::new(DriverMailbox::new());
            let sess_r = Arc::new(Session {
                headless: true,
                driver_mailbox: Some(Arc::clone(&mb_r)),
                ..Session::new(
                    &format!("eof-race-{i}"),
                    "acp",
                    "cat",
                    SessionInfo::default(),
                    Some(Arc::clone(&c)),
                    &home,
                )
            });
            let mut rt_r = DriverRuntime::new(DriverRuntimeInit {
                driver: Box::new(NoopDriver),
                channel: SessionChannel::DedicatedPipe(Arc::clone(&c)),
                mailbox: Arc::clone(&mb_r),
                start_ctx: StartContext::default(),
                policy_ctx: PolicyContext::default(),
                pricing: PricingCatalog::default(),
                max_usd: None,
                model_name: String::new(),
                fs_workers: Some(Arc::clone(&workers)),
                fs_policy: Some(FsPathPolicy::new(cwd.clone(), vec![], false)),
                enable_terminal_callbacks: true,
                sandbox_policy: None,
                wire_log_path: None,
            });
            let pf = pids_dir.join(format!("p{i}.pid"));
            rt_r.actions_buf.push(DriverAction::HostCall {
                id: HostCallId(1),
                req: HostCall::Terminal {
                    method: "terminal/create".into(),
                    params: serde_json::json!({
                        "command": "sh",
                        "args": ["-c", format!("echo $$ > '{}'; exec sleep 60", pf.display())],
                    }),
                },
            });
            rt_r.process_actions(&sess_r, &reg, &assign_lock);
            rt_r.on_eof(&sess_r, &reg, &assign_lock);
            c.kill();
        }
        drop(workers); // joins all fs-callbacks workers
        if let Ok(entries) = std::fs::read_dir(&pids_dir) {
            for ent in entries.flatten() {
                if let Ok(text) = std::fs::read_to_string(ent.path()) {
                    if let Ok(pid) = text.trim().parse::<i32>() {
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(2);
                        while protoagent_sys::proc_info(pid).is_some() {
                            assert!(
                                std::time::Instant::now() < deadline,
                                "raced pid {pid} stranded after EOF"
                            );
                            std::thread::sleep(std::time::Duration::from_millis(15));
                        }
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn driver_runtime_defers_commands_and_queues_non_control_writes_during_control_drain() {
        if protoagent_sys::OwnCommand::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("python3 not installed, skipping non-control write deferral test");
            return;
        }
        let home = temp_home("defer-nonctrl");
        let cwd = home.join("work");
        let out_file = home.join("received.log");
        std::fs::create_dir_all(&cwd).unwrap();
        let mgr = crate::manager::Manager::new(home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let reg = mgr.reg.clone();
        let assign_lock = AssignLocks::default();

        let cmd = format!(
            "python3 -c \"import sys, time; time.sleep(0.15); out=open('{}','wb'); [out.write((str(len(line))+':'+line[:12].decode()+':'+line[-6:].decode()).encode()) for line in sys.stdin.buffer]; out.close()\"",
            out_file.display()
        );
        let child =
            PtyChild::spawn_pipes(&cmd, &cwd.to_string_lossy(), &Default::default(), |_| {})
                .unwrap();
        let mb = Arc::new(DriverMailbox::new());
        let sess = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "defer-nc",
                "acp",
                "python3",
                SessionInfo::default(),
                Some(Arc::clone(&child)),
                &home,
            )
        });
        struct PromptEchoDriver;
        impl SessionDriver for PromptEchoDriver {
            fn on_start(&mut self, _ctx: &StartContext, _out: &mut Vec<DriverAction>) {}
            fn on_stdout(&mut self, _chunk: &[u8], _out: &mut Vec<DriverAction>) {}
            fn on_tick(&mut self, _now_ms: u64, _out: &mut Vec<DriverAction>) {}
            fn on_command(&mut self, cmd: DriverCommand, out: &mut Vec<DriverAction>) {
                if let DriverCommand::Prompt { text, .. } = cmd {
                    out.push(DriverAction::WriteStdin {
                        bytes: format!("CMD:{text}\n").into_bytes(),
                        is_control_reply: false,
                    });
                    out.push(DriverAction::CloseStdin);
                }
            }
            fn on_host_reply(&mut self, _reply: HostReply, _out: &mut Vec<DriverAction>) {}
            fn on_shutdown(&mut self, _out: &mut Vec<DriverAction>) {}
        }
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(PromptEchoDriver),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: None,
            fs_policy: None,
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: None,
        });

        let mut big = b"BIG:".to_vec();
        big.resize(crate::input::MAX_QUEUED_INPUT + 128, b'A');
        big.extend_from_slice(b":END!\n");
        let big_len = big.len();
        rt.actions_buf.push(DriverAction::WriteStdin {
            bytes: b"TINY:FIRST!\n".to_vec(),
            is_control_reply: true,
        });
        rt.actions_buf.push(DriverAction::WriteStdin {
            bytes: big,
            is_control_reply: true,
        });
        rt.process_actions(&sess, &reg, &assign_lock);
        assert!(rt.has_pending_stdin_writes());

        // (a) drain_commands must defer queued prompts while control replies drain.
        mb.push_command(DriverCommand::Prompt {
            text: "PROMPT1".into(),
            images: Vec::new(),
        })
        .unwrap();
        rt.drain_commands(&sess, &reg, &assign_lock);
        assert_eq!(mb.commands.lock().unwrap().len(), 1);

        // (b) direct non-control WriteStdin during control drain queues behind it without killing.
        rt.actions_buf.push(DriverAction::WriteStdin {
            bytes: b"NONCTRL:MID\n".to_vec(),
            is_control_reply: false,
        });
        rt.actions_buf.push(DriverAction::WriteStdin {
            bytes: b"REL:LAST!!!\n".to_vec(),
            is_control_reply: true,
        });
        rt.process_actions(&sess, &reg, &assign_lock);
        assert!(rt.has_pending_stdin_writes());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while rt.has_pending_stdin_writes() {
            rt.flush_pending_stdin_writes(&sess, &reg);
            assert!(
                std::time::Instant::now() < deadline,
                "pending stdin writes did not drain"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        rt.drain_commands(&sess, &reg, &assign_lock);
        assert!(reg
            .wait_exit(child.pid, std::time::Duration::from_secs(5))
            .is_some());
        let log_txt = String::from_utf8_lossy(&sess.log.lock().unwrap().tail(16384)).into_owned();
        assert!(
            !log_txt.contains("write_refused"),
            "healthy session must not be terminated during control drain: {log_txt}"
        );
        let received = std::fs::read_to_string(&out_file).unwrap();
        let expected = format!(
            "12:TINY:FIRST!\n:IRST!\n{big_len}:BIG:AAAAAAAA::END!\n12:NONCTRL:MID\n:L:MID\n12:REL:LAST!!!\n:ST!!!\n12:CMD:PROMPT1\n:OMPT1\n"
        );
        assert_eq!(received, expected, "all writes must arrive in FIFO order");

        // Case 2: Single 4 MiB control reply written directly into an empty InputQueue (so
        // `pending_stdin_writes` stays empty while `control_drain_active` is true).
        let out_file2 = home.join("received2.log");
        let cmd2 = format!(
            "python3 -c \"import sys, time; time.sleep(0.15); out=open('{}','wb'); [out.write((str(len(line))+':'+line[:12].decode()+':'+line[-6:].decode()).encode()) for line in sys.stdin.buffer]; out.close()\"",
            out_file2.display()
        );
        let child2 =
            PtyChild::spawn_pipes(&cmd2, &cwd.to_string_lossy(), &Default::default(), |_| {})
                .unwrap();
        let mb2 = Arc::new(DriverMailbox::new());
        let sess2 = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb2)),
            ..Session::new(
                "defer-nc2",
                "acp",
                "python3",
                SessionInfo::default(),
                Some(Arc::clone(&child2)),
                &home,
            )
        });
        let mut rt2 = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(PromptEchoDriver),
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child2)),
            mailbox: Arc::clone(&mb2),
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: None,
            fs_policy: None,
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: None,
        });
        let mut solo = b"SOLO:".to_vec();
        solo.resize(crate::input::MAX_QUEUED_INPUT + 128, b'S');
        solo.extend_from_slice(b":END!\n");
        let solo_len = solo.len();
        rt2.actions_buf.push(DriverAction::WriteStdin {
            bytes: solo,
            is_control_reply: true,
        });
        rt2.process_actions(&sess2, &reg, &assign_lock);
        assert!(rt2.pending_stdin_writes.is_empty());
        assert!(rt2.control_drain_active);
        assert!(rt2.has_pending_stdin_writes());

        mb2.push_command(DriverCommand::Prompt {
            text: "PROMPT2".into(),
            images: Vec::new(),
        })
        .unwrap();
        rt2.drain_commands(&sess2, &reg, &assign_lock);
        assert_eq!(mb2.commands.lock().unwrap().len(), 1);

        rt2.actions_buf.push(DriverAction::WriteStdin {
            bytes: b"NONCTRL:SOL\n".to_vec(),
            is_control_reply: false,
        });
        rt2.process_actions(&sess2, &reg, &assign_lock);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while rt2.has_pending_stdin_writes() {
            rt2.flush_pending_stdin_writes(&sess2, &reg);
            assert!(
                std::time::Instant::now() < deadline,
                "pending solo drain did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        rt2.drain_commands(&sess2, &reg, &assign_lock);
        assert!(!rt2.control_drain_active);
        assert!(reg
            .wait_exit(child2.pid, std::time::Duration::from_secs(5))
            .is_some());
        let log_txt2 = String::from_utf8_lossy(&sess2.log.lock().unwrap().tail(16384)).into_owned();
        assert!(
            !log_txt2.contains("write_refused"),
            "healthy session must not fail during solo 4 MiB control drain: {log_txt2}"
        );
        let received2 = std::fs::read_to_string(&out_file2).unwrap();
        let expected2 = format!(
            "{solo_len}:SOLO:SSSSSSS::END!\n12:NONCTRL:SOL\n:L:SOL\n12:CMD:PROMPT2\n:OMPT2\n"
        );
        assert_eq!(received2, expected2, "solo drain writes must stay FIFO");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn last_turn_outcome_preserves_same_burst_error_and_terminal_kinds() {
        let home = std::env::temp_dir().join(format!("pa-rt-outcome-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let mut t = make_runtime(&home, None, PolicyContext::default());
        let assign = AssignLocks::default();

        // Same-burst Started -> TurnEnd(Auth) -> Ended must keep error_kind=Auth (not wiped).
        t.rt.actions_buf.extend([
            DriverAction::Turn(TurnSignal::Started),
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TurnEnd {
                    stop_reason: "auth_required".into(),
                    error: Some("login".into()),
                    error_kind: Some(TurnErrorKind::Auth),
                    usage: None,
                },
            },
            DriverAction::Turn(TurnSignal::Ended {
                stop_reason: "auth_required".into(),
            }),
        ]);
        t.rt.process_actions(&t.session, &t.reg, &assign);
        assert_eq!(
            t.session.last_turn_outcome().error_kind,
            Some(TurnErrorKind::Auth)
        );

        // LoopAborted and BudgetExceeded survive follow-up TurnEnd with stop_reason="error" or
        // "end_turn", then clear on the next TurnSignal::Started.
        for (term_kind, followup_stop) in [
            (TurnErrorKind::LoopAborted, "error"),
            (TurnErrorKind::BudgetExceeded, "end_turn"),
        ] {
            t.rt.actions_buf
                .push(DriverAction::Turn(TurnSignal::Started));
            t.rt.process_actions(&t.session, &t.reg, &assign);
            assert_eq!(t.session.last_turn_outcome().error_kind, None);

            t.rt.actions_buf.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TurnEnd {
                    stop_reason: "aborted".into(),
                    error: Some("terminal".into()),
                    error_kind: Some(term_kind.clone()),
                    usage: None,
                },
            });
            t.rt.process_actions(&t.session, &t.reg, &assign);
            assert_eq!(
                t.session.last_turn_outcome().error_kind,
                Some(term_kind.clone())
            );

            t.rt.actions_buf.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TurnEnd {
                    stop_reason: followup_stop.into(),
                    error: Some("cancelled".into()),
                    error_kind: Some(TurnErrorKind::Cancelled),
                    usage: None,
                },
            });
            t.rt.process_actions(&t.session, &t.reg, &assign);
            assert_eq!(
                t.session.last_turn_outcome().error_kind,
                Some(term_kind),
                "follow-up {followup_stop} must not overwrite terminal error_kind"
            );
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn multiplexed_sibling_control_drain_defers_healthy_peer_without_protocol_fatal() {
        struct NoopDriver;
        impl SessionDriver for NoopDriver {
            fn on_start(&mut self, _ctx: &StartContext, _out: &mut Vec<DriverAction>) {}
            fn on_stdout(&mut self, _chunk: &[u8], _out: &mut Vec<DriverAction>) {}
            fn on_tick(&mut self, _now_ms: u64, _out: &mut Vec<DriverAction>) {}
            fn on_command(&mut self, _cmd: DriverCommand, _out: &mut Vec<DriverAction>) {}
            fn on_host_reply(&mut self, _reply: HostReply, _out: &mut Vec<DriverAction>) {}
            fn on_shutdown(&mut self, _out: &mut Vec<DriverAction>) {}
        }

        let home = temp_home("mux-ctrl-drain");
        let out_file = home.join("mux_ctrl.log");
        let cmd = format!(
            "python3 -c \"import sys, time; time.sleep(0.2); out=open('{}','wb'); [out.write((str(len(line))+':'+line[:20].decode()+'\\n').encode()) for line in sys.stdin.buffer]; out.close()\"",
            out_file.display()
        );
        let mgr = crate::manager::Manager::new(home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let pool = crate::channel::SharedServerPool::new(mgr.reg.clone());
        let key = crate::channel::MultiplexKey {
            profile: "mock".into(),
            transport: protoagent_protocol::agent::HeadlessTransport::Acp,
            command: cmd.clone(),
            cwd: home.clone(),
            read_only_workdir: false,
            sandbox_policy_hash: crate::channel::hash_sandbox_policy(None, &[], &[], &[], &[]),
            env_hash: crate::channel::hash_env(&Default::default()),
        };
        let (h1, _c1) = pool
            .acquire(
                key.clone(),
                &cmd,
                home.to_str().unwrap(),
                &Default::default(),
                None,
            )
            .unwrap();
        let (h2, _c2) = pool
            .acquire(key, &cmd, home.to_str().unwrap(), &Default::default(), None)
            .unwrap();
        let assign_lock = AssignLocks::default();
        let make_rt = |name: &str, handle: crate::channel::SharedServerHandle| {
            let mb = Arc::new(DriverMailbox::new());
            let sess = Arc::new(Session {
                headless: true,
                driver_mailbox: Some(Arc::clone(&mb)),
                ..Session::new(name, "acp", "python3", SessionInfo::default(), None, &home)
            });
            let rt = DriverRuntime::new(DriverRuntimeInit {
                driver: Box::new(NoopDriver),
                channel: SessionChannel::MultiplexedPeer(handle),
                mailbox: Arc::clone(&mb),
                start_ctx: StartContext::default(),
                policy_ctx: PolicyContext::default(),
                pricing: PricingCatalog::default(),
                max_usd: None,
                model_name: String::new(),
                fs_workers: None,
                fs_policy: None,
                enable_terminal_callbacks: false,
                sandbox_policy: None,
                wire_log_path: None,
            });
            (sess, rt)
        };
        let (sess1, mut rt1) = make_rt("mux-cd-1", h1);
        let (sess2, mut rt2) = make_rt("mux-cd-2", h2);

        // Peer 1 sends a >2 MiB control reply, filling the shared InputQueue past the soft limit.
        let big_ctrl = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"big_ctrl\",\"params\":{{\"pad\":\"{}\"}}}}\n",
            "A".repeat(crate::channel::STDIN_USER_SOFT_LIMIT + (256 << 10))
        );
        rt1.actions_buf.push(DriverAction::WriteStdin {
            bytes: big_ctrl.into_bytes(),
            is_control_reply: true,
        });
        rt1.process_actions(&sess1, &mgr.reg, &assign_lock);
        assert!(rt1.channel.is_control_draining());
        assert!(rt2.channel.is_control_draining());
        assert!(rt2.is_control_draining());

        // Peer 2 sends a non-control prompt: must defer cleanly, NEVER terminate with ProtocolFatal.
        let p2_frame = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/prompt\",\"params\":{\"text\":\"ok\"}}\n";
        rt2.actions_buf.push(DriverAction::WriteStdin {
            bytes: p2_frame.to_vec(),
            is_control_reply: false,
        });
        rt2.process_actions(&sess2, &mgr.reg, &assign_lock);
        assert_eq!(
            rt2.pending_stdin_writes.len(),
            1,
            "peer 2 must defer non-control write during peer 1 control drain"
        );
        let log2_mid = String::from_utf8_lossy(&sess2.log.lock().unwrap().tail(16384)).into_owned();
        assert!(
            !log2_mid.contains("write_refused"),
            "healthy sibling peer 2 must not hit write_refused: {log2_mid}"
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while rt1.has_pending_stdin_writes() || rt2.has_pending_stdin_writes() {
            rt1.flush_pending_stdin_writes(&sess1, &mgr.reg);
            rt2.flush_pending_stdin_writes(&sess2, &mgr.reg);
            assert!(
                std::time::Instant::now() < deadline,
                "shared control drain did not complete"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!rt2.is_control_draining());
        let log2_end = String::from_utf8_lossy(&sess2.log.lock().unwrap().tail(16384)).into_owned();
        assert!(
            !log2_end.contains("write_refused"),
            "peer 2 must stay healthy after drain: {log2_end}"
        );
        pool.shutdown_and_join();
        drop(mgr);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn wire_ring_redacts_extension_ui_response_value_but_keeps_status() {
        let mut ring = WireRing::new(64 << 10, 1 << 20);
        ring.push(
            WireDir::Out,
            br#"{"type":"extension_ui_response","id":"ui-1","value":"my-private-reply-42"}"#,
            1,
        );
        ring.push(
            WireDir::Out,
            br#"{"type":"extension_ui_response","id":"ui-2","confirmed":true}"#,
            2,
        );
        let f1 = String::from_utf8_lossy(&ring.frames()[0].payload);
        assert!(!f1.contains("my-private-reply-42"), "value leaked: {f1}");
        assert!(f1.contains("[REDACTED]"), "expected redaction: {f1}");
        let f2 = String::from_utf8_lossy(&ring.frames()[1].payload);
        assert!(f2.contains("\"confirmed\":true"), "status lost: {f2}");
    }

    #[test]
    fn wire_ring_redacts_extension_ui_request_prefill_without_secret_keywords() {
        let dir = temp_home("wire-prefill");
        let wire_path = dir.join("sess.wire.jsonl");
        let mut ring = WireRing::new(64 << 10, 1 << 20);
        ring.push(
            WireDir::In,
            br#"{"type":"extension_ui_request","id":"ui-9","method":"editor","title":"Edit release note","prefill":"blue-whale-99-private-draft"}"#,
            10,
        );
        ring.push(
            WireDir::In,
            br#"{"type":"extension_ui_request","id":"ui-10","method":"input","title":"API token","prefill":"cobalt-fox-42"}"#,
            11,
        );

        let f1 = String::from_utf8_lossy(&ring.frames()[0].payload);
        assert!(
            !f1.contains("blue-whale-99-private-draft"),
            "prefill leaked in RAM: {f1}"
        );
        let v1: Value = serde_json::from_str(&f1).expect("valid redacted json");
        assert_eq!(v1["type"], "extension_ui_request");
        assert_eq!(v1["id"], "ui-9");
        assert_eq!(v1["method"], "editor");
        assert_eq!(v1["title"], "Edit release note");
        assert_eq!(v1["prefill"], "[REDACTED]");

        let f2 = String::from_utf8_lossy(&ring.frames()[1].payload);
        assert!(!f2.contains("cobalt-fox-42"), "prefill leaked in RAM: {f2}");
        let v2: Value = serde_json::from_str(&f2).expect("valid redacted json");
        assert_eq!(v2["prefill"], "[REDACTED]");
        assert_eq!(v2["title"], "[REDACTED]");

        ring.flush_to_disk(&wire_path).expect("flush wire jsonl");
        let disk = std::fs::read_to_string(&wire_path).expect("read wire jsonl");
        assert!(
            !disk.contains("blue-whale-99-private-draft"),
            "prefill leaked on disk: {disk}"
        );
        assert!(
            !disk.contains("cobalt-fox-42"),
            "prefill leaked on disk: {disk}"
        );
        assert!(disk.contains("[REDACTED]"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn driver_runtime_runs_pi_rpc_burst_confirm_redaction_and_agent_settled() {
        let home = temp_home("pi-rt");
        let assign_lock = AssignLocks::default();
        let reg = Arc::new(Registry::new(home.clone()));
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &Default::default(), |_| {}).unwrap();
        let mb = Arc::new(DriverMailbox::new());
        let sess = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "pi-rt",
                "pi",
                "pi --mode rpc",
                SessionInfo {
                    name: "pi-rt".into(),
                    workdir: home.display().to_string(),
                    status: crate::registry::Status::Running,
                    pid: child.pid,
                    ..Default::default()
                },
                Some(Arc::clone(&child)),
                &home,
            )
        });
        let driver = protoagent_core::driver::create_driver(
            protoagent_protocol::agent::HeadlessTransport::PiRpc,
            &protoagent_core::acp::AcpProfileCfg::default(),
        );
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver,
            channel: SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox: Arc::clone(&mb),
            start_ctx: StartContext {
                cwd: home.clone(),
                now_ms: 10,
                ..StartContext::default()
            },
            policy_ctx: PolicyContext {
                cwd: home.clone(),
                unattended: true,
                ..PolicyContext::default()
            },
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: String::new(),
            fs_workers: None,
            fs_policy: None,
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: None,
        });
        rt.on_stdout(
            br#"{"id":"1","type":"response","command":"get_state","success":true,"data":{"sessionId":"pi-rt-1","thinkingLevel":"off"}}
"#,
            &sess,
            &reg,
            &assign_lock,
        );
        mb.push_command(DriverCommand::Prompt {
            text: "hi".into(),
            images: vec![],
        })
        .unwrap();
        rt.drain_commands(&sess, &reg, &assign_lock);
        rt.on_stdout(
            concat!(
                r#"{"type":"agent_start"}"#, "\n",
                r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hel"}}"#, "\n",
                r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"lo"}}"#, "\n",
                r#"{"type":"extension_ui_request","id":"c1","method":"confirm","title":"Run deploy","message":"Prod?"}"#, "\n",
                r#"{"type":"extension_ui_request","id":"i1","method":"input","title":"API Secret"}"#, "\n",
                r#"{"type":"agent_end","willRetry":true}"#, "\n"
            )
            .as_bytes(),
            &sess,
            &reg,
            &assign_lock,
        );
        // Unattended policy must NOT auto-allow extension_confirm; agent_end keeps turn active.
        assert!(!sess.snapshot().waiting_since.is_empty());
        let log_mid = String::from_utf8_lossy(&sess.log.lock().unwrap().tail(16384)).into_owned();
        assert!(
            !log_mid.contains("\"event\":\"turn_end\""),
            "agent_end must not emit turn_end: {log_mid}"
        );
        mb.push_command(DriverCommand::Permission {
            request_id: "c1".into(),
            decision: PermissionDecision::SelectOption {
                option_id: "confirm".into(),
            },
        })
        .unwrap();
        mb.push_command(DriverCommand::Control {
            control: SessionControl::ElicitationReply {
                request_id: "i1".into(),
                action: "accept".into(),
                content: Some(serde_json::json!({ "value": "blue-whale-99" })),
            },
        })
        .unwrap();
        rt.drain_commands(&sess, &reg, &assign_lock);
        rt.on_stdout(
            br#"{"type":"agent_settled","aborted":false}
"#,
            &sess,
            &reg,
            &assign_lock,
        );
        // Coalesced text delta and redacted WireRing answer.
        let log_txt = String::from_utf8_lossy(&sess.log.lock().unwrap().tail(16384)).into_owned();
        assert!(
            log_txt.contains("\"text\":\"hello\""),
            "expected coalesced hello: {log_txt}"
        );
        assert!(
            log_txt.contains("\"event\":\"turn_end\""),
            "expected turn_end on agent_settled: {log_txt}"
        );
        let wire_joined: String = rt
            .wire_ring
            .frames()
            .iter()
            .map(|f| String::from_utf8_lossy(&f.payload).into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !wire_joined.contains("blue-whale-99"),
            "WireRing leaked extension_ui_response value: {wire_joined}"
        );
        child.kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn turn_end_persistence_is_debounced_without_bumping_projects_gen_and_flushes_on_eof() {
        let home = temp_home("turn-debounce");
        let TestRuntime {
            mut rt,
            session,
            reg,
            next_actions,
            ..
        } = make_runtime(&home, None, PolicyContext::default());
        let assign_lock = AssignLocks::default();
        reg.set_persist_debounce(std::time::Duration::from_secs(5));
        reg.sessions
            .write()
            .unwrap()
            .insert(session.name.clone(), Arc::clone(&session));
        let p0 = reg.projects_gen();
        let g0 = reg.generation();

        // Drive two turns via process_actions.
        for text in ["turn-one", "turn-two"] {
            next_actions.lock().unwrap().extend([
                DriverAction::Turn(TurnSignal::Started),
                DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::TextDelta {
                        message_id: Some("m".into()),
                        text: text.into(),
                    },
                },
                DriverAction::Turn(TurnSignal::Ended {
                    stop_reason: "end_turn".into(),
                }),
            ]);
            rt.ensure_started(&session, &reg, &assign_lock);
            rt.on_stdout(b"x", &session, &reg, &assign_lock);
        }

        // Also drive a turn completion via drain_ready_spill_prefix.
        rt.pending_spill_fifo
            .push_back(PendingSpillItem::SpillBarrier {
                spill_id: SpillId(1),
                resolved: Some(vec![(
                    None,
                    CanonicalEvent::TextDelta {
                        message_id: Some("m".into()),
                        text: "turn-three".into(),
                    },
                )]),
            });
        rt.pending_spill_fifo
            .push_back(PendingSpillItem::Turn(TurnSignal::Started));
        rt.pending_spill_fifo.push_back(PendingSpillItem::Feed {
            scope_id: None,
            event: Box::new(CanonicalEvent::TextDelta {
                message_id: Some("m3".into()),
                text: "turn-three".into(),
            }),
        });
        rt.pending_spill_fifo
            .push_back(PendingSpillItem::Turn(TurnSignal::Ended {
                stop_reason: "end_turn".into(),
            }));
        rt.drain_ready_spill_prefix(&session, &reg, &assign_lock);

        // Wait briefly so an immediate (non-debounced) persist() would already have flushed.
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert_eq!(
            reg.projects_gen(),
            p0,
            "turn end must not bump projects_gen"
        );
        assert_eq!(
            reg.persist_writes(),
            0,
            "turn ends must stay debounced inside the debounce window"
        );
        assert!(rt.recovery_unflushed);
        assert!(
            !home.join("turn_recovery.json").exists(),
            "debounced turn_recovery.json should not be flushed yet"
        );

        // Session EOF must promote the debounced write immediately without waiting 200ms.
        rt.on_eof(&session, &reg, &assign_lock);
        assert!(!rt.recovery_unflushed);
        let rec_path = home.join("turn_recovery.json");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while !rec_path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(rec_path.exists(), "on_eof must flush turn_recovery.json");
        let saved: std::collections::BTreeMap<String, TurnRecoveryState> =
            serde_json::from_slice(&std::fs::read(&rec_path).unwrap()).unwrap();
        let state = saved.get("s1").expect("s1 recovery state");
        assert!(!state.in_progress_turn);
        assert_eq!(state.turn_fingerprints.len(), 3);
        assert_eq!(reg.projects_gen(), p0);
        // Only the turn signals may bump generation (never persist itself).
        assert!(reg.generation() >= g0);

        session.child.lock().unwrap().as_ref().unwrap().kill();
        drop(rt);
        drop(reg);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn wire_flush_ack_flushes_on_eof_and_never_hangs_after_drop() {
        let home = temp_home("wire-ack-eof");
        let TestRuntime {
            mut rt,
            session,
            reg,
            ..
        } = make_runtime(&home, None, PolicyContext::default());
        let assign_lock = AssignLocks::default();
        let mailbox = Arc::clone(rt.mailbox());
        let wire_path = home.join("s1.wire.jsonl");

        rt.record_stdout_wire(b"{\"jsonrpc\":\"2.0\",\"method\":\"hello\"}\n", 123);
        let (tx, rx) = crossbeam_channel::bounded(1);
        mailbox.request_wire_flush_ack(tx);

        rt.on_eof(&session, &reg, &assign_lock);
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(1))
                .expect("on_eof must ack pending wire flush")
                .ok(),
            Some(())
        );
        let dumped = std::fs::read_to_string(&wire_path).unwrap();
        assert!(dumped.contains("hello"), "expected wire frame: {dumped}");

        // Pending ack queued before Drop resolves immediately when runtime drops.
        let (tx_drop, rx_drop) = crossbeam_channel::bounded(1);
        mailbox.request_wire_flush_ack(tx_drop);
        session.child.lock().unwrap().as_ref().unwrap().kill();
        drop(rt);
        assert_eq!(
            rx_drop
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("drop must resolve pending wire flush ack")
                .ok(),
            Some(())
        );

        // New ack arriving after Drop resolves immediately instead of hanging.
        let (tx_after, rx_after) = crossbeam_channel::bounded(1);
        mailbox.request_wire_flush_ack(tx_after);
        assert_eq!(
            rx_after
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("post-drop request_wire_flush_ack must return immediately")
                .ok(),
            Some(())
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn turn_start_persists_immediately_while_turn_end_stays_debounced() {
        let home = temp_home("turn-start-immediate");
        let TestRuntime {
            mut rt,
            session,
            reg,
            next_actions,
            ..
        } = make_runtime(&home, None, PolicyContext::default());
        let assign_lock = AssignLocks::default();
        reg.set_persist_debounce(std::time::Duration::from_secs(5));
        reg.sessions
            .write()
            .unwrap()
            .insert(session.name.clone(), Arc::clone(&session));
        let p0 = reg.projects_gen();
        let rec_path = home.join("turn_recovery.json");

        // Turn start alone must persist immediately inside the 5s debounce window.
        next_actions
            .lock()
            .unwrap()
            .push(DriverAction::Turn(TurnSignal::Started));
        rt.ensure_started(&session, &reg, &assign_lock);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !rec_path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            rec_path.exists(),
            "turn start must persist turn_recovery.json immediately"
        );
        let saved_start: std::collections::BTreeMap<String, TurnRecoveryState> =
            serde_json::from_slice(&std::fs::read(&rec_path).unwrap()).unwrap();
        assert!(
            saved_start.get("s1").expect("s1").in_progress_turn,
            "persisted start state must set in_progress_turn=true"
        );
        assert_eq!(reg.projects_gen(), p0);
        let writes_after_start = reg.persist_writes();

        // Turn end stays debounced inside the debounce window.
        next_actions.lock().unwrap().extend([
            DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TextDelta {
                    message_id: Some("m".into()),
                    text: "answer".into(),
                },
            },
            DriverAction::Turn(TurnSignal::Ended {
                stop_reason: "end_turn".into(),
            }),
        ]);
        rt.on_stdout(b"x", &session, &reg, &assign_lock);
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert_eq!(
            reg.persist_writes(),
            writes_after_start,
            "turn end must remain debounced inside the debounce window"
        );
        assert_eq!(reg.projects_gen(), p0);

        // EOF flushes the debounced turn end immediately.
        rt.on_eof(&session, &reg, &assign_lock);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while reg.persist_writes() == writes_after_start && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let saved_end: std::collections::BTreeMap<String, TurnRecoveryState> =
            serde_json::from_slice(&std::fs::read(&rec_path).unwrap()).unwrap();
        let st = saved_end.get("s1").expect("s1");
        assert!(!st.in_progress_turn);
        assert_eq!(st.turn_fingerprints.len(), 1);

        session.child.lock().unwrap().as_ref().unwrap().kill();
        drop(rt);
        drop(reg);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn on_eof_drops_shutdown_stdin_writes_and_closes_stdin() {
        struct ShutdownEmitDriver;
        impl SessionDriver for ShutdownEmitDriver {
            fn on_start(&mut self, _ctx: &StartContext, _out: &mut Vec<DriverAction>) {}
            fn on_stdout(&mut self, _chunk: &[u8], _out: &mut Vec<DriverAction>) {}
            fn on_tick(&mut self, _now_ms: u64, _out: &mut Vec<DriverAction>) {}
            fn on_command(&mut self, _cmd: DriverCommand, _out: &mut Vec<DriverAction>) {}
            fn on_host_reply(&mut self, _reply: HostReply, _out: &mut Vec<DriverAction>) {}
            fn on_shutdown(&mut self, out: &mut Vec<DriverAction>) {
                out.push(DriverAction::WriteStdin {
                    bytes: b"{\"method\":\"session/cancel\",\"sentinel\":\"eof-cancel\"}\n"
                        .to_vec(),
                    is_control_reply: true,
                });
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::TextDelta {
                        message_id: Some("m-eof".into()),
                        text: "eof-cleanup".into(),
                    },
                });
                out.push(DriverAction::CloseStdin);
            }
        }

        let home = temp_home("eof-drop-stdin");
        let reg = Registry::new(home.clone());
        let child = PtyChild::spawn_pipes(
            "sleep 10",
            "/tmp",
            &std::collections::BTreeMap::new(),
            |_| {},
        )
        .unwrap();
        let info = SessionInfo {
            name: "s-eof".into(),
            workdir: home.display().to_string(),
            status: crate::registry::Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let session = Arc::new(Session {
            headless: true,
            ..Session::new(
                "s-eof",
                "acp",
                "sleep 10",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        let mailbox = Arc::new(DriverMailbox::new());
        let mut rt = DriverRuntime::new(DriverRuntimeInit {
            driver: Box::new(ShutdownEmitDriver),
            channel: crate::channel::SessionChannel::DedicatedPipe(Arc::clone(&child)),
            mailbox,
            start_ctx: StartContext::default(),
            policy_ctx: PolicyContext::default(),
            pricing: PricingCatalog::default(),
            max_usd: None,
            model_name: "test".into(),
            fs_workers: None,
            fs_policy: None,
            enable_terminal_callbacks: false,
            sandbox_policy: None,
            wire_log_path: None,
        });
        let assign_lock = AssignLocks::default();

        rt.on_eof(&session, &reg, &assign_lock);
        assert!(rt.is_shutdown_done());
        let wire_joined: String = rt
            .wire_ring
            .frames()
            .iter()
            .map(|f| String::from_utf8_lossy(&f.payload).into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !wire_joined.contains("eof-cancel"),
            "on_eof must drop shutdown WriteStdin instead of writing to dead pipe: {wire_joined}"
        );
        let log_txt = String::from_utf8_lossy(&session.log.lock().unwrap().tail(4096)).into_owned();
        assert!(
            log_txt.contains("eof-cleanup"),
            "non-stdin cleanup action emitted by on_shutdown must still run: {log_txt}"
        );

        child.kill();
        drop(rt);
        drop(reg);
        let _ = std::fs::remove_dir_all(&home);
    }
}
