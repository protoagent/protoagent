//! Sans-I/O driver for `codex app-server --listen stdio://`.
//!
//! Pure synchronous state machine (zero I/O, zero locks, zero `tokio`), owned exclusively by a
//! daemon `out-mux-<k>` shard thread via [`crate::driver::SessionDriver`].
//!
//! Wire quirk: `codex app-server` omits `"jsonrpc": "2.0"` on all JSON-RPC messages (verified
//! against `codex app-server` 0.180.0 schemas and `crates/core/tests/fixtures/acp/codex.json`).
//! Outbound frames omit `"jsonrpc"` and inbound frames are accepted with or without it.

use crate::acp::AcpProfileCfg;
use crate::driver::common::{BlobSpillPolicy, LineSplitter, RpcCorrelationTable, SplitEvent};
use crate::driver::guard::classify_turn_error;
use crate::driver::{
    DriverAction, DriverCommand, DriverError, HostReply, SessionDriver, SpillId, StartContext,
    TurnSignal, MAX_INFLIGHT_RPC, MAX_PENDING_PROMPTS,
};
use crate::pricing::normalize_inclusive_input_tokens;
use protoagent_protocol::agent::AgentKind;
use protoagent_protocol::events::{
    CanonicalEvent, ConfigOptionChoice, NormalizedConfigOption, PermissionOption, PlanEntry,
    SessionCapabilities, TokenUsage, TurnErrorKind, UsageScope,
};
use protoagent_protocol::{BlobRef, PermissionDecision, PermissionScope, SessionControl};
use serde_json::value::RawValue;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};

/// Upper bound on tracked streamed message IDs per turn (prevents duplicate `agentMessage` emit
/// on `item/completed` without unbounded growth).
const MAX_STREAMED_MESSAGE_IDS: usize = 256;

/// Fallback post-ack compaction completion timeout when `handshake_timeout_ms == 0`.
const DEFAULT_COMPACT_COMPLETION_TIMEOUT_MS: u64 = 60_000;

/// Upper bound on abandoned turn IDs retained after compaction timeouts.
const MAX_ABANDONED_TURN_IDS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
enum CompactState {
    /// No compaction in progress.
    Idle,
    /// `thread/compact/start` RPC sent; awaiting `{}` ack (covered by RPC table timeout).
    AwaitingAck {
        had_prior_turn: bool,
        compact_turn_started: bool,
        compact_turn_id: Option<String>,
    },
    /// `thread/compact/start` acked with `{}`; awaiting async compaction completion
    /// (`contextCompaction` `item/completed`, legacy `thread/compacted`, compaction
    /// `turn/completed`, or completion deadline).
    Running {
        deadline_ms: u64,
        had_prior_turn: bool,
        compact_turn_started: bool,
        compact_turn_id: Option<String>,
    },
}

/// Handshake lifecycle phase of [`CodexAppServerDriver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexHandshakePhase {
    Uninitialized,
    Initializing {
        started_ms: u64,
        timeout_ms: u64,
        timed_out: bool,
    },
    OpeningThread {
        started_ms: u64,
        timeout_ms: u64,
        timed_out: bool,
    },
    Ready,
    Failed,
}

#[derive(Debug, Clone)]
enum PendingRpc {
    Initialize,
    ThreadStart,
    ThreadResume,
    ThreadFork,
    TurnStart,
    TurnSteer,
    TurnInterrupt,
    ThreadCompact,
}

#[derive(Debug, Clone)]
enum PendingPermissionKind {
    CommandExecution,
    FileChange,
    Permissions { requested: Value },
}

#[derive(Debug, Clone)]
struct PendingPermission {
    rpc_id: Value,
    kind: PendingPermissionKind,
    scope_id: Option<String>,
}

#[derive(Debug, Clone)]
enum PendingElicitation {
    ToolUserInput {
        rpc_id: Value,
        question_ids: Vec<String>,
    },
    McpElicitation {
        rpc_id: Value,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpillTarget {
    ToolUpdateOutput,
    ToolCallPatch,
    ToolUpdatePatch,
    PermissionPatch,
}

struct PendingSpill {
    scope_id: Option<String>,
    target: SpillTarget,
    event: CanonicalEvent,
}

/// Pure synchronous driver implementing `codex app-server --listen stdio://`.
pub struct CodexAppServerDriver {
    cfg: AcpProfileCfg,
    splitter: LineSplitter,
    rpc: RpcCorrelationTable<PendingRpc>,
    blob_policy: BlobSpillPolicy,
    phase: CodexHandshakePhase,
    ctx: StartContext,
    now_ms: u64,
    agent_name: String,
    agent_version: Option<String>,
    thread_id: Option<String>,
    active_turn_id: Option<String>,
    turn_active: bool,
    turn_start_rpc_id: Option<u64>,
    turn_started_emitted: bool,
    auth_blocked: bool,
    handshake_error: Option<(String, TurnErrorKind)>,
    pending_interrupt: bool,
    interrupt_in_flight: bool,
    compact_state: CompactState,
    abandoned_turn_ids: VecDeque<String>,
    abandoned_anonymous_turns: usize,
    expect_late_compact_completion: bool,
    model: Option<String>,
    effort: Option<String>,
    approval_policy: Option<String>,
    sandbox_policy: Option<String>,
    pending_prompts: VecDeque<(String, Vec<BlobRef>)>,
    pending_controls: VecDeque<SessionControl>,
    pending_permissions: HashMap<String, PendingPermission>,
    pending_elicitations: HashMap<String, PendingElicitation>,
    next_spill_id: u64,
    pending_spills: HashMap<SpillId, PendingSpill>,
    streamed_message_ids: HashSet<String>,
    emitted_turn_diff_id: Option<String>,
}

impl CodexAppServerDriver {
    pub fn new(cfg: AcpProfileCfg) -> Self {
        Self {
            cfg,
            splitter: LineSplitter::default(),
            rpc: RpcCorrelationTable::default(),
            blob_policy: BlobSpillPolicy::default(),
            phase: CodexHandshakePhase::Uninitialized,
            ctx: StartContext::default(),
            now_ms: 0,
            agent_name: "codex".into(),
            agent_version: None,
            thread_id: None,
            active_turn_id: None,
            turn_active: false,
            turn_start_rpc_id: None,
            turn_started_emitted: false,
            auth_blocked: false,
            handshake_error: None,
            pending_interrupt: false,
            interrupt_in_flight: false,
            compact_state: CompactState::Idle,
            abandoned_turn_ids: VecDeque::new(),
            abandoned_anonymous_turns: 0,
            expect_late_compact_completion: false,
            model: None,
            effort: None,
            approval_policy: None,
            sandbox_policy: None,
            pending_prompts: VecDeque::new(),
            pending_controls: VecDeque::new(),
            pending_permissions: HashMap::new(),
            pending_elicitations: HashMap::new(),
            next_spill_id: 1,
            pending_spills: HashMap::new(),
            streamed_message_ids: HashSet::new(),
            emitted_turn_diff_id: None,
        }
    }

    /// Current handshake phase (useful for diagnostics and unit tests).
    pub const fn phase(&self) -> &CodexHandshakePhase {
        &self.phase
    }

    /// Active root thread ID once opened.
    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    /// Active root turn ID once confirmed by `turn/started` or `turn/start` response.
    pub fn active_turn_id(&self) -> Option<&str> {
        self.active_turn_id.as_deref()
    }

    fn is_compact_in_flight(&self) -> bool {
        !matches!(self.compact_state, CompactState::Idle)
    }

    fn compact_completion_timeout_ms(&self) -> u64 {
        if self.cfg.handshake_timeout_ms == 0 {
            DEFAULT_COMPACT_COMPLETION_TIMEOUT_MS
        } else {
            self.cfg.handshake_timeout_ms.saturating_mul(6)
        }
    }

    fn clear_compact_prior_turn(&mut self) {
        match &mut self.compact_state {
            CompactState::AwaitingAck { had_prior_turn, .. }
            | CompactState::Running { had_prior_turn, .. } => {
                *had_prior_turn = false;
            }
            CompactState::Idle => {}
        }
    }

    fn remember_abandoned_turn(&mut self, turn_id: Option<String>) {
        if let Some(tid) = turn_id.filter(|s| !s.is_empty()) {
            if !self.abandoned_turn_ids.iter().any(|x| x == &tid) {
                if self.abandoned_turn_ids.len() >= MAX_ABANDONED_TURN_IDS {
                    self.abandoned_turn_ids.pop_front();
                }
                self.abandoned_turn_ids.push_back(tid);
            }
        } else {
            self.abandoned_anonymous_turns = self.abandoned_anonymous_turns.saturating_add(1);
        }
    }

    fn reset_state(&mut self) {
        self.splitter = LineSplitter::default();
        self.rpc = RpcCorrelationTable::default();
        self.thread_id = None;
        self.agent_version = None;
        self.active_turn_id = None;
        self.turn_active = false;
        self.turn_start_rpc_id = None;
        self.turn_started_emitted = false;
        self.auth_blocked = false;
        self.handshake_error = None;
        self.pending_interrupt = false;
        self.interrupt_in_flight = false;
        self.compact_state = CompactState::Idle;
        self.abandoned_turn_ids.clear();
        self.abandoned_anonymous_turns = 0;
        self.expect_late_compact_completion = false;
        self.model = None;
        self.effort = None;
        self.pending_prompts.clear();
        self.pending_controls.clear();
        self.pending_permissions.clear();
        self.pending_elicitations.clear();
        self.pending_spills.clear();
        self.streamed_message_ids.clear();
        self.emitted_turn_diff_id = None;
    }

    fn capabilities() -> SessionCapabilities {
        SessionCapabilities {
            can_steer: true,
            can_fork: true,
            can_resume: true,
            can_list: true,
            can_set_model: true,
            can_set_mode: true,
            can_set_effort: true,
            supports_images: true,
            supports_audio: false,
            supports_elicitation: true,
            supports_subagents: true,
            has_approval_gate: true,
            can_compact: true,
            mcp_http: false,
            mcp_sse: false,
        }
    }

    fn current_config_options(&self) -> Vec<NormalizedConfigOption> {
        vec![
            NormalizedConfigOption {
                id: "model".into(),
                category: "model".into(),
                label: "Model".into(),
                current_value: self.model.clone(),
                choices: Vec::new(),
            },
            NormalizedConfigOption {
                id: "effort".into(),
                category: "thought_level".into(),
                label: "Reasoning effort".into(),
                current_value: self.effort.clone(),
                choices: vec![
                    ConfigOptionChoice {
                        value: "low".into(),
                        label: "Low".into(),
                        description: None,
                    },
                    ConfigOptionChoice {
                        value: "medium".into(),
                        label: "Medium".into(),
                        description: None,
                    },
                    ConfigOptionChoice {
                        value: "high".into(),
                        label: "High".into(),
                        description: None,
                    },
                ],
            },
            NormalizedConfigOption {
                id: "approvalPolicy".into(),
                category: "mode".into(),
                label: "Approval policy".into(),
                current_value: self.approval_policy.clone(),
                choices: vec![
                    ConfigOptionChoice {
                        value: "untrusted".into(),
                        label: "Untrusted".into(),
                        description: None,
                    },
                    ConfigOptionChoice {
                        value: "on-request".into(),
                        label: "On request".into(),
                        description: None,
                    },
                    ConfigOptionChoice {
                        value: "never".into(),
                        label: "Never".into(),
                        description: None,
                    },
                ],
            },
        ]
    }

    /// Sends an outbound JSON-RPC request omitting `"jsonrpc"` (matching `codex app-server`).
    fn send_rpc(
        &mut self,
        method: &str,
        params: Value,
        meta: PendingRpc,
        timeout_ms: u64,
        is_control_reply: bool,
        out: &mut Vec<DriverAction>,
    ) -> Option<u64> {
        let id = self.rpc.insert(self.now_ms, timeout_ms, meta)?;
        let frame = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        let mut bytes = serde_json::to_vec(&frame).unwrap_or_default();
        bytes.push(b'\n');
        out.push(DriverAction::WriteStdin {
            bytes,
            is_control_reply,
        });
        Some(id)
    }

    /// Sends an outbound JSON-RPC notification omitting `"jsonrpc"`.
    fn send_notification(method: &str, params: Option<Value>, out: &mut Vec<DriverAction>) {
        let frame = match params {
            Some(p) => json!({ "method": method, "params": p }),
            None => json!({ "method": method }),
        };
        let mut bytes = serde_json::to_vec(&frame).unwrap_or_default();
        bytes.push(b'\n');
        out.push(DriverAction::WriteStdin {
            bytes,
            is_control_reply: true,
        });
    }

    /// Sends an outbound JSON-RPC result reply omitting `"jsonrpc"`.
    fn send_reply(id: Value, result: Value, out: &mut Vec<DriverAction>) {
        let frame = json!({
            "id": id,
            "result": result,
        });
        let mut bytes = serde_json::to_vec(&frame).unwrap_or_default();
        bytes.push(b'\n');
        out.push(DriverAction::WriteStdin {
            bytes,
            is_control_reply: true,
        });
    }

    /// Sends an outbound JSON-RPC error reply omitting `"jsonrpc"`.
    fn send_error_reply(id: Value, code: i64, message: &str, out: &mut Vec<DriverAction>) {
        let frame = json!({
            "id": id,
            "error": { "code": code, "message": message },
        });
        let mut bytes = serde_json::to_vec(&frame).unwrap_or_default();
        bytes.push(b'\n');
        out.push(DriverAction::WriteStdin {
            bytes,
            is_control_reply: true,
        });
    }

    fn emit_notice(
        scope_id: Option<String>,
        severity: &str,
        message: impl Into<String>,
        out: &mut Vec<DriverAction>,
    ) {
        out.push(DriverAction::EmitFeed {
            scope_id,
            event: CanonicalEvent::Notice {
                severity: severity.into(),
                message: message.into(),
            },
        });
    }

    fn maybe_spill_event(
        &mut self,
        scope_id: Option<String>,
        target: SpillTarget,
        mut event: CanonicalEvent,
        raw_bytes: String,
        out: &mut Vec<DriverAction>,
    ) {
        if self.blob_policy.should_spill(raw_bytes.len()) {
            let preview = self.blob_policy.make_preview(&raw_bytes);
            match (&mut event, target) {
                (CanonicalEvent::ToolUpdate { output, .. }, SpillTarget::ToolUpdateOutput) => {
                    *output = Some(preview.clone());
                }
                (CanonicalEvent::ToolCall { patch, .. }, SpillTarget::ToolCallPatch)
                | (CanonicalEvent::ToolUpdate { patch, .. }, SpillTarget::ToolUpdatePatch)
                | (CanonicalEvent::PermissionRequest { patch, .. }, SpillTarget::PermissionPatch) =>
                {
                    *patch = Some(preview.clone());
                }
                _ => {}
            }
            let spill_id = SpillId(self.next_spill_id);
            self.next_spill_id = self.next_spill_id.saturating_add(1);
            self.pending_spills.insert(
                spill_id,
                PendingSpill {
                    scope_id,
                    target,
                    event,
                },
            );
            out.push(DriverAction::SpillBlob {
                spill_id,
                mime: "text/plain".into(),
                preview,
                bytes: raw_bytes.into_bytes(),
            });
        } else {
            match (&mut event, target) {
                (CanonicalEvent::ToolUpdate { output, .. }, SpillTarget::ToolUpdateOutput) => {
                    *output = Some(raw_bytes);
                }
                (CanonicalEvent::ToolCall { patch, .. }, SpillTarget::ToolCallPatch)
                | (CanonicalEvent::ToolUpdate { patch, .. }, SpillTarget::ToolUpdatePatch)
                | (CanonicalEvent::PermissionRequest { patch, .. }, SpillTarget::PermissionPatch) =>
                {
                    *patch = Some(raw_bytes);
                }
                _ => {}
            }
            out.push(DriverAction::EmitFeed { scope_id, event });
        }
    }

    fn handle_line(&mut self, line: &str, out: &mut Vec<DriverAction>) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        // Explicitly accept frames with or without `"jsonrpc"`.
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            Self::emit_notice(
                None,
                "warning",
                "ignored malformed non-JSON line from Codex app-server",
                out,
            );
            return;
        };
        if !msg.is_object() {
            Self::emit_notice(
                None,
                "warning",
                "ignored malformed non-object frame from Codex app-server",
                out,
            );
            return;
        }

        let has_method = msg
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty());
        let has_id = msg.get("id").is_some_and(|v| !v.is_null());

