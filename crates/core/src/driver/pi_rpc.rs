//! Sans-I/O driver for `pi --mode rpc` (`@earendil-works/pi-coding-agent`).
//!
//! Pure synchronous state machine (zero I/O, zero locks, zero `tokio`), owned exclusively by a
//! daemon `out-mux-<k>` shard thread via [`crate::driver::SessionDriver`].
//!
//! Key protocol rules (verified against `docs/research/cli-agents/pi.md` and
//! `crates/core/tests/fixtures/acp/pi.json`):
//! - Split stdout strictly on LF (`b'\n'`) via [`LineSplitter`] so `U+2028`/`U+2029` inside JSON
//!   strings are preserved intact.
//! - Open with `get_state`, then fetch `get_available_models` and `get_commands`.
//! - Treat `agent_settled` (not `agent_end`) as the true end-of-turn boundary, unless the
//!   `prompt` response returns `data.disposition == "handled"`.
//! - Pi has no built-in tool approval gate (`has_approval_gate = false`). Interactive
//!   `extension_ui_request` dialogs (`confirm`, `select`, `input`, `editor`) map to
//!   `PermissionRequest` / `ElicitationRequest` with fail-closed `extension_ui_response` replies.

use crate::acp::AcpProfileCfg;
use crate::driver::common::{BlobSpillPolicy, LineSplitter, RpcCorrelationTable, SplitEvent};
use crate::driver::guard::classify_turn_error;
use crate::driver::{
    DriverAction, DriverCommand, DriverError, HostReply, SessionDriver, SpillId, StartContext,
    TurnSignal, MAX_INFLIGHT_RPC, MAX_PENDING_PROMPTS,
};
use protoagent_protocol::events::{
    CanonicalEvent, ConfigOptionChoice, NormalizedConfigOption, PermissionOption,
    SessionCapabilities, SlashCommandInfo, TokenUsage, TurnErrorKind, UsageScope,
};
use protoagent_protocol::{BlobRef, PermissionDecision, PermissionScope, SessionControl};
use serde_json::value::RawValue;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};

/// Allowlisted Pi thinking levels (`docs/research/cli-agents/pi.md` §2).
const ALLOWED_THINKING_LEVELS: [&str; 7] =
    ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Fallback compaction completion timeout when `handshake_timeout_ms == 0`.
const DEFAULT_COMPACT_TIMEOUT_MS: u64 = 60_000;

/// Maximum number of options retained for a `select` extension UI dialog.
const MAX_SELECT_OPTIONS: usize = 128;

/// Handshake lifecycle phase of [`PiRpcDriver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiHandshakePhase {
    Uninitialized,
    Initializing {
        started_ms: u64,
        timeout_ms: u64,
        timed_out: bool,
    },
    Ready,
    Failed,
}

#[derive(Debug, Clone)]
enum PendingRpc {
    GetState,
    GetAvailableModels,
    GetCommands,
    Prompt,
    Steer,
    Abort,
    Compact,
    SetModel {
        provider: Option<String>,
        model_id: String,
    },
    SetThinkingLevel {
        level: String,
    },
    ExtCommand {
        namespace: String,
        kind: String,
    },
}

impl PendingRpc {
    const fn expected_command(&self) -> Option<&'static str> {
        match self {
            Self::GetState => Some("get_state"),
            Self::GetAvailableModels => Some("get_available_models"),
            Self::GetCommands => Some("get_commands"),
            Self::Prompt => Some("prompt"),
            Self::Steer => Some("steer"),
            Self::Abort => Some("abort"),
            Self::Compact => Some("compact"),
            Self::SetModel { .. } => Some("set_model"),
            Self::SetThinkingLevel { .. } => Some("set_thinking_level"),
            Self::ExtCommand { .. } => None,
        }
    }
}

#[derive(Debug, Clone)]
struct PendingConfirm {
    deadline_ms: Option<u64>,
}

#[derive(Debug, Clone)]
enum PendingUiKind {
    Select { options: Vec<String> },
    Input,
    Editor,
}

#[derive(Debug, Clone)]
struct PendingUiDialog {
    kind: PendingUiKind,
    deadline_ms: Option<u64>,
}

/// Pure synchronous driver implementing `pi --mode rpc`.
pub struct PiRpcDriver {
    cfg: AcpProfileCfg,
    splitter: LineSplitter,
    rpc: RpcCorrelationTable<PendingRpc>,
    blob_policy: BlobSpillPolicy,
    phase: PiHandshakePhase,
    ctx: StartContext,
    now_ms: u64,
    session_id: Option<String>,
    model_id: Option<String>,
    provider: Option<String>,
    /// `(provider, model_id, display_label)` entries returned by `get_available_models`.
    available_models: Vec<(Option<String>, String, String)>,
    thinking_level: String,
    turn_active: bool,
    agent_started: bool,
    prompt_rpc_id: Option<u64>,
    turn_started_emitted: bool,
    auth_blocked: bool,
    handshake_error: Option<(String, TurnErrorKind)>,
    abort_rpc_id: Option<u64>,
    pending_abort: bool,
    compact_in_flight: bool,
    compact_rpc_id: Option<u64>,
    compact_deadline_ms: Option<u64>,
    compaction_emitted_in_rpc: bool,
    suppress_next_compaction_end: bool,
    prompt_deadline_ms: Option<u64>,
    config_barriers_in_flight: usize,
    streamed_text_this_message: bool,
    usage_emitted_this_message: bool,
    current_message_id: Option<String>,
    last_turn_error: Option<String>,
    pending_prompts: VecDeque<(String, Vec<BlobRef>)>,
    pending_controls: VecDeque<SessionControl>,
    pending_permissions: HashMap<String, PendingConfirm>,
    pending_elicitations: HashMap<String, PendingUiDialog>,
    next_spill_id: u64,
    pending_spills: HashMap<SpillId, (Option<String>, CanonicalEvent)>,
}

impl PiRpcDriver {
    pub fn new(cfg: AcpProfileCfg) -> Self {
        Self {
            cfg,
            splitter: LineSplitter::default(),
            rpc: RpcCorrelationTable::default(),
            blob_policy: BlobSpillPolicy::default(),
            phase: PiHandshakePhase::Uninitialized,
            ctx: StartContext::default(),
            now_ms: 0,
            session_id: None,
            model_id: None,
            provider: None,
            available_models: Vec::new(),
            thinking_level: "off".into(),
            turn_active: false,
            agent_started: false,
            prompt_rpc_id: None,
            turn_started_emitted: false,
            auth_blocked: false,
            handshake_error: None,
            abort_rpc_id: None,
            pending_abort: false,
            compact_in_flight: false,
            compact_rpc_id: None,
            compact_deadline_ms: None,
            compaction_emitted_in_rpc: false,
            suppress_next_compaction_end: false,
            prompt_deadline_ms: None,
            config_barriers_in_flight: 0,
            streamed_text_this_message: false,
            usage_emitted_this_message: false,
            current_message_id: None,
            last_turn_error: None,
            pending_prompts: VecDeque::new(),
            pending_controls: VecDeque::new(),
            pending_permissions: HashMap::new(),
            pending_elicitations: HashMap::new(),
            next_spill_id: 1,
            pending_spills: HashMap::new(),
        }
    }

    /// Current handshake lifecycle phase (useful for diagnostics and tests).
    pub const fn phase(&self) -> &PiHandshakePhase {
        &self.phase
    }

