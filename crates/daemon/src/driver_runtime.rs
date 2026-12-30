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

use crate::channel::SessionChannel;
use crate::lock_order::{self, Ranked};
use crate::manager::AssignLocks;
use crate::registry::{Registry, Session, FEED_ITEMS};
use crate::turn::{Asker, Event};
use protoagent_core::acp::TurnRecoveryState;
use protoagent_core::driver::common::{DeltaCoalescer, TurnFingerprinter};
use protoagent_core::driver::guard::{LoopDetector, LoopVerdict};
use protoagent_core::driver::{
    DriverAction, DriverCommand, HostCallResult, HostReply, SessionDriver, StartContext,
    TurnSignal, MAX_TURN_FINGERPRINTS,
};
use protoagent_core::policy::{PermissionPolicy, PolicyContext, PolicyVerdict};
use protoagent_core::pricing::{PricingCatalog, UsageAggregator};
use protoagent_protocol::events::{
    CanonicalEnvelope, CanonicalEvent, SessionCapabilities, TokenUsage, TurnErrorKind,
};
use protoagent_protocol::{PermissionDecision, SessionControl};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum queued host replies (`fs`, `terminal`, `blob` spills) in [`DriverMailbox`].
pub const MAX_INFLIGHT_HOST_CALLS: usize = 32;
/// Maximum queued user commands in [`DriverMailbox`]; the only queue that returns `ERR_BUSY`.
pub const MAX_PENDING_COMMANDS: usize = 16;
/// Upper bound on tracked in-flight tool metadata entries for `LoopDetector` correlation.
const MAX_TRACKED_TOOLS: usize = 64;
/// Upper bound on re-entrant guard action passes per shard step.
const MAX_REENTRANT_PASSES: usize = 8;

/// Error returned when a bounded [`DriverMailbox`] queue is full (mapped to `ERR_BUSY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("driver mailbox {queue} queue is full")]
pub struct DriverBusy {
    pub queue: &'static str,
}

/// Priority-separated mailbox connecting external callers to a shard-owned [`SessionDriver`].
///
/// Lock order: `host_replies` and `commands` are `lock_order::LEAF` and are never nested.
pub struct DriverMailbox {
    /// Coalesced highest-priority shutdown signal (0 queue slots, never dropped).
    pub shutdown: AtomicBool,
    /// Coalesced latest monotonic/epoch timestamp in milliseconds (0 = none pending).
    pub pending_tick_ms: AtomicU64,
    /// Bounded host callback replies (`MAX_INFLIGHT_HOST_CALLS = 32`).
    pub host_replies: Ranked<VecDeque<HostReply>, { lock_order::LEAF }>,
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
            host_replies: Ranked::new(VecDeque::with_capacity(MAX_INFLIGHT_HOST_CALLS)),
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

    fn wake(&self) {
        let cb = self.wake.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    /// Returns `true` if any signal, reply, tick, or command is waiting to be drained.
    pub fn has_pending(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
            || self.pending_tick_ms.load(Ordering::Acquire) != 0
            || !self.host_replies.lock().unwrap().is_empty()
            || !self.commands.lock().unwrap().is_empty()
    }

    /// Requests graceful driver shutdown (coalesced atomic, never blocked by full `commands`).
    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.wake();
    }

    /// Schedules a timer tick at `now_ms` (coalesced atomic, never blocked by full `commands`).
    pub fn request_tick(&self, now_ms: u64) {
        self.pending_tick_ms.store(now_ms.max(1), Ordering::Release);
        self.wake();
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
    start_ctx: StartContext,
    started: bool,
    shutdown_done: bool,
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
}

impl DriverRuntime {
    pub fn new(init: DriverRuntimeInit) -> Self {
        let recovery = init.start_ctx.recovery.clone();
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
            start_ctx: init.start_ctx,
            started: false,
            shutdown_done: false,
        }
    }

    pub fn mailbox(&self) -> &Arc<DriverMailbox> {
        &self.mailbox
    }

    pub fn is_shutdown_done(&self) -> bool {
        self.shutdown_done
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
            self.driver.on_shutdown(&mut self.actions_buf);
            self.process_actions(session, reg, assign_lock);
        }