        if has_method && has_id {
            self.handle_server_request(msg, out);
        } else if has_method {
            self.handle_notification(msg, out);
        } else if has_id {
            self.handle_response(msg, out);
        }
    }

    fn handle_response(&mut self, msg: Value, out: &mut Vec<DriverAction>) {
        let Some(id) = msg.get("id").and_then(Value::as_u64) else {
            return;
        };
        let Some(pending) = self.rpc.take(id) else {
            return;
        };

        if let Some(err) = msg.get("error") {
            let code = err.get("code").and_then(Value::as_i64);
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_string();
            let err_kind = classify_codex_error(err, code, &message, None);
            match pending {
                PendingRpc::Initialize => {
                    self.fail_handshake("Codex initialize error", message, err_kind, out);
                }
                PendingRpc::ThreadStart | PendingRpc::ThreadResume | PendingRpc::ThreadFork => {
                    self.fail_handshake("Codex thread open error", message, err_kind, out);
                }
                PendingRpc::TurnStart => {
                    // Ignore late errors from an earlier turn's turn/start RPC so they cannot
                    // abort a newer turn.
                    if self.turn_start_rpc_id != Some(id) {
                        return;
                    }
                    self.finish_turn_state(out);
                    self.clear_compact_prior_turn();
                    if err_kind == TurnErrorKind::Auth {
                        self.auth_blocked = true;
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::AuthRequired {
                                message: message.clone(),
                                auth_methods: Vec::new(),
                                terminal_cmd: self.cfg.auth_hint.clone(),
                            },
                        });
                    }
                    let stop_reason = if err_kind == TurnErrorKind::Auth {
                        "auth_required"
                    } else {
                        "error"
                    };
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: stop_reason.into(),
                            error: Some(message),
                            error_kind: Some(err_kind.clone()),
                            usage: None,
                        },
                    });
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: stop_reason.into(),
                    }));
                    if err_kind != TurnErrorKind::Auth {
                        self.flush_pending_prompt(out);
                    }
                }
                PendingRpc::TurnInterrupt => {
                    self.interrupt_in_flight = false;
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("Codex turn/interrupt failed: {message}"),
                        out,
                    );
                }
                PendingRpc::ThreadCompact => {
                    self.compact_state = CompactState::Idle;
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("Codex thread/compact/start failed: {message}"),
                        out,
                    );
                }
                PendingRpc::TurnSteer => {
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("Codex turn/steer failed: {message}"),
                        out,
                    );
                }
            }
            self.retry_deferred_after_rpc_slot(out);
            return;
        }

        let result = msg.get("result").cloned().unwrap_or(Value::Null);
        match pending {
            PendingRpc::Initialize => self.on_initialize_result(result, out),
            PendingRpc::ThreadStart | PendingRpc::ThreadResume | PendingRpc::ThreadFork => {
                let is_resume = matches!(pending, PendingRpc::ThreadResume);
                self.on_thread_ready(result, is_resume, out);
            }
            PendingRpc::TurnStart => {
                if self.turn_start_rpc_id == Some(id) {
                    self.turn_start_rpc_id = None;
                    self.expect_late_compact_completion = false;
                    if self.turn_active {
                        if let Some(tid) = extract_turn_id(&result) {
                            self.active_turn_id = Some(tid);
                            if self.pending_interrupt {
                                self.send_turn_interrupt_if_possible(out);
                            }
                        }
                    }
                }
            }
            PendingRpc::TurnInterrupt => {
                self.interrupt_in_flight = false;
            }
            PendingRpc::ThreadCompact => {
                // `thread/compact/start` acks `{}` immediately while compaction runs
                // asynchronously via `turn/*` + `contextCompaction` (or legacy `thread/compacted`).
                if let CompactState::AwaitingAck {
                    had_prior_turn,
                    compact_turn_started,
                    compact_turn_id,
                } = self.compact_state.clone()
                {
                    self.compact_state = CompactState::Running {
                        deadline_ms: self
                            .now_ms
                            .saturating_add(self.compact_completion_timeout_ms()),
                        had_prior_turn,
                        compact_turn_started,
                        compact_turn_id,
                    };
                }
            }
            PendingRpc::TurnSteer => {}
        }
        self.retry_deferred_after_rpc_slot(out);
    }

    fn on_initialize_result(&mut self, result: Value, out: &mut Vec<DriverAction>) {
        self.agent_version = result
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                result
                    .get("userAgent")
                    .and_then(Value::as_str)
                    .and_then(parse_version_from_user_agent)
            });

        if !self.ctx.required_mcp_transports.is_empty() {
            let caps = Self::capabilities();
            let unsupported: Vec<&str> = self
                .ctx
                .required_mcp_transports
                .iter()
                .map(String::as_str)
                .filter(|t| !caps.supports_mcp_transport(t, self.cfg.drops_mcp_servers))
                .collect();
            if !unsupported.is_empty() {
                let msg = format!(
                    "agent does not support required MCP transport(s): {}",
                    unsupported.join(", ")
                );
                let had_prompts = !self.pending_prompts.is_empty();
                self.fail_handshake(
                    "Codex MCP transport check failed",
                    msg.clone(),
                    TurnErrorKind::ProtocolFatal,
                    out,
                );
                if !had_prompts {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: "mcp_unsupported".into(),
                            error: Some(format!("Codex MCP transport check failed: {msg}")),
                            error_kind: Some(TurnErrorKind::ProtocolFatal),
                            usage: None,
                        },
                    });
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: "mcp_unsupported".into(),
                    }));
                }
                return;
            }
        }

        Self::send_notification("initialized", None, out);

        self.phase = CodexHandshakePhase::OpeningThread {
            started_ms: self.now_ms,
            timeout_ms: self.cfg.handshake_timeout_ms,
            timed_out: false,
        };

        let cwd = self.ctx.cwd.to_string_lossy().to_string();
        let (method, pending, mut params) =
            if let Some(src) = self.ctx.fork_from.as_deref().filter(|s| !s.is_empty()) {
                let mut p = json!({
                    "threadId": src,
                    "cwd": cwd,
                });
                if let Some(last_turn) = self.ctx.fork_at.as_deref().filter(|s| !s.is_empty()) {
                    p["lastTurnId"] = Value::String(last_turn.to_string());
                }
                ("thread/fork", PendingRpc::ThreadFork, p)
            } else if let Some(rid) = self.ctx.resume_id.as_deref().filter(|s| !s.is_empty()) {
                let p = json!({
                    "threadId": rid,
                    "cwd": cwd,
                });
                ("thread/resume", PendingRpc::ThreadResume, p)
            } else {
                let p = json!({ "cwd": cwd });
                ("thread/start", PendingRpc::ThreadStart, p)
            };

        if let Some(pol) = self.approval_policy.as_deref() {
            params["approvalPolicy"] = Value::String(pol.to_string());
        }
        if let Some(sb) = self.sandbox_policy.as_deref() {
            params["sandbox"] = Value::String(sb.to_string());
        }
        if matches!(pending, PendingRpc::ThreadStart) {
            if let Some(m) = self.model.as_deref() {
                params["model"] = Value::String(m.to_string());
            }
        }

        // `timeout_ms = 0`: `self.phase` emits the single handshake timeout notice while keeping
        // the RPC entry alive so a slow server response still recovers cleanly to `Ready`.
        self.send_rpc(method, params, pending, 0, true, out);
    }

    fn on_thread_ready(&mut self, result: Value, is_resume: bool, out: &mut Vec<DriverAction>) {
        let thread_obj = result.get("thread");
        let thread_id = thread_obj
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .or_else(|| result.get("threadId").and_then(Value::as_str))
            .or_else(|| result.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .or_else(|| is_resume.then(|| self.ctx.resume_id.clone()).flatten())
            .unwrap_or_default();

        if self.model.is_none() {
            self.model = result
                .get("model")
                .or_else(|| thread_obj.and_then(|t| t.get("model")))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if self.effort.is_none() {
            self.effort = result
                .get("reasoningEffort")
                .or_else(|| result.get("effort"))
                .or_else(|| thread_obj.and_then(|t| t.get("reasoningEffort")))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && is_allowed_codex_effort(s))
                .map(str::to_string);
        }
        if let Some(pol) = result
            .get("approvalPolicy")
            .or_else(|| thread_obj.and_then(|t| t.get("approvalPolicy")))
            .and_then(Value::as_str)
            .filter(|s| is_allowed_approval_policy(s))
        {
            self.approval_policy = Some(pol.to_string());
        }

        self.thread_id = Some(thread_id.clone());
        self.phase = CodexHandshakePhase::Ready;

        if !thread_id.is_empty() {
            out.push(DriverAction::SessionId(thread_id.clone()));
        }
        out.push(DriverAction::EmitFeed {
            scope_id: None,
            event: CanonicalEvent::Init {
                agent_name: self.agent_name.clone(),
                agent_version: self.agent_version.clone(),
                session_id: thread_id,
                capabilities: Self::capabilities(),
                config_options: self.current_config_options(),
                auth_methods: Vec::new(),
            },
        });

        // Drain pre-handshake controls (e.g. SetModel, SetEffort) before starting the first turn.
        let controls: Vec<SessionControl> = self.pending_controls.drain(..).collect();
        for ctrl in controls {
            self.dispatch_control(ctrl, out);
        }
        self.flush_pending_prompt(out);
    }

    fn retry_deferred_after_rpc_slot(&mut self, out: &mut Vec<DriverAction>) {
        if self.pending_interrupt {
            self.send_turn_interrupt_if_possible(out);
        }
        self.flush_pending_prompt(out);
    }

    fn send_turn_interrupt_if_possible(&mut self, out: &mut Vec<DriverAction>) {
        if !self.turn_active || self.interrupt_in_flight {
            return;
        }
        let (Some(tid), Some(turn_id)) = (self.thread_id.clone(), self.active_turn_id.clone())
        else {
            // Defer until `turnId` arrives; Codex rejects `turn/interrupt` without `turnId`.
            return;
        };
        let params = json!({
            "threadId": tid,
            "turnId": turn_id,
        });
        if self
            .send_rpc(
                "turn/interrupt",
                params,
                PendingRpc::TurnInterrupt,
                self.cfg.handshake_timeout_ms,
                true,
                out,
            )
            .is_some()
        {
            self.interrupt_in_flight = true;
            self.pending_interrupt = false;
        } else {
            self.pending_interrupt = true;
            Self::emit_notice(
                None,
                "warning",
                "Codex turn/interrupt deferred: in-flight RPC table is full",
                out,
            );
        }
    }

    fn fail_handshake(
        &mut self,
        prefix: &str,
        message: String,
        err_kind: TurnErrorKind,
        out: &mut Vec<DriverAction>,
    ) {
        let detail = format!("{prefix}: {message}");
        self.phase = CodexHandshakePhase::Failed;
        self.handshake_error = Some((detail.clone(), err_kind.clone()));
        self.pending_controls.clear();
        if err_kind == TurnErrorKind::Auth {
            self.auth_blocked = true;
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::AuthRequired {
                    message,
                    auth_methods: Vec::new(),
                    terminal_cmd: self.cfg.auth_hint.clone(),
                },
            });
        }
        Self::emit_notice(None, "error", detail.clone(), out);
        let stop_reason = if err_kind == TurnErrorKind::Auth {
            "auth_required"
        } else {
            "error"
        };
        while self.pending_prompts.pop_front().is_some() {
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::TurnEnd {
                    stop_reason: stop_reason.into(),
                    error: Some(detail.clone()),
                    error_kind: Some(err_kind.clone()),
                    usage: None,
                },
            });
            out.push(DriverAction::Turn(TurnSignal::Ended {
                stop_reason: stop_reason.into(),
            }));
        }
        out.push(DriverAction::CloseStdin);
    }

    fn flush_pending_prompt(&mut self, out: &mut Vec<DriverAction>) {
        if self.phase != CodexHandshakePhase::Ready
            || self.auth_blocked
            || self.is_compact_in_flight()
            || self.turn_active
            || self.turn_start_rpc_id.is_some()
        {
            return;
        }
        let Some(thread_id) = self.thread_id.clone() else {
            return;
        };
        let Some((text, attachments)) = self.pending_prompts.front() else {
            return;
        };
        let text = text.clone();
        let attachments = attachments.clone();

        let mut input = Vec::new();
        if !text.is_empty() || attachments.is_empty() {
            input.push(json!({ "type": "text", "text": text }));
        }
        let mut kept_attachments = Vec::new();
        for blob in &attachments {
            if !is_valid_sha256_hex(&blob.sha256) {
                Self::emit_notice(
                    None,
                    "warning",
                    format!(
                        "omitted image attachment with invalid blob digest \"{}\"",
                        blob.sha256
                    ),
                    out,
                );
                continue;
            }
            if let Some(dir) = self.ctx.blobs_dir.as_deref() {
                let path = dir.join(&blob.sha256);
                input.push(json!({
                    "type": "localImage",
                    "path": path.to_string_lossy(),
                }));
                kept_attachments.push(blob.clone());
            } else {
                Self::emit_notice(
                    None,
                    "warning",
                    "omitted image attachment: session blobs directory is unavailable for localImage path",
                    out,
                );
            }
        }
        if input.is_empty() {
            // Avoid sending an empty input array when only unresolvable images were attached.
            self.pending_prompts.pop_front();
            return;
        }

        let mut params = json!({
            "threadId": thread_id,
            "input": input,
        });
        if let Some(m) = self.model.as_deref() {
            params["model"] = Value::String(m.to_string());
        }
        if let Some(e) = self.effort.as_deref() {
            params["effort"] = Value::String(e.to_string());
        }
        if let Some(pol) = self.approval_policy.as_deref() {
            params["approvalPolicy"] = Value::String(pol.to_string());
        }
        if let Some(sb) = self
            .sandbox_policy
            .as_deref()
            .and_then(encode_turn_sandbox_policy)
        {
            params["sandboxPolicy"] = sb;
        }

        if let Some(rpc_id) = self.send_rpc(
            "turn/start",
            params,
            PendingRpc::TurnStart,
            self.cfg.handshake_timeout_ms,
            false,
            out,
        ) {
            self.pending_prompts.pop_front();
            self.turn_start_rpc_id = Some(rpc_id);
            self.turn_active = true;
            self.turn_started_emitted = true;
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::User {
                    text,
                    attachments: kept_attachments,
                },
            });
            out.push(DriverAction::Turn(TurnSignal::Started));
        } else {
            Self::emit_notice(
                None,
                "warning",
                "Codex turn/start deferred: in-flight RPC table is full",
                out,
            );
        }
    }

    fn finish_turn_state(&mut self, out: &mut Vec<DriverAction>) {
        self.turn_active = false;
        self.turn_start_rpc_id = None;
        self.turn_started_emitted = false;
        self.pending_interrupt = false;
        self.interrupt_in_flight = false;
        self.active_turn_id = None;
        self.streamed_message_ids.clear();
        self.emitted_turn_diff_id = None;
        self.cancel_pending_requests(out);
    }

    fn cancel_pending_requests(&mut self, out: &mut Vec<DriverAction>) {
        let elicitations: Vec<(String, PendingElicitation)> =
            self.pending_elicitations.drain().collect();
        for (request_id, pending) in elicitations {
            match pending {
                PendingElicitation::ToolUserInput { rpc_id, .. } => {
                    Self::send_reply(rpc_id, json!({ "answers": {} }), out);
                }
                PendingElicitation::McpElicitation { rpc_id } => {
                    Self::send_reply(rpc_id, json!({ "action": "cancel" }), out);
                }
            }
            Self::emit_notice(
                None,
                "internal",
                format!("elicitation_resolved:{request_id}"),
                out,
            );
        }

        let permissions: Vec<(String, PendingPermission)> =
            self.pending_permissions.drain().collect();
        for (request_id, pending) in permissions {
            let reply = encode_permission_reply(&pending.kind, "cancel");
            Self::send_reply(pending.rpc_id, reply, out);
            out.push(DriverAction::EmitFeed {
                scope_id: pending.scope_id,
                event: CanonicalEvent::PermissionResolved {
                    request_id,
                    outcome: "cancelled".into(),
                },
            });
        }
    }

    fn apply_model_update(&mut self, value: &str, out: &mut Vec<DriverAction>) {
        let trimmed = value.trim();
        if !AgentKind::Codex.accepts_model(trimmed) {
            Self::emit_notice(
                None,
                "warning",
                format!("rejected unsupported Codex model \"{trimmed}\""),
                out,
            );
            return;
        }
        self.model = (!trimmed.is_empty()).then(|| trimmed.to_string());
        out.push(DriverAction::EmitFeed {
            scope_id: None,
            event: CanonicalEvent::ConfigUpdate {
                config_options: self.current_config_options(),
            },
        });
    }

    fn apply_effort_update(&mut self, value: &str, out: &mut Vec<DriverAction>) {
        let trimmed = value.trim();
        if !is_allowed_codex_effort(trimmed) || !AgentKind::Codex.accepts_effort(trimmed) {
            Self::emit_notice(
                None,
                "warning",
                format!("rejected unsupported Codex reasoning effort \"{trimmed}\""),
                out,
            );
            return;
        }
        self.effort = (!trimmed.is_empty()).then(|| trimmed.to_string());
        out.push(DriverAction::EmitFeed {
            scope_id: None,
            event: CanonicalEvent::ConfigUpdate {
                config_options: self.current_config_options(),
            },
        });
    }

    fn apply_approval_policy_update(&mut self, value: &str, out: &mut Vec<DriverAction>) {
        let trimmed = value.trim();
        if !is_allowed_approval_policy(trimmed) {
            Self::emit_notice(
                None,
                "warning",
                format!("rejected unsupported Codex approvalPolicy \"{trimmed}\""),
                out,
            );
            return;
        }
        self.approval_policy = Some(trimmed.to_string());
        out.push(DriverAction::EmitFeed {
            scope_id: None,
            event: CanonicalEvent::ConfigUpdate {
                config_options: self.current_config_options(),
            },
        });
    }

    fn dispatch_control(&mut self, control: SessionControl, out: &mut Vec<DriverAction>) {
        match control {
            SessionControl::Interrupt => {
                // Always clear queued prompts (including pre-Ready cancels) and withdraw pending
                // approval/elicitation cards.
                self.pending_prompts.clear();
                self.cancel_pending_requests(out);
                if self.turn_active {
                    self.pending_interrupt = true;
                    self.send_turn_interrupt_if_possible(out);
                }
            }
            SessionControl::Initialize => {
                if self.phase == CodexHandshakePhase::Ready {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::ConfigUpdate {
                            config_options: self.current_config_options(),
                        },
                    });
                }
            }
            SessionControl::SetModel { model } => {
                self.apply_model_update(&model, out);
            }
            SessionControl::SetEffort { effort } => {
                self.apply_effort_update(&effort, out);
            }
            SessionControl::SetPermissionMode { mode } => {
                self.apply_approval_policy_update(&mode, out);
            }
            SessionControl::SetConfigOption { config_id, value } => {
                let s = match value {
                    Value::String(s) => s,
                    Value::Null => String::new(),
                    _ => {
                        Self::emit_notice(
                            None,
                            "warning",
                            format!(
                                "rejected non-string value for Codex config option \"{config_id}\""
                            ),
                            out,
                        );
                        return;
                    }
                };
                match config_id.as_str() {
                    "model" => self.apply_model_update(&s, out),
                    "effort" | "thought_level" | "reasoningEffort" | "model_reasoning_effort" => {
                        self.apply_effort_update(&s, out);
                    }
                    "approvalPolicy" | "approval_policy" | "mode" => {
                        self.apply_approval_policy_update(&s, out);
                    }
                    _ => {
                        Self::emit_notice(
                            None,
                            "warning",
                            format!("rejected unsupported Codex config option \"{config_id}\""),
                            out,
                        );
                    }
                }
            }
            SessionControl::Steer { text } => {
                let (Some(tid), Some(turn_id)) =
                    (self.thread_id.clone(), self.active_turn_id.clone())
                else {
                    Self::emit_notice(
                        None,
                        "warning",
                        "cannot steer Codex turn without an active turnId",
                        out,
                    );
                    return;
                };
                let params = json!({
                    "threadId": tid,
                    "expectedTurnId": turn_id,
                    "input": [{ "type": "text", "text": text }],
                });
                if self
                    .send_rpc(
                        "turn/steer",
                        params,
                        PendingRpc::TurnSteer,
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    )
                    .is_none()
                {
                    Self::emit_notice(
                        None,
                        "warning",
                        "Codex turn/steer dropped: in-flight RPC table is full",
                        out,
                    );
                }
            }
            SessionControl::Compact => {
                if self.is_compact_in_flight() {
                    return;
                }
                let Some(tid) = self.thread_id.clone() else {
                    Self::emit_notice(
                        None,
                        "warning",
                        "cannot compact Codex thread before thread is ready",
                        out,
                    );
                    return;
                };
                if self
                    .send_rpc(
                        "thread/compact/start",
                        json!({ "threadId": tid }),
                        PendingRpc::ThreadCompact,
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    )
                    .is_some()
                {
                    self.compact_state = CompactState::AwaitingAck {
                        had_prior_turn: self.turn_active || self.turn_start_rpc_id.is_some(),
                        compact_turn_started: false,
                        compact_turn_id: None,
                    };
                } else {
                    Self::emit_notice(
                        None,
                        "warning",
                        "Codex thread/compact/start dropped: in-flight RPC table is full",
                        out,
                    );
                }
            }
            SessionControl::ElicitationReply {
                request_id,
                action,
                content,
            } => {
                let Some(pending) = self.pending_elicitations.remove(&request_id) else {
                    return;
                };
                let safe_action = match action.as_str() {
                    "accept" | "decline" | "cancel" => action.as_str(),
                    other => {
                        Self::emit_notice(
                            None,
                            "warning",
                            format!("invalid elicitation action \"{other}\"; cancelling"),
                            out,
                        );
                        "cancel"
                    }
                };
                match pending {
                    PendingElicitation::McpElicitation { rpc_id } => {
                        let mut res = json!({ "action": safe_action });
                        if let Some(c) = content {
                            res["content"] = c;
                        }
                        Self::send_reply(rpc_id, res, out);
                    }
                    PendingElicitation::ToolUserInput {
                        rpc_id,
                        question_ids,
                    } => {
                        let reply = if safe_action == "accept" {
                            encode_user_input_answers(&question_ids, content.as_ref())
                        } else {
                            json!({ "answers": {} })
                        };
                        Self::send_reply(rpc_id, reply, out);
                    }
                }
                Self::emit_notice(
                    None,
                    "internal",
                    format!("elicitation_resolved:{request_id}"),
                    out,
                );
            }
            _ => {}
        }
    }

    fn extract_scope_id(&self, params: &Value) -> Option<String> {
        if let Some(s) = params
            .get("scopeId")
            .or_else(|| params.get("scope_id"))
            .or_else(|| params.get("subagentId"))
            .or_else(|| params.get("subagent_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
        let param_tid = params
            .get("threadId")
            .or_else(|| params.get("thread").and_then(|t| t.get("id")))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if let (Some(pt), Some(root)) = (param_tid, self.thread_id.as_deref()) {
            if !root.is_empty() && pt != root {
                return Some(pt.to_string());
            }
        }
        None
    }

    fn handle_notification(&mut self, msg: Value, out: &mut Vec<DriverAction>) {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").unwrap_or(&Value::Null);
        let scope_id = self.extract_scope_id(params);

        match method {
            "turn/started" => {
                if let Some(sub) = scope_id {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::SubagentScope {
                            subagent_id: sub,
                            state: "running".into(),
                            summary: None,
                        },
                    });
                    return;
                }
                let tid = extract_turn_id(params);
                if tid
                    .as_deref()
                    .is_some_and(|id| self.abandoned_turn_ids.iter().any(|old| old == id))
                {
                    return;
                }
                if !self.turn_active && self.turn_start_rpc_id.is_none() {
                    match &mut self.compact_state {
                        CompactState::AwaitingAck {
                            had_prior_turn,
                            compact_turn_started,
                            compact_turn_id,
                        }
                        | CompactState::Running {
                            had_prior_turn,
                            compact_turn_started,
                            compact_turn_id,
                            ..
                        } if !*had_prior_turn => {
                            *compact_turn_started = true;
                            *compact_turn_id = tid.clone();
                        }
                        _ => {}
                    }
                }
                if let Some(tid) = tid {
                    if self.turn_start_rpc_id.is_some() || !self.is_compact_in_flight() {
                        self.expect_late_compact_completion = false;
                    }
                    self.active_turn_id = Some(tid);
                }
                if !self.turn_started_emitted {
                    self.turn_active = true;
                    self.turn_started_emitted = true;
                    out.push(DriverAction::Turn(TurnSignal::Started));
                }
                if self.pending_interrupt {
                    self.send_turn_interrupt_if_possible(out);
                }
            }
            "turn/completed" => {
                let turn_obj = params.get("turn").unwrap_or(params);
                let status = turn_obj
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                if let Some(sub) = scope_id {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::SubagentScope {
                            subagent_id: sub,
                            state: status.to_string(),
                            summary: None,
                        },
                    });
                    return;
                }
                let completed_turn_id = extract_turn_id(params);
                if let Some(ref cid) = completed_turn_id {
                    if let Some(pos) = self.abandoned_turn_ids.iter().position(|old| old == cid) {
                        self.abandoned_turn_ids.remove(pos);
                        return;
                    }
                    if let Some(ref active) = self.active_turn_id {
                        if active != cid {
                            return;
                        }
                    } else if self.expect_late_compact_completion
                        && self.turn_start_rpc_id.is_some()
                    {
                        self.expect_late_compact_completion = false;
                        return;
                    }
                } else if self.abandoned_anonymous_turns > 0 {
                    self.abandoned_anonymous_turns -= 1;
                    return;
                } else if self.expect_late_compact_completion && self.turn_start_rpc_id.is_some() {
                    self.expect_late_compact_completion = false;
                    return;
                }
                let usage = turn_obj
                    .get("tokenUsage")
                    .or_else(|| params.get("tokenUsage"))
                    .and_then(parse_codex_token_usage);
                let err_obj = turn_obj.get("error").or_else(|| params.get("error"));
                let (stop_reason, error, error_kind) = match status {
                    "failed" => {
                        let msg = err_obj
                            .and_then(|e| {
                                e.get("message")
                                    .and_then(Value::as_str)
                                    .or_else(|| e.as_str())
                            })
                            .unwrap_or("turn failed")
                            .to_string();
                        let code = err_obj.and_then(|e| e.get("code")).and_then(Value::as_i64);
                        let kind = classify_codex_error(
                            err_obj.unwrap_or(&Value::Null),
                            code,
                            &msg,
                            Some("error"),
                        );
                        let stop = if kind == TurnErrorKind::Auth {
                            "auth_required"
                        } else {
                            "error"
                        };
                        (stop.to_string(), Some(msg), Some(kind))
                    }
                    "interrupted" | "cancelled" | "canceled" => (
                        "cancelled".to_string(),
                        None,
                        Some(TurnErrorKind::Cancelled),
                    ),
                    _ => ("end_turn".to_string(), None, None),
                };

                let clear_compact = match &mut self.compact_state {
                    CompactState::Idle => false,
                    CompactState::AwaitingAck {
                        had_prior_turn,
                        compact_turn_started,
                        compact_turn_id,
                    }
                    | CompactState::Running {
                        had_prior_turn,
                        compact_turn_started,
                        compact_turn_id,
                        ..
                    } => {
                        let matches_compact_id = compact_turn_id.is_some()
                            && completed_turn_id.is_some()
                            && *compact_turn_id == completed_turn_id;
                        if *compact_turn_started || matches_compact_id || !*had_prior_turn {
                            true
                        } else {
                            *had_prior_turn = false;
                            false
                        }
                    }
                };
                if clear_compact {
                    self.compact_state = CompactState::Idle;
                }
                self.finish_turn_state(out);
                if error_kind.as_ref() == Some(&TurnErrorKind::Auth) {
                    self.auth_blocked = true;
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::AuthRequired {
                            message: error
                                .clone()
                                .unwrap_or_else(|| "authentication required".into()),
                            auth_methods: Vec::new(),
                            terminal_cmd: self.cfg.auth_hint.clone(),
                        },
                    });
                }
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::TurnEnd {
                        stop_reason: stop_reason.clone(),
                        error,
                        error_kind: error_kind.clone(),
                        usage,
                    },
                });
                out.push(DriverAction::Turn(TurnSignal::Ended { stop_reason }));
                if error_kind.as_ref() != Some(&TurnErrorKind::Auth) {
                    self.flush_pending_prompt(out);
                }
            }
            "item/agentMessage/delta" => {
                let text = params
                    .get("delta")
                    .or_else(|| params.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if text.is_empty() {
                    return;
                }
                let message_id = params
                    .get("itemId")
                    .or_else(|| params.get("messageId"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(ref mid) = message_id {
                    if self.streamed_message_ids.len() < MAX_STREAMED_MESSAGE_IDS {
                        self.streamed_message_ids.insert(mid.clone());
                    }
                }
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::TextDelta {
                        text: text.to_string(),
                        message_id,
                    },
                });
            }
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
                let text = params
                    .get("delta")
                    .or_else(|| params.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if text.is_empty() {
                    return;
                }
                let message_id = params
                    .get("itemId")
                    .or_else(|| params.get("messageId"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::ThoughtDelta {
                        text: text.to_string(),
                        message_id,
                    },
                });
            }
            "item/started" => {
                let item = params.get("item").unwrap_or(params);
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(
                    item_type,
                    "agentMessage"
                        | "reasoning"
                        | "userMessage"
                        | "contextCompaction"
                        | "context_compaction"
                ) {
                    return;
                }
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let (title, kind, input, locations, patch_opt) = match item_type {
                    "commandExecution" => {
                        let cmd = item
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("command")
                            .to_string();
                        (
                            cmd.clone(),
                            "execute".to_string(),
                            json!({ "command": cmd }),
                            Vec::new(),
                            None,
                        )
                    }
                    "fileChange" => {
                        let (locs, patch) = extract_file_changes(item);
                        let title = if locs.len() == 1 {
                            format!("Edit {}", locs[0])
                        } else {
                            "File changes".to_string()
                        };
                        (
                            title,
                            "edit".to_string(),
                            json!({ "paths": locs }),
                            locs,
                            patch,
                        )
                    }
                    "mcpToolCall" => {
                        let server = item.get("server").and_then(Value::as_str).unwrap_or("");
                        let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
                        let title = if server.is_empty() {
                            tool.to_string()
                        } else {
                            format!("{server}:{tool}")
                        };
                        let input = item.get("arguments").cloned().unwrap_or(Value::Null);
                        (title, "other".to_string(), input, Vec::new(), None)
                    }
                    "webSearch" => {
                        let q = item
                            .get("query")
                            .and_then(Value::as_str)
                            .unwrap_or("search");
                        (
                            format!("Search {q}"),
                            "search".to_string(),
                            json!({ "query": q }),
                            Vec::new(),
                            None,
                        )
                    }
                    other => (
                        other.to_string(),
                        "other".to_string(),
                        item.clone(),
                        Vec::new(),
                        None,
                    ),
                };
                let ev = CanonicalEvent::ToolCall {
                    id,
                    title,
                    kind,
                    input,
                    locations,
                    patch: None,
                    patch_blob: None,
                };
                if let Some(patch_text) = patch_opt {
                    self.maybe_spill_event(
                        scope_id,
                        SpillTarget::ToolCallPatch,
                        ev,
                        patch_text,
                        out,
                    );
                } else {
                    out.push(DriverAction::EmitFeed {
                        scope_id,
                        event: ev,
                    });
                }
            }
            "item/completed" => {
                let item = params.get("item").unwrap_or(params);
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                match item_type {
                    "agentMessage" => {
                        if !id.is_empty() && self.streamed_message_ids.remove(&id) {
                            return;
                        }
                        if let Some(text) = item
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            out.push(DriverAction::EmitFeed {
                                scope_id,
                                event: CanonicalEvent::TextDelta {
                                    text: text.to_string(),
                                    message_id: (!id.is_empty()).then_some(id),
                                },
                            });
                        }
                    }
                    "reasoning" | "userMessage" => {}
                    "contextCompaction" | "context_compaction" => {
                        let before_tokens = item
                            .get("beforeTokens")
                            .or_else(|| item.get("before_tokens"))
                            .or_else(|| params.get("beforeTokens"))
                            .or_else(|| params.get("before_tokens"))
                            .and_then(Value::as_u64);
                        let after_tokens = item
                            .get("afterTokens")
                            .or_else(|| item.get("after_tokens"))
                            .or_else(|| params.get("afterTokens"))
                            .or_else(|| params.get("after_tokens"))
                            .and_then(Value::as_u64);
                        let summary = item
                            .get("summary")
                            .or_else(|| params.get("summary"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let is_root = scope_id.is_none();
                        out.push(DriverAction::EmitFeed {
                            scope_id,
                            event: CanonicalEvent::Compaction {
                                before_tokens,
                                after_tokens,
                                summary,
                            },
                        });
                        if is_root {
                            let in_compact_turn = self.turn_active
                                && self.turn_start_rpc_id.is_none()
                                && matches!(
                                    self.compact_state,
                                    CompactState::AwaitingAck {
                                        compact_turn_started: true,
                                        ..
                                    } | CompactState::Running {
                                        compact_turn_started: true,
                                        ..
                                    }
                                );
                            if !in_compact_turn {
                                self.compact_state = CompactState::Idle;
                                self.flush_pending_prompt(out);
                            }
                        }
                    }
                    "commandExecution" => {
                        let status = item
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("completed")
                            .to_string();
                        let exit_code = item.get("exitCode").and_then(Value::as_i64);
                        let is_error = status == "failed" || exit_code.is_some_and(|c| c != 0);
                        let output_opt = item
                            .get("aggregatedOutput")
                            .or_else(|| item.get("output"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let ev = CanonicalEvent::ToolUpdate {
                            id,
                            status: Some(status),
                            output: None,
                            output_blob: None,
                            is_error,
                            patch: None,
                            patch_blob: None,
                        };
                        if let Some(output_text) = output_opt {
                            self.maybe_spill_event(
                                scope_id,
                                SpillTarget::ToolUpdateOutput,
                                ev,
                                output_text,
                                out,
                            );
                        } else {
                            out.push(DriverAction::EmitFeed {
                                scope_id,
                                event: ev,
                            });
                        }
                    }
                    "fileChange" => {
                        let status = item
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("completed")
                            .to_string();
                        let is_error = status == "failed" || status == "declined";
                        let (_, patch_opt) = extract_file_changes(item);
                        let ev = CanonicalEvent::ToolUpdate {
                            id,
                            status: Some(status),
                            output: None,
                            output_blob: None,
                            is_error,
                            patch: None,
                            patch_blob: None,
                        };
                        if let Some(patch_text) = patch_opt {
                            self.maybe_spill_event(
                                scope_id,
                                SpillTarget::ToolUpdatePatch,
                                ev,
                                patch_text,
                                out,
                            );
                        } else {
                            out.push(DriverAction::EmitFeed {
                                scope_id,
                                event: ev,
                            });
                        }
                    }
                    "mcpToolCall" => {
                        let status = item
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("completed")
                            .to_string();
                        let has_err = item.get("error").is_some_and(|v| !v.is_null());
                        let is_error = status == "failed" || has_err;
                        let output_opt = if has_err {
                            item.get("error").map(|e| e.to_string())
                        } else {
                            item.get("result")
                                .filter(|v| !v.is_null())
                                .map(stringify_value)
                        };
                        let ev = CanonicalEvent::ToolUpdate {
                            id,
                            status: Some(status),
                            output: None,
                            output_blob: None,
                            is_error,
                            patch: None,
                            patch_blob: None,
                        };
                        if let Some(output_text) = output_opt {
                            self.maybe_spill_event(
                                scope_id,
                                SpillTarget::ToolUpdateOutput,
                                ev,
                                output_text,
                                out,
                            );
                        } else {
                            out.push(DriverAction::EmitFeed {
                                scope_id,
                                event: ev,
                            });
                        }
                    }
                    _ => {
                        let status = item
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("completed")
                            .to_string();
                        let is_error = status == "failed";
                        out.push(DriverAction::EmitFeed {
                            scope_id,
                            event: CanonicalEvent::ToolUpdate {
                                id,
                                status: Some(status),
                                output: None,
                                output_blob: None,
                                is_error,
                                patch: None,
                                patch_blob: None,
                            },
                        });
                    }
                }
            }
            "item/commandExecution/outputDelta" | "item/commandExecution/terminalInteraction" => {
                let id = params
                    .get("itemId")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let delta = params
                    .get("delta")
                    .or_else(|| params.get("stdin"))
                    .or_else(|| params.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let ev = CanonicalEvent::ToolUpdate {
                    id,
                    status: Some("in_progress".into()),
                    output: None,
                    output_blob: None,
                    is_error: false,
                    patch: None,
                    patch_blob: None,
                };
                if !delta.is_empty() {
                    self.maybe_spill_event(scope_id, SpillTarget::ToolUpdateOutput, ev, delta, out);
                } else {
                    out.push(DriverAction::EmitFeed {
                        scope_id,
                        event: ev,
                    });
                }
            }
            "item/fileChange/outputDelta" => {
                let id = params
                    .get("itemId")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let delta = params
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if delta.is_empty() {
                    return;
                }
                let ev = CanonicalEvent::ToolUpdate {
                    id,
                    status: Some("in_progress".into()),
                    output: None,
                    output_blob: None,
                    is_error: false,
                    patch: None,
                    patch_blob: None,
                };
                self.maybe_spill_event(scope_id, SpillTarget::ToolUpdateOutput, ev, delta, out);
            }
            "item/fileChange/patchUpdated" => {
                let id = params
                    .get("itemId")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let (_, patch_opt) = extract_file_changes(params);
                let Some(patch_text) = patch_opt else {
                    return;
                };
                let ev = CanonicalEvent::ToolUpdate {
                    id,
                    status: Some("in_progress".into()),
                    output: None,
                    output_blob: None,
                    is_error: false,
                    patch: None,
                    patch_blob: None,
                };
                self.maybe_spill_event(scope_id, SpillTarget::ToolUpdatePatch, ev, patch_text, out);
            }
            "item/mcpToolCall/progress" => {
                let id = params
                    .get("itemId")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let ev = CanonicalEvent::ToolUpdate {
                    id,
                    status: Some("in_progress".into()),
                    output: (!message.is_empty()).then_some(message),
                    output_blob: None,
                    is_error: false,
                    patch: None,
                    patch_blob: None,
                };
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: ev,
                });
            }
            "turn/diff/updated" => {
                let diff_text = params
                    .get("diff")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if diff_text.is_empty() {
                    return;
                }
                let tid = params
                    .get("turnId")
                    .and_then(Value::as_str)
                    .or(self.active_turn_id.as_deref())
                    .unwrap_or("current");
                let card_id = format!("turn-diff:{tid}");
                if self.emitted_turn_diff_id.as_deref() == Some(card_id.as_str()) {
                    let ev = CanonicalEvent::ToolUpdate {
                        id: card_id,
                        status: Some("updated".into()),
                        output: None,
                        output_blob: None,
                        is_error: false,
                        patch: None,
                        patch_blob: None,
                    };
                    self.maybe_spill_event(
                        scope_id,
                        SpillTarget::ToolUpdatePatch,
                        ev,
                        diff_text,
                        out,
                    );
                } else {
                    self.emitted_turn_diff_id = Some(card_id.clone());
                    let ev = CanonicalEvent::ToolCall {
                        id: card_id,
                        title: "Turn diff".into(),
                        kind: "edit".into(),
                        input: json!({ "turnId": tid }),
                        locations: Vec::new(),
                        patch: None,
                        patch_blob: None,
                    };
                    self.maybe_spill_event(
                        scope_id,
                        SpillTarget::ToolCallPatch,
                        ev,
                        diff_text,
                        out,
                    );
                }
            }
            "turn/plan/updated" => {
                let entries = params
                    .get("plan")
                    .or_else(|| params.get("entries"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|e| {
                                let content = e
                                    .get("step")
                                    .or_else(|| e.get("content"))
                                    .and_then(Value::as_str)?
                                    .to_string();
                                let raw_status =
                                    e.get("status").and_then(Value::as_str).unwrap_or("pending");
                                let status = match raw_status {
                                    "inProgress" => "in_progress",
                                    other => other,
                                }
                                .to_string();
                                Some(PlanEntry {
                                    content,
                                    status,
                                    priority: e
                                        .get("priority")
                                        .and_then(Value::as_str)
                                        .map(str::to_string),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::Plan { entries },
                });
            }
            "thread/tokenUsage/updated" => {
                if let Some(usage) = params
                    .get("tokenUsage")
                    .or_else(|| params.get("usage"))
                    .or(Some(params))
                    .and_then(parse_codex_token_usage)
                {
                    out.push(DriverAction::EmitFeed {
                        scope_id,
                        event: CanonicalEvent::Usage(usage),
                    });
                }
            }
            "thread/compacted" => {
                let is_root = scope_id.is_none();
                let before_tokens = params
                    .get("beforeTokens")
                    .or_else(|| params.get("before_tokens"))
                    .and_then(Value::as_u64);
                let after_tokens = params
                    .get("afterTokens")
                    .or_else(|| params.get("after_tokens"))
                    .and_then(Value::as_u64);
                let summary = params
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::Compaction {
                        before_tokens,
                        after_tokens,
                        summary,
                    },
                });
                if is_root {
                    self.compact_state = CompactState::Idle;
                    self.flush_pending_prompt(out);
                }
            }
            "serverRequest/resolved" => {
                let Some(rid_val) = params.get("requestId").or_else(|| params.get("id")) else {
                    return;
                };
                let request_id = rpc_id_to_string(rid_val);
                if let Some(pending) = self.pending_permissions.remove(&request_id) {
                    let outcome = params
                        .get("outcome")
                        .or_else(|| params.get("decision"))
                        .and_then(Value::as_str)
                        .unwrap_or("resolved")
                        .to_string();
                    out.push(DriverAction::EmitFeed {
                        scope_id: pending.scope_id.or(scope_id),
                        event: CanonicalEvent::PermissionResolved {
                            request_id,
                            outcome,
                        },
                    });
                } else if self.pending_elicitations.remove(&request_id).is_some() {
                    Self::emit_notice(
                        scope_id,
                        "internal",
                        format!("elicitation_resolved:{request_id}"),
                        out,
                    );
                }
            }
            other => {
                let raw = RawValue::from_string(params.to_string())
                    .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("static json"));
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::Ext {
                        namespace: "codex".into(),
                        kind: other.to_string(),
                        payload: raw,
                    },
                });
            }
        }
    }

    fn handle_server_request(&mut self, msg: Value, out: &mut Vec<DriverAction>) {
        let rpc_id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").unwrap_or(&Value::Null);
        let request_id = rpc_id_to_string(&rpc_id);
        let scope_id = self.extract_scope_id(params);

        match method {
            "item/commandExecution/requestApproval" => {
                let tool_call_id = params
                    .get("itemId")
                    .or_else(|| params.get("approvalId"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let (input, title) = build_command_approval_input(params);
                self.pending_permissions.insert(
                    request_id.clone(),
                    PendingPermission {
                        rpc_id,
                        kind: PendingPermissionKind::CommandExecution,
                        scope_id: scope_id.clone(),
                    },
                );
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::PermissionRequest {
                        request_id,
                        tool_call_id,
                        title,
                        kind: "execute".into(),
                        input,
                        patch: None,
                        patch_blob: None,
                        options: codex_approval_options(),
                    },
                });
            }
            "item/fileChange/requestApproval" => {
                let tool_call_id = params
                    .get("itemId")
                    .or_else(|| params.get("approvalId"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let base_reason = params
                    .get("reason")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("File change approval");
                let title = match params
                    .get("grantRoot")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    Some(root) => format!("{base_reason} [grantRoot: {root}]"),
                    None => base_reason.to_string(),
                };
                let (_, patch_opt) = extract_file_changes(params);
                let input = params
                    .get("grantRoot")
                    .map(|r| json!({ "grantRoot": r }))
                    .unwrap_or_else(|| json!({}));
                self.pending_permissions.insert(
                    request_id.clone(),
                    PendingPermission {
                        rpc_id,
                        kind: PendingPermissionKind::FileChange,
                        scope_id: scope_id.clone(),
                    },
                );
                let ev = CanonicalEvent::PermissionRequest {
                    request_id,
                    tool_call_id,
                    title,
                    kind: "edit".into(),
                    input,
                    patch: None,
                    patch_blob: None,
                    options: codex_approval_options(),
                };
                if let Some(patch_text) = patch_opt {
                    self.maybe_spill_event(
                        scope_id,
                        SpillTarget::PermissionPatch,
                        ev,
                        patch_text,
                        out,
                    );
                } else {
                    out.push(DriverAction::EmitFeed {
                        scope_id,
                        event: ev,
                    });
                }
            }
            "item/permissions/requestApproval" => {
                let tool_call_id = params
                    .get("itemId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let requested = params
                    .get("permissions")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let base_title = params
                    .get("reason")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Additional permissions requested");
                let mut title = base_title.to_string();
                let mut details = Vec::new();
                if let Some(scope) = params
                    .get("scope")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    details.push(format!("scope: {scope}"));
                }
                if let Some(summary) = summarize_permissions(&requested) {
                    details.push(summary);
                }
                if !details.is_empty() {
                    title = format!("{title} [{}]", details.join("; "));
                }
                self.pending_permissions.insert(
                    request_id.clone(),
                    PendingPermission {
                        rpc_id,
                        kind: PendingPermissionKind::Permissions {
                            requested: requested.clone(),
                        },
                        scope_id: scope_id.clone(),
                    },
                );
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::PermissionRequest {
                        request_id,
                        tool_call_id,
                        title,
                        kind: "permissions".into(),
                        input: json!({ "permissions": requested }),
                        patch: None,
                        patch_blob: None,
                        options: codex_approval_options(),
                    },
                });
            }
            "item/tool/requestUserInput" => {
                let questions = params
                    .get("questions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut question_ids = Vec::new();
                let mut properties = serde_json::Map::new();
                let mut required = Vec::new();
                let mut message_parts = Vec::new();

                for q in &questions {
                    let Some(qid) = q.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    question_ids.push(qid.to_string());
                    let desc = q
                        .get("question")
                        .or_else(|| q.get("header"))
                        .and_then(Value::as_str)
                        .unwrap_or(qid);
                    message_parts.push(desc.to_string());
                    let mut prop = json!({ "type": "string", "description": desc });
                    if let Some(opts) = q.get("options").and_then(Value::as_array) {
                        let vals: Vec<Value> = opts
                            .iter()
                            .filter_map(|o| {
                                o.get("label")
                                    .and_then(Value::as_str)
                                    .or_else(|| o.as_str())
                                    .map(|s| Value::String(s.to_string()))
                            })
                            .collect();
                        if !vals.is_empty() {
                            prop["enum"] = Value::Array(vals);
                        }
                    }
                    properties.insert(qid.to_string(), prop);
                    required.push(Value::String(qid.to_string()));
                }

                let message = if message_parts.is_empty() {
                    params
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Input requested")
                        .to_string()
                } else {
                    message_parts.join("\n")
                };
                let schema = json!({
                    "type": "object",
                    "properties": properties,
                    "required": required,
                });
                self.pending_elicitations.insert(
                    request_id.clone(),
                    PendingElicitation::ToolUserInput {
                        rpc_id,
                        question_ids,
                    },
                );
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::ElicitationRequest {
                        request_id,
                        message,
                        schema,
                    },
                });
            }
            "mcpServer/elicitation/request" => {
                let server_name = params
                    .get("serverName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let mode = params.get("mode").and_then(Value::as_str);
                let url = params
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let raw_msg = params
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let has_user_verification = params
                    .get("_meta")
                    .and_then(|m| m.get("openai/userVerification"))
                    .is_some();
                let base_msg = raw_msg.unwrap_or(if has_user_verification || mode == Some("url") {
                    "User verification requested"
                } else {
                    "MCP elicitation requested"
                });
                let mut message = match server_name {
                    Some(srv) => format!("[{srv}] {base_msg}"),
                    None => base_msg.to_string(),
                };
                if let Some(u) = url {
                    message = format!("{message} (url: {u})");
                }
                let schema = params
                    .get("requestedSchema")
                    .or_else(|| params.get("schema"))
                    .cloned()
                    .unwrap_or(Value::Null);
                self.pending_elicitations.insert(
                    request_id.clone(),
                    PendingElicitation::McpElicitation { rpc_id },
                );
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::ElicitationRequest {
                        request_id,
                        message,
                        schema,
                    },
                });
            }
            _ => {
                Self::send_error_reply(rpc_id, -32601, "method not supported", out);
            }
        }
    }
}