    /// Active Pi session ID once `get_state` completes.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn capabilities() -> SessionCapabilities {
        SessionCapabilities {
            can_steer: true,
            can_fork: false,
            can_resume: true,
            can_list: false,
            can_set_model: true,
            can_set_mode: false,
            can_set_effort: true,
            supports_images: false,
            supports_audio: false,
            supports_elicitation: true,
            supports_subagents: false,
            has_approval_gate: false,
            can_compact: true,
            mcp_http: false,
            mcp_sse: false,
        }
    }

    fn compact_timeout_ms(&self) -> u64 {
        if self.cfg.handshake_timeout_ms == 0 {
            DEFAULT_COMPACT_TIMEOUT_MS
        } else {
            self.cfg.handshake_timeout_ms.saturating_mul(6)
        }
    }

    fn current_model_value(&self) -> Option<String> {
        let model = self.model_id.as_deref()?;
        match self.provider.as_deref() {
            Some(p) if !p.is_empty() && !model.contains('/') => Some(format!("{p}/{model}")),
            _ => Some(model.to_string()),
        }
    }

    fn current_config_options(&self) -> Vec<NormalizedConfigOption> {
        let model_choices = self
            .available_models
            .iter()
            .map(|(provider, id, label)| {
                let value = match provider.as_deref() {
                    Some(p) if !p.is_empty() && !id.contains('/') => format!("{p}/{id}"),
                    _ => id.clone(),
                };
                ConfigOptionChoice {
                    value,
                    label: label.clone(),
                    description: None,
                }
            })
            .collect();
        let thinking_choices = ALLOWED_THINKING_LEVELS
            .iter()
            .map(|lvl| ConfigOptionChoice {
                value: (*lvl).to_string(),
                label: (*lvl).to_string(),
                description: None,
            })
            .collect();
        vec![
            NormalizedConfigOption {
                id: "model".into(),
                category: "model".into(),
                label: "Model".into(),
                current_value: self.current_model_value(),
                choices: model_choices,
            },
            NormalizedConfigOption {
                id: "thinkingLevel".into(),
                category: "thought_level".into(),
                label: "Thinking level".into(),
                current_value: Some(self.thinking_level.clone()),
                choices: thinking_choices,
            },
        ]
    }

    fn reset_state(&mut self) {
        self.splitter = LineSplitter::default();
        self.rpc = RpcCorrelationTable::default();
        self.session_id = None;
        self.model_id = None;
        self.provider = None;
        self.available_models.clear();
        self.thinking_level = "off".into();
        self.turn_active = false;
        self.agent_started = false;
        self.prompt_rpc_id = None;
        self.turn_started_emitted = false;
        self.auth_blocked = false;
        self.handshake_error = None;
        self.abort_rpc_id = None;
        self.pending_abort = false;
        self.compact_in_flight = false;
        self.compact_rpc_id = None;
        self.compact_deadline_ms = None;
        self.compaction_emitted_in_rpc = false;
        self.suppress_next_compaction_end = false;
        self.prompt_deadline_ms = None;
        self.config_barriers_in_flight = 0;
        self.streamed_text_this_message = false;
        self.usage_emitted_this_message = false;
        self.current_message_id = None;
        self.last_turn_error = None;
        self.pending_prompts.clear();
        self.pending_controls.clear();
        self.pending_permissions.clear();
        self.pending_elicitations.clear();
        self.pending_spills.clear();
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

    fn send_rpc(
        &mut self,
        cmd_type: &str,
        mut body: Map<String, Value>,
        meta: PendingRpc,
        timeout_ms: u64,
        is_control_reply: bool,
        out: &mut Vec<DriverAction>,
    ) -> Option<u64> {
        let id = self.rpc.insert(self.now_ms, timeout_ms, meta)?;
        body.insert("id".into(), Value::String(id.to_string()));
        body.insert("type".into(), Value::String(cmd_type.to_string()));
        let mut bytes = serde_json::to_vec(&Value::Object(body)).unwrap_or_default();
        bytes.push(b'\n');
        out.push(DriverAction::WriteStdin {
            bytes,
            is_control_reply,
        });
        Some(id)
    }

    fn send_ui_response(id: &str, payload: Value, out: &mut Vec<DriverAction>) {
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String("extension_ui_response".into()));
        obj.insert("id".into(), Value::String(id.to_string()));
        if let Value::Object(fields) = payload {
            for (k, v) in fields {
                if k != "type" && k != "id" {
                    obj.insert(k, v);
                }
            }
        }
        let mut bytes = serde_json::to_vec(&Value::Object(obj)).unwrap_or_default();
        bytes.push(b'\n');
        out.push(DriverAction::WriteStdin {
            bytes,
            is_control_reply: true,
        });
    }

    fn fail_handshake(
        &mut self,
        prefix: &str,
        message: String,
        err_kind: TurnErrorKind,
        out: &mut Vec<DriverAction>,
    ) {
        let detail = format!("{prefix}: {message}");
        self.phase = PiHandshakePhase::Failed;
        self.handshake_error = Some((detail.clone(), err_kind.clone()));
        self.pending_controls.clear();
        self.config_barriers_in_flight = 0;
        self.compact_in_flight = false;
        self.compact_rpc_id = None;
        self.compact_deadline_ms = None;
        self.compaction_emitted_in_rpc = false;
        self.suppress_next_compaction_end = false;
        self.prompt_deadline_ms = None;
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

    fn has_pending_ui_dialog(&self) -> bool {
        !self.pending_permissions.is_empty() || !self.pending_elicitations.is_empty()
    }

    fn refresh_prompt_deadline_after_dialog(&mut self) {
        if self.prompt_rpc_id.is_some()
            && !self.agent_started
            && !self.has_pending_ui_dialog()
            && self.cfg.handshake_timeout_ms > 0
        {
            self.prompt_deadline_ms =
                Some(self.now_ms.saturating_add(self.cfg.handshake_timeout_ms));
        }
    }

    fn finish_turn_state(&mut self, out: &mut Vec<DriverAction>) {
        self.turn_active = false;
        self.agent_started = false;
        if let Some(pid) = self.prompt_rpc_id.take() {
            let _ = self.rpc.take(pid);
        }
        if let Some(aid) = self.abort_rpc_id.take() {
            let _ = self.rpc.take(aid);
        }
        self.prompt_deadline_ms = None;
        self.turn_started_emitted = false;
        self.pending_abort = false;
        self.streamed_text_this_message = false;
        self.usage_emitted_this_message = false;
        self.current_message_id = None;
        self.last_turn_error = None;
        self.cancel_pending_requests(out);
    }

    fn cancel_pending_requests(&mut self, out: &mut Vec<DriverAction>) {
        let permissions: Vec<String> = self.pending_permissions.drain().map(|(k, _)| k).collect();
        for request_id in permissions {
            Self::send_ui_response(&request_id, json!({ "cancelled": true }), out);
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::PermissionResolved {
                    request_id,
                    outcome: "cancelled".into(),
                },
            });
        }
        let elicitations: Vec<String> = self.pending_elicitations.drain().map(|(k, _)| k).collect();
        for request_id in elicitations {
            Self::send_ui_response(&request_id, json!({ "cancelled": true }), out);
            Self::emit_notice(
                None,
                "internal",
                format!("elicitation_resolved:{request_id}"),
                out,
            );
        }
    }

    fn expire_pending_ui_dialogs(&mut self, now_ms: u64, out: &mut Vec<DriverAction>) {
        let mut expired_any = false;
        let expired_perms: Vec<String> = self
            .pending_permissions
            .iter()
            .filter(|(_, p)| p.deadline_ms.is_some_and(|d| now_ms >= d))
            .map(|(k, _)| k.clone())
            .collect();
        for request_id in expired_perms {
            expired_any = true;
            self.pending_permissions.remove(&request_id);
            Self::send_ui_response(&request_id, json!({ "cancelled": true }), out);
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::PermissionResolved {
                    request_id,
                    outcome: "cancelled".into(),
                },
            });
        }
        let expired_elicits: Vec<String> = self
            .pending_elicitations
            .iter()
            .filter(|(_, e)| e.deadline_ms.is_some_and(|d| now_ms >= d))
            .map(|(k, _)| k.clone())
            .collect();
        for request_id in expired_elicits {
            expired_any = true;
            self.pending_elicitations.remove(&request_id);
            Self::send_ui_response(&request_id, json!({ "cancelled": true }), out);
            Self::emit_notice(
                None,
                "internal",
                format!("elicitation_resolved:{request_id}"),
                out,
            );
        }
        if expired_any {
            self.refresh_prompt_deadline_after_dialog();
        }
    }

    fn maybe_spill_tool_update(
        &mut self,
        scope_id: Option<String>,
        id: String,
        status: &'static str,
        output_text: Option<String>,
        is_error: bool,
        out: &mut Vec<DriverAction>,
    ) {
        if let Some(text) = output_text {
            if self.blob_policy.should_spill(text.len()) {
                let preview = self.blob_policy.make_preview(&text);
                let spill_id = SpillId(self.next_spill_id);
                self.next_spill_id = self.next_spill_id.saturating_add(1);
                let ev = CanonicalEvent::ToolUpdate {
                    id,
                    status: Some(status.into()),
                    output: Some(preview.clone()),
                    output_blob: None,
                    is_error,
                    patch: None,
                    patch_blob: None,
                };
                self.pending_spills.insert(spill_id, (scope_id, ev));
                out.push(DriverAction::SpillBlob {
                    spill_id,
                    mime: "text/plain".into(),
                    preview,
                    bytes: text.into_bytes(),
                });
                return;
            }
            out.push(DriverAction::EmitFeed {
                scope_id,
                event: CanonicalEvent::ToolUpdate {
                    id,
                    status: Some(status.into()),
                    output: Some(text),
                    output_blob: None,
                    is_error,
                    patch: None,
                    patch_blob: None,
                },
            });
        } else {
            out.push(DriverAction::EmitFeed {
                scope_id,
                event: CanonicalEvent::ToolUpdate {
                    id,
                    status: Some(status.into()),
                    output: None,
                    output_blob: None,
                    is_error,
                    patch: None,
                    patch_blob: None,
                },
            });
        }
    }

    fn send_abort_if_possible(&mut self, out: &mut Vec<DriverAction>) {
        if self.abort_rpc_id.is_some() || (!self.turn_active && !self.agent_started) {
            return;
        }
        if let Some(aid) = self.send_rpc(
            "abort",
            Map::new(),
            PendingRpc::Abort,
            self.cfg.handshake_timeout_ms,
            true,
            out,
        ) {
            self.abort_rpc_id = Some(aid);
            self.pending_abort = false;
        } else {
            self.pending_abort = true;
            Self::emit_notice(
                None,
                "warning",
                "Pi abort deferred: in-flight RPC table is full",
                out,
            );
        }
    }

    fn retry_deferred_after_rpc_slot(&mut self, out: &mut Vec<DriverAction>) {
        if self.pending_abort {
            self.send_abort_if_possible(out);
        }
        self.flush_pending_prompt(out);
    }

    fn flush_pending_prompt(&mut self, out: &mut Vec<DriverAction>) {
        if self.phase != PiHandshakePhase::Ready
            || self.auth_blocked
            || self.compact_in_flight
            || self.config_barriers_in_flight > 0
            || self.turn_active
            || self.prompt_rpc_id.is_some()
        {
            return;
        }

        while let Some((text, images)) = self.pending_prompts.front() {
            if !images.is_empty() {
                Self::emit_notice(
                    None,
                    "warning",
                    "omitted image attachment(s): Pi RPC driver does not inline BlobRef bytes yet",
                    out,
                );
            }
            if text.is_empty() && !images.is_empty() {
                self.pending_prompts.pop_front();
                continue;
            }
            let text = text.clone();
            let mut body = Map::new();
            body.insert("message".into(), Value::String(text.clone()));
            // `timeout_ms = 0`: `prompt_deadline_ms` enforces the pre-start timeout so open
            // `extension_ui_request` dialogs can pause and restart it cleanly.
            if let Some(rpc_id) = self.send_rpc("prompt", body, PendingRpc::Prompt, 0, false, out) {
                self.pending_prompts.pop_front();
                self.prompt_rpc_id = Some(rpc_id);
                self.prompt_deadline_ms = (self.cfg.handshake_timeout_ms > 0)
                    .then(|| self.now_ms.saturating_add(self.cfg.handshake_timeout_ms));
                self.turn_active = true;
                self.agent_started = false;
                self.turn_started_emitted = true;
                self.last_turn_error = None;
                self.streamed_text_this_message = false;
                self.usage_emitted_this_message = false;
                self.current_message_id = None;
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::User {
                        text,
                        attachments: Vec::new(),
                    },
                });
                out.push(DriverAction::Turn(TurnSignal::Started));
            } else {
                Self::emit_notice(
                    None,
                    "warning",
                    "Pi prompt deferred: in-flight RPC table is full",
                    out,
                );
            }
            return;
        }
    }

    fn handle_line(&mut self, line: &str, out: &mut Vec<DriverAction>) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            Self::emit_notice(
                None,
                "warning",
                "ignored malformed non-JSON line from Pi RPC",
                out,
            );
            return;
        };
        if !msg.is_object() {
            Self::emit_notice(
                None,
                "warning",
                "ignored malformed non-object frame from Pi RPC",
                out,
            );
            return;
        }
        let frame_type = msg
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match frame_type.as_str() {
            "response" => self.handle_response(msg, out),
            "extension_ui_request" => self.handle_extension_ui_request(msg, out),
            other => self.handle_event(other, msg, out),
        }
    }

    fn handle_response(&mut self, msg: Value, out: &mut Vec<DriverAction>) {
        let id_opt = msg.get("id").and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        });
        let Some(id) = id_opt else {
            return;
        };
        let Some(pending) = self.rpc.take(id) else {
            return;
        };
        let resp_cmd = msg.get("command").and_then(Value::as_str);
        if let (Some(expected), Some(got)) = (pending.expected_command(), resp_cmd) {
            if expected != got {
                let detail =
                    format!("Pi response id {id} command mismatch: expected {expected}, got {got}");
                match pending {
                    PendingRpc::GetState => {
                        self.fail_handshake(
                            "Pi handshake protocol error",
                            detail,
                            TurnErrorKind::ProtocolFatal,
                            out,
                        );
                        return;
                    }
                    PendingRpc::Prompt if self.prompt_rpc_id == Some(id) && !self.agent_started => {
                        self.finish_turn_state(out);
                        Self::emit_notice(None, "warning", detail.clone(), out);
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::TurnEnd {
                                stop_reason: "error".into(),
                                error: Some(detail),
                                error_kind: Some(TurnErrorKind::ProtocolFatal),
                                usage: None,
                            },
                        });
                        out.push(DriverAction::Turn(TurnSignal::Ended {
                            stop_reason: "error".into(),
                        }));
                    }
                    _ => {
                        Self::emit_notice(None, "warning", detail, out);
                        // Release any latch held by the mismatched slot without corrupting active state.
                        self.release_rpc_latch_on_error(id, &pending, out);
                    }
                }
                self.retry_deferred_after_rpc_slot(out);
                return;
            }
        }

        let success = msg.get("success").and_then(Value::as_bool).unwrap_or(false);
        if !success {
            let err_msg = msg
                .get("error")
                .and_then(|e| {
                    e.as_str()
                        .or_else(|| e.get("message").and_then(Value::as_str))
                })
                .unwrap_or("unknown error")
                .to_string();
            let err_kind = classify_turn_error(None, &err_msg, None);
            match pending {
                PendingRpc::GetState => {
                    self.fail_handshake("Pi get_state failed", err_msg, err_kind, out);
                    return;
                }
                PendingRpc::GetAvailableModels | PendingRpc::GetCommands => {}
                PendingRpc::Prompt => {
                    if self.prompt_rpc_id != Some(id) {
                        self.retry_deferred_after_rpc_slot(out);
                        return;
                    }
                    self.finish_turn_state(out);
                    if err_kind == TurnErrorKind::Auth {
                        self.auth_blocked = true;
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::AuthRequired {
                                message: err_msg.clone(),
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
                            error: Some(err_msg),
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
                PendingRpc::Abort => {
                    if self.abort_rpc_id == Some(id) {
                        self.abort_rpc_id = None;
                    }
                    Self::emit_notice(None, "warning", format!("Pi abort failed: {err_msg}"), out);
                }
                PendingRpc::Compact => {
                    if self.compact_rpc_id == Some(id) {
                        self.compact_rpc_id = None;
                        self.compact_in_flight = false;
                        self.compact_deadline_ms = None;
                        self.compaction_emitted_in_rpc = false;
                        self.suppress_next_compaction_end = false;
                    }
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("Pi compact failed: {err_msg}"),
                        out,
                    );
                }
                PendingRpc::SetModel { .. } => {
                    self.config_barriers_in_flight =
                        self.config_barriers_in_flight.saturating_sub(1);
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("Pi set_model failed: {err_msg}"),
                        out,
                    );
                }
                PendingRpc::SetThinkingLevel { .. } => {
                    self.config_barriers_in_flight =
                        self.config_barriers_in_flight.saturating_sub(1);
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("Pi set_thinking_level failed: {err_msg}"),
                        out,
                    );
                }
                PendingRpc::Steer => {
                    Self::emit_notice(None, "warning", format!("Pi steer failed: {err_msg}"), out);
                }
                PendingRpc::ExtCommand { namespace, kind } => {
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("Pi extension command {namespace}/{kind} failed: {err_msg}"),
                        out,
                    );
                }
            }
            self.retry_deferred_after_rpc_slot(out);
            return;
        }

        let data = msg.get("data").unwrap_or(&Value::Null);
        match pending {
            PendingRpc::GetState => self.on_get_state_ok(data, out),
            PendingRpc::GetAvailableModels => {
                self.on_available_models_ok(data, out);
            }
            PendingRpc::GetCommands => {
                self.on_commands_ok(data, out);
            }
            PendingRpc::Prompt => {
                if self.prompt_rpc_id != Some(id) {
                    self.retry_deferred_after_rpc_slot(out);
                    return;
                }
                self.prompt_rpc_id = None;
                self.prompt_deadline_ms = None;
                let disposition = data.get("disposition").and_then(Value::as_str);
                if disposition == Some("handled") {
                    self.finish_turn_state(out);
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: "end_turn".into(),
                            error: None,
                            error_kind: None,
                            usage: None,
                        },
                    });
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: "end_turn".into(),
                    }));
                } else if self.pending_abort {
                    self.send_abort_if_possible(out);
                }
            }
            PendingRpc::Abort => {
                if self.abort_rpc_id == Some(id) {
                    self.abort_rpc_id = None;
                }
            }
            PendingRpc::Compact => {
                if self.compact_rpc_id != Some(id) {
                    self.retry_deferred_after_rpc_slot(out);
                    return;
                }
                self.compact_rpc_id = None;
                let already_emitted = self.compaction_emitted_in_rpc;
                self.compaction_emitted_in_rpc = false;
                self.compact_in_flight = false;
                self.compact_deadline_ms = None;
                if !already_emitted {
                    self.suppress_next_compaction_end = true;
                    let before_tokens = data
                        .get("tokensBefore")
                        .or_else(|| data.get("beforeTokens"))
                        .and_then(Value::as_u64);
                    let after_tokens = data
                        .get("tokensAfter")
                        .or_else(|| data.get("afterTokens"))
                        .and_then(Value::as_u64);
                    let summary = data
                        .get("summary")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Compaction {
                            before_tokens,
                            after_tokens,
                            summary,
                        },
                    });
                }
            }
            PendingRpc::SetModel { provider, model_id } => {
                self.config_barriers_in_flight = self.config_barriers_in_flight.saturating_sub(1);
                if let Some(p) = data
                    .get("provider")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && *s != "unknown")
                    .map(str::to_string)
                    .or(provider)
                {
                    self.provider = Some(p);
                }
                let resolved_id = data
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && *s != "unknown")
                    .map(str::to_string)
                    .unwrap_or(model_id);
                self.model_id = Some(resolved_id);
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::ConfigUpdate {
                        config_options: self.current_config_options(),
                    },
                });
            }
            PendingRpc::SetThinkingLevel { level } => {
                self.config_barriers_in_flight = self.config_barriers_in_flight.saturating_sub(1);
                let resolved = data
                    .get("thinkingLevel")
                    .and_then(Value::as_str)
                    .filter(|l| is_allowed_thinking_level(l))
                    .unwrap_or(&level);
                self.thinking_level = resolved.to_string();
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::ConfigUpdate {
                        config_options: self.current_config_options(),
                    },
                });
            }
            PendingRpc::Steer => {}
            PendingRpc::ExtCommand { namespace, kind } => {
                let emit_ext = match data {
                    Value::Object(map) => !map.is_empty(),
                    Value::Array(arr) => !arr.is_empty(),
                    _ => false,
                };
                if emit_ext {
                    let raw = RawValue::from_string(data.to_string()).unwrap_or_else(|_| {
                        RawValue::from_string("null".into()).expect("static json")
                    });
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Ext {
                            namespace,
                            kind,
                            payload: raw,
                        },
                    });
                }
            }
        }
        self.retry_deferred_after_rpc_slot(out);
    }

    fn release_rpc_latch_on_error(
        &mut self,
        id: u64,
        pending: &PendingRpc,
        _out: &mut Vec<DriverAction>,
    ) {
        match pending {
            PendingRpc::Prompt => {
                if self.prompt_rpc_id == Some(id) {
                    self.prompt_rpc_id = None;
                    self.prompt_deadline_ms = None;
                }
            }
            PendingRpc::Abort => {
                if self.abort_rpc_id == Some(id) {
                    self.abort_rpc_id = None;
                }
            }
            PendingRpc::Compact => {
                if self.compact_rpc_id == Some(id) {
                    self.compact_rpc_id = None;
                    self.compact_in_flight = false;
                    self.compact_deadline_ms = None;
                    self.compaction_emitted_in_rpc = false;
                    self.suppress_next_compaction_end = false;
                }
            }
            PendingRpc::SetModel { .. } | PendingRpc::SetThinkingLevel { .. } => {
                self.config_barriers_in_flight = self.config_barriers_in_flight.saturating_sub(1);
            }
            PendingRpc::GetState
            | PendingRpc::GetAvailableModels
            | PendingRpc::GetCommands
            | PendingRpc::Steer
            | PendingRpc::ExtCommand { .. } => {}
        }
    }

    fn on_get_state_ok(&mut self, data: &Value, out: &mut Vec<DriverAction>) {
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
                    "Pi MCP transport check failed",
                    msg.clone(),
                    TurnErrorKind::ProtocolFatal,
                    out,
                );
                if !had_prompts {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: "mcp_unsupported".into(),
                            error: Some(format!("Pi MCP transport check failed: {msg}")),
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

        let sid = data
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        if let Some(expected) = self.ctx.resume_id.as_deref().filter(|s| !s.is_empty()) {
            if sid.is_empty() || sid != expected {
                let got = if sid.is_empty() {
                    "<none>"
                } else {
                    sid.as_str()
                };
                let msg =
                    format!("expected stored session \"{expected}\", but Pi opened \"{got}\"");
                let had_prompts = !self.pending_prompts.is_empty();
                self.fail_handshake(
                    "Pi resume failed",
                    msg.clone(),
                    TurnErrorKind::ProtocolFatal,
                    out,
                );
                if !had_prompts {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: "resume_failed".into(),
                            error: Some(format!("Pi resume failed: {msg}")),
                            error_kind: Some(TurnErrorKind::ProtocolFatal),
                            usage: None,
                        },
                    });
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: "resume_failed".into(),
                    }));
                }
                return;
            }
        }
        if let Some(model) = data.get("model") {
            self.model_id = model
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "unknown")
                .map(str::to_string);
            self.provider = model
                .get("provider")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "unknown")
                .map(str::to_string);
        }
        if let Some(level) = data
            .get("thinkingLevel")
            .and_then(Value::as_str)
            .filter(|l| is_allowed_thinking_level(l))
        {
            self.thinking_level = level.to_string();
        }
        if data
            .get("isCompacting")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            self.compact_in_flight = true;
            self.compact_deadline_ms = Some(self.now_ms.saturating_add(self.compact_timeout_ms()));
        }
        if data
            .get("isStreaming")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            self.turn_active = true;
            self.agent_started = true;
            self.turn_started_emitted = true;
        }

        self.session_id = Some(sid.clone());
        self.phase = PiHandshakePhase::Ready;

        if !sid.is_empty() {
            out.push(DriverAction::SessionId(sid.clone()));
        }
        out.push(DriverAction::EmitFeed {
            scope_id: None,
            event: CanonicalEvent::Init {
                agent_name: "pi".into(),
                agent_version: None,
                session_id: sid,
                capabilities: Self::capabilities(),
                config_options: self.current_config_options(),
                auth_methods: Vec::new(),
            },
        });
        if self.turn_active {
            out.push(DriverAction::Turn(TurnSignal::Started));
        }

        self.send_rpc(
            "get_available_models",
            Map::new(),
            PendingRpc::GetAvailableModels,
            self.cfg.handshake_timeout_ms,
            true,
            out,
        );
        self.send_rpc(
            "get_commands",
            Map::new(),
            PendingRpc::GetCommands,
            self.cfg.handshake_timeout_ms,
            true,
            out,
        );

        let controls: Vec<SessionControl> = self.pending_controls.drain(..).collect();
        for ctrl in controls {
            self.dispatch_control(ctrl, out);
        }
        self.flush_pending_prompt(out);
    }

    fn on_available_models_ok(&mut self, data: &Value, out: &mut Vec<DriverAction>) {
        let Some(models) = data.get("models").and_then(Value::as_array) else {
            return;
        };
        let mut parsed = Vec::new();
        for item in models {
            if let Some(id) = item.as_str().filter(|s| !s.is_empty()) {
                parsed.push((None, id.to_string(), id.to_string()));
            } else if let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let provider = item
                    .get("provider")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && *s != "unknown")
                    .map(str::to_string);
                let label = item
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_string();
                parsed.push((provider, id.to_string(), label));
            }
        }
        self.available_models = parsed;
        out.push(DriverAction::EmitFeed {
            scope_id: None,
            event: CanonicalEvent::ConfigUpdate {
                config_options: self.current_config_options(),
            },
        });
    }

    fn on_commands_ok(&mut self, data: &Value, out: &mut Vec<DriverAction>) {
        let Some(cmds) = data.get("commands").and_then(Value::as_array) else {
            return;
        };
        let commands: Vec<SlashCommandInfo> = cmds
            .iter()
            .filter_map(|c| {
                let name = c.get("name").and_then(Value::as_str)?.to_string();
                let description = c
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let input_hint = c
                    .get("inputHint")
                    .or_else(|| c.get("input").and_then(|i| i.get("hint")))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                Some(SlashCommandInfo {
                    name,
                    description,
                    input_hint,
                })
            })
            .collect();
        out.push(DriverAction::EmitFeed {
            scope_id: None,
            event: CanonicalEvent::CommandsUpdate { commands },
        });
    }

    fn handle_event(&mut self, event_type: &str, msg: Value, out: &mut Vec<DriverAction>) {
        let scope_id = msg
            .get("parentToolCallId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        match event_type {
            "agent_start" => {
                self.agent_started = true;
                self.prompt_deadline_ms = None;
                if !self.turn_started_emitted {
                    self.turn_active = true;
                    self.turn_started_emitted = true;
                    self.last_turn_error = None;
                    out.push(DriverAction::Turn(TurnSignal::Started));
                }
                if self.pending_abort {
                    self.send_abort_if_possible(out);
                }
            }
            "agent_end" => {
                // Intentionally do NOT end the turn on `agent_end`: Pi may retry, compact,
                // or run steering/follow-ups before emitting `agent_settled`.
            }
            "agent_settled" => {
                if !self.turn_active && !self.turn_started_emitted {
                    self.cancel_pending_requests(out);
                    self.flush_pending_prompt(out);
                    return;
                }
                let aborted = msg.get("aborted").and_then(Value::as_bool).unwrap_or(false);
                let last_err = self.last_turn_error.take();
                let (stop_reason, error, error_kind) = if aborted {
                    ("cancelled", None, Some(TurnErrorKind::Cancelled))
                } else if let Some(err) = last_err {
                    let kind = classify_turn_error(None, &err, Some("error"));
                    let stop = if kind == TurnErrorKind::Auth {
                        "auth_required"
                    } else {
                        "error"
                    };
                    (stop, Some(err), Some(kind))
                } else {
                    ("end_turn", None, None)
                };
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
                        stop_reason: stop_reason.into(),
                        error,
                        error_kind: error_kind.clone(),
                        usage: None,
                    },
                });
                out.push(DriverAction::Turn(TurnSignal::Ended {
                    stop_reason: stop_reason.into(),
                }));
                if error_kind.as_ref() != Some(&TurnErrorKind::Auth) {
                    self.flush_pending_prompt(out);
                }
            }
            "turn_start" => {
                self.streamed_text_this_message = false;
                self.usage_emitted_this_message = false;
                self.current_message_id = None;
            }
            "message_start" => {
                if msg
                    .get("message")
                    .and_then(|m| m.get("role"))
                    .and_then(Value::as_str)
                    == Some("assistant")
                {
                    self.streamed_text_this_message = false;
                    self.usage_emitted_this_message = false;
                    self.current_message_id = msg
                        .get("message")
                        .and_then(|m| m.get("id"))
                        .or_else(|| msg.get("messageId"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
            }
            "message_update" => {
                let Some(ev) = msg.get("assistantMessageEvent") else {
                    return;
                };
                let kind = ev.get("type").and_then(Value::as_str).unwrap_or("");
                let message_id = ev
                    .get("messageId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| self.current_message_id.clone());
                match kind {
                    "text_delta" => {
                        let text = ev.get("delta").and_then(Value::as_str).unwrap_or("");
                        if !text.is_empty() {
                            self.streamed_text_this_message = true;
                            out.push(DriverAction::EmitFeed {
                                scope_id,
                                event: CanonicalEvent::TextDelta {
                                    text: text.to_string(),
                                    message_id,
                                },
                            });
                        }
                    }
                    "thinking_delta" => {
                        let text = ev.get("delta").and_then(Value::as_str).unwrap_or("");
                        if !text.is_empty() {
                            out.push(DriverAction::EmitFeed {
                                scope_id,
                                event: CanonicalEvent::ThoughtDelta {
                                    text: text.to_string(),
                                    message_id,
                                },
                            });
                        }
                    }
                    "error" => {
                        let err = ev
                            .get("error")
                            .and_then(|e| {
                                e.as_str()
                                    .or_else(|| e.get("errorMessage").and_then(Value::as_str))
                                    .or_else(|| e.get("message").and_then(Value::as_str))
                            })
                            .or_else(|| ev.get("reason").and_then(Value::as_str))
                            .unwrap_or("assistant message error")
                            .to_string();
                        self.last_turn_error = Some(err.clone());
                        Self::emit_notice(scope_id, "warning", err, out);
                    }
                    "start" | "text_start" | "text_end" | "thinking_start" | "thinking_end"
                    | "toolcall_start" | "toolcall_delta" | "toolcall_end" | "done" => {}
                    _ => {}
                }
            }
            "message_end" => {
                let message = msg.get("message").unwrap_or(&Value::Null);
                let role = message.get("role").and_then(Value::as_str).unwrap_or("");
                if role == "assistant" {
                    if !self.streamed_text_this_message {
                        let fallback = extract_pi_message_text(message);
                        if !fallback.is_empty() {
                            out.push(DriverAction::EmitFeed {
                                scope_id: scope_id.clone(),
                                event: CanonicalEvent::TextDelta {
                                    text: fallback,
                                    message_id: self.current_message_id.clone(),
                                },
                            });
                        }
                    }
                    let stop_reason = message.get("stopReason").and_then(Value::as_str);
                    if stop_reason == Some("error") {
                        let err = message
                            .get("errorMessage")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .or_else(|| self.last_turn_error.take())
                            .unwrap_or_else(|| "assistant message error".to_string());
                        self.last_turn_error = Some(err);
                    } else if stop_reason != Some("aborted") {
                        self.last_turn_error = None;
                    }
                    if !self.usage_emitted_this_message {
                        if let Some(usage) = message.get("usage").and_then(parse_pi_usage) {
                            self.usage_emitted_this_message = true;
                            out.push(DriverAction::EmitFeed {
                                scope_id,
                                event: CanonicalEvent::Usage(usage),
                            });
                        }
                    }
                    self.streamed_text_this_message = false;
                    self.current_message_id = None;
                }
            }
            "turn_end" => {
                if !self.usage_emitted_this_message {
                    if let Some(usage) = msg
                        .get("message")
                        .and_then(|m| m.get("usage"))
                        .and_then(parse_pi_usage)
                    {
                        self.usage_emitted_this_message = true;
                        out.push(DriverAction::EmitFeed {
                            scope_id,
                            event: CanonicalEvent::Usage(usage),
                        });
                    }
                }
            }
            "tool_execution_start" => {
                let id = msg
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let title = msg
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let kind = map_pi_tool_kind(&title).to_string();
                let input = msg.get("args").cloned().unwrap_or(Value::Null);
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::ToolCall {
                        id,
                        title,
                        kind,
                        input,
                        locations: Vec::new(),
                        patch: None,
                        patch_blob: None,
                    },
                });
            }
            "tool_execution_update" => {
                let id = msg
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let output_text = msg.get("partialResult").and_then(extract_pi_result_text);
                self.maybe_spill_tool_update(scope_id, id, "in_progress", output_text, false, out);
            }
            "tool_execution_end" => {
                let id = msg
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let is_error = msg.get("isError").and_then(Value::as_bool).unwrap_or(false);
                let output_text = msg.get("result").and_then(extract_pi_result_text);
                let status = if is_error { "failed" } else { "completed" };
                self.maybe_spill_tool_update(scope_id, id, status, output_text, is_error, out);
            }
            "compaction_start" => {
                self.compact_in_flight = true;
                self.suppress_next_compaction_end = false;
                self.compact_deadline_ms =
                    Some(self.now_ms.saturating_add(self.compact_timeout_ms()));
            }
            "compaction_end" => {
                self.compact_in_flight = false;
                self.compact_deadline_ms = None;
                let suppressed = std::mem::take(&mut self.suppress_next_compaction_end);
                let aborted = msg.get("aborted").and_then(Value::as_bool).unwrap_or(false);
                let error_msg = msg
                    .get("errorMessage")
                    .or_else(|| msg.get("error"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if self.compact_rpc_id.is_some() {
                    self.compaction_emitted_in_rpc = true;
                }
                if aborted || error_msg.is_some() {
                    let message = match error_msg {
                        Some(err) => format!("Pi compaction failed: {err}"),
                        None => "Pi compaction aborted".to_string(),
                    };
                    Self::emit_notice(scope_id, "warning", message, out);
                } else if !suppressed {
                    let result = msg.get("result").unwrap_or(&msg);
                    let before_tokens = result
                        .get("tokensBefore")
                        .or_else(|| msg.get("tokensBefore"))
                        .and_then(Value::as_u64);
                    let after_tokens = result
                        .get("tokensAfter")
                        .or_else(|| msg.get("tokensAfter"))
                        .and_then(Value::as_u64);
                    let summary = result
                        .get("summary")
                        .or_else(|| msg.get("summary"))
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
                }
                self.flush_pending_prompt(out);
            }
            "auto_retry_start" => {
                self.last_turn_error = None;
                let attempt = msg.get("attempt").and_then(Value::as_u64).unwrap_or(1);
                let max_attempts = msg.get("maxAttempts").and_then(Value::as_u64).unwrap_or(1);
                Self::emit_notice(
                    scope_id,
                    "info",
                    format!("Pi retrying ({attempt}/{max_attempts})"),
                    out,
                );
            }
            "auto_retry_end" => {
                if msg.get("success").and_then(Value::as_bool).unwrap_or(true) {
                    self.last_turn_error = None;
                } else {
                    let err = msg
                        .get("finalError")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| self.last_turn_error.take())
                        .unwrap_or_else(|| "retry failed".to_string());
                    self.last_turn_error = Some(err.clone());
                    Self::emit_notice(scope_id, "warning", format!("Pi retry failed: {err}"), out);
                }
            }
            "extension_error" => {
                let err = msg
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("extension error");
                Self::emit_notice(scope_id, "warning", format!("Pi extension: {err}"), out);
            }
            "thinking_level_changed" => {
                if let Some(level) = msg
                    .get("thinkingLevel")
                    .and_then(Value::as_str)
                    .filter(|l| is_allowed_thinking_level(l))
                {
                    self.thinking_level = level.to_string();
                    out.push(DriverAction::EmitFeed {
                        scope_id,
                        event: CanonicalEvent::ConfigUpdate {
                            config_options: self.current_config_options(),
                        },
                    });
                }
            }
            "queue_update"
            | "entry_appended"
            | "session_info_changed"
            | "bash_execution_update" => {}
            other => {
                let raw = RawValue::from_string(msg.to_string())
                    .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("static json"));
                out.push(DriverAction::EmitFeed {
                    scope_id,
                    event: CanonicalEvent::Ext {
                        namespace: "pi".into(),
                        kind: other.to_string(),
                        payload: raw,
                    },
                });
            }
        }
    }

    fn handle_extension_ui_request(&mut self, msg: Value, out: &mut Vec<DriverAction>) {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let request_id = msg
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        match method {
            // Fire-and-forget notifications: never send extension_ui_response.
            "notify" => {
                let message = msg
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let severity = match msg.get("notifyType").and_then(Value::as_str) {
                    Some("warning") => "warning",
                    Some("error") => "error",
                    _ => "info",
                };
                if !message.is_empty() {
                    Self::emit_notice(None, severity, message, out);
                }
            }
            "setStatus" => {
                let status_text = msg
                    .get("statusText")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if !status_text.is_empty() {
                    let message = match msg
                        .get("statusKey")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        Some(key) => format!("[{key}] {status_text}"),
                        None => status_text.to_string(),
                    };
                    Self::emit_notice(None, "info", message, out);
                }
            }
            "setWidget" | "setTitle" | "set_editor_text" => {
                let raw = RawValue::from_string(msg.to_string())
                    .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("static json"));
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Ext {
                        namespace: "pi".into(),
                        kind: method.to_string(),
                        payload: raw,
                    },
                });
            }
            "confirm" => {
                let Some(rid) = request_id else {
                    Self::emit_notice(
                        None,
                        "warning",
                        "ignored Pi extension_ui_request confirm without id",
                        out,
                    );
                    return;
                };
                if self.pending_permissions.len() + self.pending_elicitations.len()
                    >= MAX_INFLIGHT_RPC
                {
                    Self::send_ui_response(&rid, json!({ "cancelled": true }), out);
                    Self::emit_notice(
                        None,
                        "warning",
                        "cancelled Pi extension confirm: pending dialog limit reached",
                        out,
                    );
                    return;
                }
                let raw_title = msg
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let raw_msg = msg
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let title = combine_title_and_message(raw_title, raw_msg, "Extension confirmation");
                let deadline_ms = parse_dialog_deadline_ms(self.now_ms, &msg);
                self.pending_permissions
                    .insert(rid.clone(), PendingConfirm { deadline_ms });
                self.prompt_deadline_ms = None;
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::PermissionRequest {
                        request_id: rid,
                        tool_call_id: String::new(),
                        title,
                        // Intentionally not in PermissionPolicy's read-only allowlist so
                        // unattended mode always asks a human.
                        kind: "extension_confirm".into(),
                        input: json!({
                            "title": raw_title,
                            "message": raw_msg,
                        }),
                        patch: None,
                        patch_blob: None,
                        options: vec![
                            PermissionOption {
                                option_id: "confirm".into(),
                                name: "Confirm".into(),
                                kind: "allow_once".into(),
                                scope: PermissionScope::Once,
                            },
                            PermissionOption {
                                option_id: "decline".into(),
                                name: "Cancel".into(),
                                kind: "reject_once".into(),
                                scope: PermissionScope::Once,
                            },
                        ],
                    },
                });
            }
            "select" | "input" | "editor" => {
                let Some(rid) = request_id else {
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("ignored Pi extension_ui_request {method} without id"),
                        out,
                    );
                    return;
                };
                if self.pending_permissions.len() + self.pending_elicitations.len()
                    >= MAX_INFLIGHT_RPC
                {
                    Self::send_ui_response(&rid, json!({ "cancelled": true }), out);
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("cancelled Pi extension {method}: pending dialog limit reached"),
                        out,
                    );
                    return;
                }
                let raw_title = msg
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let raw_msg = msg
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let fallback = match method {
                    "select" => "Select an option",
                    "editor" => "Edit text",
                    _ => "Input requested",
                };
                let message = combine_title_and_message(raw_title, raw_msg, fallback);
                let deadline_ms = parse_dialog_deadline_ms(self.now_ms, &msg);

                let (kind, schema) = if method == "select" {
                    let options = parse_select_options(&msg);
                    let mut prop = json!({
                        "type": "string",
                        "description": message,
                    });
                    if !options.is_empty() {
                        prop["enum"] =
                            Value::Array(options.iter().cloned().map(Value::String).collect());
                    }
                    let schema = json!({
                        "type": "object",
                        "properties": { "value": prop },
                        "required": ["value"],
                    });
                    (PendingUiKind::Select { options }, schema)
                } else {
                    let desc = msg
                        .get("placeholder")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(fallback);
                    let mut prop = json!({
                        "type": "string",
                        "description": desc,
                    });
                    if let Some(prefill) = msg
                        .get("prefill")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        prop["default"] = Value::String(prefill.to_string());
                    }
                    let schema = json!({
                        "type": "object",
                        "properties": { "value": prop },
                        "required": ["value"],
                    });
                    let ui_kind = if method == "editor" {
                        PendingUiKind::Editor
                    } else {
                        PendingUiKind::Input
                    };
                    (ui_kind, schema)
                };

                self.pending_elicitations
                    .insert(rid.clone(), PendingUiDialog { kind, deadline_ms });
                self.prompt_deadline_ms = None;
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::ElicitationRequest {
                        request_id: rid,
                        message,
                        schema,
                    },
                });
            }
            other => {
                if let Some(rid) = request_id {
                    Self::send_ui_response(&rid, json!({ "cancelled": true }), out);
                }
                Self::emit_notice(
                    None,
                    "warning",
                    format!("unsupported Pi extension_ui_request method \"{other}\""),
                    out,
                );
            }
        }
    }

    fn apply_model_control(&mut self, value: &str, out: &mut Vec<DriverAction>) {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            Self::emit_notice(
                None,
                "warning",
                format!("rejected invalid Pi model \"{trimmed}\""),
                out,
            );
            return;
        }
        let (provider, model_id) = match trimmed.split_once('/') {
            Some((p, m)) if !p.is_empty() && !m.is_empty() => (Some(p.to_string()), m.to_string()),
            _ => {
                let p = self
                    .available_models
                    .iter()
                    .find(|(_, id, _)| id == trimmed)
                    .and_then(|(prov, _, _)| prov.clone())
                    .or_else(|| self.provider.clone());
                (p, trimmed.to_string())
            }
        };
        let mut body = Map::new();
        if let Some(ref p) = provider {
            body.insert("provider".into(), Value::String(p.clone()));
        }
        body.insert("modelId".into(), Value::String(model_id.clone()));
        if self
            .send_rpc(
                "set_model",
                body,
                PendingRpc::SetModel { provider, model_id },
                self.cfg.handshake_timeout_ms,
                true,
                out,
            )
            .is_some()
        {
            self.config_barriers_in_flight = self.config_barriers_in_flight.saturating_add(1);
        } else {
            Self::emit_notice(
                None,
                "warning",
                "Pi set_model dropped: in-flight RPC table is full",
                out,
            );
        }
    }

    fn apply_thinking_level_control(&mut self, value: &str, out: &mut Vec<DriverAction>) {
        let trimmed = value.trim();
        if !is_allowed_thinking_level(trimmed) {
            Self::emit_notice(
                None,
                "warning",
                format!("rejected unsupported Pi thinking level \"{trimmed}\""),
                out,
            );
            return;
        }
        let mut body = Map::new();
        body.insert("level".into(), Value::String(trimmed.to_string()));
        if self
            .send_rpc(
                "set_thinking_level",
                body,
                PendingRpc::SetThinkingLevel {
                    level: trimmed.to_string(),
                },
                self.cfg.handshake_timeout_ms,
                true,
                out,
            )
            .is_some()
        {
            self.config_barriers_in_flight = self.config_barriers_in_flight.saturating_add(1);
        } else {
            Self::emit_notice(
                None,
                "warning",
                "Pi set_thinking_level dropped: in-flight RPC table is full",
                out,
            );
        }
    }

    fn dispatch_control(&mut self, control: SessionControl, out: &mut Vec<DriverAction>) {
        match control {
            SessionControl::Interrupt => {
                self.pending_prompts.clear();
                self.cancel_pending_requests(out);
                self.refresh_prompt_deadline_after_dialog();
                if self.turn_active || self.agent_started {
                    self.pending_abort = true;
                    self.send_abort_if_possible(out);
                }
            }
            SessionControl::Initialize => {
                if self.phase == PiHandshakePhase::Ready {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::ConfigUpdate {
                            config_options: self.current_config_options(),
                        },
                    });
                }
            }
            SessionControl::Authenticate { .. } => {
                if self.phase == PiHandshakePhase::Ready {
                    self.auth_blocked = false;
                    Self::emit_notice(None, "internal", "auth_resolved", out);
                    self.flush_pending_prompt(out);
                }
            }
            SessionControl::SetModel { model } => self.apply_model_control(&model, out),
            SessionControl::SetEffort { effort } => self.apply_thinking_level_control(&effort, out),
            SessionControl::SetConfigOption { config_id, value } => {
                let Some(s) = value.as_str() else {
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("rejected non-string value for Pi config option \"{config_id}\""),
                        out,
                    );
                    return;
                };
                match config_id.as_str() {
                    "model" => self.apply_model_control(s, out),
                    "thinkingLevel" | "thinking_level" | "thought_level" | "effort" => {
                        self.apply_thinking_level_control(s, out);
                    }
                    _ => Self::emit_notice(
                        None,
                        "warning",
                        format!("rejected unsupported Pi config option \"{config_id}\""),
                        out,
                    ),
                }
            }
            SessionControl::Steer { text } => {
                let mut body = Map::new();
                body.insert("message".into(), Value::String(text));
                if self
                    .send_rpc(
                        "steer",
                        body,
                        PendingRpc::Steer,
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    )
                    .is_none()
                {
                    Self::emit_notice(
                        None,
                        "warning",
                        "Pi steer dropped: in-flight RPC table is full",
                        out,
                    );
                }
            }
            SessionControl::Compact => {
                if self.compact_in_flight || self.compact_rpc_id.is_some() {
                    Self::emit_notice(None, "info", "compaction is already in progress", out);
                    return;
                }
                if let Some(cid) = self.send_rpc(
                    "compact",
                    Map::new(),
                    PendingRpc::Compact,
                    self.compact_timeout_ms(),
                    true,
                    out,
                ) {
                    self.compact_in_flight = true;
                    self.compact_rpc_id = Some(cid);
                    self.compaction_emitted_in_rpc = false;
                    self.suppress_next_compaction_end = false;
                    self.compact_deadline_ms =
                        Some(self.now_ms.saturating_add(self.compact_timeout_ms()));
                } else {
                    Self::emit_notice(
                        None,
                        "warning",
                        "Pi compact dropped: in-flight RPC table is full",
                        out,
                    );
                }
            }
            SessionControl::ElicitationReply {
                request_id,
                action,
                content,
            } => {
                let Some(dialog) = self.pending_elicitations.remove(&request_id) else {
                    return;
                };
                self.refresh_prompt_deadline_after_dialog();
                match action.as_str() {
                    "accept" => {
                        let value = extract_elicitation_string(content.as_ref());
                        let valid = match (&dialog.kind, value) {
                            (PendingUiKind::Select { options }, Some(v))
                                if options.is_empty() || options.iter().any(|o| o == &v) =>
                            {
                                Some(v)
                            }
                            (PendingUiKind::Input | PendingUiKind::Editor, Some(v)) => Some(v),
                            (PendingUiKind::Select { .. }, Some(v)) => {
                                Self::emit_notice(
                                    None,
                                    "warning",
                                    format!(
                                        "rejected non-allowlisted Pi select option \"{v}\"; cancelling"
                                    ),
                                    out,
                                );
                                None
                            }
                            (_, None) => {
                                Self::emit_notice(
                                    None,
                                    "warning",
                                    "missing string value for Pi extension UI reply; cancelling",
                                    out,
                                );
                                None
                            }
                        };
                        match valid {
                            Some(v) => {
                                Self::send_ui_response(&request_id, json!({ "value": v }), out);
                            }
                            None => {
                                Self::send_ui_response(
                                    &request_id,
                                    json!({ "cancelled": true }),
                                    out,
                                );
                            }
                        }
                    }
                    "decline" | "cancel" => {
                        Self::send_ui_response(&request_id, json!({ "cancelled": true }), out);
                    }
                    other => {
                        Self::emit_notice(
                            None,
                            "warning",
                            format!("invalid elicitation action \"{other}\"; cancelling"),
                            out,
                        );
                        Self::send_ui_response(&request_id, json!({ "cancelled": true }), out);
                    }
                }
                Self::emit_notice(
                    None,
                    "internal",
                    format!("elicitation_resolved:{request_id}"),
                    out,
                );
            }
            SessionControl::ExtCommand {
                namespace,
                kind,
                payload,
            } => {
                let parsed: Value = serde_json::from_str(payload.get()).unwrap_or(Value::Null);
                let ns = namespace.trim_start_matches('_');
                let cmd_type = format!("{ns}/{kind}");
                let mut body = Map::new();
                match parsed {
                    Value::Object(map) => {
                        for (k, v) in map {
                            if k != "id" && k != "type" {
                                body.insert(k, v);
                            }
                        }
                    }
                    Value::Null => {}
                    other => {
                        body.insert("payload".into(), other);
                    }
                }
                if self
                    .send_rpc(
                        &cmd_type,
                        body,
                        PendingRpc::ExtCommand { namespace, kind },
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    )
                    .is_none()
                {
                    Self::emit_notice(
                        None,
                        "warning",
                        "Pi extension command dropped: in-flight RPC table is full",
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

impl SessionDriver for PiRpcDriver {
    fn on_start(&mut self, ctx: &StartContext, out: &mut Vec<DriverAction>) {
        self.reset_state();
        self.ctx = ctx.clone();
        self.now_ms = ctx.now_ms;
        self.phase = PiHandshakePhase::Initializing {
            started_ms: ctx.now_ms,
            timeout_ms: self.cfg.handshake_timeout_ms,
            timed_out: false,
        };
        // `timeout_ms = 0`: `self.phase` emits one timeout notice while keeping the RPC entry
        // alive so a slow startup can still transition cleanly to `Ready`.
        self.send_rpc("get_state", Map::new(), PendingRpc::GetState, 0, true, out);
    }

    fn on_stdout(&mut self, chunk: &[u8], out: &mut Vec<DriverAction>) {
        let mut events = Vec::new();
        self.splitter.push(chunk, &mut events);
        for ev in events {
            match ev {
                SplitEvent::Line(line) => self.handle_line(&line, out),
                SplitEvent::Error(err) => Self::emit_notice(None, "warning", err.to_string(), out),
            }
        }
    }

    fn on_tick(&mut self, now_ms: u64, out: &mut Vec<DriverAction>) {
        self.now_ms = now_ms;
        if let PiHandshakePhase::Initializing {
            started_ms,
            timeout_ms,
            timed_out,
        } = &mut self.phase
        {
            if !*timed_out && *timeout_ms > 0 && now_ms.saturating_sub(*started_ms) >= *timeout_ms {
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

        let expired = self.rpc.drain_expired(now_ms);
        let freed_slot = !expired.is_empty();
        for (id, pending) in expired {
            match pending {
                PendingRpc::Prompt => {
                    // Prompt pre-start timeout is managed explicitly via `prompt_deadline_ms`.
                }
                PendingRpc::Abort => {
                    if self.abort_rpc_id == Some(id) {
                        self.abort_rpc_id = None;
                    }
                    Self::emit_notice(None, "warning", "Pi abort timed out", out);
                }
                PendingRpc::Compact => {
                    if self.compact_rpc_id == Some(id) {
                        self.compact_rpc_id = None;
                        self.compact_in_flight = false;
                        self.compact_deadline_ms = None;
                        self.compaction_emitted_in_rpc = false;
                        self.suppress_next_compaction_end = false;
                    }
                    Self::emit_notice(None, "warning", "Pi compact timed out", out);
                }
                PendingRpc::SetModel { .. } => {
                    self.config_barriers_in_flight =
                        self.config_barriers_in_flight.saturating_sub(1);
                    Self::emit_notice(None, "warning", "Pi set_model timed out", out);
                }
                PendingRpc::SetThinkingLevel { .. } => {
                    self.config_barriers_in_flight =
                        self.config_barriers_in_flight.saturating_sub(1);
                    Self::emit_notice(None, "warning", "Pi set_thinking_level timed out", out);
                }
                PendingRpc::Steer => {
                    Self::emit_notice(None, "warning", "Pi steer timed out", out);
                }
                PendingRpc::ExtCommand { namespace, kind } => {
                    Self::emit_notice(
                        None,
                        "warning",
                        format!("Pi extension command {namespace}/{kind} timed out"),
                        out,
                    );
                }
                PendingRpc::GetState | PendingRpc::GetAvailableModels | PendingRpc::GetCommands => {
                }
            }
        }

        if self.compact_in_flight && self.compact_deadline_ms.is_some_and(|d| now_ms >= d) {
            self.compact_in_flight = false;
            if let Some(cid) = self.compact_rpc_id.take() {
                let _ = self.rpc.take(cid);
            }
            self.compact_deadline_ms = None;
            self.compaction_emitted_in_rpc = false;
            self.suppress_next_compaction_end = false;
            Self::emit_notice(
                None,
                "warning",
                "Pi compaction did not finish before deadline; resuming queued prompts",
                out,
            );
            self.flush_pending_prompt(out);
        }

        // Expire UI dialogs first so a dialog timing out restarts `prompt_deadline_ms` rather
        // than expiring the prompt in the same tick.
        self.expire_pending_ui_dialogs(now_ms, out);

        if let Some(pid) = self.prompt_rpc_id {
            if !self.agent_started
                && !self.has_pending_ui_dialog()
                && self.prompt_deadline_ms.is_some_and(|d| now_ms >= d)
            {
                self.prompt_rpc_id = None;
                self.prompt_deadline_ms = None;
                let _ = self.rpc.take(pid);
                self.finish_turn_state(out);
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::TurnEnd {
                        stop_reason: "timeout".into(),
                        error: Some("Pi prompt timed out".into()),
                        error_kind: Some(TurnErrorKind::ProtocolFatal),
                        usage: None,
                    },
                });
                out.push(DriverAction::Turn(TurnSignal::Ended {
                    stop_reason: "timeout".into(),
                }));
                self.retry_deferred_after_rpc_slot(out);
            }
        }

        if freed_slot {
            self.retry_deferred_after_rpc_slot(out);
        }
    }

    fn on_command(&mut self, cmd: DriverCommand, out: &mut Vec<DriverAction>) {
        match cmd {
            DriverCommand::Prompt { text, images } => {
                if self.phase == PiHandshakePhase::Failed {
                    let (detail, err_kind) = self.handshake_error.clone().unwrap_or_else(|| {
                        (
                            "Pi session handshake failed".into(),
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
                        format!("Pi session unavailable: {detail}"),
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
                if self.phase == PiHandshakePhase::Ready {
                    self.auth_blocked = false;
                }
                self.flush_pending_prompt(out);
            }
            DriverCommand::Permission {
                request_id,
                decision,
            } => {
                if self.pending_permissions.remove(&request_id).is_none() {
                    return;
                }
                self.refresh_prompt_deadline_after_dialog();
                let (payload, outcome) = match decision {
                    PermissionDecision::Allow { .. } => (json!({ "confirmed": true }), "confirmed"),
                    PermissionDecision::Deny {
                        interrupt: false, ..
                    } => (json!({ "confirmed": false }), "declined"),
                    PermissionDecision::Deny {
                        interrupt: true, ..
                    } => (json!({ "cancelled": true }), "cancelled"),
                    PermissionDecision::SelectOption { option_id } => {
                        match option_id.as_str() {
                            "confirm" => (json!({ "confirmed": true }), "confirmed"),
                            "decline" => (json!({ "confirmed": false }), "declined"),
                            "cancel" => (json!({ "cancelled": true }), "cancelled"),
                            other => {
                                Self::emit_notice(
                                None,
                                "warning",
                                format!("rejected unknown Pi confirm option \"{other}\"; cancelling"),
                                out,
                            );
                                (json!({ "cancelled": true }), "cancelled")
                            }
                        }
                    }
                };
                Self::send_ui_response(&request_id, payload, out);
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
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
                if self.phase == PiHandshakePhase::Failed
                    && !matches!(
                        control,
                        SessionControl::Interrupt | SessionControl::ElicitationReply { .. }
                    )
                {
                    Self::emit_notice(
                        None,
                        "warning",
                        "Pi session handshake failed; ignoring control command",
                        out,
                    );
                    return;
                }
                if self.phase != PiHandshakePhase::Ready
                    && !matches!(
                        control,
                        SessionControl::Interrupt | SessionControl::ElicitationReply { .. }
                    )
                {
                    if self.pending_controls.len() < MAX_INFLIGHT_RPC {
                        self.pending_controls.push_back(control);
                    } else {
                        Self::emit_notice(None, "warning", "Pi pending control queue is full", out);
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
                if let Some((scope_id, mut ev)) = self.pending_spills.remove(&spill_id) {
                    if let CanonicalEvent::ToolUpdate { output_blob, .. } = &mut ev {
                        *output_blob = Some(blob);
                    }
                    out.push(DriverAction::EmitFeed {
                        scope_id,
                        event: ev,
                    });
                }
            }
            HostReply::BlobFailed { spill_id, reason } => {
                if let Some((scope_id, ev)) = self.pending_spills.remove(&spill_id) {
                    out.push(DriverAction::EmitFeed {
                        scope_id: scope_id.clone(),
                        event: ev,
                    });
                    Self::emit_notice(
                        scope_id,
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
        self.cancel_pending_requests(out);
        self.pending_prompts.clear();
        self.pending_controls.clear();
        self.pending_spills.clear();
        self.compact_in_flight = false;
        self.compact_rpc_id = None;
        self.compact_deadline_ms = None;
        self.compaction_emitted_in_rpc = false;
        self.suppress_next_compaction_end = false;
        self.prompt_deadline_ms = None;
        self.config_barriers_in_flight = 0;
        self.abort_rpc_id = None;
        self.pending_abort = false;
        out.push(DriverAction::CloseStdin);
    }
}

fn is_allowed_thinking_level(level: &str) -> bool {
    ALLOWED_THINKING_LEVELS.contains(&level)
}

fn combine_title_and_message(title: &str, message: &str, fallback: &str) -> String {
    match (title.is_empty(), message.is_empty()) {
        (false, false) if title != message => format!("{title}: {message}"),
        (false, _) => title.to_string(),
        (true, false) => message.to_string(),
        (true, true) => fallback.to_string(),
    }
}

fn parse_dialog_deadline_ms(now_ms: u64, msg: &Value) -> Option<u64> {
    let timeout = msg.get("timeout").and_then(Value::as_u64)?;
    (timeout > 0).then(|| now_ms.saturating_add(timeout))
}

fn parse_select_options(msg: &Value) -> Vec<String> {
    let Some(arr) = msg.get("options").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .take(MAX_SELECT_OPTIONS)
        .filter_map(|item| {
            item.as_str()
                .or_else(|| item.get("value").and_then(Value::as_str))
                .or_else(|| item.get("label").and_then(Value::as_str))
                .map(str::to_string)
        })
        .collect()
}

fn extract_elicitation_string(content: Option<&Value>) -> Option<String> {
    let c = content?;
    match c {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => {
            if let Some(s) = map.get("value").and_then(Value::as_str) {
                return Some(s.to_string());
            }
            if map.len() == 1 {
                return map
                    .values()
                    .next()
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            None
        }
        _ => None,
    }
}

fn map_pi_tool_kind(name: &str) -> &'static str {
    match name.trim().to_ascii_lowercase().as_str() {
        "bash" | "shell" | "execute" | "command" => "execute",
        "read" | "read_file" | "view" => "read",
        "edit" | "str_replace" | "patch" => "edit",
        "write" | "write_file" => "write",
        "grep" | "find" | "search" | "ls" | "glob" => "search",
        "fetch" | "web_fetch" => "fetch",
        _ => "other",
    }
}

fn extract_pi_message_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|part| {
                let kind = part.get("type").and_then(Value::as_str).unwrap_or("text");
                (kind == "text")
                    .then(|| part.get("text").and_then(Value::as_str))
                    .flatten()
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn extract_pi_result_text(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => {
            if let Some(Value::Array(arr)) = map.get("content") {
                let parts: Vec<&str> = arr
                    .iter()
                    .filter_map(|item| {
                        item.get("text").and_then(Value::as_str).or_else(|| {
                            item.get("content")
                                .and_then(|c| c.get("text"))
                                .and_then(Value::as_str)
                        })
                    })
                    .collect();
                if !parts.is_empty() {
                    return Some(parts.join("\n"));
                }
            }
            if let Some(s) = map.get("text").and_then(Value::as_str) {
                return Some(s.to_string());
            }
            None
        }
        _ => None,
    }
}

fn parse_pi_usage(val: &Value) -> Option<TokenUsage> {
    let input = val
        .get("input")
        .or_else(|| val.get("inputTokens"))
        .or_else(|| val.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = val
        .get("output")
        .or_else(|| val.get("outputTokens"))
        .or_else(|| val.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = val
        .get("cacheRead")
        .or_else(|| val.get("cacheReadTokens"))
        .or_else(|| val.get("cache_read_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = val
        .get("cacheWrite")
        .or_else(|| val.get("cacheWriteTokens"))
        .or_else(|| val.get("cache_write_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cost_usd = val
        .get("cost")
        .and_then(|c| c.get("total").or_else(|| c.get("amount")).or(Some(c)))
        .and_then(Value::as_f64);
    if input == 0 && output == 0 && cache_read == 0 && cache_write == 0 && cost_usd.is_none() {
        return None;
    }
    Some(TokenUsage {
        uncached_input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        reasoning_tokens: 0,
        scope: UsageScope::TurnDelta,
        context_used: None,
        context_window: None,
        cost_usd,
        cost_estimated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{PermissionPolicy, PolicyContext, PolicyVerdict};
    use std::path::PathBuf;

    fn feed_json(drv: &mut PiRpcDriver, val: Value, out: &mut Vec<DriverAction>) {
        let mut line = serde_json::to_vec(&val).expect("serialize frame");
        line.push(b'\n');
        drv.on_stdout(&line, out);
    }

    fn written_frames(actions: &[DriverAction]) -> Vec<Value> {
        actions
            .iter()
            .filter_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => serde_json::from_slice(bytes).ok(),
                _ => None,
            })
            .collect()
    }

    fn start_ready_driver() -> PiRpcDriver {
        let mut drv = PiRpcDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/tmp/repo"),
                now_ms: 100,
                ..StartContext::default()
            },
            &mut out,
        );
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": {
                    "sessionId": "pi-s1",
                    "thinkingLevel": "low",
                    "isStreaming": false,
                    "isCompacting": false,
                    "model": { "id": "claude-sonnet-4", "provider": "anthropic" }
                }
            }),
            &mut out,
        );
        assert_eq!(*drv.phase(), PiHandshakePhase::Ready);
        drv
    }

    #[test]
    fn strict_lf_preserves_unicode_separators_and_recovers_from_overflow() {
        let mut drv = start_ready_driver();
        let mut out = Vec::new();
        let payload = "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"a\u{2028}b\u{2029}—ok\"}}\n";
        let bytes = payload.as_bytes();
        // Split inside the 3-byte em-dash.
        let split = bytes.len() - 6;
        drv.on_stdout(&bytes[..split], &mut out);
        assert!(out.is_empty());
        drv.on_stdout(&bytes[split..], &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TextDelta { text, .. },
                ..
            } if text == "a\u{2028}b\u{2029}—ok"
        )));

        // Oversized line discards until LF and recovers cleanly on the next valid frame.
        out.clear();
        let mut huge = vec![b'x'; crate::driver::MAX_LINE_BYTES + 16];
        huge.extend_from_slice(b"\n{\"type\":\"extension_ui_request\",\"method\":\"notify\",\"message\":\"recovered\"}\n");
        drv.on_stdout(&huge, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { message, .. },
                ..
            } if message.contains("8388608") || message.contains("exceeded")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { message, .. },
                ..
            } if message == "recovered"
        )));
    }

    #[test]
    fn get_state_handshake_timeout_recovers_and_failure_drains_prompts() {
        let mut drv = PiRpcDriver::new(AcpProfileCfg {
            handshake_timeout_ms: 500,
            ..AcpProfileCfg::default()
        });
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/tmp/repo"),
                now_ms: 0,
                ..StartContext::default()
            },
            &mut out,
        );
        let init_frames = written_frames(&out);
        assert_eq!(init_frames.len(), 1);
        assert_eq!(init_frames[0]["type"], "get_state");
        assert_eq!(init_frames[0]["id"], "1");

        // Timeout notice fires once, keeps RPC entry alive for late recovery.
        out.clear();
        drv.on_tick(500, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "error" && message.contains("timed out")
        )));
        out.clear();
        drv.on_tick(1_000, &mut out);
        assert!(out.is_empty(), "handshake timeout notice must fire once");

        // Late get_state still transitions cleanly to Ready and emits Init with has_approval_gate = false.
        feed_json(
            &mut drv,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": { "sessionId": "late-1", "thinkingLevel": "off", "model": { "id": "unknown", "provider": "unknown" } }
            }),
            &mut out,
        );
        assert_eq!(*drv.phase(), PiHandshakePhase::Ready);
        assert_eq!(drv.session_id(), Some("late-1"));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Init { capabilities, config_options, .. },
                ..
            } if !capabilities.has_approval_gate
                && config_options.iter().find(|o| o.id == "model").is_some_and(|o| o.current_value.is_none())
        )));
        let probes = written_frames(&out);
        assert!(probes.iter().any(|f| f["type"] == "get_available_models"));
        assert!(probes.iter().any(|f| f["type"] == "get_commands"));

        // Failure path drains queued prompts and closes stdin.
        let mut bad = PiRpcDriver::new(AcpProfileCfg::default());
        out.clear();
        bad.on_start(&StartContext::default(), &mut out);
        bad.on_command(
            DriverCommand::Prompt {
                text: "queued".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();
        feed_json(
            &mut bad,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": false,
                "error": "invalid api key"
            }),
            &mut out,
        );
        assert_eq!(*bad.phase(), PiHandshakePhase::Failed);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired { .. },
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd { stop_reason, .. },
                ..
            } if stop_reason == "auth_required"
        )));
        assert!(out.iter().any(|a| matches!(a, DriverAction::CloseStdin)));
    }

    #[test]
    fn agent_end_waits_for_agent_settled_and_handled_completes_immediately() {
        let mut drv = start_ready_driver();
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Prompt {
                text: "first".into(),
                images: vec![],
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Prompt {
                text: "second".into(),
                images: vec![],
            },
            &mut out,
        );
        let p_id = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "prompt")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("first prompt id");

        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": p_id,
                "type": "response",
                "command": "prompt",
                "success": true,
                "data": { "disposition": "started" }
            }),
            &mut out,
        );
        feed_json(&mut drv, json!({ "type": "agent_start" }), &mut out);
        feed_json(
            &mut drv,
            json!({
                "type": "message_update",
                "assistantMessageEvent": { "type": "text_delta", "delta": "hi" }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "agent_end", "willRetry": true }),
            &mut out,
        );
        assert!(
            !out.iter()
                .any(|a| matches!(a, DriverAction::Turn(TurnSignal::Ended { .. }))),
            "agent_end must NOT end the turn"
        );
        assert!(
            !written_frames(&out).iter().any(|f| f["type"] == "prompt"),
            "second prompt must wait until agent_settled"
        );

        feed_json(
            &mut drv,
            json!({ "type": "agent_settled", "aborted": false }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "end_turn"
        )));
        let second_id = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "prompt" && f["message"] == "second")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("second prompt flushed after agent_settled");

        // `disposition: "handled"` ends turn immediately without waiting for `agent_settled`.
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": second_id,
                "type": "response",
                "command": "prompt",
                "success": true,
                "data": { "disposition": "handled" }
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "end_turn"
        )));
    }

    #[test]
    fn extension_ui_dialogs_enforce_allowlists_ask_human_and_timeout_cleanup() {
        let mut drv = start_ready_driver();
        let mut out = Vec::new();

        // confirm -> PermissionRequest that PermissionPolicy must NOT auto-allow even unattended.
        feed_json(
            &mut drv,
            json!({
                "type": "extension_ui_request",
                "id": "ui-c1",
                "method": "confirm",
                "title": "Delete cache",
                "message": "Remove /tmp/cache?"
            }),
            &mut out,
        );
        let perm = out
            .iter()
            .find_map(|a| match a {
                DriverAction::EmitFeed {
                    event:
                        CanonicalEvent::PermissionRequest {
                            request_id,
                            title,
                            kind,
                            input,
                            options,
                            ..
                        },
                    ..
                } => Some((
                    request_id.clone(),
                    title.clone(),
                    kind.clone(),
                    input.clone(),
                    options.clone(),
                )),
                _ => None,
            })
            .expect("confirm emitted PermissionRequest");
        assert_eq!(perm.0, "ui-c1");
        assert!(perm.1.contains("Delete cache") && perm.1.contains("Remove /tmp/cache?"));
        assert_eq!(
            PermissionPolicy::evaluate(
                &perm.2,
                &perm.1,
                &perm.3,
                &perm.4,
                &PolicyContext {
                    cwd: PathBuf::from("/tmp/repo"),
                    unattended: true,
                    ..PolicyContext::default()
                },
            ),
            PolicyVerdict::AskHuman
        );

        // Unknown option_id fails closed with cancelled: true.
        out.clear();
        drv.on_command(
            DriverCommand::Permission {
                request_id: "ui-c1".into(),
                decision: PermissionDecision::SelectOption {
                    option_id: "bogus".into(),
                },
            },
            &mut out,
        );
        let replies = written_frames(&out);
        assert_eq!(replies[0]["type"], "extension_ui_response");
        assert_eq!(replies[0]["id"], "ui-c1");
        assert_eq!(replies[0]["cancelled"], true);

        // select rejects non-allowlisted option and accepts allowlisted option.
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "type": "extension_ui_request",
                "id": "ui-s1",
                "method": "select",
                "title": "Pick mode",
                "options": ["fast", "safe"]
            }),
            &mut out,
        );
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::ElicitationReply {
                    request_id: "ui-s1".into(),
                    action: "accept".into(),
                    content: Some(json!({ "value": "evil" })),
                },
            },
            &mut out,
        );
        let sel_reply = written_frames(&out);
        assert_eq!(sel_reply[0]["cancelled"], true);

        // notify never emits extension_ui_response; unknown method with id fails closed.
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "type": "extension_ui_request",
                "id": "ui-n1",
                "method": "notify",
                "notifyType": "warning",
                "message": "heads up"
            }),
            &mut out,
        );
        assert!(written_frames(&out).is_empty());
        feed_json(
            &mut drv,
            json!({
                "type": "extension_ui_request",
                "id": "ui-unk",
                "method": "custom_modal"
            }),
            &mut out,
        );
        let unk_reply = written_frames(&out);
        assert_eq!(unk_reply[0]["id"], "ui-unk");
        assert_eq!(unk_reply[0]["cancelled"], true);

        // Dialog timeout expires in on_tick and cleans up pending state.
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "type": "extension_ui_request",
                "id": "ui-t1",
                "method": "input",
                "title": "Token?",
                "timeout": 200
            }),
            &mut out,
        );
        out.clear();
        drv.on_tick(300, &mut out);
        let exp_reply = written_frames(&out);
        assert_eq!(exp_reply[0]["id"], "ui-t1");
        assert_eq!(exp_reply[0]["cancelled"], true);
    }

    #[test]
    fn cancel_cleanup_config_barriers_compact_and_auth_recovery() {
        let mut drv = PiRpcDriver::new(AcpProfileCfg {
            handshake_timeout_ms: 1_000,
            ..AcpProfileCfg::default()
        });
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/tmp/repo"),
                now_ms: 0,
                ..StartContext::default()
            },
            &mut out,
        );
        // Queue SetModel + Prompt before Ready; model barrier holds prompt until reply.
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetModel {
                    model: "anthropic/claude-opus-4".into(),
                },
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Prompt {
                text: "after model".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": { "sessionId": "pi-b1", "thinkingLevel": "off" }
            }),
            &mut out,
        );
        let frames = written_frames(&out);
        let set_model_id = frames
            .iter()
            .find(|f| f["type"] == "set_model")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("set_model sent");
        assert!(
            !frames.iter().any(|f| f["type"] == "prompt"),
            "prompt must wait behind set_model barrier"
        );

        // set_model error releases barrier and flushes prompt.
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": set_model_id,
                "type": "response",
                "command": "set_model",
                "success": false,
                "error": "unknown model"
            }),
            &mut out,
        );
        let prompt_id = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "prompt")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("prompt released after set_model error");

        // Auth error sets auth_blocked, blocking queued follow-up until Authenticate/Prompt recovery.
        drv.on_command(
            DriverCommand::Prompt {
                text: "queued-behind-auth".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": prompt_id,
                "type": "response",
                "command": "prompt",
                "success": false,
                "error": "invalid api key"
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired { .. },
                ..
            }
        )));
        assert!(!written_frames(&out).iter().any(|f| f["type"] == "prompt"));

        // Authenticate clears auth_blocked and flushes queued prompt.
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Authenticate {
                    method_id: "env".into(),
                },
            },
            &mut out,
        );
        assert!(written_frames(&out)
            .iter()
            .any(|f| f["type"] == "prompt" && f["message"] == "queued-behind-auth"));

        // Cancel clears pending confirm + queued prompts + emits abort.
        drv.on_command(
            DriverCommand::Prompt {
                text: "should-clear".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "type": "extension_ui_request",
                "id": "ui-cancel",
                "method": "confirm",
                "title": "Approve?"
            }),
            &mut out,
        );
        out.clear();
        drv.on_command(DriverCommand::Cancel, &mut out);
        let cframes = written_frames(&out);
        assert!(cframes.iter().any(|f| f["type"] == "extension_ui_response"
            && f["id"] == "ui-cancel"
            && f["cancelled"] == true));
        assert!(cframes.iter().any(|f| f["type"] == "abort"));

        // Tool spill > 256 KiB emits SpillBlob and resolves via BlobPersisted/BlobFailed.
        out.clear();
        let big = "z".repeat(300 * 1024);
        feed_json(
            &mut drv,
            json!({
                "type": "tool_execution_end",
                "toolCallId": "tc-1",
                "toolName": "bash",
                "result": big,
                "isError": false
            }),
            &mut out,
        );
        let spill_id = out
            .iter()
            .find_map(|a| match a {
                DriverAction::SpillBlob { spill_id, .. } => Some(*spill_id),
                _ => None,
            })
            .expect("expected SpillBlob");
        out.clear();
        drv.on_host_reply(
            HostReply::BlobPersisted {
                spill_id,
                blob: BlobRef {
                    sha256: "a".repeat(64),
                    mime: "text/plain".into(),
                    bytes: (300 * 1024) as u64,
                    preview: "z".into(),
                },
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

        // Unknown event type maps to Ext { namespace: "pi", .. }.
        out.clear();
        feed_json(
            &mut drv,
            json!({ "type": "future_pi_event", "x": 1 }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Ext { namespace, kind, .. },
                ..
            } if namespace == "pi" && kind == "future_pi_event"
        )));
    }

    #[test]
    fn compact_latch_clears_on_compaction_end_and_deadline_and_stale_prompt_ignored() {
        let mut drv = PiRpcDriver::new(AcpProfileCfg {
            handshake_timeout_ms: 1_000,
            ..AcpProfileCfg::default()
        });
        let mut out = Vec::new();
        drv.on_start(&StartContext::default(), &mut out);
        feed_json(
            &mut drv,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": { "sessionId": "pi-c1", "thinkingLevel": "off" }
            }),
            &mut out,
        );
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        let compact_id = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "compact")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("compact id");
        drv.on_command(
            DriverCommand::Prompt {
                text: "after-compact".into(),
                images: vec![],
            },
            &mut out,
        );
        assert!(
            !written_frames(&out).iter().any(|f| f["type"] == "prompt"),
            "prompt must wait during compaction"
        );
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "type": "compaction_end",
                "aborted": false,
                "result": { "tokensBefore": 5000, "tokensAfter": 1200 }
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Compaction {
                    before_tokens: Some(5000),
                    after_tokens: Some(1200),
                    ..
                },
                ..
            }
        )));
        let active_prompt_id = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "prompt")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("prompt flushed after compaction_end");
        // Trailing compact success response must not emit a duplicate Compaction.
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": compact_id,
                "type": "response",
                "command": "compact",
                "success": true,
                "data": {}
            }),
            &mut out,
        );
        assert!(!out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Compaction { .. },
                ..
            }
        )));

        // Stale prompt response with wrong id cannot abort the active turn.
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": "999",
                "type": "response",
                "command": "prompt",
                "success": false,
                "error": "stale"
            }),
            &mut out,
        );
        assert!(out.is_empty());
        assert_ne!(active_prompt_id, "999");

        // Second compaction deadline recovery via on_tick.
        feed_json(
            &mut drv,
            json!({ "type": "agent_settled", "aborted": false }),
            &mut out,
        );
        out.clear();
        feed_json(&mut drv, json!({ "type": "compaction_start" }), &mut out);
        drv.on_command(
            DriverCommand::Prompt {
                text: "after-timeout".into(),
                images: vec![],
            },
            &mut out,
        );
        assert!(!written_frames(&out).iter().any(|f| f["type"] == "prompt"));
        out.clear();
        drv.on_tick(7_000, &mut out);
        assert!(written_frames(&out)
            .iter()
            .any(|f| f["type"] == "prompt" && f["message"] == "after-timeout"));
    }

    #[test]
    fn prompt_rpc_timeout_fails_only_before_agent_start_and_effort_allowlist() {
        let mut drv = PiRpcDriver::new(AcpProfileCfg {
            handshake_timeout_ms: 500,
            ..AcpProfileCfg::default()
        });
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/tmp"),
                now_ms: 0,
                ..StartContext::default()
            },
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": { "sessionId": "pi-t1", "thinkingLevel": "off" }
            }),
            &mut out,
        );
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetEffort {
                    effort: "ultra".into(),
                },
            },
            &mut out,
        );
        assert!(
            written_frames(&out).is_empty(),
            "invalid thinking level must be rejected"
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, .. },
                ..
            } if severity == "warning"
        )));

        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "hang".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();
        drv.on_tick(500, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd { stop_reason, .. },
                ..
            } if stop_reason == "timeout"
        )));

        // Once agent_start fires, a long-running turn must NOT time out on handshake_timeout_ms.
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "long".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(&mut drv, json!({ "type": "agent_start" }), &mut out);
        out.clear();
        drv.on_tick(2_000, &mut out);
        assert!(!out
            .iter()
            .any(|a| matches!(a, DriverAction::Turn(TurnSignal::Ended { .. }))));
    }

    #[test]
    fn auto_retry_clears_stale_error_is_streaming_emits_start_and_mismatch_cleans_up() {
        // 1. Transient error followed by successful auto-retry settles cleanly as end_turn.
        let mut drv = start_ready_driver();
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Prompt {
                text: "retry me".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(&mut drv, json!({ "type": "agent_start" }), &mut out);
        feed_json(
            &mut drv,
            json!({
                "type": "message_update",
                "assistantMessageEvent": { "type": "error", "error": "temporary 503" }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "auto_retry_start", "attempt": 1, "maxAttempts": 2 }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "auto_retry_end", "success": true }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "type": "message_end",
                "message": { "role": "assistant", "stopReason": "stop", "content": [{ "type": "text", "text": "recovered" }] }
            }),
            &mut out,
        );
        out.clear();
        feed_json(
            &mut drv,
            json!({ "type": "agent_settled", "aborted": false }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    stop_reason,
                    error: None,
                    error_kind: None,
                    ..
                },
                ..
            } if stop_reason == "end_turn"
        )));

        // 2. `isStreaming: true` on get_state emits TurnSignal::Started.
        let mut streaming = PiRpcDriver::new(AcpProfileCfg::default());
        out.clear();
        streaming.on_start(&StartContext::default(), &mut out);
        out.clear();
        feed_json(
            &mut streaming,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": { "sessionId": "pi-stream", "isStreaming": true }
            }),
            &mut out,
        );
        assert!(out
            .iter()
            .any(|a| matches!(a, DriverAction::Turn(TurnSignal::Started))));

        // 3. Command mismatch on get_state fails handshake; mismatch on unstarted prompt ends turn.
        let mut bad_gs = PiRpcDriver::new(AcpProfileCfg::default());
        out.clear();
        bad_gs.on_start(&StartContext::default(), &mut out);
        out.clear();
        feed_json(
            &mut bad_gs,
            json!({
                "id": "1",
                "type": "response",
                "command": "prompt",
                "success": true
            }),
            &mut out,
        );
        assert_eq!(*bad_gs.phase(), PiHandshakePhase::Failed);

        let mut bad_prompt = start_ready_driver();
        out.clear();
        bad_prompt.on_command(
            DriverCommand::Prompt {
                text: "check mismatch".into(),
                images: vec![],
            },
            &mut out,
        );
        let pid = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "prompt")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("prompt id");
        out.clear();
        feed_json(
            &mut bad_prompt,
            json!({
                "id": pid,
                "type": "response",
                "command": "get_state",
                "success": true
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    stop_reason,
                    error_kind: Some(TurnErrorKind::ProtocolFatal),
                    ..
                },
                ..
            } if stop_reason == "error"
        )));
    }

    #[test]
    fn tool_turn_emits_usage_once_without_double_counting_on_tool_result() {
        let mut drv = start_ready_driver();
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Prompt {
                text: "run tool".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();
        feed_json(&mut drv, json!({ "type": "agent_start" }), &mut out);
        feed_json(&mut drv, json!({ "type": "turn_start" }), &mut out);
        feed_json(
            &mut drv,
            json!({ "type": "message_start", "message": { "id": "u1", "role": "user" } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "message_end", "message": { "id": "u1", "role": "user" } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "message_start", "message": { "id": "a1", "role": "assistant" } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "type": "message_update",
                "assistantMessageEvent": { "type": "text_delta", "delta": "checking" }
            }),
            &mut out,
        );
        let usage = json!({ "input": 100, "output": 20, "cost": { "total": 0.50 } });
        feed_json(
            &mut drv,
            json!({
                "type": "message_end",
                "message": { "id": "a1", "role": "assistant", "stopReason": "toolUse", "usage": usage }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "tool_execution_start", "toolCallId": "tc-1", "toolName": "read", "args": {} }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "tool_execution_end", "toolCallId": "tc-1", "toolName": "read", "result": "ok", "isError": false }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "message_start", "message": { "id": "tr1", "role": "toolResult" } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "message_end", "message": { "id": "tr1", "role": "toolResult" } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "type": "turn_end",
                "message": { "id": "a1", "role": "assistant", "usage": usage }
            }),
            &mut out,
        );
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
        assert_eq!(usages.len(), 1, "tool turn must emit Usage strictly once");
        assert_eq!(usages[0].uncached_input_tokens, 100);
        assert_eq!(usages[0].cost_usd, Some(0.50));

        // Second sub-turn in the same run emits its own usage strictly once.
        out.clear();
        let usage2 = json!({ "input": 50, "output": 10, "cost": { "total": 0.25 } });
        feed_json(&mut drv, json!({ "type": "turn_start" }), &mut out);
        feed_json(
            &mut drv,
            json!({ "type": "message_start", "message": { "id": "a2", "role": "assistant" } }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "type": "message_end",
                "message": { "id": "a2", "role": "assistant", "stopReason": "stop", "usage": usage2 }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "type": "turn_end",
                "message": { "id": "a2", "role": "assistant", "usage": usage2 }
            }),
            &mut out,
        );
        let usages2: Vec<&TokenUsage> = out
            .iter()
            .filter_map(|a| match a {
                DriverAction::EmitFeed {
                    event: CanonicalEvent::Usage(u),
                    ..
                } => Some(u),
                _ => None,
            })
            .collect();
        assert_eq!(usages2.len(), 1);
        assert_eq!(usages2[0].uncached_input_tokens, 50);
    }

    #[test]
    fn prompt_timeout_pauses_during_open_ui_dialog_and_restarts_after_reply() {
        let mut drv = PiRpcDriver::new(AcpProfileCfg {
            handshake_timeout_ms: 1_000,
            ..AcpProfileCfg::default()
        });
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/tmp"),
                now_ms: 1_000,
                ..StartContext::default()
            },
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": { "sessionId": "pi-dlg", "thinkingLevel": "off" }
            }),
            &mut out,
        );

        // Case A: prompt asks confirm dialog before agent_start; long pause does not expire.
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "/confirm-me".into(),
                images: vec![],
            },
            &mut out,
        );
        let pid1 = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "prompt")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("prompt 1 id");
        feed_json(
            &mut drv,
            json!({
                "type": "extension_ui_request",
                "id": "dlg-1",
                "method": "confirm",
                "title": "Proceed?"
            }),
            &mut out,
        );
        out.clear();
        drv.on_tick(15_000, &mut out);
        assert!(!out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd { .. } | CanonicalEvent::PermissionResolved { .. },
                ..
            }
        )));
        assert!(!written_frames(&out)
            .iter()
            .any(|f| f["type"] == "extension_ui_response" && f["cancelled"] == true));

        drv.on_command(
            DriverCommand::Permission {
                request_id: "dlg-1".into(),
                decision: PermissionDecision::Allow {
                    updated_input: None,
                    remember: None,
                },
            },
            &mut out,
        );
        out.clear();
        drv.on_tick(15_999, &mut out);
        assert!(!out
            .iter()
            .any(|a| matches!(a, DriverAction::Turn(TurnSignal::Ended { .. }))));

        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": pid1,
                "type": "response",
                "command": "prompt",
                "success": true,
                "data": { "disposition": "handled" }
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd { stop_reason, .. },
                ..
            } if stop_reason == "end_turn"
        )));

        // Case B: after elicitation reply, restarted deadline expires cleanly if agent stays silent.
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "/ask-then-hang".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "type": "extension_ui_request",
                "id": "dlg-2",
                "method": "input",
                "title": "Name?"
            }),
            &mut out,
        );
        drv.on_tick(30_000, &mut out);
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::ElicitationReply {
                    request_id: "dlg-2".into(),
                    action: "accept".into(),
                    content: Some(json!({ "value": "alice" })),
                },
            },
            &mut out,
        );
        out.clear();
        drv.on_tick(30_999, &mut out);
        assert!(!out
            .iter()
            .any(|a| matches!(a, DriverAction::Turn(TurnSignal::Ended { .. }))));
        out.clear();
        drv.on_tick(31_000, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    stop_reason,
                    error_kind: Some(TurnErrorKind::ProtocolFatal),
                    ..
                },
                ..
            } if stop_reason == "timeout"
        )));
    }

    #[test]
    fn resume_id_succeeds_on_match_and_fails_visibly_on_mismatch_or_empty() {
        // Case A: matching sessionId succeeds.
        let mut ok_drv = PiRpcDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        ok_drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/tmp/repo"),
                resume_id: Some("pi-saved-1".into()),
                ..StartContext::default()
            },
            &mut out,
        );
        out.clear();
        feed_json(
            &mut ok_drv,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": { "sessionId": "pi-saved-1", "thinkingLevel": "off" }
            }),
            &mut out,
        );
        assert_eq!(*ok_drv.phase(), PiHandshakePhase::Ready);
        assert!(out
            .iter()
            .any(|a| matches!(a, DriverAction::SessionId(sid) if sid == "pi-saved-1")));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Init { capabilities, .. },
                ..
            } if capabilities.can_resume
        )));

        // Case B & C: mismatched or empty sessionId fails visibly without SessionId or Init.
        for bad_data in [json!({ "sessionId": "pi-new-999" }), json!({})] {
            let mut drv = PiRpcDriver::new(AcpProfileCfg::default());
            out.clear();
            drv.on_start(
                &StartContext {
                    cwd: PathBuf::from("/tmp/repo"),
                    resume_id: Some("pi-saved-1".into()),
                    ..StartContext::default()
                },
                &mut out,
            );
            out.clear();
            feed_json(
                &mut drv,
                json!({
                    "id": "1",
                    "type": "response",
                    "command": "get_state",
                    "success": true,
                    "data": bad_data
                }),
                &mut out,
            );
            assert_eq!(*drv.phase(), PiHandshakePhase::Failed);
            assert!(!out.iter().any(|a| matches!(a, DriverAction::SessionId(_))));
            assert!(!out.iter().any(|a| matches!(
                a,
                DriverAction::EmitFeed {
                    event: CanonicalEvent::Init { .. },
                    ..
                }
            )));
            assert!(out.iter().any(|a| matches!(
                a,
                DriverAction::EmitFeed {
                    event: CanonicalEvent::Notice { severity, message },
                    ..
                } if severity == "error" && message.contains("Pi resume failed")
            )));
            assert!(out.iter().any(|a| matches!(
                a,
                DriverAction::EmitFeed {
                    event: CanonicalEvent::TurnEnd {
                        stop_reason,
                        error_kind: Some(TurnErrorKind::ProtocolFatal),
                        ..
                    },
                    ..
                } if stop_reason == "resume_failed"
            )));
            assert!(out.iter().any(|a| matches!(a, DriverAction::CloseStdin)));
        }
    }

    #[test]
    fn compaction_end_with_aborted_false_and_error_message_fails_with_warning() {
        let mut drv = start_ready_driver();
        let mut out = Vec::new();
        feed_json(&mut drv, json!({ "type": "compaction_start" }), &mut out);
        drv.on_command(
            DriverCommand::Prompt {
                text: "after failed compact".into(),
                images: vec![],
            },
            &mut out,
        );
        assert!(!written_frames(&out).iter().any(|f| f["type"] == "prompt"));
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "type": "compaction_end",
                "aborted": false,
                "errorMessage": "context summarization failed"
            }),
            &mut out,
        );
        assert!(!out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Compaction { .. },
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "warning" && message.contains("context summarization failed")
        )));
        assert!(written_frames(&out)
            .iter()
            .any(|f| f["type"] == "prompt" && f["message"] == "after failed compact"));
    }

    #[test]
    fn failed_auto_retry_and_error_message_end_preserve_last_turn_error() {
        // Case A: auth failure after retry emits AuthRequired and TurnErrorKind::Auth.
        let mut drv = start_ready_driver();
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Prompt {
                text: "hi".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(&mut drv, json!({ "type": "agent_start" }), &mut out);
        feed_json(
            &mut drv,
            json!({
                "type": "message_end",
                "message": { "role": "assistant", "stopReason": "error", "errorMessage": "401 invalid api key" }
            }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "auto_retry_start", "attempt": 1, "maxAttempts": 2 }),
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({ "type": "auto_retry_end", "success": false, "finalError": "401 invalid api key" }),
            &mut out,
        );
        out.clear();
        feed_json(
            &mut drv,
            json!({ "type": "agent_settled", "aborted": false }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired { .. },
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    stop_reason,
                    error: Some(err),
                    error_kind: Some(TurnErrorKind::Auth),
                    ..
                },
                ..
            } if stop_reason == "auth_required" && err == "401 invalid api key"
        )));

        // Case B: rate limit failure after retry preserves finalError and TurnErrorKind::RateLimit.
        let mut drv2 = start_ready_driver();
        out.clear();
        drv2.on_command(
            DriverCommand::Prompt {
                text: "hi".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(&mut drv2, json!({ "type": "agent_start" }), &mut out);
        feed_json(
            &mut drv2,
            json!({ "type": "auto_retry_start", "attempt": 1, "maxAttempts": 3 }),
            &mut out,
        );
        feed_json(
            &mut drv2,
            json!({ "type": "auto_retry_end", "success": false, "finalError": "429 rate limit exceeded" }),
            &mut out,
        );
        out.clear();
        feed_json(
            &mut drv2,
            json!({ "type": "agent_settled", "aborted": false }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    stop_reason,
                    error: Some(err),
                    error_kind: Some(TurnErrorKind::RateLimit { .. }),
                    ..
                },
                ..
            } if stop_reason == "error" && err == "429 rate limit exceeded"
        )));

        // Case C: message_end stopReason=error without errorMessage sets fallback error.
        let mut drv3 = start_ready_driver();
        out.clear();
        drv3.on_command(
            DriverCommand::Prompt {
                text: "hi".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(&mut drv3, json!({ "type": "agent_start" }), &mut out);
        feed_json(
            &mut drv3,
            json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": "error" } }),
            &mut out,
        );
        out.clear();
        feed_json(
            &mut drv3,
            json!({ "type": "agent_settled", "aborted": false }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    stop_reason,
                    error: Some(err),
                    error_kind: Some(_),
                    ..
                },
                ..
            } if stop_reason == "error" && err == "assistant message error"
        )));
    }

    #[test]
    fn stale_rpc_mismatch_does_not_clobber_active_prompt_abort_or_compact_latch() {
        let mut drv = start_ready_driver();
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Prompt {
                text: "turn 1".into(),
                images: vec![],
            },
            &mut out,
        );
        let p1 = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "prompt")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("turn 1 prompt id");
        feed_json(&mut drv, json!({ "type": "agent_start" }), &mut out);
        feed_json(
            &mut drv,
            json!({ "type": "agent_settled", "aborted": false }),
            &mut out,
        );

        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "turn 2".into(),
                images: vec![],
            },
            &mut out,
        );
        let p2 = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "prompt")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("turn 2 prompt id");
        assert_ne!(p1, p2);

        // Stale mismatched response for turn 1 must not disturb turn 2.
        out.clear();
        feed_json(
            &mut drv,
            json!({ "id": p1, "type": "response", "command": "abort", "success": true }),
            &mut out,
        );
        let p2_num: u64 = p2.parse().expect("u64 prompt id");
        assert_eq!(drv.prompt_rpc_id, Some(p2_num));

        // Direct latch-guard check for Prompt, Abort, and Compact with a stale id.
        let stale = p2_num + 999;
        drv.abort_rpc_id = Some(p2_num + 1);
        drv.compact_rpc_id = Some(p2_num + 2);
        drv.compact_in_flight = true;
        drv.release_rpc_latch_on_error(stale, &PendingRpc::Prompt, &mut out);
        drv.release_rpc_latch_on_error(stale, &PendingRpc::Abort, &mut out);
        drv.release_rpc_latch_on_error(stale, &PendingRpc::Compact, &mut out);
        assert_eq!(drv.prompt_rpc_id, Some(p2_num));
        assert_eq!(drv.abort_rpc_id, Some(p2_num + 1));
        assert_eq!(drv.compact_rpc_id, Some(p2_num + 2));
        assert!(drv.compact_in_flight);

        drv.abort_rpc_id = None;
        drv.compact_rpc_id = None;
        drv.compact_in_flight = false;

        // Turn 2 completes cleanly on disposition=handled.
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": p2,
                "type": "response",
                "command": "prompt",
                "success": true,
                "data": { "disposition": "handled" }
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd { stop_reason, .. },
                ..
            } if stop_reason == "end_turn"
        )));
    }

    #[test]
    fn compact_deduplicates_both_orderings_and_rejects_overlapping_compact() {
        // Ordering A: compaction_end before compact RPC response; overlapping Compact rejected.
        let mut drv = start_ready_driver();
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        let c1 = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "compact")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("c1 id");
        out.clear();
        feed_json(
            &mut drv,
            json!({ "type": "compaction_end", "aborted": false, "result": { "tokensBefore": 3000, "tokensAfter": 800 } }),
            &mut out,
        );
        assert_eq!(
            out.iter()
                .filter(|a| matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::Compaction { .. },
                        ..
                    }
                ))
                .count(),
            1
        );

        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        assert!(!written_frames(&out).iter().any(|f| f["type"] == "compact"));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "info" && message.contains("already in progress")
        )));

        out.clear();
        feed_json(
            &mut drv,
            json!({ "id": c1, "type": "response", "command": "compact", "success": true, "data": {} }),
            &mut out,
        );
        assert!(!out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Compaction { .. },
                ..
            }
        )));

        // Ordering B: compact RPC response before compaction_end deduplicates trailing event.
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        let c2 = written_frames(&out)
            .into_iter()
            .find(|f| f["type"] == "compact")
            .and_then(|f| f["id"].as_str().map(str::to_string))
            .expect("c2 id");
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "id": c2,
                "type": "response",
                "command": "compact",
                "success": true,
                "data": { "tokensBefore": 4000, "tokensAfter": 900 }
            }),
            &mut out,
        );
        assert_eq!(
            out.iter()
                .filter(|a| matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::Compaction { .. },
                        ..
                    }
                ))
                .count(),
            1
        );
        out.clear();
        feed_json(
            &mut drv,
            json!({
                "type": "compaction_end",
                "aborted": false,
                "result": { "tokensBefore": 4000, "tokensAfter": 900 }
            }),
            &mut out,
        );
        assert!(!out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Compaction { .. },
                ..
            }
        )));

        // Subsequent auto-compaction emits normally (suppress flag consumed/reset).
        out.clear();
        feed_json(&mut drv, json!({ "type": "compaction_start" }), &mut out);
        feed_json(
            &mut drv,
            json!({ "type": "compaction_end", "aborted": false, "result": { "tokensBefore": 2000, "tokensAfter": 500 } }),
            &mut out,
        );
        assert_eq!(
            out.iter()
                .filter(|a| matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::Compaction { .. },
                        ..
                    }
                ))
                .count(),
            1
        );
    }

    #[test]
    fn interrupt_with_open_ui_dialog_restarts_prompt_deadline_and_flushes_queued_prompt() {
        let mut drv = PiRpcDriver::new(AcpProfileCfg {
            handshake_timeout_ms: 1_000,
            ..AcpProfileCfg::default()
        });
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/tmp"),
                now_ms: 1_000,
                ..StartContext::default()
            },
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "id": "1",
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": { "sessionId": "pi-stop-dlg", "thinkingLevel": "off" }
            }),
            &mut out,
        );

        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "/dlg-stop".into(),
                images: vec![],
            },
            &mut out,
        );
        feed_json(
            &mut drv,
            json!({
                "type": "extension_ui_request",
                "id": "dlg-stop",
                "method": "confirm",
                "title": "Proceed?"
            }),
            &mut out,
        );
        out.clear();
        drv.on_tick(5_000, &mut out);
        assert!(!out
            .iter()
            .any(|a| matches!(a, DriverAction::Turn(TurnSignal::Ended { .. }))));

        out.clear();
        drv.on_command(DriverCommand::Cancel, &mut out);
        assert!(written_frames(&out).iter().any(|f| {
            f["type"] == "extension_ui_response" && f["id"] == "dlg-stop" && f["cancelled"] == true
        }));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::PermissionResolved {
                    request_id,
                    outcome,
                },
                ..
            } if request_id == "dlg-stop" && outcome == "cancelled"
        )));

        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "after-cancel".into(),
                images: vec![],
            },
            &mut out,
        );
        assert!(!written_frames(&out)
            .iter()
            .any(|f| f["type"] == "prompt" && f["message"] == "after-cancel"));

        out.clear();
        drv.on_tick(5_999, &mut out);
        assert!(!out
            .iter()
            .any(|a| matches!(a, DriverAction::Turn(TurnSignal::Ended { .. }))));

        out.clear();
        drv.on_tick(6_000, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd {
                    stop_reason,
                    error_kind: Some(TurnErrorKind::ProtocolFatal),
                    ..
                },
                ..
            } if stop_reason == "timeout"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "timeout"
        )));
        assert!(written_frames(&out)
            .iter()
            .any(|f| f["type"] == "prompt" && f["message"] == "after-cancel"));
    }
}