        // 2. Host replies (never starved by full user commands).
        let replies: Vec<HostReply> = {
            let mut q = self.mailbox.host_replies.lock().unwrap();
            q.drain(..).collect()
        };
        for reply in replies {
            self.driver.on_host_reply(reply, &mut self.actions_buf);
            self.process_actions(session, reg, assign_lock);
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
        if self.shutdown_done {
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
        self.driver.on_stdout(data, &mut self.actions_buf);
        self.process_actions(session, reg, assign_lock);
    }

    /// Requests graceful shutdown on EOF / shard exit if not already run.
    pub(crate) fn on_eof(
        &mut self,
        session: &Arc<Session>,
        reg: &Registry,
        assign_lock: &AssignLocks,
    ) {
        if !self.shutdown_done {
            self.shutdown_done = true;
            self.driver.on_shutdown(&mut self.actions_buf);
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
        followup_cmds: &mut Vec<DriverCommand>,
        prompt_events: &mut Vec<String>,
        synthetic_events: &mut Vec<(Option<String>, CanonicalEvent)>,
        recovery_dirty: &mut bool,
        flush_log: &mut bool,
    ) {
        for (_, ev) in batch.iter_mut() {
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
                    self.record_usage(usage, followup_cmds, synthetic_events, flush_log);
                }
                CanonicalEvent::TurnEnd {
                    usage: Some(usage), ..
                } => {
                    self.record_usage(usage, followup_cmds, synthetic_events, flush_log);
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
                        self.coalescer
                            .push(scope_id, event, &mut self.coalesced_buf);
                    }
                    DriverAction::Turn(sig) => {
                        // Flush and evaluate preceding feed events before applying Turn signals
                        // so replay events emitted before `Started` never leak into the new turn,
                        // and turn output emitted before `Ended` is recorded in its fingerprint.
                        self.coalescer.flush(&mut self.coalesced_buf);
                        if !self.coalesced_buf.is_empty() {
                            let mut batch = std::mem::take(&mut self.coalesced_buf);
                            self.evaluate_events(
                                &mut batch,
                                &mut followup_cmds,
                                &mut prompt_events,
                                &mut synthetic_events,
                                &mut recovery_dirty,
                                &mut flush_log,
                            );
                            pass_events.extend(batch);
                        }
                        match &sig {
                            TurnSignal::Started => {
                                self.pending_turn_text.clear();
                                self.pending_turn_tools.clear();
                                self.loop_detector.on_turn_start();
                                self.loop_aborted = false;
                                self.budget_exceeded = false;
                                self.recovery.in_progress_turn = true;
                                recovery_dirty = true;
                            }
                            TurnSignal::Ended { .. } => {
                                if self.recovery.in_progress_turn
                                    || !self.pending_turn_text.is_empty()
                                    || !self.pending_turn_tools.is_empty()
                                {
                                    self.push_turn_fingerprint();
                                    self.recovery.in_progress_turn = false;
                                    recovery_dirty = true;
                                }
                            }
                        }
                        turn_signals.push(sig);
                    }
                    DriverAction::SessionId(sid) => session_ids.push(sid),
                    DriverAction::CloseStdin => close_stdin = true,
                    DriverAction::SpillBlob { spill_id, .. } => {
                        // Wave 1B introduces dedicated `blob-io` + `BlobStore`; reply immediately
                        // so the driver never stalls waiting on an unimplemented spill worker.
                        followup_replies.push(HostReply::BlobFailed {
                            spill_id,
                            reason: "blob store is not enabled yet (Wave 1B)".into(),
                        });
                    }
                    DriverAction::HostCall { id, req } => {
                        // Wave 1B/3 wire `fs-callbacks` and sandboxed `terminal/*`.
                        let res = HostCallResult::Err {
                            code: -32601,
                            message: "host callbacks are not enabled yet".into(),
                        };
                        let reply = match req {
                            protoagent_core::driver::HostCall::Terminal { .. } => {
                                HostReply::Terminal { id, res }
                            }
                            protoagent_core::driver::HostCall::FsReadTextFile { .. }
                            | protoagent_core::driver::HostCall::FsWriteTextFile { .. } => {
                                HostReply::Fs { id, res }
                            }
                        };
                        followup_replies.push(reply);
                    }
                }
            }
            self.coalescer.flush(&mut self.coalesced_buf);
            if !self.coalesced_buf.is_empty() {
                let mut batch = std::mem::take(&mut self.coalesced_buf);
                self.evaluate_events(
                    &mut batch,
                    &mut followup_cmds,
                    &mut prompt_events,
                    &mut synthetic_events,
                    &mut recovery_dirty,
                    &mut flush_log,
                );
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
            self.commit_burst(session, ts_ms, flush_log);
            flush_log = false;
        }

        // Commit any remaining coalesced events in one log lock.
        if !self.coalesced_buf.is_empty() {
            self.commit_burst(session, ts_ms, flush_log);
        }

        // Coalesced off-shard TurnRecoveryState persistence (zero atomic_write/fsync on shard).
        if recovery_dirty {
            *session.turn_recovery.lock().unwrap() = self.recovery.clone();
            reg.persist();
        }

        // Non-log side effects outside `session.log`.
        let mut refused_prompt_err: Option<String> = None;
        for (bytes, is_control_reply) in stdin_writes {
            if let Err(e) = self.channel.write_stdin(&bytes, is_control_reply) {
                dwarn!(
                    "daemon",
                    "{}: driver stdin write failed (control={is_control_reply}): {e}",
                    session.name
                );
                if !is_control_reply {
                    refused_prompt_err = Some(e.to_string());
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
        if let Some(err_msg) = refused_prompt_err {
            let notice = CanonicalEnvelope {
                v: 1,
                proto: "acp".into(),
                ts_ms,
                scope_id: None,
                event: CanonicalEvent::Notice {
                    severity: "error".into(),
                    message: format!("prompt write refused: {err_msg}; terminating session"),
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
            if session.on_turn(Event::TurnEnd("write_refused".into())) {
                reg.notify();
            }
            if self.recovery.in_progress_turn {
                self.recovery.in_progress_turn = false;
                *session.turn_recovery.lock().unwrap() = self.recovery.clone();
                reg.persist();
            }
            self.channel.close_stdin();
            self.channel.terminate();
        }
        for sid in session_ids {
            record_agent_session_id(session, reg, assign_lock, sid);
        }
        if close_stdin {
            self.channel.close_stdin();
        }
    }

    fn record_usage(
        &mut self,
        usage: &mut TokenUsage,
        followup_cmds: &mut Vec<DriverCommand>,
        synthetic_events: &mut Vec<(Option<String>, CanonicalEvent)>,
        flush_log: &mut bool,
    ) {
        self.pricing.apply_estimate(&self.model_name, usage);
        self.usage_agg.record(usage);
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
    fn commit_burst(&mut self, session: &Arc<Session>, ts_ms: u64, flush_log: bool) {
        if self.coalesced_buf.is_empty() {
            return;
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

        self.coalesced_buf.clear();
        if self.scratch.capacity() > 64 * 1024 {
            self.scratch.shrink_to(16 * 1024);
        }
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
        assert!(items
            .iter()
            .any(|it| matches!(it, protoagent_core::feed::Item::Text { text } if text == "hello")));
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
}