impl SessionDriver for CodexAppServerDriver {
    fn on_start(&mut self, ctx: &StartContext, out: &mut Vec<DriverAction>) {
        self.reset_state();
        self.ctx = ctx.clone();
        self.now_ms = ctx.now_ms;
        self.approval_policy = Some(if ctx.bypass {
            "never".into()
        } else {
            "on-request".into()
        });
        self.sandbox_policy = Some(if ctx.bypass {
            "danger-full-access".into()
        } else if ctx.read_only_workdir {
            "read-only".into()
        } else {
            "workspace-write".into()
        });
        self.phase = CodexHandshakePhase::Initializing {
            started_ms: ctx.now_ms,
            timeout_ms: self.cfg.handshake_timeout_ms,
            timed_out: false,
        };
        let params = json!({
            "clientInfo": {
                "name": "protoagent",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {
                "experimentalApi": true,
            },
        });
        // `timeout_ms = 0`: `self.phase` tracks handshake timeout without dropping the RPC entry
        // so a late `initialize` response can still complete cleanly.
        self.send_rpc("initialize", params, PendingRpc::Initialize, 0, true, out);
    }

    fn on_stdout(&mut self, chunk: &[u8], out: &mut Vec<DriverAction>) {
        let mut events = Vec::new();
        self.splitter.push(chunk, &mut events);
        for ev in events {
            match ev {
                SplitEvent::Line(line) => self.handle_line(&line, out),
                SplitEvent::Error(err) => {
                    Self::emit_notice(None, "warning", err.to_string(), out);
                }
            }
        }
    }

    fn on_tick(&mut self, now_ms: u64, out: &mut Vec<DriverAction>) {
        self.now_ms = now_ms;
        match &mut self.phase {
            CodexHandshakePhase::Initializing {
                started_ms,
                timeout_ms,
                timed_out,
            } => {
                if !*timed_out
                    && *timeout_ms > 0
                    && now_ms.saturating_sub(*started_ms) >= *timeout_ms
                {
                    *timed_out = true;
                    Self::emit_notice(
                        None,
                        "error",
                        DriverError::HandshakeTimeout {
                            timeout_ms: *timeout_ms,
                        }
                        .to_string(),
                        out,
                    );
                }
            }
            CodexHandshakePhase::OpeningThread {
                started_ms,
                timeout_ms,
                timed_out,
            } => {
                if !*timed_out
                    && *timeout_ms > 0
                    && now_ms.saturating_sub(*started_ms) >= *timeout_ms
                {
                    *timed_out = true;
                    Self::emit_notice(
                        None,
                        "error",
                        format!("Codex thread open timed out after {timeout_ms} ms"),
                        out,
                    );
                }
            }
            CodexHandshakePhase::Uninitialized
            | CodexHandshakePhase::Ready
            | CodexHandshakePhase::Failed => {}
        }

        let expired = self.rpc.drain_expired(now_ms);
        let freed_slot = !expired.is_empty();
        for (id, pending) in expired {
            match pending {
                PendingRpc::TurnStart => {
                    if self.turn_start_rpc_id != Some(id) {
                        continue;
                    }
                    self.turn_start_rpc_id = None;
                    // Only fail if `turn/started` never confirmed the turn; an active turn may run
                    // far longer than `handshake_timeout_ms`.
                    if self.active_turn_id.is_none() {
                        self.finish_turn_state(out);
                        self.clear_compact_prior_turn();
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::TurnEnd {
                                stop_reason: "timeout".into(),
                                error: Some("Codex turn/start timed out".into()),
                                error_kind: Some(TurnErrorKind::ProtocolFatal),
                                usage: None,
                            },
                        });
                        out.push(DriverAction::Turn(TurnSignal::Ended {
                            stop_reason: "timeout".into(),
                        }));
                        self.flush_pending_prompt(out);
                    }
                }
                PendingRpc::TurnInterrupt => {
                    self.interrupt_in_flight = false;
                    Self::emit_notice(None, "warning", "Codex turn/interrupt timed out", out);
                }
                PendingRpc::ThreadCompact => {
                    self.compact_state = CompactState::Idle;
                    Self::emit_notice(None, "warning", "Codex thread/compact/start timed out", out);
                }
                PendingRpc::TurnSteer => {
                    Self::emit_notice(None, "warning", "Codex turn/steer timed out", out);
                }
                PendingRpc::Initialize
                | PendingRpc::ThreadStart
                | PendingRpc::ThreadResume
                | PendingRpc::ThreadFork => {}
            }
        }
        if freed_slot {
            self.retry_deferred_after_rpc_slot(out);
        }
        if let CompactState::Running {
            deadline_ms,
            compact_turn_started,
            compact_turn_id,
            ..
        } = self.compact_state.clone()
        {
            if now_ms >= deadline_ms {
                self.compact_state = CompactState::Idle;
                if compact_turn_started && self.turn_active && self.turn_start_rpc_id.is_none() {
                    let abandoned_id = compact_turn_id.or_else(|| self.active_turn_id.clone());
                    self.remember_abandoned_turn(abandoned_id);
                    self.finish_turn_state(out);
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: "compact_timeout".into(),
                    }));
                } else if let Some(tid) = compact_turn_id {
                    self.remember_abandoned_turn(Some(tid));
                } else {
                    self.expect_late_compact_completion = true;
                }
                Self::emit_notice(
                    None,
                    "warning",
                    format!(
                        "Codex thread compaction did not complete within {} ms; resuming queued prompts",
                        self.compact_completion_timeout_ms()
                    ),
                    out,
                );
                self.flush_pending_prompt(out);
            }
        }
    }

    fn on_command(&mut self, cmd: DriverCommand, out: &mut Vec<DriverAction>) {
        match cmd {
            DriverCommand::Prompt { text, images } => {
                if self.phase == CodexHandshakePhase::Failed {
                    let (detail, err_kind) = self.handshake_error.clone().unwrap_or_else(|| {
                        (
                            "Codex session handshake failed".into(),
                            TurnErrorKind::ProtocolFatal,
                        )
                    });
                    let stop_reason = if err_kind == TurnErrorKind::Auth {
                        "auth_required"
                    } else {
                        "error"
                    };
                    Self::emit_notice(
                        None,
                        "error",
                        format!("Codex session unavailable: {detail}"),
                        out,
                    );
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: stop_reason.into(),
                            error: Some(detail),
                            error_kind: Some(err_kind),
                            usage: None,
                        },
                    });
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: stop_reason.into(),
                    }));
                    return;
                }
                if self.pending_prompts.len() >= MAX_PENDING_PROMPTS {
                    Self::emit_notice(
                        None,
                        "warning",
                        DriverError::PromptQueueFull.to_string(),
                        out,
                    );
                    return;
                }
                self.pending_prompts.push_back((text, images));
                if self.phase == CodexHandshakePhase::Ready {
                    self.auth_blocked = false;
                }
                self.flush_pending_prompt(out);
            }
            DriverCommand::Permission {
                request_id,
                decision,
            } => {
                let Some(pending) = self.pending_permissions.remove(&request_id) else {
                    return;
                };
                let decision_str = match decision {
                    PermissionDecision::Allow { remember, .. } => {
                        if remember.is_some() {
                            "acceptForSession"
                        } else {
                            "accept"
                        }
                    }
                    PermissionDecision::Deny { interrupt, .. } => {
                        if interrupt {
                            "cancel"
                        } else {
                            "decline"
                        }
                    }
                    PermissionDecision::SelectOption { ref option_id } => {
                        match option_id.as_str() {
                            "accept" => "accept",
                            "acceptForSession" => "acceptForSession",
                            "decline" => "decline",
                            "cancel" => "cancel",
                            other => {
                                Self::emit_notice(
                                    pending.scope_id.clone(),
                                    "warning",
                                    format!("rejected unknown Codex permission option \"{other}\"; declining"),
                                    out,
                                );
                                "decline"
                            }
                        }
                    }
                };
                let reply = encode_permission_reply(&pending.kind, decision_str);
                Self::send_reply(pending.rpc_id, reply, out);
                let outcome = if decision_str == "cancel" {
                    "cancelled"
                } else {
                    decision_str
                };
                out.push(DriverAction::EmitFeed {
                    scope_id: pending.scope_id,
                    event: CanonicalEvent::PermissionResolved {
                        request_id,
                        outcome: outcome.into(),
                    },
                });
            }
            DriverCommand::Cancel => {
                self.dispatch_control(SessionControl::Interrupt, out);
            }
            DriverCommand::Control { control } => {
                if self.phase == CodexHandshakePhase::Failed
                    && !matches!(
                        control,
                        SessionControl::Interrupt | SessionControl::ElicitationReply { .. }
                    )
                {
                    Self::emit_notice(
                        None,
                        "warning",
                        format!(
                            "ignored Codex control \"{}\": session handshake failed",
                            control.label()
                        ),
                        out,
                    );
                    return;
                }
                if self.phase != CodexHandshakePhase::Ready
                    && !matches!(
                        control,
                        SessionControl::Interrupt | SessionControl::ElicitationReply { .. }
                    )
                {
                    if self.pending_controls.len() < MAX_INFLIGHT_RPC {
                        self.pending_controls.push_back(control);
                    } else {
                        Self::emit_notice(
                            None,
                            "warning",
                            format!(
                                "dropped pre-handshake Codex control \"{}\": queue full (cap {MAX_INFLIGHT_RPC})",
                                control.label()
                            ),
                            out,
                        );
                    }
                    return;
                }
                self.dispatch_control(control, out);
            }
        }
    }

    fn on_host_reply(&mut self, reply: HostReply, out: &mut Vec<DriverAction>) {
        match reply {
            HostReply::BlobPersisted { spill_id, blob } => {
                if let Some(mut pending) = self.pending_spills.remove(&spill_id) {
                    match (&mut pending.event, pending.target) {
                        (
                            CanonicalEvent::ToolUpdate { output_blob, .. },
                            SpillTarget::ToolUpdateOutput,
                        ) => {
                            *output_blob = Some(blob);
                        }
                        (
                            CanonicalEvent::ToolCall { patch_blob, .. },
                            SpillTarget::ToolCallPatch,
                        )
                        | (
                            CanonicalEvent::ToolUpdate { patch_blob, .. },
                            SpillTarget::ToolUpdatePatch,
                        )
                        | (
                            CanonicalEvent::PermissionRequest { patch_blob, .. },
                            SpillTarget::PermissionPatch,
                        ) => {
                            *patch_blob = Some(blob);
                        }
                        _ => {}
                    }
                    out.push(DriverAction::EmitFeed {
                        scope_id: pending.scope_id,
                        event: pending.event,
                    });
                }
            }
            HostReply::BlobFailed { spill_id, reason } => {
                if let Some(pending) = self.pending_spills.remove(&spill_id) {
                    out.push(DriverAction::EmitFeed {
                        scope_id: pending.scope_id.clone(),
                        event: pending.event,
                    });
                    Self::emit_notice(
                        pending.scope_id,
                        "warning",
                        format!("blob persistence failed: {reason}"),
                        out,
                    );
                }
            }
            HostReply::Fs { .. } | HostReply::Terminal { .. } => {}
        }
    }

    fn on_shutdown(&mut self, out: &mut Vec<DriverAction>) {
        self.pending_prompts.clear();
        self.compact_state = CompactState::Idle;
        self.abandoned_turn_ids.clear();
        self.abandoned_anonymous_turns = 0;
        self.expect_late_compact_completion = false;
        self.cancel_pending_requests(out);
        if self.turn_active {
            self.pending_interrupt = true;
            self.send_turn_interrupt_if_possible(out);
        }
        out.push(DriverAction::CloseStdin);
    }
}

fn rpc_id_to_string(rpc_id: &Value) -> String {
    match rpc_id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn parse_version_from_user_agent(ua: &str) -> Option<String> {
    let first_tok = ua.split_whitespace().next()?;
    let (_, ver) = first_tok.split_once('/')?;
    (!ver.is_empty()).then(|| ver.to_string())
}

fn is_allowed_codex_effort(effort: &str) -> bool {
    matches!(effort, "" | "none" | "minimal" | "low" | "medium" | "high")
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Encodes Codex v2 `TurnStartParams.sandboxPolicy` as a tagged JSON object.
fn encode_turn_sandbox_policy(mode: &str) -> Option<Value> {
    match mode {
        "read-only" => Some(json!({ "type": "readOnly" })),
        "workspace-write" => Some(json!({ "type": "workspaceWrite" })),
        "danger-full-access" => Some(json!({ "type": "dangerFullAccess" })),
        _ => None,
    }
}

fn is_allowed_approval_policy(policy: &str) -> bool {
    matches!(policy, "untrusted" | "on-request" | "never")
}

fn codex_approval_options() -> Vec<PermissionOption> {
    vec![
        PermissionOption {
            option_id: "accept".into(),
            name: "Accept".into(),
            kind: "allow_once".into(),
            scope: PermissionScope::Once,
        },
        PermissionOption {
            option_id: "acceptForSession".into(),
            name: "Accept for session".into(),
            kind: "allow_session".into(),
            scope: PermissionScope::ToolKindSession,
        },
        PermissionOption {
            option_id: "decline".into(),
            name: "Decline".into(),
            kind: "reject_once".into(),
            scope: PermissionScope::Once,
        },
        PermissionOption {
            option_id: "cancel".into(),
            name: "Cancel".into(),
            kind: "reject_once".into(),
            scope: PermissionScope::Once,
        },
    ]
}

fn encode_permission_reply(kind: &PendingPermissionKind, decision_str: &str) -> Value {
    match kind {
        PendingPermissionKind::CommandExecution | PendingPermissionKind::FileChange => {
            json!({ "decision": decision_str })
        }
        PendingPermissionKind::Permissions { requested } => match decision_str {
            "accept" => json!({ "permissions": requested, "scope": "turn" }),
            "acceptForSession" => json!({ "permissions": requested, "scope": "session" }),
            _ => json!({ "permissions": {}, "scope": "turn" }),
        },
    }
}

fn is_safe_argv_token(tok: &str) -> bool {
    !tok.is_empty()
        && !tok.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '$' | '`'
                        | ';'
                        | '|'
                        | '&'
                        | '<'
                        | '>'
                        | '('
                        | ')'
                        | '{'
                        | '}'
                        | '\''
                        | '"'
                        | '\\'
                        | '\n'
                        | '\r'
                )
        })
}

fn summarize_permissions(perms: &Value) -> Option<String> {
    if perms.is_null() {
        return None;
    }
    let Some(obj) = perms.as_object() else {
        return Some(perms.to_string());
    };
    if obj.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(fs) = obj.get("fileSystem").and_then(Value::as_object) {
        for (op, val) in fs {
            if !val.is_null() {
                parts.push(format!("fs.{op}={val}"));
            }
        }
    }
    if let Some(net) = obj.get("network") {
        if let Some(net_obj) = net.as_object() {
            if let Some(hosts) = net_obj.get("hosts").filter(|v| !v.is_null()) {
                parts.push(format!("network.hosts={hosts}"));
            } else if let Some(enabled) = net_obj.get("enabled").and_then(Value::as_bool) {
                parts.push(format!("network={enabled}"));
            } else if !net_obj.is_empty() {
                parts.push(format!("network={net}"));
            }
        } else if !net.is_null() {
            parts.push(format!("network={net}"));
        }
    }
    if parts.is_empty() {
        Some(perms.to_string())
    } else {
        Some(parts.join(", "))
    }
}

/// Builds `(input, title)` for `item/commandExecution/requestApproval`.
///
/// Security: when `command` is an argv array, only join it into `input["command"]` when every
/// token is free of whitespace and shell metacharacters; otherwise keep it under `input["argv"]`
/// without `"command"` so `PermissionPolicy` fails closed to `AskHuman`.
fn build_command_approval_input(params: &Value) -> (Value, String) {
    let mut map = serde_json::Map::new();
    if let Some(cwd) = params.get("cwd") {
        map.insert("cwd".into(), cwd.clone());
    }
    for key in ["networkApprovalContext", "additionalPermissions", "kind"] {
        if let Some(val) = params.get(key).filter(|v| !v.is_null()) {
            map.insert(key.into(), val.clone());
        }
    }
    let cmd_desc = if let Some(cmd_str) = params.get("command").and_then(Value::as_str) {
        map.insert("command".into(), Value::String(cmd_str.to_string()));
        cmd_str.to_string()
    } else if let Some(arr) = params.get("command").and_then(Value::as_array) {
        let tokens: Option<Vec<&str>> = arr.iter().map(Value::as_str).collect();
        if let Some(toks) = tokens {
            map.insert(
                "argv".into(),
                Value::Array(toks.iter().map(|t| Value::String((*t).into())).collect()),
            );
            let joined = toks.join(" ");
            if !toks.is_empty() && toks.iter().all(|t| is_safe_argv_token(t)) {
                map.insert("command".into(), Value::String(joined.clone()));
            }
            joined
        } else {
            map.insert("argv".into(), Value::Array(arr.clone()));
            "Run command".into()
        }
    } else {
        "Run command".into()
    };

    let mut tags = Vec::new();
    if params
        .get("kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k.eq_ignore_ascii_case("writeStdin"))
    {
        tags.push("writeStdin".to_string());
    }
    if let Some(net) = params
        .get("networkApprovalContext")
        .filter(|v| !v.is_null())
    {
        let net_desc = match (
            net.get("protocol").and_then(Value::as_str),
            net.get("host").and_then(Value::as_str),
        ) {
            (Some(proto), Some(host)) => format!("network: {proto}://{host}"),
            (None, Some(host)) => format!("network: {host}"),
            _ => format!("network: {net}"),
        };
        tags.push(net_desc);
    }
    if let Some(add) = params.get("additionalPermissions").filter(|v| !v.is_null()) {
        if let Some(summary) = summarize_permissions(add) {
            tags.push(format!("permissions: {summary}"));
        }
    }

    let reason = params
        .get("reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let mut final_title = match reason {
        Some(r) if !cmd_desc.is_empty() && r != cmd_desc => format!("{r}: {cmd_desc}"),
        Some(r) => r.to_string(),
        None => cmd_desc,
    };
    if !tags.is_empty() {
        final_title = format!("{final_title} [{}]", tags.join("; "));
    }
    (Value::Object(map), final_title)
}

fn encode_user_input_answers(question_ids: &[String], content: Option<&Value>) -> Value {
    let mut answers_map = serde_json::Map::new();
    let Some(val) = content else {
        return json!({ "answers": answers_map });
    };
    if let Some(pre) = val.get("answers").and_then(Value::as_object) {
        return json!({ "answers": pre });
    }
    match val {
        Value::Object(obj) => {
            for (k, v) in obj {
                let arr = match v {
                    Value::String(s) => vec![Value::String(s.clone())],
                    Value::Array(items) => items
                        .iter()
                        .map(|i| match i {
                            Value::String(s) => Value::String(s.clone()),
                            other => Value::String(stringify_value(other)),
                        })
                        .collect(),
                    other => vec![Value::String(stringify_value(other))],
                };
                answers_map.insert(k.clone(), json!({ "answers": arr }));
            }
        }
        Value::String(s) if question_ids.len() == 1 => {
            answers_map.insert(question_ids[0].clone(), json!({ "answers": [s] }));
        }
        _ => {}
    }
    json!({ "answers": answers_map })
}

fn extract_turn_id(val: &Value) -> Option<String> {
    val.get("turn")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .or_else(|| val.get("turnId").and_then(Value::as_str))
        .or_else(|| val.get("id").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_file_changes(item: &Value) -> (Vec<String>, Option<String>) {
    let mut locs = Vec::new();
    let mut patches = Vec::new();
    if let Some(changes) = item.get("changes").and_then(Value::as_array) {
        for ch in changes {
            if let Some(p) = ch.get("path").and_then(Value::as_str) {
                locs.push(p.to_string());
            }
            if let Some(d) = ch
                .get("diff")
                .or_else(|| ch.get("patch"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                patches.push(d);
            }
        }
    } else if let Some(d) = item
        .get("diff")
        .or_else(|| item.get("patch"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        patches.push(d);
    }
    let patch = (!patches.is_empty()).then(|| patches.join("\n"));
    (locs, patch)
}

fn stringify_value(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn classify_codex_error(
    err: &Value,
    code: Option<i64>,
    message: &str,
    stop_reason: Option<&str>,
) -> TurnErrorKind {
    let raw_info = err.get("codexErrorInfo").and_then(|v| {
        v.as_str().or_else(|| {
            v.as_object()
                .and_then(|m| m.keys().next().map(String::as_str))
        })
    });
    if let Some(info) = raw_info {
        match info.to_ascii_lowercase().as_str() {
            "contextwindowexceeded" => return TurnErrorKind::ContextOverflow,
            "usagelimitexceeded" => return TurnErrorKind::BudgetExceeded,
            "unauthorized" => return TurnErrorKind::Auth,
            "ratelimited" | "ratelimitexceeded" => {
                let retry_after_ms = match classify_turn_error(code, message, stop_reason) {
                    TurnErrorKind::RateLimit { retry_after_ms } => retry_after_ms,
                    _ => None,
                };
                return TurnErrorKind::RateLimit { retry_after_ms };
            }
            "serveroverloaded" | "serviceunavailable" => return TurnErrorKind::ProviderOverloaded,
            "cancelled" | "interrupted" => return TurnErrorKind::Cancelled,
            "badrequest" => return TurnErrorKind::ProtocolFatal,
            _ => {}
        }
    }
    let effective_code = code.or_else(|| {
        err.get("codexErrorInfo")
            .and_then(|v| v.as_object())
            .and_then(|m| m.values().next())
            .and_then(|inner| inner.get("httpStatusCode"))
            .and_then(Value::as_i64)
    });
    classify_turn_error(effective_code, message, stop_reason)
}

/// Parses Codex `thread/tokenUsage/updated` payloads while subtracting cached tokens from
/// inclusive `inputTokens` so `uncached_input_tokens` is never double-counted.
fn parse_codex_token_usage(val: &Value) -> Option<TokenUsage> {
    let total_obj = val.get("total").filter(|v| v.is_object());
    let last_obj = val.get("last").filter(|v| v.is_object());
    let (src, scope) = if let Some(t) = total_obj {
        (t, UsageScope::SessionCumulative)
    } else if let Some(l) = last_obj {
        (l, UsageScope::TurnDelta)
    } else if val.is_object()
        && (val.get("inputTokens").is_some()
            || val.get("input_tokens").is_some()
            || val.get("outputTokens").is_some()
            || val.get("output_tokens").is_some())
    {
        (val, UsageScope::TurnDelta)
    } else {
        return None;
    };

    let total_input = src
        .get("inputTokens")
        .or_else(|| src.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = src
        .get("cachedInputTokens")
        .or_else(|| src.get("cached_input_tokens"))
        .or_else(|| src.get("cacheReadInputTokens"))
        .or_else(|| src.get("cache_read_input_tokens"))
        .or_else(|| src.get("cacheReadTokens"))
        .or_else(|| src.get("cache_read_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = src
        .get("cacheWriteInputTokens")
        .or_else(|| src.get("cache_write_input_tokens"))
        .or_else(|| src.get("cacheWriteTokens"))
        .or_else(|| src.get("cache_write_tokens"))
        .or_else(|| src.get("cacheCreationInputTokens"))
        .or_else(|| src.get("cache_creation_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = src
        .get("outputTokens")
        .or_else(|| src.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = src
        .get("reasoningOutputTokens")
        .or_else(|| src.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let uncached_input_tokens =
        normalize_inclusive_input_tokens(total_input, cache_read, cache_write);

    let context_used = last_obj
        .and_then(|l| l.get("totalTokens").or_else(|| l.get("total_tokens")))
        .or_else(|| total_obj.and_then(|t| t.get("totalTokens").or_else(|| t.get("total_tokens"))))
        .or_else(|| val.get("totalTokens").or_else(|| val.get("total_tokens")))
        .and_then(Value::as_u64);
    let context_window = val
        .get("modelContextWindow")
        .or_else(|| val.get("model_context_window"))
        .and_then(Value::as_u64);

    Some(TokenUsage {
        uncached_input_tokens,
        output_tokens,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        reasoning_tokens,
        scope,
        context_used,
        context_window,
        cost_usd: None,
        cost_estimated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sent_frames(out: &[DriverAction]) -> Vec<Value> {
        out.iter()
            .filter_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let s = std::str::from_utf8(bytes).expect("utf8 frame");
                    assert!(s.ends_with('\n'), "frame must end with LF");
                    Some(serde_json::from_str::<Value>(s).expect("valid json frame"))
                }
                _ => None,
            })
            .collect()
    }

    fn feed_json(drv: &mut CodexAppServerDriver, val: &Value, out: &mut Vec<DriverAction>) {
        let mut line = serde_json::to_vec(val).expect("encode json");
        line.push(b'\n');
        drv.on_stdout(&line, out);
    }

    fn ready_driver() -> (CodexAppServerDriver, Vec<DriverAction>) {
        let mut drv = CodexAppServerDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                blobs_dir: Some(PathBuf::from("/tmp/codex-blobs")),
                now_ms: 1000,
                ..Default::default()
            },
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({
                "id": 1,
                "result": {
                    "userAgent": "codex/0.180.0 (linux)",
                    "codexHome": "/home/u/.codex",
                    "platformFamily": "unix",
                    "platformOs": "linux"
                }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({
                "id": 2,
                "result": { "thread": { "id": "thr-1", "model": "gpt-5-codex" } }
            }),
            &mut out,
        );
        (drv, out)
    }

    #[test]
    fn handshake_omits_jsonrpc_and_supports_start_resume_and_fork_with_last_turn_id() {
        // 1. thread/start (also verifies outbound frames omit "jsonrpc" and tolerate incoming "jsonrpc").
        let (drv, out) = ready_driver();
        assert_eq!(drv.phase(), &CodexHandshakePhase::Ready);
        assert_eq!(drv.thread_id(), Some("thr-1"));
        let frames = sent_frames(&out);
        assert_eq!(frames.len(), 3);
        for f in &frames {
            assert!(f.get("jsonrpc").is_none(), "must omit jsonrpc: {f}");
        }
        assert_eq!(frames[0]["method"], "initialize");
        assert_eq!(frames[1]["method"], "initialized");
        assert!(frames[1].get("id").is_none());
        assert_eq!(frames[2]["method"], "thread/start");
        assert!(
            frames[2]["params"].get("effort").is_none(),
            "thread/start must not send effort: {}",
            frames[2]
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::SessionId(id) if id == "thr-1"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Init {
                    agent_name,
                    agent_version,
                    session_id,
                    capabilities,
                    ..
                },
                ..
            } if agent_name == "codex"
                && agent_version.as_deref() == Some("0.180.0")
                && session_id == "thr-1"
                && capabilities.can_steer
                && capabilities.can_fork
                && capabilities.can_compact
        )));

        // 2. thread/resume (tolerating inbound `"jsonrpc": "2.0"`).
        let mut rdrv = CodexAppServerDriver::new(AcpProfileCfg::default());
        let mut rout = Vec::new();
        rdrv.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                resume_id: Some("thr-old".into()),
                now_ms: 100,
                ..Default::default()
            },
            &mut rout,
        );
        feed_json(
            &mut rdrv,
            &json!({ "jsonrpc": "2.0", "id": 1, "result": { "userAgent": "codex/0.180.0" } }),
            &mut rout,
        );
        let rframes = sent_frames(&rout);
        assert_eq!(rframes[2]["method"], "thread/resume");
        assert_eq!(rframes[2]["params"]["threadId"], "thr-old");

        // 3. thread/fork with lastTurnId.
        let mut fdrv = CodexAppServerDriver::new(AcpProfileCfg::default());
        let mut fout = Vec::new();
        fdrv.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                fork_from: Some("thr-src".into()),
                fork_at: Some("turn-7".into()),
                now_ms: 100,
                ..Default::default()
            },
            &mut fout,
        );
        feed_json(&mut fdrv, &json!({ "id": 1, "result": {} }), &mut fout);
        let fframes = sent_frames(&fout);
        assert_eq!(fframes[2]["method"], "thread/fork");
        assert_eq!(fframes[2]["params"]["threadId"], "thr-src");
        assert_eq!(fframes[2]["params"]["lastTurnId"], "turn-7");

        // 4. thread/fork without lastTurnId omits the field.
        let mut fdrv2 = CodexAppServerDriver::new(AcpProfileCfg::default());
        let mut fout2 = Vec::new();
        fdrv2.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                fork_from: Some("thr-src".into()),
                fork_at: None,
                now_ms: 100,
                ..Default::default()
            },
            &mut fout2,
        );
        feed_json(&mut fdrv2, &json!({ "id": 1, "result": {} }), &mut fout2);
        let fframes2 = sent_frames(&fout2);
        assert_eq!(fframes2[2]["method"], "thread/fork");
        assert!(fframes2[2]["params"].get("lastTurnId").is_none());
    }

    #[test]
    fn turn_start_steer_expected_turn_id_interrupt_compact_and_config_allowlists() {
        let (mut drv, _) = ready_driver();
        let mut out = Vec::new();

        // Pre-turn steer must be rejected with warning and send nothing.
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "too early".into(),
                },
            },
            &mut out,
        );
        assert!(sent_frames(&out).is_empty());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, .. },
                ..
            } if severity == "warning"
        )));

        // Offered approvalPolicy choices exclude codex 0.180.0's rejected "on-failure" variant.
        let opts = drv.current_config_options();
        let ap_opt = opts
            .iter()
            .find(|o| o.id == "approvalPolicy")
            .expect("approvalPolicy option");
        let ap_values: Vec<&str> = ap_opt.choices.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(ap_values, vec!["untrusted", "on-request", "never"]);

        // Unsupported effort ("xhigh", "max"), policy ("on-failure", "yolo"), model, and
        // config_id are rejected.
        for ctrl in [
            SessionControl::SetEffort {
                effort: "xhigh".into(),
            },
            SessionControl::SetEffort {
                effort: "max".into(),
            },
            SessionControl::SetEffort {
                effort: "turbo".into(),
            },
            SessionControl::SetModel {
                model: "opus".into(),
            },
            SessionControl::SetPermissionMode {
                mode: "on-failure".into(),
            },
            SessionControl::SetConfigOption {
                config_id: "approvalPolicy".into(),
                value: json!("on-failure"),
            },
            SessionControl::SetPermissionMode {
                mode: "yolo".into(),
            },
            SessionControl::SetConfigOption {
                config_id: "unknownKey".into(),
                value: json!("v"),
            },
        ] {
            out.clear();
            drv.on_command(DriverCommand::Control { control: ctrl }, &mut out);
            assert!(sent_frames(&out).is_empty());
            assert!(out.iter().any(|a| matches!(
                a,
                DriverAction::EmitFeed {
                    event: CanonicalEvent::Notice { severity, .. },
                    ..
                } if severity == "warning"
            )));
        }

        // Valid config updates apply to next turn/start.
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetModel {
                    model: "gpt-5-codex".into(),
                },
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetEffort {
                    effort: "high".into(),
                },
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetPermissionMode {
                    mode: "untrusted".into(),
                },
            },
            &mut out,
        );

        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "fix bug".into(),
                images: vec![BlobRef {
                    sha256: "a".repeat(64),
                    mime: "image/png".into(),
                    bytes: 42,
                    preview: "img".into(),
                }],
            },
            &mut out,
        );
        let frames = sent_frames(&out);
        assert_eq!(frames[0]["method"], "turn/start");
        assert_eq!(frames[0]["params"]["threadId"], "thr-1");
        assert_eq!(frames[0]["params"]["model"], "gpt-5-codex");
        assert_eq!(frames[0]["params"]["effort"], "high");
        assert_eq!(frames[0]["params"]["approvalPolicy"], "untrusted");
        assert_eq!(
            frames[0]["params"]["sandboxPolicy"],
            json!({ "type": "workspaceWrite" }),
            "sandboxPolicy must be a Codex v2 tagged object"
        );
        assert_eq!(frames[0]["params"]["input"][0]["text"], "fix bug");
        assert_eq!(frames[0]["params"]["input"][1]["type"], "localImage");
        assert_eq!(
            frames[0]["params"]["input"][1]["path"],
            format!("/tmp/codex-blobs/{}", "a".repeat(64))
        );

        // Confirm turn/started -> steer carries expectedTurnId.
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "turn-42" } } }),
            &mut out,
        );
        assert_eq!(drv.active_turn_id(), Some("turn-42"));

        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "also check tests".into(),
                },
            },
            &mut out,
        );
        let steer = sent_frames(&out);
        assert_eq!(steer[0]["method"], "turn/steer");
        assert_eq!(steer[0]["params"]["expectedTurnId"], "turn-42");

        // Interrupt and compact.
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        // Duplicate compact while in flight is suppressed.
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        drv.on_command(DriverCommand::Cancel, &mut out);
        let cframes = sent_frames(&out);
        assert_eq!(cframes.len(), 2);
        assert_eq!(cframes[0]["method"], "thread/compact/start");
        assert_eq!(cframes[1]["method"], "turn/interrupt");
        assert_eq!(cframes[1]["params"]["turnId"], "turn-42");
    }

    #[test]
    fn streaming_deltas_diffs_plan_compaction_subagents_and_usage_subtraction() {
        let (mut drv, _) = ready_driver();
        let mut out = Vec::new();

        feed_json(
            &mut drv,
            &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t1" } } }),
            &mut out,
        );
        // Text delta + completed same itemId (must NOT duplicate).
        feed_json(
            &mut drv,
            &json!({ "method": "item/agentMessage/delta", "params": { "itemId": "m1", "delta": "Hello " } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({ "method": "item/completed", "params": { "item": { "id": "m1", "type": "agentMessage", "text": "Hello " } } }),
            &mut out,
        );
        // Reasoning deltas.
        feed_json(
            &mut drv,
            &json!({ "method": "item/reasoning/textDelta", "params": { "itemId": "r1", "delta": "think" } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({ "method": "item/reasoning/summaryTextDelta", "params": { "itemId": "r1", "delta": "sum" } }),
            &mut out,
        );
        // Subagent notification propagates scope_id via foreign threadId.
        feed_json(
            &mut drv,
            &json!({ "method": "item/agentMessage/delta", "params": { "threadId": "sub-9", "itemId": "sm1", "delta": "child" } }),
            &mut out,
        );
        // Live turn diff (first -> ToolCall, second -> ToolUpdate).
        feed_json(
            &mut drv,
            &json!({ "method": "turn/diff/updated", "params": { "turnId": "t1", "diff": "+a" } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({ "method": "turn/diff/updated", "params": { "turnId": "t1", "diff": "+a\n+b" } }),
            &mut out,
        );
        // Plan updated.
        feed_json(
            &mut drv,
            &json!({ "method": "turn/plan/updated", "params": { "plan": [{ "step": "Write code", "status": "inProgress" }] } }),
            &mut out,
        );
        // Compaction.
        feed_json(
            &mut drv,
            &json!({ "method": "thread/compacted", "params": { "beforeTokens": 1000, "afterTokens": 200 } }),
            &mut out,
        );
        // Token usage subtraction: 1000 - 600 (read) - 100 (write) = 300 uncached; saturating underflow safe.
        feed_json(
            &mut drv,
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "tokenUsage": {
                        "total": { "inputTokens": 1000, "cachedInputTokens": 600, "cacheWriteInputTokens": 100, "outputTokens": 120, "reasoningOutputTokens": 40, "totalTokens": 1120 },
                        "last": { "inputTokens": 200, "cachedInputTokens": 100, "outputTokens": 20, "totalTokens": 220 },
                        "modelContextWindow": 200000
                    }
                }
            }),
            &mut out,
        );
        // Live item/fileChange/patchUpdated uses real Codex changes[{path, diff, kind}] shape.
        feed_json(
            &mut drv,
            &json!({
                "method": "item/fileChange/patchUpdated",
                "params": {
                    "itemId": "fc-live",
                    "changes": [{ "path": "src/lib.rs", "diff": "+live", "kind": "update" }]
                }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "tokenUsage": {
                        "last": { "inputTokens": 50, "cachedInputTokens": 99, "outputTokens": 5 }
                    }
                }
            }),
            &mut out,
        );
        // Unknown notification becomes Ext.
        feed_json(
            &mut drv,
            &json!({ "method": "hook/started", "params": { "name": "stop" } }),
            &mut out,
        );

        let text_deltas: Vec<_> = out
            .iter()
            .filter_map(|a| match a {
                DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::TextDelta { text, .. },
                } => Some((scope_id.clone(), text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            text_deltas,
            vec![
                (None, "Hello ".into()),
                (Some("sub-9".into()), "child".into()),
            ]
        );

        let thought_count = out
            .iter()
            .filter(|a| {
                matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::ThoughtDelta { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(thought_count, 2);

        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ToolCall { id, patch: Some(p), .. },
                ..
            } if id == "turn-diff:t1" && p == "+a"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ToolUpdate { id, patch: Some(p), .. },
                ..
            } if id == "turn-diff:t1" && p == "+a\n+b"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Plan { entries },
                ..
            } if entries.len() == 1 && entries[0].status == "in_progress"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Compaction {
                    before_tokens: Some(1000),
                    after_tokens: Some(200),
                    ..
                },
                ..
            }
        )));

        let usages: Vec<&TokenUsage> = out
            .iter()
            .filter_map(|a| match a {
                DriverAction::EmitFeed {
                    event: CanonicalEvent::Usage(u),
                    ..
                } => Some(u),
                _ => None,
            })
            .collect();
        assert_eq!(usages.len(), 2);
        assert_eq!(usages[0].uncached_input_tokens, 300);
        assert_eq!(usages[0].cache_read_tokens, 600);
        assert_eq!(usages[0].cache_write_tokens, 100);
        assert_eq!(usages[0].output_tokens, 120);
        assert_eq!(usages[0].reasoning_tokens, 40);
        assert_eq!(usages[0].scope, UsageScope::SessionCumulative);
        assert_eq!(usages[0].context_used, Some(220));
        assert_eq!(usages[0].context_window, Some(200000));
        assert_eq!(usages[1].uncached_input_tokens, 0);
        assert_eq!(usages[1].scope, UsageScope::TurnDelta);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ToolUpdate { id, patch: Some(p), .. },
                ..
            } if id == "fc-live" && p == "+live"
        )));

        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Ext { namespace, kind, .. },
                ..
            } if namespace == "codex" && kind == "hook/started"
        )));
    }

    #[test]
    fn approvals_elicitations_resolved_cancellation_and_argv_fail_closed() {
        let (mut drv, _) = ready_driver();
        let mut out = Vec::new();

        // Safe argv array populates input["command"]; metacharacter argv omits input["command"].
        feed_json(
            &mut drv,
            &json!({
                "id": 10,
                "method": "item/commandExecution/requestApproval",
                "params": { "itemId": "c1", "command": ["git", "status"] }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({
                "id": 11,
                "method": "item/commandExecution/requestApproval",
                "params": { "itemId": "c2", "command": ["sh", "-c", "echo hi; rm -rf /"] }
            }),
            &mut out,
        );
        let perms: Vec<_> = out
            .iter()
            .filter_map(|a| match a {
                DriverAction::EmitFeed {
                    event:
                        CanonicalEvent::PermissionRequest {
                            request_id, input, ..
                        },
                    ..
                } => Some((request_id.clone(), input.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(perms[0].1["command"], "git status");
        assert!(
            perms[1].1.get("command").is_none(),
            "unsafe argv must not join into input.command: {}",
            perms[1].1
        );

        // Escalation fields and kind=writeStdin must be surfaced in both input and title
        // (including when reason is set and command is argv).
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": 12,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "itemId": "c3",
                    "reason": "Needs elevated access",
                    "command": ["sh", "-c", "ls /"],
                    "kind": "writeStdin",
                    "networkApprovalContext": { "host": "example.com", "protocol": "https" },
                    "additionalPermissions": { "fileSystem": { "write": ["/"] } }
                }
            }),
            &mut out,
        );
        let (esc_title, esc_input) = out
            .iter()
            .find_map(|a| match a {
                DriverAction::EmitFeed {
                    event: CanonicalEvent::PermissionRequest { title, input, .. },
                    ..
                } => Some((title.clone(), input.clone())),
                _ => None,
            })
            .expect("escalation permission request");
        assert!(esc_title.contains("Needs elevated access"), "{esc_title}");
        assert!(esc_title.contains("sh -c ls /"), "{esc_title}");
        assert!(esc_title.contains("writeStdin"), "{esc_title}");
        assert!(esc_title.contains("example.com"), "{esc_title}");
        assert!(esc_title.contains("fs.write=[\"/\"]"), "{esc_title}");

        // item/permissions/requestApproval must include requested permissions in title.
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": 13,
                "method": "item/permissions/requestApproval",
                "params": {
                    "itemId": "p1",
                    "reason": "Write config",
                    "scope": "turn",
                    "permissions": { "fileSystem": { "write": ["/etc/app"] } }
                }
            }),
            &mut out,
        );
        let perm_title = out
            .iter()
            .find_map(|a| match a {
                DriverAction::EmitFeed {
                    event: CanonicalEvent::PermissionRequest { title, .. },
                    ..
                } => Some(title.clone()),
                _ => None,
            })
            .expect("permissions request");
        assert!(perm_title.contains("Write config"), "{perm_title}");
        assert!(perm_title.contains("scope: turn"), "{perm_title}");
        assert!(
            perm_title.contains("fs.write=[\"/etc/app\"]"),
            "{perm_title}"
        );

        // Out-of-workspace cwd on commandExecution approval must fail closed to AskHuman in policy.
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": 14,
                "method": "item/commandExecution/requestApproval",
                "params": { "itemId": "c4", "command": "cat passwd", "cwd": "/etc" }
            }),
            &mut out,
        );
        let (cwd_title, cwd_input) = out
            .iter()
            .find_map(|a| match a {
                DriverAction::EmitFeed {
                    event: CanonicalEvent::PermissionRequest { title, input, .. },
                    ..
                } => Some((title.clone(), input.clone())),
                _ => None,
            })
            .expect("cwd permission request");
        assert_eq!(
            crate::policy::PermissionPolicy::evaluate(
                "execute",
                &cwd_title,
                &cwd_input,
                &codex_approval_options(),
                &crate::policy::PolicyContext {
                    cwd: PathBuf::from("/repo"),
                    allowed_paths: vec![PathBuf::from("/repo")],
                    unattended: true,
                    max_auto_scope: PermissionScope::Once,
                    bypass: false,
                },
            ),
            crate::policy::PolicyVerdict::AskHuman
        );

        // fileChange grantRoot must be visible in PermissionRequest.title.
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": 15,
                "method": "item/fileChange/requestApproval",
                "params": {
                    "itemId": "fc-root",
                    "reason": "Apply edits",
                    "grantRoot": "/"
                }
            }),
            &mut out,
        );
        let fc_title = out
            .iter()
            .find_map(|a| match a {
                DriverAction::EmitFeed {
                    event: CanonicalEvent::PermissionRequest { title, .. },
                    ..
                } => Some(title.clone()),
                _ => None,
            })
            .expect("fileChange permission request");
        assert!(fc_title.contains("Apply edits"), "{fc_title}");
        assert!(fc_title.contains("grantRoot: /"), "{fc_title}");

        // mcpServer/elicitation/request mode=url and openai/userVerification must surface serverName, url, and message.
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": 16,
                "method": "mcpServer/elicitation/request",
                "params": {
                    "serverName": "github",
                    "mode": "url",
                    "url": "https://github.com/login/device",
                    "message": "",
                    "_meta": { "openai/userVerification": true }
                }
            }),
            &mut out,
        );
        let el_msg = out
            .iter()
            .find_map(|a| match a {
                DriverAction::EmitFeed {
                    event: CanonicalEvent::ElicitationRequest { message, .. },
                    ..
                } => Some(message.clone()),
                _ => None,
            })
            .expect("mcp elicitation request");
        assert!(el_msg.contains("github"), "{el_msg}");
        assert!(
            el_msg.contains("https://github.com/login/device"),
            "{el_msg}"
        );
        assert!(el_msg.contains("User verification"), "{el_msg}");
        assert_eq!(esc_input["kind"], "writeStdin");
        assert_eq!(esc_input["networkApprovalContext"]["host"], "example.com");
        assert_eq!(
            esc_input["additionalPermissions"]["fileSystem"]["write"],
            json!(["/"])
        );

        // Unknown option_id falls back to "decline".
        out.clear();
        drv.on_command(
            DriverCommand::Permission {
                request_id: "10".into(),
                decision: PermissionDecision::SelectOption {
                    option_id: "bogus".into(),
                },
            },
            &mut out,
        );
        assert_eq!(sent_frames(&out)[0]["result"]["decision"], "decline");

        // Permissions approval encodes granted permissions + scope.
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": 12,
                "method": "item/permissions/requestApproval",
                "params": { "itemId": "p1", "permissions": { "network": true } }
            }),
            &mut out,
        );
        drv.on_command(
            DriverCommand::Permission {
                request_id: "12".into(),
                decision: PermissionDecision::SelectOption {
                    option_id: "acceptForSession".into(),
                },
            },
            &mut out,
        );
        let pframes = sent_frames(&out);
        assert_eq!(pframes[0]["result"]["scope"], "session");
        assert_eq!(pframes[0]["result"]["permissions"]["network"], true);

        // File change resolved remotely by serverRequest/resolved.
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": 13,
                "method": "item/fileChange/requestApproval",
                "params": { "itemId": "f1", "reason": "Edit lib.rs" }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({ "method": "serverRequest/resolved", "params": { "requestId": 13, "outcome": "accept" } }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::PermissionResolved { request_id, outcome },
                ..
            } if request_id == "13" && outcome == "accept"
        )));

        // User input request + accepted reply encoding.
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": 14,
                "method": "item/tool/requestUserInput",
                "params": { "questions": [{ "id": "q1", "question": "Proceed?", "options": [{ "label": "Yes" }, { "label": "No" }] }] }
            }),
            &mut out,
        );
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::ElicitationReply {
                    request_id: "14".into(),
                    action: "accept".into(),
                    content: Some(json!({ "q1": "Yes" })),
                },
            },
            &mut out,
        );
        assert_eq!(
            sent_frames(&out)[0]["result"]["answers"]["q1"]["answers"],
            json!(["Yes"])
        );

        // MCP elicitation + pending approval cancelled on turn/completed.
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": 15,
                "method": "mcpServer/elicitation/request",
                "params": { "message": "Token?", "requestedSchema": { "type": "object" } }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({ "method": "turn/completed", "params": { "turn": { "status": "completed" } } }),
            &mut out,
        );
        let done_frames = sent_frames(&out);
        assert!(done_frames
            .iter()
            .any(|f| f["id"] == 11 && f["result"]["decision"] == "cancel"));
        assert!(done_frames
            .iter()
            .any(|f| f["id"] == 15 && f["result"]["action"] == "cancel"));

        // Unknown ServerRequest returns -32601.
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "id": 99, "method": "attestation/generate", "params": {} }),
            &mut out,
        );
        let unk = sent_frames(&out);
        assert_eq!(unk[0]["id"], 99);
        assert_eq!(unk[0]["error"]["code"], -32601);
    }

    #[test]
    fn timeouts_error_cleanup_malformed_lines_and_blob_spills() {
        // 1. Handshake timeout emits once.
        let mut hdrv = CodexAppServerDriver::new(AcpProfileCfg {
            handshake_timeout_ms: 500,
            ..Default::default()
        });
        let mut out = Vec::new();
        hdrv.on_start(
            &StartContext {
                now_ms: 0,
                ..Default::default()
            },
            &mut out,
        );
        out.clear();
        hdrv.on_tick(500, &mut out);
        hdrv.on_tick(1000, &mut out);
        let timeout_notices = out
            .iter()
            .filter(|a| {
                matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::Notice { severity, .. },
                        ..
                    } if severity == "error"
                )
            })
            .count();
        assert_eq!(timeout_notices, 1);

        // 2. Active confirmed turn does NOT time out past handshake_timeout_ms, whereas an
        //    unacknowledged turn/start DOES clean up and start the next queued prompt.
        let (mut drv, _) = ready_driver();
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "p1".into(),
                images: vec![],
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Prompt {
                text: "p2".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();
        drv.on_tick(12_000, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd { stop_reason, .. },
                ..
            } if stop_reason == "timeout"
        )));
        assert!(
            sent_frames(&out)
                .iter()
                .any(|f| f["method"] == "turn/start" && f["params"]["input"][0]["text"] == "p2"),
            "timeout must unblock queued prompt"
        );

        // Now confirm turn/started on p2 -> must stay alive past another timeout interval.
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "method": "turn/started", "params": { "turn": { "id": "t2" } } }),
            &mut out,
        );
        out.clear();
        drv.on_tick(99_000, &mut out);
        assert!(out.is_empty(), "confirmed active turn must not time out");

        // Malformed line emits warning mentioning "malformed".
        drv.on_stdout(b"{broken json\n", &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { message, .. },
                ..
            } if message.contains("malformed")
        )));

        // Spill > 256 KiB tool output and diff, resolving one via BlobPersisted and one via BlobFailed.
        out.clear();
        let big = "x".repeat(300 * 1024);
        feed_json(
            &mut drv,
            &json!({
                "method": "item/completed",
                "params": { "item": { "id": "cmd-1", "type": "commandExecution", "status": "completed", "aggregatedOutput": big } }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({ "method": "turn/diff/updated", "params": { "turnId": "t2", "diff": big } }),
            &mut out,
        );
        let spill_ids: Vec<SpillId> = out
            .iter()
            .filter_map(|a| match a {
                DriverAction::SpillBlob { spill_id, .. } => Some(*spill_id),
                _ => None,
            })
            .collect();
        assert_eq!(spill_ids.len(), 2);

        out.clear();
        drv.on_host_reply(
            HostReply::BlobPersisted {
                spill_id: spill_ids[0],
                blob: BlobRef {
                    sha256: "b".repeat(64),
                    mime: "text/plain".into(),
                    bytes: 300 * 1024,
                    preview: "x".into(),
                },
            },
            &mut out,
        );
        drv.on_host_reply(
            HostReply::BlobFailed {
                spill_id: spill_ids[1],
                reason: "disk full".into(),
            },
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ToolUpdate {
                    output_blob: Some(_),
                    ..
                },
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ToolCall {
                    patch: Some(_),
                    patch_blob: None,
                    ..
                },
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { message, .. },
                ..
            } if message.contains("disk full")
        )));

        // turn/completed with camelCase codexErrorInfo classification.
        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "method": "turn/completed",
                "params": { "turn": { "status": "failed", "error": { "message": "too big", "codexErrorInfo": "contextWindowExceeded" } } }
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    error_kind: Some(TurnErrorKind::ContextOverflow),
                    ..
                },
                ..
            }
        )));

        // Late turn/start response after turn/completed must not resurrect a stale active_turn_id.
        let (mut ldrv, _) = ready_driver();
        out.clear();
        ldrv.on_command(
            DriverCommand::Prompt {
                text: "quick".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(
            &mut ldrv,
            &json!({ "method": "turn/completed", "params": { "turn": { "status": "completed" } } }),
            &mut out,
        );
        feed_json(
            &mut ldrv,
            &json!({ "id": 3, "result": { "turn": { "id": "stale-t3" } } }),
            &mut out,
        );
        assert_eq!(ldrv.active_turn_id(), None);
    }

    #[test]
    fn deferred_interrupt_requires_turn_id_and_cancel_before_ready_clears_prompts() {
        // 1. Cancel before Ready clears queued prompts so thread/start does not fire turn/start.
        let mut pre = CodexAppServerDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        pre.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                read_only_workdir: true,
                now_ms: 0,
                ..Default::default()
            },
            &mut out,
        );
        pre.on_command(
            DriverCommand::Prompt {
                text: "never send".into(),
                images: vec![],
            },
            &mut out,
        );
        pre.on_command(DriverCommand::Cancel, &mut out);
        out.clear();
        feed_json(&mut pre, &json!({ "id": 1, "result": {} }), &mut out);
        feed_json(
            &mut pre,
            &json!({ "id": 2, "result": { "thread": { "id": "thr-pre" } } }),
            &mut out,
        );
        assert!(
            sent_frames(&out).iter().all(|f| f["method"] != "turn/start" && f["method"] != "turn/interrupt"),
            "cancel before ready must clear prompt and never send turn/interrupt without turnId: {:?}",
            sent_frames(&out)
        );

        // 2. Cancel when idle sends nothing.
        out.clear();
        pre.on_command(DriverCommand::Cancel, &mut out);
        assert!(sent_frames(&out).is_empty());

        // 3. Cancel while turn/start is in flight (turnId unknown) defers turn/interrupt until
        //    turnId arrives, then sends it with both threadId and turnId.
        out.clear();
        pre.on_command(
            DriverCommand::Prompt {
                text: "slow start".into(),
                images: vec![],
            },
            &mut out,
        );
        let ts = sent_frames(&out);
        assert_eq!(
            ts[0]["params"]["sandboxPolicy"],
            json!({ "type": "readOnly" })
        );
        out.clear();
        pre.on_command(DriverCommand::Cancel, &mut out);
        assert!(
            sent_frames(&out).is_empty(),
            "must NOT send turn/interrupt without turnId"
        );
        feed_json(
            &mut pre,
            &json!({ "id": 3, "result": { "turn": { "id": "turn-deferred" } } }),
            &mut out,
        );
        let intr = sent_frames(&out);
        assert_eq!(intr.len(), 1);
        assert_eq!(intr[0]["method"], "turn/interrupt");
        assert_eq!(intr[0]["params"]["threadId"], "thr-pre");
        assert_eq!(intr[0]["params"]["turnId"], "turn-deferred");

        // 4. Bypass mode encodes dangerFullAccess sandboxPolicy; on_shutdown skips turn/interrupt
        //    when turnId is unknown.
        let mut by = CodexAppServerDriver::new(AcpProfileCfg::default());
        out.clear();
        by.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                bypass: true,
                now_ms: 0,
                ..Default::default()
            },
            &mut out,
        );
        feed_json(&mut by, &json!({ "id": 1, "result": {} }), &mut out);
        feed_json(
            &mut by,
            &json!({ "id": 2, "result": { "thread": { "id": "thr-by" } } }),
            &mut out,
        );
        out.clear();
        by.on_command(
            DriverCommand::Prompt {
                text: "run".into(),
                images: vec![],
            },
            &mut out,
        );
        assert_eq!(
            sent_frames(&out)[0]["params"]["sandboxPolicy"],
            json!({ "type": "dangerFullAccess" })
        );
        out.clear();
        by.on_shutdown(&mut out);
        assert!(
            sent_frames(&out).is_empty(),
            "on_shutdown must not emit turn/interrupt without turnId"
        );
    }

    #[test]
    fn rpc_saturation_preserves_prompt_and_does_not_wedge_compact_or_controls() {
        // Pre-handshake control overflow emits warning notice.
        let mut pre = CodexAppServerDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        pre.on_start(&StartContext::default(), &mut out);
        out.clear();
        for _ in 0..=MAX_INFLIGHT_RPC {
            pre.on_command(
                DriverCommand::Control {
                    control: SessionControl::SetEffort {
                        effort: "low".into(),
                    },
                },
                &mut out,
            );
        }
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "warning" && message.contains("queue full")
        )));

        // Fill RPC table on ready driver -> prompt stays queued & Compact stays unwedged.
        let (mut drv, _) = ready_driver();
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t-sat" } } }),
            &mut out,
        );
        for i in 0..MAX_INFLIGHT_RPC {
            drv.on_command(
                DriverCommand::Control {
                    control: SessionControl::Steer {
                        text: format!("s{i}"),
                    },
                },
                &mut out,
            );
        }
        let first_steer_id = sent_frames(&out)[0]["id"].as_u64().expect("steer rpc id");

        // Compact fails with warning and does NOT stick compact_in_flight.
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        assert!(!drv.is_compact_in_flight());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, .. },
                ..
            } if severity == "warning"
        )));

        // End active turn and queue prompt while table is still full -> prompt stays queued!
        feed_json(
            &mut drv,
            &json!({ "method": "turn/completed", "params": { "turn": { "status": "completed" } } }),
            &mut out,
        );
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "must not drop".into(),
                images: vec![],
            },
            &mut out,
        );
        assert!(sent_frames(&out).is_empty());
        assert_eq!(drv.pending_prompts.len(), 1);

        // Free one RPC slot -> deferred prompt immediately sends turn/start.
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "id": first_steer_id, "result": {} }),
            &mut out,
        );
        let frames = sent_frames(&out);
        assert!(
            frames.iter().any(|f| f["method"] == "turn/start"
                && f["params"]["input"][0]["text"] == "must not drop"),
            "freed RPC slot must flush deferred prompt: {frames:?}"
        );
    }

    #[test]
    fn handshake_timeout_recovers_on_late_response_and_errors_suppress_timeout() {
        // 1. Slow initialize + slow thread/start recover cleanly after timeout notice.
        let mut drv = CodexAppServerDriver::new(AcpProfileCfg {
            handshake_timeout_ms: 500,
            ..Default::default()
        });
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                now_ms: 0,
                ..Default::default()
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Prompt {
                text: "after slow init".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();
        drv.on_tick(600, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, .. },
                ..
            } if severity == "error"
        )));

        out.clear();
        feed_json(&mut drv, &json!({ "id": 1, "result": {} }), &mut out);
        assert!(matches!(
            drv.phase(),
            CodexHandshakePhase::OpeningThread { .. }
        ));
        feed_json(
            &mut drv,
            &json!({ "id": 2, "result": { "thread": { "id": "thr-late" } } }),
            &mut out,
        );
        assert_eq!(drv.phase(), &CodexHandshakePhase::Ready);
        assert!(sent_frames(&out)
            .iter()
            .any(|f| f["method"] == "turn/start"
                && f["params"]["input"][0]["text"] == "after slow init"));

        // 2. Initialize error sets Failed so on_tick emits no duplicate timeout notice.
        let mut err_drv = CodexAppServerDriver::new(AcpProfileCfg {
            handshake_timeout_ms: 500,
            ..Default::default()
        });
        out.clear();
        err_drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                now_ms: 0,
                ..Default::default()
            },
            &mut out,
        );
        out.clear();
        feed_json(
            &mut err_drv,
            &json!({ "id": 1, "error": { "code": -32603, "message": "init failed" } }),
            &mut out,
        );
        assert_eq!(err_drv.phase(), &CodexHandshakePhase::Failed);
        out.clear();
        err_drv.on_tick(1000, &mut out);
        assert!(out.is_empty(), "Failed phase must not emit timeout notice");
    }

    #[test]
    fn cross_turn_start_correlation_ignores_stale_response_error_and_timeout() {
        let (mut drv, _) = ready_driver();
        let mut out = Vec::new();

        // Turn 1 starts (rpc_id = 3).
        drv.on_command(
            DriverCommand::Prompt {
                text: "turn 1".into(),
                images: vec![],
            },
            &mut out,
        );
        let t1_rpc = sent_frames(&out)[0]["id"].as_u64().expect("t1 rpc id");
        // Queue Turn 2.
        drv.on_command(
            DriverCommand::Prompt {
                text: "turn 2".into(),
                images: vec![],
            },
            &mut out,
        );
        // Turn 1 completes before its turn/start RPC returns -> flushes Turn 2 (rpc_id = 4).
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "method": "turn/completed", "params": { "turn": { "id": "t1", "status": "completed" } } }),
            &mut out,
        );
        let t2_rpc = sent_frames(&out)[0]["id"].as_u64().expect("t2 rpc id");
        assert_ne!(t1_rpc, t2_rpc);
        feed_json(
            &mut drv,
            &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t2" } } }),
            &mut out,
        );
        assert_eq!(drv.active_turn_id(), Some("t2"));

        // Stale Turn 1 response must NOT overwrite active_turn_id="t2".
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "id": t1_rpc, "result": { "turn": { "id": "dead-t1" } } }),
            &mut out,
        );
        assert_eq!(drv.active_turn_id(), Some("t2"));

        // Repeat for stale Turn 1 error response -> must NOT abort Turn 2.
        let (mut drv2, _) = ready_driver();
        out.clear();
        drv2.on_command(
            DriverCommand::Prompt {
                text: "turn 1".into(),
                images: vec![],
            },
            &mut out,
        );
        let t1_err_rpc = sent_frames(&out)[0]["id"].as_u64().expect("t1 err rpc");
        drv2.on_command(
            DriverCommand::Prompt {
                text: "turn 2".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(
            &mut drv2,
            &json!({ "method": "turn/completed", "params": { "turn": { "status": "completed" } } }),
            &mut out,
        );
        feed_json(
            &mut drv2,
            &json!({ "method": "turn/started", "params": { "turn": { "id": "t2-live" } } }),
            &mut out,
        );
        out.clear();
        feed_json(
            &mut drv2,
            &json!({ "id": t1_err_rpc, "error": { "code": -32000, "message": "late t1 error" } }),
            &mut out,
        );
        assert!(drv2.turn_active);
        assert_eq!(drv2.active_turn_id(), Some("t2-live"));
        assert!(out.is_empty());
    }

    #[test]
    fn auth_failure_on_turn_completed_emits_auth_required_and_camel_case_error_info() {
        let (mut drv, _) = ready_driver();
        let mut out = Vec::new();
        for (info, expected) in [
            (
                json!("contextWindowExceeded"),
                TurnErrorKind::ContextOverflow,
            ),
            (json!("usageLimitExceeded"), TurnErrorKind::BudgetExceeded),
            (json!("unauthorized"), TurnErrorKind::Auth),
            (
                json!("rateLimitExceeded"),
                TurnErrorKind::RateLimit {
                    retry_after_ms: None,
                },
            ),
            (json!("serverOverloaded"), TurnErrorKind::ProviderOverloaded),
            (
                json!({ "httpConnectionFailed": { "httpStatusCode": 503 } }),
                TurnErrorKind::ProviderOverloaded,
            ),
        ] {
            let err = json!({ "codexErrorInfo": info });
            assert_eq!(classify_codex_error(&err, None, "msg", None), expected);
        }

        feed_json(
            &mut drv,
            &json!({
                "method": "turn/completed",
                "params": {
                    "turn": {
                        "status": "failed",
                        "error": { "message": "login expired", "codexErrorInfo": "unauthorized" }
                    }
                }
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired { message, .. },
                ..
            } if message == "login expired"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    stop_reason,
                    error_kind: Some(TurnErrorKind::Auth),
                    ..
                },
                ..
            } if stop_reason == "auth_required"
        )));
    }

    #[test]
    fn images_without_blobs_dir_or_bad_digest_omit_blob_url_with_notice() {
        let mut drv = CodexAppServerDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                blobs_dir: None,
                now_ms: 0,
                ..Default::default()
            },
            &mut out,
        );
        feed_json(&mut drv, &json!({ "id": 1, "result": {} }), &mut out);
        feed_json(
            &mut drv,
            &json!({ "id": 2, "result": { "thread": { "id": "thr-img" } } }),
            &mut out,
        );
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "describe".into(),
                images: vec![
                    BlobRef {
                        sha256: "a".repeat(64),
                        mime: "image/png".into(),
                        bytes: 10,
                        preview: "img".into(),
                    },
                    BlobRef {
                        sha256: "../evil".into(),
                        mime: "image/png".into(),
                        bytes: 10,
                        preview: "bad".into(),
                    },
                ],
            },
            &mut out,
        );
        let frame = &sent_frames(&out)[0];
        let input = frame["params"]["input"].as_array().expect("input array");
        assert_eq!(input.len(), 1);
        assert_eq!(input[0]["type"], "text");
        assert!(!frame.to_string().contains("blob://"));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, .. },
                ..
            } if severity == "warning"
        )));
    }

    #[test]
    fn auth_error_holds_queued_prompts_without_cascade() {
        // 1. Auth error on turn/start must hold queued prompts instead of cascading via
        //    retry_deferred_after_rpc_slot, on_command(Prompt), or on_tick.
        let (mut drv, _) = ready_driver();
        let mut out = Vec::new();
        for text in ["prompt-1", "prompt-2", "prompt-3"] {
            drv.on_command(
                DriverCommand::Prompt {
                    text: text.into(),
                    images: vec![],
                },
                &mut out,
            );
        }
        let first_frames = sent_frames(&out);
        assert_eq!(first_frames.len(), 1);
        assert_eq!(first_frames[0]["method"], "turn/start");
        let t1_rpc = first_frames[0]["id"].as_u64().expect("turn/start rpc id");
        assert_eq!(drv.pending_prompts.len(), 2);

        out.clear();
        feed_json(
            &mut drv,
            &json!({
                "id": t1_rpc,
                "error": {
                    "code": -32000,
                    "message": "unauthorized",
                    "codexErrorInfo": "unauthorized"
                }
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired { message, .. },
                ..
            } if message == "unauthorized"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    stop_reason,
                    error_kind: Some(TurnErrorKind::Auth),
                    ..
                },
                ..
            } if stop_reason == "auth_required"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "auth_required"
        )));
        assert!(
            sent_frames(&out)
                .iter()
                .all(|f| f["method"] != "turn/start"),
            "auth error must not cascade queued prompts: {:?}",
            sent_frames(&out)
        );
        assert_eq!(drv.pending_prompts.len(), 2);

        // Ticks must keep the queue held while auth-blocked.
        out.clear();
        drv.on_tick(50_000, &mut out);
        assert!(sent_frames(&out)
            .iter()
            .all(|f| f["method"] != "turn/start"));
        assert_eq!(drv.pending_prompts.len(), 2);

        // An explicit new Prompt after auth recovery clears auth_blocked and sends exactly one
        // turn/start (remaining queued prompts stay held without cascading).
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "prompt-4".into(),
                images: vec![],
            },
            &mut out,
        );
        let turn_starts: Vec<_> = sent_frames(&out)
            .into_iter()
            .filter(|f| f["method"] == "turn/start")
            .collect();
        assert_eq!(
            turn_starts.len(),
            1,
            "explicit Prompt after auth error must send exactly one turn/start: {turn_starts:?}"
        );
        assert!(!drv.auth_blocked);
        assert_eq!(drv.pending_prompts.len(), 2);

        // 2. Auth error on turn/completed also holds queued prompts even after another RPC slot
        //    frees. Send `p1` first so it starts the active turn cleanly behind the compact
        //    barrier.
        let (mut drv2, _) = ready_driver();
        out.clear();
        drv2.on_command(
            DriverCommand::Prompt {
                text: "p1".into(),
                images: vec![],
            },
            &mut out,
        );
        drv2.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        let compact_id = sent_frames(&out)
            .iter()
            .find(|f| f["method"] == "thread/compact/start")
            .and_then(|f| f["id"].as_u64())
            .expect("compact rpc id");
        for text in ["p2", "p3"] {
            drv2.on_command(
                DriverCommand::Prompt {
                    text: text.into(),
                    images: vec![],
                },
                &mut out,
            );
        }
        assert_eq!(drv2.pending_prompts.len(), 2);
        out.clear();
        feed_json(
            &mut drv2,
            &json!({
                "method": "turn/completed",
                "params": {
                    "turn": {
                        "status": "failed",
                        "error": { "message": "token expired", "codexErrorInfo": "unauthorized" }
                    }
                }
            }),
            &mut out,
        );
        feed_json(
            &mut drv2,
            &json!({ "id": compact_id, "result": {} }),
            &mut out,
        );
        assert!(
            sent_frames(&out)
                .iter()
                .all(|f| f["method"] != "turn/start"),
            "turn/completed auth error must hold queued prompts across freed RPC slots: {:?}",
            sent_frames(&out)
        );
        assert_eq!(drv2.pending_prompts.len(), 2);
    }

    #[test]
    fn failed_handshake_drains_queued_prompts_closes_stdin_and_refuses_later_prompts() {
        // 1. thread/resume failure drains pre-queued prompts with error Notice/TurnEnd/Ended,
        //    clears pending controls, closes stdin, and visibly refuses later prompts/controls.
        let mut drv = CodexAppServerDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/repo"),
                resume_id: Some("missing-thr".into()),
                now_ms: 0,
                ..Default::default()
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Prompt {
                text: "queued-1".into(),
                images: vec![],
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Prompt {
                text: "queued-2".into(),
                images: vec![],
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetEffort {
                    effort: "low".into(),
                },
            },
            &mut out,
        );
        feed_json(&mut drv, &json!({ "id": 1, "result": {} }), &mut out);

        out.clear();
        feed_json(
            &mut drv,
            &json!({ "id": 2, "error": { "code": -32600, "message": "thread not found" } }),
            &mut out,
        );
        assert_eq!(drv.phase(), &CodexHandshakePhase::Failed);
        assert!(drv.pending_prompts.is_empty());
        assert!(drv.pending_controls.is_empty());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "error" && message.contains("thread not found")
        )));
        let turn_ends = out
            .iter()
            .filter(|a| {
                matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::TurnEnd { error: Some(_), .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(turn_ends, 2);
        let ended_signals = out
            .iter()
            .filter(|a| {
                matches!(
                    a,
                    DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "error"
                )
            })
            .count();
        assert_eq!(ended_signals, 2);
        assert!(out.iter().any(|a| matches!(a, DriverAction::CloseStdin)));

        // Later prompt and control are visibly refused and never queued.
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "too-late".into(),
                images: vec![],
            },
            &mut out,
        );
        assert!(drv.pending_prompts.is_empty());
        assert!(sent_frames(&out).is_empty());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "error" && message.contains("thread not found")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd { error: Some(_), .. },
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "error"
        )));

        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetEffort {
                    effort: "high".into(),
                },
            },
            &mut out,
        );
        assert!(drv.pending_controls.is_empty());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, .. },
                ..
            } if severity == "warning"
        )));

        // 2. initialize error with a pre-queued prompt drains and closes stdin as well.
        let mut init_drv = CodexAppServerDriver::new(AcpProfileCfg::default());
        out.clear();
        init_drv.on_start(&StartContext::default(), &mut out);
        init_drv.on_command(
            DriverCommand::Prompt {
                text: "init-queued".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();
        feed_json(
            &mut init_drv,
            &json!({ "id": 1, "error": { "code": -32603, "message": "boom" } }),
            &mut out,
        );
        assert_eq!(init_drv.phase(), &CodexHandshakePhase::Failed);
        assert!(init_drv.pending_prompts.is_empty());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "error" && message.contains("boom")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd { error: Some(_), .. },
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "error"
        )));
        assert!(out.iter().any(|a| matches!(a, DriverAction::CloseStdin)));
    }

    #[test]
    fn compact_barrier_blocks_turn_start_until_thread_compacted_flushes() {
        let (mut drv, _) = ready_driver();
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        assert!(drv.is_compact_in_flight());
        let compact_id = sent_frames(&out)
            .iter()
            .find(|f| f["method"] == "thread/compact/start")
            .and_then(|f| f["id"].as_u64())
            .expect("compact rpc id");

        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "after compact".into(),
                images: vec![],
            },
            &mut out,
        );
        assert!(
            sent_frames(&out)
                .iter()
                .all(|f| f["method"] != "turn/start"),
            "turn/start must wait behind compact barrier: {:?}",
            sent_frames(&out)
        );

        // Immediate `{}` ack must NOT release the latch.
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "id": compact_id, "result": {} }),
            &mut out,
        );
        assert!(drv.is_compact_in_flight());
        assert!(
            sent_frames(&out)
                .iter()
                .all(|f| f["method"] != "turn/start"),
            "immediate compact ack must not flush queued prompt: {:?}",
            sent_frames(&out)
        );

        feed_json(
            &mut drv,
            &json!({ "method": "thread/compacted", "params": { "threadId": "thr-1" } }),
            &mut out,
        );
        assert!(!drv.is_compact_in_flight());
        assert!(
            sent_frames(&out)
                .iter()
                .any(|f| f["method"] == "turn/start"),
            "thread/compacted must flush queued prompt: {:?}",
            sent_frames(&out)
        );
    }

    #[test]
    fn compact_ack_first_waits_for_context_compaction_turn_error_or_timeout() {
        let start_compact = |drv: &mut CodexAppServerDriver| -> u64 {
            let mut out = Vec::new();
            drv.on_command(
                DriverCommand::Control {
                    control: SessionControl::Compact,
                },
                &mut out,
            );
            let id = sent_frames(&out)
                .iter()
                .find(|f| f["method"] == "thread/compact/start")
                .and_then(|f| f["id"].as_u64())
                .expect("compact rpc id");
            drv.on_command(
                DriverCommand::Prompt {
                    text: "continuation".into(),
                    images: vec![],
                },
                &mut out,
            );
            assert!(sent_frames(&out)
                .iter()
                .all(|f| f["method"] != "turn/start"));
            id
        };

        // 1. Real ack-first order: {} ack -> turn/started -> item/started(contextCompaction)
        //    -> item/completed(contextCompaction) -> turn/completed.
        let (mut drv, _) = ready_driver();
        let cid = start_compact(&mut drv);
        let mut out = Vec::new();
        feed_json(&mut drv, &json!({ "id": cid, "result": {} }), &mut out);
        assert!(drv.is_compact_in_flight());
        assert!(sent_frames(&out)
            .iter()
            .all(|f| f["method"] != "turn/start"));

        feed_json(
            &mut drv,
            &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "cmp-t1" } } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            &json!({ "method": "item/started", "params": { "threadId": "thr-1", "item": { "id": "cc-1", "type": "contextCompaction" } } }),
            &mut out,
        );
        assert!(
            !out.iter().any(|a| matches!(
                a,
                DriverAction::EmitFeed {
                    event: CanonicalEvent::ToolCall { .. },
                    ..
                }
            )),
            "contextCompaction item/started must not emit a bogus ToolCall"
        );
        feed_json(
            &mut drv,
            &json!({ "method": "item/completed", "params": { "threadId": "thr-1", "item": { "id": "cc-1", "type": "contextCompaction", "beforeTokens": 8000, "afterTokens": 1200 } } }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Compaction {
                    before_tokens: Some(8000),
                    after_tokens: Some(1200),
                    ..
                },
                ..
            }
        )));
        // Still waiting for the wrapping compaction turn to complete.
        assert!(drv.is_compact_in_flight());
        assert!(sent_frames(&out)
            .iter()
            .all(|f| f["method"] != "turn/start"));

        feed_json(
            &mut drv,
            &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "cmp-t1", "status": "completed" } } }),
            &mut out,
        );
        assert!(!drv.is_compact_in_flight());
        assert!(sent_frames(&out)
            .iter()
            .any(|f| f["method"] == "turn/start"));

        // 2. Standalone contextCompaction item/completed (no wrapping turn/started) flushes immediately.
        let (mut drv, _) = ready_driver();
        let cid = start_compact(&mut drv);
        out.clear();
        feed_json(&mut drv, &json!({ "id": cid, "result": {} }), &mut out);
        assert!(sent_frames(&out)
            .iter()
            .all(|f| f["method"] != "turn/start"));
        feed_json(
            &mut drv,
            &json!({ "method": "item/completed", "params": { "threadId": "thr-1", "item": { "id": "cc-2", "type": "contextCompaction" } } }),
            &mut out,
        );
        assert!(!drv.is_compact_in_flight());
        assert!(sent_frames(&out)
            .iter()
            .any(|f| f["method"] == "turn/start"));

        // 3. Compaction turn/started + turn/completed without contextCompaction item flushes.
        let (mut drv, _) = ready_driver();
        let cid = start_compact(&mut drv);
        out.clear();
        feed_json(&mut drv, &json!({ "id": cid, "result": {} }), &mut out);
        feed_json(
            &mut drv,
            &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "cmp-t3" } } }),
            &mut out,
        );
        assert!(sent_frames(&out)
            .iter()
            .all(|f| f["method"] != "turn/start"));
        feed_json(
            &mut drv,
            &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "cmp-t3", "status": "completed" } } }),
            &mut out,
        );
        assert!(!drv.is_compact_in_flight());
        assert!(sent_frames(&out)
            .iter()
            .any(|f| f["method"] == "turn/start"));

        // 4. RPC error and pre-ack timeout both clear latch and flush queued prompt.
        let (mut drv, _) = ready_driver();
        let cid = start_compact(&mut drv);
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "id": cid, "error": { "code": -32603, "message": "compact failed" } }),
            &mut out,
        );
        assert!(!drv.is_compact_in_flight());
        assert!(sent_frames(&out)
            .iter()
            .any(|f| f["method"] == "turn/start"));

        let (mut drv, _) = ready_driver();
        let _cid = start_compact(&mut drv);
        out.clear();
        drv.on_tick(drv.now_ms + drv.cfg.handshake_timeout_ms + 1, &mut out);
        assert!(!drv.is_compact_in_flight());
        assert!(sent_frames(&out)
            .iter()
            .any(|f| f["method"] == "turn/start"));

        // 5. Post-ack completion timeout (without and with a hung compaction turn) clears latch
        //    and resumes queued prompt.
        for with_turn in [false, true] {
            let (mut drv, _) = ready_driver();
            let cid = start_compact(&mut drv);
            out.clear();
            feed_json(&mut drv, &json!({ "id": cid, "result": {} }), &mut out);
            if with_turn {
                feed_json(
                    &mut drv,
                    &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "hung-t" } } }),
                    &mut out,
                );
            }
            assert!(sent_frames(&out)
                .iter()
                .all(|f| f["method"] != "turn/start"));
            let deadline = drv.now_ms + drv.compact_completion_timeout_ms();
            drv.on_tick(deadline.saturating_sub(1), &mut out);
            assert!(drv.is_compact_in_flight());
            assert!(sent_frames(&out)
                .iter()
                .all(|f| f["method"] != "turn/start"));

            drv.on_tick(deadline, &mut out);
            assert!(!drv.is_compact_in_flight());
            assert!(sent_frames(&out)
                .iter()
                .any(|f| f["method"] == "turn/start"));
            if with_turn {
                assert!(out.iter().any(|a| matches!(
                    a,
                    DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "compact_timeout"
                )));
            }
        }

        // 6. Prior active user turn completing while compact is in flight must NOT release the latch.
        let (mut drv, _) = ready_driver();
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "prior".into(),
                images: vec![],
            },
            &mut out,
        );
        let cid = start_compact(&mut drv);
        out.clear();
        feed_json(
            &mut drv,
            &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "prior-t", "status": "completed" } } }),
            &mut out,
        );
        feed_json(&mut drv, &json!({ "id": cid, "result": {} }), &mut out);
        assert!(drv.is_compact_in_flight());
        assert!(
            sent_frames(&out)
                .iter()
                .all(|f| f["method"] != "turn/start"),
            "prior user turn completing must not flush queued continuation: {:?}",
            sent_frames(&out)
        );
        feed_json(
            &mut drv,
            &json!({ "method": "item/completed", "params": { "threadId": "thr-1", "item": { "id": "cc-6", "type": "contextCompaction" } } }),
            &mut out,
        );
        assert!(!drv.is_compact_in_flight());
        assert!(sent_frames(&out)
            .iter()
            .any(|f| f["method"] == "turn/start"));
    }

    #[test]
    fn post_initialize_mcp_check_fails_fast_with_and_without_queued_prompt() {
        for queue_prompt in [false, true] {
            let mut drv = CodexAppServerDriver::new(AcpProfileCfg::default());
            let mut out = Vec::new();
            drv.on_start(
                &StartContext {
                    cwd: PathBuf::from("/repo"),
                    required_mcp_transports: vec!["http".into()],
                    now_ms: 1000,
                    ..Default::default()
                },
                &mut out,
            );
            if queue_prompt {
                drv.on_command(
                    DriverCommand::Prompt {
                        text: "queued".into(),
                        images: vec![],
                    },
                    &mut out,
                );
            }
            out.clear();
            feed_json(
                &mut drv,
                &json!({ "id": 1, "result": { "version": "1.0.0" } }),
                &mut out,
            );
            assert_eq!(drv.phase, CodexHandshakePhase::Failed);
            assert!(sent_frames(&out)
                .iter()
                .all(|f| f["method"] != "thread/start" && f["method"] != "turn/start"));
            assert!(out.iter().any(|a| matches!(
                a,
                DriverAction::EmitFeed {
                    event: CanonicalEvent::TurnEnd {
                        error_kind: Some(TurnErrorKind::ProtocolFatal),
                        ..
                    },
                    ..
                }
            )));
            assert!(out.iter().any(|a| matches!(a, DriverAction::CloseStdin)));
        }
    }

    #[test]
    fn late_turn_completed_after_compact_timeout_does_not_end_new_user_turn() {
        let start_compact_with_two_prompts = |drv: &mut CodexAppServerDriver| -> u64 {
            let mut out = Vec::new();
            drv.on_command(
                DriverCommand::Control {
                    control: SessionControl::Compact,
                },
                &mut out,
            );
            let cid = sent_frames(&out)
                .iter()
                .find(|f| f["method"] == "thread/compact/start")
                .and_then(|f| f["id"].as_u64())
                .expect("compact rpc id");
            for text in ["user-1", "user-2"] {
                drv.on_command(
                    DriverCommand::Prompt {
                        text: text.into(),
                        images: vec![],
                    },
                    &mut out,
                );
            }
            out.clear();
            feed_json(drv, &json!({ "id": cid, "result": {} }), &mut out);
            cid
        };

        let assert_ignored = |out: &[DriverAction], drv: &CodexAppServerDriver, ctx: &str| {
            assert!(
                !out.iter().any(|a| matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::TurnEnd { .. },
                        ..
                    }
                )),
                "{ctx}: stale turn/completed must not emit TurnEnd: {out:?}"
            );
            assert!(
                !out.iter()
                    .any(|a| matches!(a, DriverAction::Turn(TurnSignal::Ended { .. }))),
                "{ctx}: stale turn/completed must not emit TurnSignal::Ended: {out:?}"
            );
            assert!(
                sent_frames(out).iter().all(|f| f["method"] != "turn/start"),
                "{ctx}: stale turn/completed must not send concurrent turn/start: {:?}",
                sent_frames(out)
            );
            assert!(drv.turn_active, "{ctx}: new user turn must stay active");
            assert_eq!(
                drv.pending_prompts.len(),
                1,
                "{ctx}: user-2 must stay queued"
            );
        };

        for status in ["completed", "interrupted"] {
            // 1. Before the new user turn's ID is known (active_turn_id == None, turn_start_rpc_id.is_some()).
            let (mut drv, _) = ready_driver();
            start_compact_with_two_prompts(&mut drv);
            let mut out = Vec::new();
            feed_json(
                &mut drv,
                &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "hung-t" } } }),
                &mut out,
            );
            let deadline = drv.now_ms + drv.compact_completion_timeout_ms();
            out.clear();
            drv.on_tick(deadline, &mut out);
            let u1_rpc = sent_frames(&out)
                .iter()
                .find(|f| f["method"] == "turn/start")
                .and_then(|f| f["id"].as_u64())
                .expect("user-1 turn/start sent after compact timeout");
            assert!(drv.active_turn_id().is_none());
            assert!(drv.turn_start_rpc_id.is_some());

            // Late turn/started and turn/completed for the abandoned compaction turn are ignored.
            out.clear();
            feed_json(
                &mut drv,
                &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "hung-t" } } }),
                &mut out,
            );
            assert!(
                drv.active_turn_id().is_none(),
                "late turn/started for abandoned turn must not set active_turn_id ({status})"
            );
            feed_json(
                &mut drv,
                &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "hung-t", "status": status } } }),
                &mut out,
            );
            assert_ignored(&out, &drv, &format!("before-id/{status}"));

            // Real user-1 reply + completion finishes user-1 and flushes user-2.
            out.clear();
            feed_json(
                &mut drv,
                &json!({ "id": u1_rpc, "result": { "turn": { "id": "user-t1" } } }),
                &mut out,
            );
            feed_json(
                &mut drv,
                &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "user-t1", "status": "completed" } } }),
                &mut out,
            );
            assert!(out.iter().any(|a| matches!(
                a,
                DriverAction::EmitFeed {
                    event: CanonicalEvent::TurnEnd { stop_reason, .. },
                    ..
                } if stop_reason == "end_turn"
            )));
            assert!(sent_frames(&out)
                .iter()
                .any(|f| f["method"] == "turn/start"));
            assert_eq!(drv.pending_prompts.len(), 0);

            // 2. After the new user turn's ID is known (active_turn_id == Some("user-t1")).
            let (mut drv, _) = ready_driver();
            start_compact_with_two_prompts(&mut drv);
            out.clear();
            feed_json(
                &mut drv,
                &json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "hung-t" } } }),
                &mut out,
            );
            let deadline = drv.now_ms + drv.compact_completion_timeout_ms();
            out.clear();
            drv.on_tick(deadline, &mut out);
            let u1_rpc = sent_frames(&out)
                .iter()
                .find(|f| f["method"] == "turn/start")
                .and_then(|f| f["id"].as_u64())
                .expect("user-1 turn/start");
            out.clear();
            feed_json(
                &mut drv,
                &json!({ "id": u1_rpc, "result": { "turn": { "id": "user-t1" } } }),
                &mut out,
            );
            assert_eq!(drv.active_turn_id(), Some("user-t1"));

            out.clear();
            feed_json(
                &mut drv,
                &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "hung-t", "status": status } } }),
                &mut out,
            );
            feed_json(
                &mut drv,
                &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "other-stale", "status": status } } }),
                &mut out,
            );
            assert_ignored(&out, &drv, &format!("after-id/{status}"));
            assert_eq!(drv.active_turn_id(), Some("user-t1"));

            out.clear();
            feed_json(
                &mut drv,
                &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "user-t1", "status": "completed" } } }),
                &mut out,
            );
            assert!(out.iter().any(|a| matches!(
                a,
                DriverAction::EmitFeed {
                    event: CanonicalEvent::TurnEnd { stop_reason, .. },
                    ..
                } if stop_reason == "end_turn"
            )));
            assert!(sent_frames(&out)
                .iter()
                .any(|f| f["method"] == "turn/start"));
            assert_eq!(drv.pending_prompts.len(), 0);

            // 3. Compaction timed out before any turn/started arrived (compact_turn_started == false).
            let (mut drv, _) = ready_driver();
            start_compact_with_two_prompts(&mut drv);
            let deadline = drv.now_ms + drv.compact_completion_timeout_ms();
            out.clear();
            drv.on_tick(deadline, &mut out);
            let u1_rpc = sent_frames(&out)
                .iter()
                .find(|f| f["method"] == "turn/start")
                .and_then(|f| f["id"].as_u64())
                .expect("user-1 turn/start");
            assert!(drv.expect_late_compact_completion);

            out.clear();
            feed_json(
                &mut drv,
                &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "late-cmp", "status": status } } }),
                &mut out,
            );
            assert_ignored(&out, &drv, &format!("no-turn-started/{status}"));

            out.clear();
            feed_json(
                &mut drv,
                &json!({ "id": u1_rpc, "result": { "turn": { "id": "user-t1" } } }),
                &mut out,
            );
            feed_json(
                &mut drv,
                &json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "user-t1", "status": "completed" } } }),
                &mut out,
            );
            assert!(out.iter().any(|a| matches!(
                a,
                DriverAction::EmitFeed {
                    event: CanonicalEvent::TurnEnd { stop_reason, .. },
                    ..
                } if stop_reason == "end_turn"
            )));
            assert!(sent_frames(&out)
                .iter()
                .any(|f| f["method"] == "turn/start"));
            assert_eq!(drv.pending_prompts.len(), 0);
        }
    }
}
