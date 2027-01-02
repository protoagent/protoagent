//! Sans-I/O Agent Client Protocol (ACP) driver with handshake-time v1/v2 dispatch,
//! unconditional defensive normalizers, and turn-level `session/load` reconciliation.

use crate::acp::{
    classify_permission_scope, normalize_capabilities, normalize_config_options,
    parse_mode_update_text, select_permission_option, AcpProfileCfg, AgentInfo, LoadReconciler,
};
use crate::driver::common::{
    BlobSpillPolicy, LineSplitter, RpcCorrelationTable, SplitEvent, TurnFingerprinter,
};
use crate::driver::{
    DriverAction, DriverCommand, HostCall, HostCallId, HostCallResult, HostReply, SessionDriver,
    SpillId, StartContext, TurnSignal, MAX_INFLIGHT_RPC, MAX_PENDING_PROMPTS,
};
use protoagent_protocol::events::{
    AuthMethod, CanonicalEvent, PermissionOption, PlanEntry, SessionCapabilities, SlashCommandInfo,
    TokenUsage, TurnErrorKind, UsageScope,
};
use protoagent_protocol::{BlobRef, PermissionDecision, SessionControl};
use serde_json::value::RawValue;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};

/// State negotiated after the `initialize` RPC completes.
#[derive(Debug, Clone)]
pub struct InitHandshakeState {
    pub started_ms: u64,
    pub timeout_ms: u64,
    pub timed_out: bool,
}

/// Active ACP v1 session state.
#[derive(Debug, Clone)]
pub struct V1State {
    pub agent_name: String,
    pub agent_version: Option<String>,
    pub session_id: Option<String>,
    pub capabilities: SessionCapabilities,
    pub auth_methods: Vec<AuthMethod>,
    pub active_prompt_id: Option<u64>,
    pub load_in_progress: bool,
    pub replayed_fps: Vec<[u8; 16]>,
}

/// Active ACP v2 session state (activated when `initialize` negotiates `protocolVersion == 2`).
#[derive(Debug, Clone)]
pub struct V2State {
    pub inner: V1State,
}

/// Handshake-time protocol version dispatch held inside [`AcpDriver`].
#[derive(Debug, Clone)]
pub enum AcpProtocolState {
    Initializing(InitHandshakeState),
    V1(V1State),
    V2(V2State),
}

impl AcpProtocolState {
    /// Returns the active protocol version number once negotiated (`None` while initializing).
    pub const fn negotiated_version(&self) -> Option<u64> {
        match self {
            Self::Initializing(_) => None,
            Self::V1(_) => Some(1),
            Self::V2(_) => Some(2),
        }
    }

    fn session_mut(&mut self) -> Option<&mut V1State> {
        match self {
            Self::Initializing(_) => None,
            Self::V1(s) => Some(s),
            Self::V2(s) => Some(&mut s.inner),
        }
    }

    fn session_ref(&self) -> Option<&V1State> {
        match self {
            Self::Initializing(_) => None,
            Self::V1(s) => Some(s),
            Self::V2(s) => Some(&s.inner),
        }
    }
}

#[derive(Debug, Clone)]
enum PendingRpc {
    Initialize,
    SessionNew,
    SessionResume,
    SessionLoad,
    SessionPrompt,
    Compact,
    SetModel,
    Steer { text: String },
    ExtCommand { namespace: String, kind: String },
    Control { label: &'static str },
}

#[derive(Debug, Clone)]
struct PendingPermission {
    rpc_id: Value,
    options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, Default)]
struct ReplayedTurn {
    text: String,
    tool_ids: Vec<String>,
    events: Vec<(Option<String>, CanonicalEvent)>,
}

/// Pure synchronous ACP driver owned by a daemon shard thread.
pub struct AcpDriver {
    cfg: AcpProfileCfg,
    splitter: LineSplitter,
    rpc: RpcCorrelationTable<PendingRpc>,
    state: AcpProtocolState,
    ctx: StartContext,
    now_ms: u64,
    pending_prompts: VecDeque<(String, Vec<BlobRef>)>,
    pending_controls: VecDeque<SessionControl>,
    last_config_options: Vec<protoagent_protocol::events::NormalizedConfigOption>,
    pending_permissions: HashMap<String, PendingPermission>,
    pending_elicitations: HashMap<String, Value>,
    auth_blocked_handshake: Option<PendingRpc>,
    compact_in_flight: bool,
    model_barriers_in_flight: usize,
    mcp_blocked: bool,
    mcp_block_reason: Option<String>,
    reconciler: LoadReconciler,
    blob_policy: BlobSpillPolicy,
    load_turns: Vec<ReplayedTurn>,
    next_spill_id: u64,
    pending_spills: HashMap<SpillId, (Option<String>, CanonicalEvent)>,
    next_host_call_id: u64,
    pending_host_calls: HashMap<HostCallId, Value>,
}

impl AcpDriver {
    pub fn new(cfg: AcpProfileCfg) -> Self {
        let timeout_ms = cfg.handshake_timeout_ms;
        Self {
            cfg,
            splitter: LineSplitter::default(),
            rpc: RpcCorrelationTable::default(),
            state: AcpProtocolState::Initializing(InitHandshakeState {
                started_ms: 0,
                timeout_ms,
                timed_out: false,
            }),
            ctx: StartContext::default(),
            now_ms: 0,
            pending_prompts: VecDeque::new(),
            pending_controls: VecDeque::new(),
            last_config_options: Vec::new(),
            pending_permissions: HashMap::new(),
            pending_elicitations: HashMap::new(),
            auth_blocked_handshake: None,
            compact_in_flight: false,
            model_barriers_in_flight: 0,
            mcp_blocked: false,
            mcp_block_reason: None,
            reconciler: LoadReconciler::new(Default::default(), 0),
            blob_policy: BlobSpillPolicy::default(),
            load_turns: Vec::new(),
            next_spill_id: 1,
            pending_spills: HashMap::new(),
            next_host_call_id: 1,
            pending_host_calls: HashMap::new(),
        }
    }

    fn is_load_in_progress(&self) -> bool {
        self.state.session_ref().is_some_and(|s| s.load_in_progress)
    }

    fn push_feed_event(
        &mut self,
        scope_id: Option<String>,
        event: CanonicalEvent,
        out: &mut Vec<DriverAction>,
    ) {
        if self.is_load_in_progress() {
            if self.load_turns.is_empty() {
                self.load_turns.push(ReplayedTurn::default());
            }
            if let Some(turn) = self.load_turns.last_mut() {
                turn.events.push((scope_id, event));
            }
        } else {
            out.push(DriverAction::EmitFeed { scope_id, event });
        }
    }

    /// Current protocol negotiation state (useful for diagnostics and unit tests).
    pub const fn protocol_state(&self) -> &AcpProtocolState {
        &self.state
    }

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
            "jsonrpc": "2.0",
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

    fn send_reply(id: Value, result: Value, out: &mut Vec<DriverAction>) {
        let frame = json!({
            "jsonrpc": "2.0",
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

    fn send_error_reply(id: Value, code: i64, message: &str, out: &mut Vec<DriverAction>) {
        let frame = json!({
            "jsonrpc": "2.0",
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

    fn send_notification(method: &str, params: Value, out: &mut Vec<DriverAction>) {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut bytes = serde_json::to_vec(&frame).unwrap_or_default();
        bytes.push(b'\n');
        out.push(DriverAction::WriteStdin {
            bytes,
            is_control_reply: true,
        });
    }

    fn handle_line(&mut self, line: &str, out: &mut Vec<DriverAction>) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::Notice {
                    severity: "warning".into(),
                    message: "ignored malformed non-JSON line from ACP agent".into(),
                },
            });
            return;
        };

        let has_method = msg.get("method").and_then(Value::as_str).is_some();
        let has_id = msg.get("id").is_some_and(|v| !v.is_null());

        if has_method && has_id {
            self.handle_agent_request(msg, out);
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
            let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_string();
            let data_str = err.get("data").and_then(Value::as_str);
            let auth_match =
                self.cfg.auth_matchers.iter().any(|m| {
                    m.matches(code, &message) || data_str.is_some_and(|d| m.matches(code, d))
                }) || (code == -32000
                    && (err.get("data").and_then(|d| d.get("authMethods")).is_some()
                        || matches!(
                            pending,
                            PendingRpc::SessionNew
                                | PendingRpc::SessionResume
                                | PendingRpc::SessionLoad
                        )));
            if auth_match {
                if matches!(
                    pending,
                    PendingRpc::SessionNew | PendingRpc::SessionResume | PendingRpc::SessionLoad
                ) {
                    self.auth_blocked_handshake = Some(pending.clone());
                }
                let mut auth_methods = err.get("data").map(parse_auth_methods).unwrap_or_default();
                if auth_methods.is_empty() {
                    auth_methods = self
                        .state
                        .session_ref()
                        .map(|s| s.auth_methods.clone())
                        .unwrap_or_default();
                }
                let auth_message = match data_str.map(str::trim).filter(|d| !d.is_empty()) {
                    Some(d) if !message.contains(d) => format!("{message}: {d}"),
                    _ => message.clone(),
                };
                match pending {
                    PendingRpc::SessionLoad => {
                        if let Some(s) = self.state.session_mut() {
                            s.load_in_progress = false;
                        }
                        self.load_turns.clear();
                    }
                    PendingRpc::Compact => {
                        self.compact_in_flight = false;
                    }
                    PendingRpc::SetModel => {
                        self.model_barriers_in_flight =
                            self.model_barriers_in_flight.saturating_sub(1);
                    }
                    _ => {}
                }
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::AuthRequired {
                        message: auth_message,
                        auth_methods,
                        terminal_cmd: self.cfg.auth_hint.clone(),
                    },
                });
                if matches!(pending, PendingRpc::SessionPrompt) {
                    if let Some(s) = self.state.session_mut() {
                        s.active_prompt_id = None;
                    }
                    self.cancel_pending_requests(out);
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: "auth_required".into(),
                            error: Some(message),
                            error_kind: Some(TurnErrorKind::Auth),
                            usage: None,
                        },
                    });
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: "auth_required".into(),
                    }));
                }
                return;
            }

            if matches!(pending, PendingRpc::SessionLoad) {
                if let Some(s) = self.state.session_mut() {
                    s.load_in_progress = false;
                }
                self.load_turns.clear();
            }

            if matches!(pending, PendingRpc::SessionPrompt) {
                if let Some(s) = self.state.session_mut() {
                    s.active_prompt_id = None;
                }
                self.cancel_pending_requests(out);
                let kind =
                    crate::driver::guard::classify_turn_error(Some(code), &message, Some("error"));
                if kind == TurnErrorKind::Auth {
                    let mut auth_methods =
                        err.get("data").map(parse_auth_methods).unwrap_or_default();
                    if auth_methods.is_empty() {
                        auth_methods = self
                            .state
                            .session_ref()
                            .map(|s| s.auth_methods.clone())
                            .unwrap_or_default();
                    }
                    let auth_message = match data_str.map(str::trim).filter(|d| !d.is_empty()) {
                        Some(d) if !message.contains(d) => format!("{message}: {d}"),
                        _ => message.clone(),
                    };
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::AuthRequired {
                            message: auth_message,
                            auth_methods,
                            terminal_cmd: self.cfg.auth_hint.clone(),
                        },
                    });
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: "auth_required".into(),
                            error: Some(message),
                            error_kind: Some(TurnErrorKind::Auth),
                            usage: None,
                        },
                    });
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: "auth_required".into(),
                    }));
                } else {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: "error".into(),
                            error: Some(message),
                            error_kind: Some(kind),
                            usage: None,
                        },
                    });
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: "error".into(),
                    }));
                    self.flush_pending_prompt(out);
                }
            } else if matches!(pending, PendingRpc::Compact) {
                self.compact_in_flight = false;
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Notice {
                        severity: "warning".into(),
                        message: format!("ACP session/compact failed ({code}): {message}"),
                    },
                });
                self.flush_pending_prompt(out);
            } else if matches!(pending, PendingRpc::SetModel) {
                self.model_barriers_in_flight = self.model_barriers_in_flight.saturating_sub(1);
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Notice {
                        severity: "warning".into(),
                        message: format!("ACP session/set_model failed ({code}): {message}"),
                    },
                });
                self.flush_pending_prompt(out);
            } else if matches!(pending, PendingRpc::Steer { .. }) {
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Notice {
                        severity: "warning".into(),
                        message: format!("ACP steering failed ({code}): {message}"),
                    },
                });
            } else if let PendingRpc::ExtCommand { namespace, kind } = &pending {
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Notice {
                        severity: "warning".into(),
                        message: format!(
                            "ACP extension command {namespace}/{kind} failed ({code}): {message}"
                        ),
                    },
                });
            } else {
                let ctx_label = match &pending {
                    PendingRpc::Control { label } => format!(" ({label})"),
                    _ => String::new(),
                };
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Notice {
                        severity: "error".into(),
                        message: format!("ACP error {code}{ctx_label}: {message}"),
                    },
                });
            }
            return;
        }

        let result = msg.get("result").cloned().unwrap_or(Value::Null);
        match pending {
            PendingRpc::Initialize => self.on_initialize_result(result, out),
            PendingRpc::SessionNew | PendingRpc::SessionResume | PendingRpc::SessionLoad => {
                let was_load = matches!(pending, PendingRpc::SessionLoad);
                self.on_session_ready(result, was_load, out);
            }
            PendingRpc::SessionPrompt => {
                if let Some(s) = self.state.session_mut() {
                    s.active_prompt_id = None;
                }
                let stop_reason = result
                    .get("stopReason")
                    .or_else(|| result.get("stop_reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn")
                    .to_string();
                let usage = result.get("usage").map(parse_token_usage);
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::TurnEnd {
                        stop_reason: stop_reason.clone(),
                        error: None,
                        error_kind: None,
                        usage,
                    },
                });
                self.cancel_pending_requests(out);
                out.push(DriverAction::Turn(TurnSignal::Ended { stop_reason }));
                self.flush_pending_prompt(out);
            }
            PendingRpc::Compact => {
                let before_tokens = result
                    .get("beforeTokens")
                    .or_else(|| result.get("before_tokens"))
                    .and_then(Value::as_u64);
                let after_tokens = result
                    .get("afterTokens")
                    .or_else(|| result.get("after_tokens"))
                    .and_then(Value::as_u64);
                let summary = result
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
                self.compact_in_flight = false;
                self.flush_pending_prompt(out);
            }
            PendingRpc::SetModel => {
                self.model_barriers_in_flight = self.model_barriers_in_flight.saturating_sub(1);
                self.flush_pending_prompt(out);
            }
            PendingRpc::Steer { text } => {
                let outcome = result.get("outcome").and_then(Value::as_str);
                if matches!(outcome, Some("promptRequired" | "prompt_required")) {
                    if self.mcp_blocked {
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::Notice {
                                severity: "warning".into(),
                                message: "ACP steering requires a prompt, but session is blocked due to unsupported MCP transports".into(),
                            },
                        });
                    } else if self.pending_prompts.len() < MAX_PENDING_PROMPTS {
                        self.pending_prompts.push_back((text, Vec::new()));
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::Notice {
                                severity: "info".into(),
                                message: "no active turn for steering; queued as next prompt"
                                    .into(),
                            },
                        });
                        self.flush_pending_prompt(out);
                    } else {
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::Notice {
                                severity: "warning".into(),
                                message: "ACP steering requires a prompt, but pending prompt queue is full".into(),
                            },
                        });
                    }
                } else if let Some(other) =
                    outcome.filter(|o| !matches!(*o, "injected" | "accepted" | "ok" | "queued"))
                {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: format!("ACP steering returned outcome \"{other}\""),
                        },
                    });
                }
            }
            PendingRpc::ExtCommand { namespace, kind } => {
                let emit_ext = match &result {
                    Value::Object(map) => !map.is_empty(),
                    Value::Array(arr) => !arr.is_empty(),
                    _ => false,
                };
                if emit_ext {
                    let raw = RawValue::from_string(result.to_string()).unwrap_or_else(|_| {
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
            PendingRpc::Control { label } => {
                if label == "authenticate" {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "internal".into(),
                            message: "auth_resolved".into(),
                        },
                    });
                    let no_session = self
                        .state
                        .session_ref()
                        .and_then(|s| s.session_id.as_deref())
                        .is_none_or(str::is_empty);
                    if let Some(handshake) = self.auth_blocked_handshake.take() {
                        if no_session {
                            self.send_session_open(handshake, out);
                        }
                    } else if !no_session {
                        self.flush_pending_prompt(out);
                    }
                }
            }
        }
    }

    fn on_initialize_result(&mut self, result: Value, out: &mut Vec<DriverAction>) {
        let version = result
            .get("protocolVersion")
            .or_else(|| result.get("protocol_version"))
            .and_then(Value::as_u64)
            .unwrap_or(1);
        // Defensive: cursor-agent can emit `agentInfo: null`.
        let info: AgentInfo = result
            .get("agentInfo")
            .or_else(|| result.get("agent_info"))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let capabilities = normalize_capabilities(&result);
        let auth_methods = parse_auth_methods(&result);
        let base = V1State {
            agent_name: info.name.unwrap_or_else(|| "acp".into()),
            agent_version: info.version,
            session_id: None,
            capabilities: capabilities.clone(),
            auth_methods,
            active_prompt_id: None,
            load_in_progress: false,
            replayed_fps: Vec::new(),
        };
        self.state = if version >= 2 {
            AcpProtocolState::V2(V2State { inner: base })
        } else {
            AcpProtocolState::V1(base)
        };

        if !self.ctx.required_mcp_transports.is_empty() {
            let unsupported: Vec<&str> = self
                .ctx
                .required_mcp_transports
                .iter()
                .map(String::as_str)
                .filter(|t| !capabilities.supports_mcp_transport(t, self.cfg.drops_mcp_servers))
                .collect();
            if !unsupported.is_empty() {
                self.mcp_blocked = true;
                self.pending_prompts.clear();
                self.pending_controls.clear();
                let msg = format!(
                    "agent does not support required MCP transport(s): {}",
                    unsupported.join(", ")
                );
                self.mcp_block_reason = Some(msg.clone());
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Notice {
                        severity: "error".into(),
                        message: msg.clone(),
                    },
                });
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::TurnEnd {
                        stop_reason: "mcp_unsupported".into(),
                        error: Some(msg),
                        error_kind: Some(TurnErrorKind::ProtocolFatal),
                        usage: None,
                    },
                });
                out.push(DriverAction::Turn(TurnSignal::Ended {
                    stop_reason: "mcp_unsupported".into(),
                }));
                out.push(DriverAction::CloseStdin);
                return;
            }
        }

        let pending = if let Some(_resume_id) = self.ctx.resume_id.as_ref() {
            if capabilities.can_resume {
                PendingRpc::SessionResume
            } else {
                PendingRpc::SessionLoad
            }
        } else {
            PendingRpc::SessionNew
        };
        self.send_session_open(pending, out);
    }

    fn send_session_open(&mut self, pending: PendingRpc, out: &mut Vec<DriverAction>) {
        let cwd = self.ctx.cwd.to_string_lossy().to_string();
        match pending {
            PendingRpc::SessionResume => {
                if let Some(resume_id) = self.ctx.resume_id.clone() {
                    let params = json!({
                        "sessionId": resume_id,
                        "cwd": cwd,
                        "mcpServers": [],
                    });
                    self.send_rpc(
                        "session/resume",
                        params,
                        PendingRpc::SessionResume,
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    );
                }
            }
            PendingRpc::SessionLoad => {
                if let Some(resume_id) = self.ctx.resume_id.clone() {
                    if let Some(s) = self.state.session_mut() {
                        s.load_in_progress = true;
                        s.replayed_fps.clear();
                    }
                    self.load_turns.clear();
                    let params = json!({
                        "sessionId": resume_id,
                        "cwd": cwd,
                        "mcpServers": [],
                    });
                    self.send_rpc(
                        "session/load",
                        params,
                        PendingRpc::SessionLoad,
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    );
                }
            }
            _ => {
                let params = json!({
                    "cwd": cwd,
                    "mcpServers": [],
                });
                self.send_rpc(
                    "session/new",
                    params,
                    PendingRpc::SessionNew,
                    self.cfg.handshake_timeout_ms,
                    true,
                    out,
                );
            }
        }
    }

    /// Cancels and clears any pending elicitations and permission prompts when a turn ends or is
    /// cancelled so the agent never waits forever and the inbox clears immediately.
    fn cancel_pending_requests(&mut self, out: &mut Vec<DriverAction>) {
        let elicitations: Vec<(String, Value)> = self.pending_elicitations.drain().collect();
        for (request_id, rpc_id) in elicitations {
            Self::send_reply(rpc_id, json!({ "action": "cancel" }), out);
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::Notice {
                    severity: "internal".into(),
                    message: format!("elicitation_resolved:{request_id}"),
                },
            });
        }
        let permissions: Vec<(String, PendingPermission)> =
            self.pending_permissions.drain().collect();
        for (request_id, pending) in permissions {
            Self::send_reply(
                pending.rpc_id,
                json!({ "outcome": { "outcome": "cancelled" } }),
                out,
            );
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::PermissionResolved {
                    request_id,
                    outcome: "cancelled".into(),
                },
            });
        }
    }

    fn on_session_ready(&mut self, result: Value, was_load: bool, out: &mut Vec<DriverAction>) {
        let session_id = result
            .get("sessionId")
            .or_else(|| result.get("session_id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| self.ctx.resume_id.clone())
            .unwrap_or_default();
        let config_options = normalize_config_options(&result);
        self.last_config_options = config_options.clone();

        let (agent_name, agent_version, capabilities, auth_methods, boundary_ev, replay_events) =
            if let Some(s) = self.state.session_mut() {
                s.session_id = Some(session_id.clone());
                let (boundary, replay_events) = if was_load && s.load_in_progress {
                    s.load_in_progress = false;
                    let turns = std::mem::take(&mut self.load_turns);
                    let base = self.ctx.recovery.base_turn_idx;
                    let fps: Vec<[u8; 16]> = turns
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| !t.text.is_empty() || !t.tool_ids.is_empty())
                        .enumerate()
                        .map(|(idx, (_, t))| {
                            let tool_refs: Vec<&str> =
                                t.tool_ids.iter().map(String::as_str).collect();
                            TurnFingerprinter::fingerprint(
                                base.saturating_add(idx as u64),
                                "assistant",
                                &t.text,
                                &tool_refs,
                            )
                        })
                        .collect();
                    s.replayed_fps = fps;
                    let plan = self.reconciler.reconcile(&s.replayed_fps);
                    let skip_turns = match &plan {
                        crate::acp::ReconcilePlan::ResumeAfter { skip_turns }
                        | crate::acp::ReconcilePlan::ReplacePartial { skip_turns, .. }
                        | crate::acp::ReconcilePlan::Reset { skip_turns, .. } => *skip_turns,
                    };
                    let boundary = LoadReconciler::boundary_event(&plan);
                    let mut assistant_seen = 0usize;
                    let mut events = Vec::new();
                    for turn in turns {
                        let has_assistant = !turn.text.is_empty() || !turn.tool_ids.is_empty();
                        if assistant_seen >= skip_turns {
                            events.extend(turn.events);
                        }
                        if has_assistant {
                            assistant_seen += 1;
                        }
                    }
                    (boundary, events)
                } else {
                    (None, Vec::new())
                };
                (
                    s.agent_name.clone(),
                    s.agent_version.clone(),
                    s.capabilities.clone(),
                    s.auth_methods.clone(),
                    boundary,
                    replay_events,
                )
            } else {
                return;
            };

        if !session_id.is_empty() {
            out.push(DriverAction::SessionId(session_id.clone()));
        }
        out.push(DriverAction::EmitFeed {
            scope_id: None,
            event: CanonicalEvent::Init {
                agent_name,
                agent_version,
                session_id,
                capabilities,
                config_options,
                auth_methods,
            },
        });
        if let Some(ev) = boundary_ev {
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: ev,
            });
        }
        for (scope_id, event) in replay_events {
            out.push(DriverAction::EmitFeed { scope_id, event });
        }
        let sid_ready = self
            .state
            .session_ref()
            .and_then(|s| s.session_id.clone())
            .unwrap_or_default();
        if !sid_ready.is_empty() {
            while let Some(ctrl) = self.pending_controls.pop_front() {
                self.dispatch_control(&sid_ready, ctrl, out);
            }
        }
        self.flush_pending_prompt(out);
    }

    fn dispatch_control(
        &mut self,
        session_id: &str,
        control: SessionControl,
        out: &mut Vec<DriverAction>,
    ) {
        match control {
            SessionControl::Interrupt => {
                Self::send_notification("session/cancel", json!({ "sessionId": session_id }), out);
                self.cancel_pending_requests(out);
            }
            SessionControl::SetConfigOption { config_id, value } => {
                self.send_rpc(
                    "session/set_config_option",
                    json!({
                        "sessionId": session_id,
                        "configId": config_id,
                        "value": value,
                    }),
                    PendingRpc::Control {
                        label: "set_config_option",
                    },
                    self.cfg.handshake_timeout_ms,
                    true,
                    out,
                );
            }
            SessionControl::SetModel { model } => {
                let model_opt_id = self
                    .last_config_options
                    .iter()
                    .find(|o| o.category == "model")
                    .map(|o| o.id.clone());
                let sent = if let Some(config_id) = model_opt_id {
                    self.send_rpc(
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": config_id,
                            "value": model,
                        }),
                        PendingRpc::SetModel,
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    )
                } else {
                    self.send_rpc(
                        "session/set_model",
                        json!({ "sessionId": session_id, "modelId": model }),
                        PendingRpc::SetModel,
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    )
                };
                if sent.is_some() {
                    self.model_barriers_in_flight = self.model_barriers_in_flight.saturating_add(1);
                } else {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: "failed to switch model: RPC table is full".into(),
                        },
                    });
                }
            }
            SessionControl::SetEffort { effort } => {
                if let Some(opt) = self.last_config_options.iter().find(|o| {
                    matches!(
                        o.category.as_str(),
                        "thought_level" | "effort" | "reasoning_effort" | "thinking"
                    ) || matches!(
                        o.id.as_str(),
                        "thought_level" | "effort" | "reasoning_effort" | "thinking"
                    )
                }) {
                    self.send_rpc(
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": opt.id,
                            "value": effort,
                        }),
                        PendingRpc::Control {
                            label: "set_config_option",
                        },
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    );
                } else {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "info".into(),
                            message: format!("effort \"{effort}\" is not supported by this agent"),
                        },
                    });
                }
            }
            SessionControl::SetPermissionMode { mode } => {
                self.send_rpc(
                    "session/set_mode",
                    json!({ "sessionId": session_id, "modeId": mode }),
                    PendingRpc::Control { label: "set_mode" },
                    self.cfg.handshake_timeout_ms,
                    true,
                    out,
                );
            }
            SessionControl::Steer { text } => {
                let can_steer = self
                    .state
                    .session_ref()
                    .is_some_and(|s| s.capabilities.can_steer);
                let method = self
                    .cfg
                    .steering_method
                    .clone()
                    .or_else(|| can_steer.then(|| "_session/steering".into()));
                if let Some(method) = method {
                    let params = json!({
                        "sessionId": session_id,
                        "prompt": [{ "type": "text", "text": text }],
                    });
                    if self
                        .send_rpc(
                            &method,
                            params,
                            PendingRpc::Steer { text },
                            self.cfg.handshake_timeout_ms,
                            true,
                            out,
                        )
                        .is_none()
                    {
                        out.push(DriverAction::EmitFeed {
                            scope_id: None,
                            event: CanonicalEvent::Notice {
                                severity: "warning".into(),
                                message: "failed to send steering: RPC table is full".into(),
                            },
                        });
                    }
                } else {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "info".into(),
                            message: "steering is not supported by this agent".into(),
                        },
                    });
                }
            }
            SessionControl::Compact => {
                let can_compact = self
                    .state
                    .session_ref()
                    .is_some_and(|s| s.capabilities.can_compact);
                if !can_compact {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "info".into(),
                            message: "compaction is not supported by this agent".into(),
                        },
                    });
                } else if self.compact_in_flight {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "info".into(),
                            message: "compaction is already in progress".into(),
                        },
                    });
                } else if self
                    .send_rpc(
                        "session/compact",
                        json!({ "sessionId": session_id }),
                        PendingRpc::Compact,
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    )
                    .is_some()
                {
                    self.compact_in_flight = true;
                } else {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: "failed to start compaction: RPC table is full".into(),
                        },
                    });
                }
            }
            SessionControl::Authenticate { method_id } => {
                self.send_rpc(
                    "authenticate",
                    json!({ "methodId": method_id }),
                    PendingRpc::Control {
                        label: "authenticate",
                    },
                    self.cfg.handshake_timeout_ms,
                    true,
                    out,
                );
            }
            SessionControl::ElicitationReply {
                request_id,
                action,
                content,
            } => {
                if let Some(rpc_id) = self.pending_elicitations.remove(&request_id) {
                    let mut res = json!({ "action": action });
                    if let Some(c) = content {
                        res["content"] = c;
                    }
                    Self::send_reply(rpc_id, res, out);
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "internal".into(),
                            message: format!("elicitation_resolved:{request_id}"),
                        },
                    });
                }
            }
            SessionControl::ExtCommand {
                namespace,
                kind,
                payload,
            } => {
                let parsed: Value = serde_json::from_str(payload.get()).unwrap_or(Value::Null);
                let ns = namespace.trim_start_matches('_');
                let method = format!("_{ns}/{kind}");
                let params = if ns == "auggie"
                    && kind == "enhancePrompt"
                    && parsed.get("action").is_none()
                    && parsed.get("draft").and_then(Value::as_str).is_some()
                {
                    let draft = parsed.get("draft").and_then(Value::as_str).unwrap_or("");
                    json!({ "sessionId": session_id, "draft": draft })
                } else {
                    json!({ "sessionId": session_id, "payload": parsed })
                };
                if self
                    .send_rpc(
                        &method,
                        params,
                        PendingRpc::ExtCommand { namespace, kind },
                        self.cfg.handshake_timeout_ms,
                        true,
                        out,
                    )
                    .is_none()
                {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: "failed to send extension command: RPC table is full".into(),
                        },
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_notification(&mut self, msg: Value, out: &mut Vec<DriverAction>) {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").unwrap_or(&Value::Null);
        let scope_id = params
            .get("scopeId")
            .or_else(|| params.get("scope_id"))
            .and_then(Value::as_str)
            .map(str::to_string);

        if method != "session/update" {
            let (namespace, kind) = match method {
                "_vibe/review" => ("vibe", "review"),
                "_auggie/enhancePrompt" => ("_auggie", "enhancePrompt"),
                _ => ("acp", method),
            };
            let raw = RawValue::from_string(params.to_string())
                .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("static json"));
            self.push_feed_event(
                scope_id,
                CanonicalEvent::Ext {
                    namespace: namespace.into(),
                    kind: kind.into(),
                    payload: raw,
                },
                out,
            );
            return;
        }

        let update = params.get("update").unwrap_or(params);
        let kind = update
            .get("sessionUpdate")
            .or_else(|| update.get("session_update"))
            .and_then(Value::as_str)
            .unwrap_or("");

        match kind {
            "user_message_chunk" => {
                let text = extract_text_content(update);
                if text.is_empty() {
                    return;
                }
                if self.is_load_in_progress() {
                    let need_new_turn = self
                        .load_turns
                        .last()
                        .is_none_or(|t| !t.text.is_empty() || !t.tool_ids.is_empty());
                    if need_new_turn {
                        self.load_turns.push(ReplayedTurn::default());
                    }
                }
                self.push_feed_event(
                    scope_id,
                    CanonicalEvent::User {
                        text,
                        attachments: Vec::new(),
                    },
                    out,
                );
            }
            "agent_message_chunk" => {
                let text = extract_text_content(update);
                if text.is_empty() {
                    return;
                }
                if let Some(mode) = parse_mode_update_text(&text) {
                    self.push_feed_event(
                        scope_id,
                        CanonicalEvent::ConfigUpdate {
                            config_options: vec![
                                protoagent_protocol::events::NormalizedConfigOption {
                                    id: "mode".into(),
                                    category: "mode".into(),
                                    label: "Mode".into(),
                                    current_value: Some(mode.to_string()),
                                    choices: Vec::new(),
                                },
                            ],
                        },
                        out,
                    );
                    return;
                }
                if self.is_load_in_progress() {
                    if self.load_turns.is_empty() {
                        self.load_turns.push(ReplayedTurn::default());
                    }
                    if let Some(turn) = self.load_turns.last_mut() {
                        turn.text.push_str(&text);
                    }
                }
                let message_id = update
                    .get("messageId")
                    .or_else(|| update.get("message_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                self.push_feed_event(
                    scope_id,
                    CanonicalEvent::TextDelta { text, message_id },
                    out,
                );
            }
            "agent_thought_chunk" => {
                let text = extract_text_content(update);
                if text.is_empty() {
                    return;
                }
                let message_id = update
                    .get("messageId")
                    .or_else(|| update.get("message_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                self.push_feed_event(
                    scope_id,
                    CanonicalEvent::ThoughtDelta { text, message_id },
                    out,
                );
            }
            "tool_call" => {
                let id = update
                    .get("toolCallId")
                    .or_else(|| update.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if self.is_load_in_progress() && !id.is_empty() {
                    if self.load_turns.is_empty() {
                        self.load_turns.push(ReplayedTurn::default());
                    }
                    if let Some(turn) = self.load_turns.last_mut() {
                        turn.tool_ids.push(id.clone());
                    }
                }
                let title = update
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let tool_kind = update
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("other")
                    .to_string();
                let input = update
                    .get("rawInput")
                    .or_else(|| update.get("input"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let locations = update
                    .get("locations")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|l| {
                                l.get("path")
                                    .and_then(Value::as_str)
                                    .or_else(|| l.as_str())
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.push_feed_event(
                    scope_id,
                    CanonicalEvent::ToolCall {
                        id,
                        title,
                        kind: tool_kind,
                        input,
                        locations,
                        patch: None,
                        patch_blob: None,
                    },
                    out,
                );
            }
            "tool_call_update" => {
                let id = update
                    .get("toolCallId")
                    .or_else(|| update.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let status = update
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let is_error = status.as_deref() == Some("failed")
                    || update
                        .get("isError")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                let raw_output = extract_tool_output(update);
                if let Some(text) = raw_output {
                    if self.blob_policy.should_spill(text.len()) {
                        let preview = self.blob_policy.make_preview(&text);
                        if self.is_load_in_progress() {
                            let ev = CanonicalEvent::ToolUpdate {
                                id,
                                status,
                                output: Some(preview),
                                output_blob: None,
                                is_error,
                                patch: None,
                                patch_blob: None,
                            };
                            self.push_feed_event(scope_id.clone(), ev, out);
                            self.push_feed_event(
                                scope_id,
                                CanonicalEvent::Notice {
                                    severity: "warning".into(),
                                    message: "replayed tool output truncated to preview".into(),
                                },
                                out,
                            );
                        } else {
                            let spill_id = SpillId(self.next_spill_id);
                            self.next_spill_id = self.next_spill_id.saturating_add(1);
                            let ev = CanonicalEvent::ToolUpdate {
                                id,
                                status,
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
                        }
                        return;
                    }
                    self.push_feed_event(
                        scope_id,
                        CanonicalEvent::ToolUpdate {
                            id,
                            status,
                            output: Some(text),
                            output_blob: None,
                            is_error,
                            patch: None,
                            patch_blob: None,
                        },
                        out,
                    );
                } else {
                    self.push_feed_event(
                        scope_id,
                        CanonicalEvent::ToolUpdate {
                            id,
                            status,
                            output: None,
                            output_blob: None,
                            is_error,
                            patch: None,
                            patch_blob: None,
                        },
                        out,
                    );
                }
            }
            "plan" => {
                let entries = update
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|e| {
                                Some(PlanEntry {
                                    content: e.get("content").and_then(Value::as_str)?.to_string(),
                                    status: e
                                        .get("status")
                                        .and_then(Value::as_str)
                                        .unwrap_or("pending")
                                        .to_string(),
                                    priority: e
                                        .get("priority")
                                        .and_then(Value::as_str)
                                        .map(str::to_string),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.push_feed_event(scope_id, CanonicalEvent::Plan { entries }, out);
            }
            "config_option_update" => {
                let config_options = normalize_config_options(update);
                self.last_config_options = config_options.clone();
                self.push_feed_event(
                    scope_id,
                    CanonicalEvent::ConfigUpdate { config_options },
                    out,
                );
            }
            "current_mode_update" => {
                let mode = update
                    .get("currentModeId")
                    .or_else(|| update.get("current_mode_id"))
                    .or_else(|| update.get("modeId"))
                    .or_else(|| update.get("mode_id"))
                    .and_then(Value::as_str);
                if let Some(mode) = mode.filter(|m| !m.is_empty()) {
                    if let Some(opt) = self
                        .last_config_options
                        .iter_mut()
                        .find(|o| o.category == "mode" || o.id == "mode")
                    {
                        opt.current_value = Some(mode.to_string());
                    } else {
                        self.last_config_options.push(
                            protoagent_protocol::events::NormalizedConfigOption {
                                id: "mode".into(),
                                category: "mode".into(),
                                label: "Mode".into(),
                                current_value: Some(mode.to_string()),
                                choices: Vec::new(),
                            },
                        );
                    }
                    let config_options = self.last_config_options.clone();
                    self.push_feed_event(
                        scope_id,
                        CanonicalEvent::ConfigUpdate { config_options },
                        out,
                    );
                }
            }
            "notice" => {
                let severity = update
                    .get("severity")
                    .and_then(Value::as_str)
                    .unwrap_or("info")
                    .to_string();
                let message = update
                    .get("message")
                    .or_else(|| update.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !message.is_empty() {
                    self.push_feed_event(
                        scope_id,
                        CanonicalEvent::Notice { severity, message },
                        out,
                    );
                }
            }
            "a2ui" => {
                let raw = RawValue::from_string(update.to_string())
                    .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("static json"));
                self.push_feed_event(
                    scope_id,
                    CanonicalEvent::Ext {
                        namespace: "qwen".into(),
                        kind: "a2ui".into(),
                        payload: raw,
                    },
                    out,
                );
            }
            "vibe/review" => {
                let raw = RawValue::from_string(update.to_string())
                    .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("static json"));
                self.push_feed_event(
                    scope_id,
                    CanonicalEvent::Ext {
                        namespace: "vibe".into(),
                        kind: "review".into(),
                        payload: raw,
                    },
                    out,
                );
            }
            "available_commands_update" => {
                let commands = update
                    .get("availableCommands")
                    .or_else(|| update.get("commands"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|c| {
                                Some(SlashCommandInfo {
                                    name: c.get("name").and_then(Value::as_str)?.to_string(),
                                    description: c
                                        .get("description")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string(),
                                    input_hint: c
                                        .get("input")
                                        .and_then(|i| i.get("hint"))
                                        .and_then(Value::as_str)
                                        .map(str::to_string),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.push_feed_event(scope_id, CanonicalEvent::CommandsUpdate { commands }, out);
            }
            "usage_update" => {
                let usage = parse_token_usage(update);
                self.push_feed_event(scope_id, CanonicalEvent::Usage(usage), out);
            }
            "compaction_update" | "compaction_summary_chunk" => {
                let before_tokens = update
                    .get("beforeTokens")
                    .or_else(|| update.get("before_tokens"))
                    .and_then(Value::as_u64);
                let after_tokens = update
                    .get("afterTokens")
                    .or_else(|| update.get("after_tokens"))
                    .and_then(Value::as_u64);
                let summary = update
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        let t = extract_text_content(update);
                        (!t.is_empty()).then_some(t)
                    });
                self.push_feed_event(
                    scope_id,
                    CanonicalEvent::Compaction {
                        before_tokens,
                        after_tokens,
                        summary,
                    },
                    out,
                );
            }
            other => {
                let raw = RawValue::from_string(update.to_string())
                    .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("static json"));
                self.push_feed_event(
                    scope_id,
                    CanonicalEvent::Ext {
                        namespace: "acp".into(),
                        kind: other.to_string(),
                        payload: raw,
                    },
                    out,
                );
            }
        }
    }

    fn handle_agent_request(&mut self, msg: Value, out: &mut Vec<DriverAction>) {
        let rpc_id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").unwrap_or(&Value::Null);
        let request_id = match &rpc_id {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };

        match method {
            "session/request_permission" => {
                let tc = params.get("toolCall").unwrap_or(&Value::Null);
                let tool_call_id = tc
                    .get("toolCallId")
                    .or_else(|| tc.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let title = tc
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Permission requested")
                    .to_string();
                let kind = tc
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("other")
                    .to_string();
                let input = tc
                    .get("rawInput")
                    .or_else(|| tc.get("input"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let options: Vec<PermissionOption> = params
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|o| {
                                let opt_id = o
                                    .get("optionId")
                                    .or_else(|| o.get("option_id"))
                                    .and_then(Value::as_str)?;
                                let opt_kind = o
                                    .get("kind")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                Some(PermissionOption {
                                    option_id: opt_id.to_string(),
                                    name: o
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .unwrap_or(opt_id)
                                        .to_string(),
                                    scope: classify_permission_scope(&opt_kind),
                                    kind: opt_kind,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                self.pending_permissions.insert(
                    request_id.clone(),
                    PendingPermission {
                        rpc_id,
                        options: options.clone(),
                    },
                );
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::PermissionRequest {
                        request_id,
                        tool_call_id,
                        title,
                        kind,
                        input,
                        patch: None,
                        patch_blob: None,
                        options,
                    },
                });
            }
            "elicitation/create" => {
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let schema = params
                    .get("requestedSchema")
                    .or_else(|| params.get("schema"))
                    .cloned()
                    .unwrap_or(Value::Null);
                self.pending_elicitations.insert(request_id.clone(), rpc_id);
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::ElicitationRequest {
                        request_id,
                        message,
                        schema,
                    },
                });
            }
            "terminal/create"
            | "terminal/output"
            | "terminal/wait_for_exit"
            | "terminal/kill"
            | "terminal/release" => {
                if !self.cfg.enable_terminal_callbacks {
                    Self::send_error_reply(
                        rpc_id,
                        -32601,
                        "terminal callbacks are not enabled",
                        out,
                    );
                    return;
                }
                if self.pending_host_calls.len() >= MAX_INFLIGHT_RPC {
                    Self::send_error_reply(rpc_id, -32603, "too many in-flight host calls", out);
                    return;
                }
                let id = HostCallId(self.next_host_call_id);
                self.next_host_call_id = self.next_host_call_id.saturating_add(1);
                self.pending_host_calls.insert(id, rpc_id);
                out.push(DriverAction::HostCall {
                    id,
                    req: HostCall::Terminal {
                        method: method.to_string(),
                        params: params.clone(),
                    },
                });
            }
            _ => {
                Self::send_error_reply(rpc_id, -32601, "method not supported", out);
            }
        }
    }

    fn flush_pending_prompt(&mut self, out: &mut Vec<DriverAction>) {
        if self.compact_in_flight || self.model_barriers_in_flight > 0 || self.mcp_blocked {
            return;
        }
        let Some((session_id, supports_images)) = self.state.session_ref().and_then(|s| {
            s.session_id
                .clone()
                .map(|id| (id, s.capabilities.supports_images))
        }) else {
            return;
        };
        if self
            .state
            .session_ref()
            .is_some_and(|s| s.active_prompt_id.is_some())
        {
            return;
        }
        let Some((text, attachments)) = self.pending_prompts.pop_front() else {
            return;
        };
        let mut prompt_blocks = vec![json!({ "type": "text", "text": text })];
        if !attachments.is_empty() {
            let msg = if supports_images {
                "image blob bytes are not yet inlined; attached unresolved blob://sha256 links"
            } else {
                "agent does not advertise image support and image blob bytes are not yet inlined; attached unresolved blob://sha256 links"
            };
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::Notice {
                    severity: "warning".into(),
                    message: msg.into(),
                },
            });
        }
        for blob in &attachments {
            prompt_blocks.push(json!({
                "type": "resource_link",
                "uri": format!("blob://sha256/{}", blob.sha256),
                "mimeType": blob.mime,
                "name": blob.preview,
            }));
        }
        let params = json!({
            "sessionId": session_id,
            "prompt": prompt_blocks,
        });
        // `timeout_ms = 0`: turns can run far longer than the handshake timeout.
        if let Some(id) = self.send_rpc(
            "session/prompt",
            params,
            PendingRpc::SessionPrompt,
            0,
            false,
            out,
        ) {
            if let Some(s) = self.state.session_mut() {
                s.active_prompt_id = Some(id);
            }
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::User { text, attachments },
            });
            out.push(DriverAction::Turn(TurnSignal::Started));
        }
    }
}

impl SessionDriver for AcpDriver {
    fn on_start(&mut self, ctx: &StartContext, out: &mut Vec<DriverAction>) {
        self.ctx = ctx.clone();
        self.now_ms = ctx.now_ms;
        self.auth_blocked_handshake = None;
        self.compact_in_flight = false;
        self.model_barriers_in_flight = 0;
        self.mcp_blocked = false;
        self.mcp_block_reason = None;
        self.reconciler = LoadReconciler::new(ctx.recovery.clone(), ctx.local_epoch);
        self.state = AcpProtocolState::Initializing(InitHandshakeState {
            started_ms: ctx.now_ms,
            timeout_ms: self.cfg.handshake_timeout_ms,
            timed_out: false,
        });

        let mut client_caps = json!({
            "fs": {
                "readTextFile": self.cfg.enable_fs_callbacks,
                "writeTextFile": self.cfg.enable_fs_callbacks,
            },
            "terminal": self.cfg.enable_terminal_callbacks,
        });
        if let Some(meta) = &self.cfg.client_meta {
            client_caps["_meta"] = meta.clone();
        }
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": client_caps,
            "clientInfo": {
                "name": "protoagent",
                "version": env!("CARGO_PKG_VERSION"),
            },
        });
        self.send_rpc(
            "initialize",
            params,
            PendingRpc::Initialize,
            self.cfg.handshake_timeout_ms,
            true,
            out,
        );
    }

    fn on_stdout(&mut self, chunk: &[u8], out: &mut Vec<DriverAction>) {
        let mut events = Vec::new();
        self.splitter.push(chunk, &mut events);
        for ev in events {
            match ev {
                SplitEvent::Line(line) => self.handle_line(&line, out),
                SplitEvent::Error(err) => out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Notice {
                        severity: "warning".into(),
                        message: err.to_string(),
                    },
                }),
            }
        }
    }

    fn on_tick(&mut self, now_ms: u64, out: &mut Vec<DriverAction>) {
        self.now_ms = now_ms;
        if let AcpProtocolState::Initializing(init) = &mut self.state {
            if !init.timed_out
                && init.timeout_ms > 0
                && now_ms.saturating_sub(init.started_ms) >= init.timeout_ms
            {
                init.timed_out = true;
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::Notice {
                        severity: "error".into(),
                        message: format!("ACP handshake timed out after {} ms", init.timeout_ms),
                    },
                });
            }
        }
        for (_, pending) in self.rpc.drain_expired(now_ms) {
            match pending {
                PendingRpc::SessionPrompt => {
                    if let Some(s) = self.state.session_mut() {
                        s.active_prompt_id = None;
                    }
                }
                PendingRpc::SessionNew | PendingRpc::SessionResume | PendingRpc::SessionLoad => {
                    let op = match pending {
                        PendingRpc::SessionNew => "session/new",
                        PendingRpc::SessionResume => "session/resume",
                        PendingRpc::SessionLoad => {
                            if let Some(s) = self.state.session_mut() {
                                s.load_in_progress = false;
                            }
                            self.load_turns.clear();
                            "session/load"
                        }
                        _ => unreachable!(),
                    };
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "error".into(),
                            message: format!(
                                "ACP {op} timed out after {} ms",
                                self.cfg.handshake_timeout_ms
                            ),
                        },
                    });
                }
                PendingRpc::Compact => {
                    self.compact_in_flight = false;
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: format!(
                                "ACP session/compact timed out after {} ms",
                                self.cfg.handshake_timeout_ms
                            ),
                        },
                    });
                    self.flush_pending_prompt(out);
                }
                PendingRpc::SetModel => {
                    self.model_barriers_in_flight = self.model_barriers_in_flight.saturating_sub(1);
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: format!(
                                "ACP session/set_model timed out after {} ms",
                                self.cfg.handshake_timeout_ms
                            ),
                        },
                    });
                    self.flush_pending_prompt(out);
                }
                PendingRpc::Steer { .. } => {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: format!(
                                "ACP steering timed out after {} ms",
                                self.cfg.handshake_timeout_ms
                            ),
                        },
                    });
                }
                PendingRpc::ExtCommand { namespace, kind } => {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: format!(
                                "ACP extension command {namespace}/{kind} timed out after {} ms",
                                self.cfg.handshake_timeout_ms
                            ),
                        },
                    });
                }
                PendingRpc::Initialize | PendingRpc::Control { .. } => {}
            }
        }
    }

    fn on_command(&mut self, cmd: DriverCommand, out: &mut Vec<DriverAction>) {
        match cmd {
            DriverCommand::Prompt { text, images } => {
                if self.mcp_blocked {
                    let detail = self.mcp_block_reason.clone().unwrap_or_else(|| {
                        "session is blocked due to unsupported MCP transports".into()
                    });
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "error".into(),
                            message: format!("session is blocked: {detail}"),
                        },
                    });
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::TurnEnd {
                            stop_reason: "mcp_unsupported".into(),
                            error: Some(detail),
                            error_kind: Some(TurnErrorKind::ProtocolFatal),
                            usage: None,
                        },
                    });
                    out.push(DriverAction::Turn(TurnSignal::Ended {
                        stop_reason: "mcp_unsupported".into(),
                    }));
                    return;
                }
                if self.pending_prompts.len() >= MAX_PENDING_PROMPTS {
                    out.push(DriverAction::EmitFeed {
                        scope_id: None,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: "pending prompt queue is full".into(),
                        },
                    });
                    return;
                }
                self.pending_prompts.push_back((text, images));
                self.flush_pending_prompt(out);
            }
            DriverCommand::Permission {
                request_id,
                decision,
            } => {
                let Some(pending) = self.pending_permissions.remove(&request_id) else {
                    return;
                };
                let (result, outcome_label) = match decision {
                    PermissionDecision::SelectOption { option_id } => (
                        json!({"outcome": {"outcome": "selected", "optionId": option_id}}),
                        option_id,
                    ),
                    PermissionDecision::Allow { .. } => {
                        if let Some(opt) = select_permission_option(&pending.options, true) {
                            (
                                json!({"outcome": {"outcome": "selected", "optionId": opt.option_id}}),
                                opt.option_id.clone(),
                            )
                        } else {
                            (
                                json!({"outcome": {"outcome": "cancelled"}}),
                                "cancelled".into(),
                            )
                        }
                    }
                    PermissionDecision::Deny { .. } => {
                        if let Some(opt) = select_permission_option(&pending.options, false) {
                            (
                                json!({"outcome": {"outcome": "selected", "optionId": opt.option_id}}),
                                opt.option_id.clone(),
                            )
                        } else {
                            (
                                json!({"outcome": {"outcome": "cancelled"}}),
                                "cancelled".into(),
                            )
                        }
                    }
                };
                Self::send_reply(pending.rpc_id, result, out);
                out.push(DriverAction::EmitFeed {
                    scope_id: None,
                    event: CanonicalEvent::PermissionResolved {
                        request_id,
                        outcome: outcome_label,
                    },
                });
            }
            DriverCommand::Cancel => {
                if let Some(session_id) =
                    self.state.session_ref().and_then(|s| s.session_id.clone())
                {
                    Self::send_notification(
                        "session/cancel",
                        json!({ "sessionId": session_id }),
                        out,
                    );
                }
                self.cancel_pending_requests(out);
            }
            DriverCommand::Control { control } => {
                if self.mcp_blocked {
                    return;
                }
                let session_id = self
                    .state
                    .session_ref()
                    .and_then(|s| s.session_id.clone())
                    .unwrap_or_default();
                if session_id.is_empty()
                    && !matches!(
                        control,
                        SessionControl::Authenticate { .. }
                            | SessionControl::ElicitationReply { .. }
                    )
                {
                    if self.pending_controls.len() < MAX_INFLIGHT_RPC {
                        self.pending_controls.push_back(control);
                    }
                    return;
                }
                self.dispatch_control(&session_id, control, out);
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
                    out.push(DriverAction::EmitFeed {
                        scope_id,
                        event: CanonicalEvent::Notice {
                            severity: "warning".into(),
                            message: format!("blob persistence failed: {reason}"),
                        },
                    });
                }
            }
            HostReply::Fs { id, res } | HostReply::Terminal { id, res } => {
                if let Some(rpc_id) = self.pending_host_calls.remove(&id) {
                    match res {
                        HostCallResult::Ok(val) => Self::send_reply(rpc_id, val, out),
                        HostCallResult::Err { code, message } => {
                            Self::send_error_reply(rpc_id, code, &message, out);
                        }
                    }
                }
            }
        }
    }

    fn on_shutdown(&mut self, out: &mut Vec<DriverAction>) {
        self.pending_host_calls.clear();
        self.auth_blocked_handshake = None;
        self.compact_in_flight = false;
        self.model_barriers_in_flight = 0;
        if let Some(session_id) = self.state.session_ref().and_then(|s| s.session_id.clone()) {
            Self::send_notification("session/cancel", json!({ "sessionId": session_id }), out);
        }
        out.push(DriverAction::CloseStdin);
    }
}

fn parse_auth_methods(val: &Value) -> Vec<AuthMethod> {
    val.get("authMethods")
        .or_else(|| val.get("auth_methods"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    Some(AuthMethod {
                        id: m.get("id").and_then(Value::as_str)?.to_string(),
                        name: m
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        description: m
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        kind: m
                            .get("_meta")
                            .and_then(|meta| meta.get("type"))
                            .and_then(Value::as_str)
                            .or_else(|| {
                                m.get("_meta")
                                    .and_then(|meta| meta.get("terminal-auth"))
                                    .is_some()
                                    .then_some("terminal")
                            })
                            .or_else(|| m.get("type").and_then(Value::as_str))
                            .map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_text_content(update: &Value) -> String {
    if let Some(text) = update.get("text").and_then(Value::as_str) {
        return text.to_string();
    }
    match update.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(obj)) => obj
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn extract_tool_output(update: &Value) -> Option<String> {
    if let Some(s) = update.get("rawOutput").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    let content = update.get("content")?.as_array()?;
    let mut parts = Vec::new();
    for item in content {
        if let Some(text) = item
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .or_else(|| item.get("text").and_then(Value::as_str))
        {
            parts.push(text);
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn parse_token_usage(val: &Value) -> TokenUsage {
    let input = val
        .get("inputTokens")
        .or_else(|| val.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = val
        .get("cachedReadTokens")
        .or_else(|| val.get("cache_read_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = val
        .get("cachedWriteTokens")
        .or_else(|| val.get("cache_write_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = val
        .get("outputTokens")
        .or_else(|| val.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning = val
        .get("thoughtTokens")
        .or_else(|| val.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cost_usd = val
        .get("cost")
        .and_then(|c| c.get("amount"))
        .and_then(Value::as_f64);
    TokenUsage {
        uncached_input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        reasoning_tokens: reasoning,
        scope: UsageScope::TurnDelta,
        context_used: val.get("used").and_then(Value::as_u64),
        context_window: val.get("size").and_then(Value::as_u64),
        cost_usd,
        cost_estimated: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::TurnRecoveryState;
    use std::path::PathBuf;

    fn start_ctx() -> StartContext {
        StartContext {
            cwd: PathBuf::from("/repo"),
            now_ms: 1000,
            ..Default::default()
        }
    }

    #[test]
    fn acp_driver_transitions_initializing_to_v1_and_v2() {
        for (ver, expected) in [(1u64, 1u64), (2u64, 2u64)] {
            let mut drv = AcpDriver::new(AcpProfileCfg::default());
            let mut out = Vec::new();
            drv.on_start(&start_ctx(), &mut out);
            assert!(matches!(
                drv.protocol_state(),
                AcpProtocolState::Initializing(_)
            ));
            out.clear();

            // Defensive: accept null agentInfo and snake_case capabilities.
            let init_resp = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":{ver},\"agentInfo\":null,\"agent_capabilities\":{{\"load_session\":true,\"prompt_capabilities\":{{\"image\":true}}}}}}}}\n"
            );
            drv.on_stdout(init_resp.as_bytes(), &mut out);
            assert_eq!(drv.protocol_state().negotiated_version(), Some(expected));
            assert!(
                out.iter()
                    .any(|a| matches!(a, DriverAction::WriteStdin { .. })),
                "expected session/new request after initialize"
            );
        }
    }

    #[test]
    fn acp_driver_emits_mode_update_and_reconciles_load_partial_turn() {
        let mut drv = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        let fp1 = TurnFingerprinter::fingerprint(0, "assistant", "prior", &[]);
        let ctx = StartContext {
            cwd: PathBuf::from("/repo"),
            resume_id: Some("sess-1".into()),
            recovery: TurnRecoveryState {
                base_turn_idx: 0,
                turn_fingerprints: vec![fp1],
                in_progress_turn: true,
            },
            local_epoch: 3,
            now_ms: 100,
            ..Default::default()
        };
        drv.on_start(&ctx, &mut out);
        out.clear();

        // No sessionCapabilities.resume -> falls back to session/load.
        let init_resp = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"gemini"},"agentCapabilities":{"loadSession":true}}}"#;
        drv.on_stdout(format!("{init_resp}\n").as_bytes(), &mut out);
        out.clear();

        // Replay prior turn (skipped), then partial turn 1 with inline mode update chunk.
        let chunk1 = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"prior"}}}}"#;
        let user2 = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-1","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"continue"}}}}"#;
        let chunk2 = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"[MODE_UPDATE] autoEdit"}}}}"#;
        let load_ok = r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sess-1","modes":{"currentModeId":"https://agentclientprotocol.com/protocol/session-modes#agent","availableModes":[{"id":"https://agentclientprotocol.com/protocol/session-modes#agent"}]}}}"#;
        drv.on_stdout(
            format!("{chunk1}\n{user2}\n{chunk2}\n{load_ok}\n").as_bytes(),
            &mut out,
        );

        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ConfigUpdate { config_options },
                ..
            } if config_options.first().and_then(|o| o.current_value.as_deref()) == Some("autoEdit")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnReplace { turn_idx: 1 },
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Init { config_options, .. },
                ..
            } if config_options
                .first()
                .and_then(|o| o.choices.first())
                .is_some_and(|c| c.label == "Agent" && c.value.ends_with("#agent"))
        )));
        let replace_pos = out
            .iter()
            .position(|a| {
                matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::TurnReplace { turn_idx: 1 },
                        ..
                    }
                )
            })
            .expect("TurnReplace emitted");
        let mode_pos = out
            .iter()
            .position(|a| {
                matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::ConfigUpdate { .. },
                        ..
                    }
                )
            })
            .expect("ConfigUpdate emitted");
        assert!(
            replace_pos < mode_pos,
            "TurnReplace must precede replayed events"
        );
    }

    fn init_ready_driver(supports_images: bool) -> AcpDriver {
        let mut drv = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(&start_ctx(), &mut out);
        let init_resp = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"acp\"}},\"agentCapabilities\":{{\"promptCapabilities\":{{\"image\":{supports_images}}}}}}}}}\n"
        );
        drv.on_stdout(init_resp.as_bytes(), &mut out);
        let new_ok = r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}"#;
        drv.on_stdout(format!("{new_ok}\n").as_bytes(), &mut out);
        drv
    }

    #[test]
    fn session_prompt_does_not_expire_on_handshake_timeout() {
        let mut drv = init_ready_driver(true);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Prompt {
                text: "long task".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();

        // Advance well past the default 10s handshake timeout.
        drv.on_tick(60_000, &mut out);
        let prompt_reply = r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#;
        drv.on_stdout(format!("{prompt_reply}\n").as_bytes(), &mut out);

        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TurnEnd { stop_reason, error: None, .. },
                ..
            } if stop_reason == "end_turn"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "end_turn"
        )));
    }

    #[test]
    fn auth_error_on_session_prompt_ends_turn_and_unblocks_next_prompt() {
        let mut drv = init_ready_driver(true);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Prompt {
                text: "first".into(),
                images: vec![],
            },
            &mut out,
        );
        out.clear();

        let auth_err = r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"login needed","data":{"authMethods":[{"id":"oauth","name":"OAuth"}]}}}"#;
        drv.on_stdout(format!("{auth_err}\n").as_bytes(), &mut out);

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

        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "second".into(),
                images: vec![],
            },
            &mut out,
        );
        assert!(
            out.iter().any(|a| matches!(
                a,
                DriverAction::WriteStdin { bytes, .. }
                    if String::from_utf8_lossy(bytes).contains("\"session/prompt\"")
            )),
            "subsequent prompt must be sent after auth error"
        );
    }

    #[test]
    fn load_reconciler_orders_feed_reset_before_replay_and_skips_resumed_turns() {
        use crate::feed::{Feed, Item};

        // Case 1: FeedReset precedes replayed history so folding into Feed preserves it.
        let mut drv = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        let ctx = StartContext {
            cwd: PathBuf::from("/repo"),
            resume_id: Some("s1".into()),
            recovery: TurnRecoveryState::default(),
            local_epoch: 1,
            now_ms: 100,
            ..Default::default()
        };
        drv.on_start(&ctx, &mut out);
        out.clear();
        let init_resp = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"gemini"},"agentCapabilities":{"loadSession":true}}}"#;
        drv.on_stdout(format!("{init_resp}\n").as_bytes(), &mut out);
        out.clear();

        let u1 = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"q1"}}}}"#;
        let a1 = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ans1"}}}}"#;
        let u2 = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"q2"}}}}"#;
        let a2 = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ans2"}}}}"#;
        let load_ok = r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}"#;
        drv.on_stdout(
            format!("{u1}\n{a1}\n{u2}\n{a2}\n{load_ok}\n").as_bytes(),
            &mut out,
        );

        let mut feed = Feed::default();
        feed.apply_event(
            None,
            &CanonicalEvent::Notice {
                severity: "info".into(),
                message: "stale".into(),
            },
        );
        for action in &out {
            if let DriverAction::EmitFeed { scope_id, event } = action {
                feed.apply_event(scope_id.as_deref(), event);
            }
        }
        assert!(
            feed.items
                .iter()
                .any(|it| matches!(it, Item::Text { text, .. } if text == "ans1"))
                && feed
                    .items
                    .iter()
                    .any(|it| matches!(it, Item::Text { text, .. } if text == "ans2")),
            "FeedReset must precede replayed items so history survives: {:?}",
            feed.items
        );

        // Case 2: Multi-turn ResumeAfter advances turn index and skips already-persisted turns.
        let fp0 = TurnFingerprinter::fingerprint(0, "assistant", "ans1", &[]);
        let fp1 = TurnFingerprinter::fingerprint(1, "assistant", "ans2", &[]);
        let mut drv2 = AcpDriver::new(AcpProfileCfg::default());
        let mut out2 = Vec::new();
        let ctx2 = StartContext {
            cwd: PathBuf::from("/repo"),
            resume_id: Some("s1".into()),
            recovery: TurnRecoveryState {
                base_turn_idx: 0,
                turn_fingerprints: vec![fp0, fp1],
                in_progress_turn: false,
            },
            local_epoch: 1,
            now_ms: 100,
            ..Default::default()
        };
        drv2.on_start(&ctx2, &mut out2);
        drv2.on_stdout(format!("{init_resp}\n").as_bytes(), &mut out2);
        out2.clear();
        let u3 = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"q3"}}}}"#;
        let a3 = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ans3"}}}}"#;
        drv2.on_stdout(
            format!("{u1}\n{a1}\n{u2}\n{a2}\n{u3}\n{a3}\n{load_ok}\n").as_bytes(),
            &mut out2,
        );
        assert!(!out2.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::FeedReset { .. } | CanonicalEvent::TurnReplace { .. },
                ..
            }
        )));
        let texts: Vec<&str> = out2
            .iter()
            .filter_map(|a| match a {
                DriverAction::EmitFeed {
                    event: CanonicalEvent::TextDelta { text, .. },
                    ..
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["ans3"]);
    }

    #[test]
    fn oversized_tool_output_spills_blob_and_handles_persist_and_failure() {
        let mut drv = init_ready_driver(true);
        let mut out = Vec::new();
        let big = "x".repeat(crate::driver::common::BLOB_INLINE_LIMIT + 128);
        let upd = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc1",
                    "status": "completed",
                    "rawOutput": big,
                }
            }
        });
        drv.on_stdout(format!("{upd}\n").as_bytes(), &mut out);

        let spill_id = out
            .iter()
            .find_map(|a| match a {
                DriverAction::SpillBlob {
                    spill_id, bytes, ..
                } if bytes.len() == big.len() => Some(*spill_id),
                _ => None,
            })
            .expect("expected SpillBlob action for oversized tool output");
        assert!(!out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ToolUpdate { .. },
                ..
            }
        )));

        out.clear();
        let blob = BlobRef {
            sha256: "abc123".into(),
            mime: "text/plain".into(),
            bytes: big.len() as u64,
            preview: "xxx".into(),
        };
        drv.on_host_reply(
            HostReply::BlobPersisted {
                spill_id,
                blob: blob.clone(),
            },
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ToolUpdate {
                    output_blob: Some(ref b),
                    ..
                },
                ..
            } if b == &blob
        )));

        // Failure path emits preview + warning notice.
        out.clear();
        drv.on_stdout(format!("{upd}\n").as_bytes(), &mut out);
        let spill_id2 = out
            .iter()
            .find_map(|a| match a {
                DriverAction::SpillBlob { spill_id, .. } => Some(*spill_id),
                _ => None,
            })
            .expect("second SpillBlob");
        out.clear();
        drv.on_host_reply(
            HostReply::BlobFailed {
                spill_id: spill_id2,
                reason: "disk full".into(),
            },
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ToolUpdate {
                    output: Some(_),
                    output_blob: None,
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
    }

    #[test]
    fn session_load_timeout_and_error_clear_load_state_and_emit_notice() {
        let start_load = |now_ms: u64| {
            let mut drv = AcpDriver::new(AcpProfileCfg::default());
            let mut out = Vec::new();
            let ctx = StartContext {
                cwd: PathBuf::from("/repo"),
                resume_id: Some("s1".into()),
                now_ms,
                ..Default::default()
            };
            drv.on_start(&ctx, &mut out);
            let init_resp = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"gemini"},"agentCapabilities":{"loadSession":true}}}"#;
            drv.on_stdout(format!("{init_resp}\n").as_bytes(), &mut out);
            out.clear();
            drv
        };

        // Timeout clears load_in_progress and emits error Notice so subsequent updates stream live.
        let mut drv_timeout = start_load(100);
        let mut out = Vec::new();
        let buffered = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"buffered"}}}}"#;
        drv_timeout.on_stdout(format!("{buffered}\n").as_bytes(), &mut out);
        assert!(out.is_empty(), "replay update should buffer while loading");

        drv_timeout.on_tick(100 + crate::acp::DEFAULT_HANDSHAKE_TIMEOUT_MS, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "error" && message.contains("session/load") && message.contains("timed out")
        )));
        out.clear();
        let live = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"live"}}}}"#;
        drv_timeout.on_stdout(format!("{live}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TextDelta { text, .. },
                ..
            } if text == "live"
        )));

        // RPC error also clears load_in_progress and emits error Notice.
        let mut drv_err = start_load(100);
        out.clear();
        let err_resp = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32002,"message":"not found"}}"#;
        drv_err.on_stdout(format!("{err_resp}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "error" && message.contains("not found")
        )));
        out.clear();
        drv_err.on_stdout(format!("{live}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::TextDelta { text, .. },
                ..
            } if text == "live"
        )));
    }

    #[test]
    fn prompt_images_always_warn_until_blob_bytes_are_inlined() {
        for supports_images in [false, true] {
            let mut drv = init_ready_driver(supports_images);
            let mut out = Vec::new();
            let img = BlobRef {
                sha256: "deadbeef".into(),
                mime: "image/png".into(),
                bytes: 1024,
                preview: "shot.png".into(),
            };
            drv.on_command(
                DriverCommand::Prompt {
                    text: "look".into(),
                    images: vec![img],
                },
                &mut out,
            );

            let sent = out
                .iter()
                .find_map(|a| match a {
                    DriverAction::WriteStdin { bytes, .. } => {
                        Some(String::from_utf8_lossy(bytes).into_owned())
                    }
                    _ => None,
                })
                .expect("expected prompt frame on stdin");
            assert!(sent.contains("\"resource_link\""), "sent: {sent}");
            assert!(sent.contains("blob://sha256/deadbeef"), "sent: {sent}");
            assert!(sent.contains("image/png"), "sent: {sent}");
            assert!(
                out.iter().any(|a| matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::Notice { severity, message },
                        ..
                    } if severity == "warning" && message.contains("blob://sha256")
                )),
                "expected warning notice for supports_images={supports_images}"
            );
        }
    }

    #[test]
    fn startup_controls_defer_until_session_ready_and_ext_command_emits_rpc() {
        let mut drv = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(&StartContext::default(), &mut out);
        out.clear();

        // Queue SetModel, SetEffort, ExtCommand, and Prompt BEFORE session/new returns.
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetModel { model: "m2".into() },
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
                control: SessionControl::ExtCommand {
                    namespace: "qwen".into(),
                    kind: "a2ui".into(),
                    payload: serde_json::value::RawValue::from_string(r#"{"ok":true}"#.into())
                        .expect("raw"),
                },
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Prompt {
                text: "hello".into(),
                images: vec![],
            },
            &mut out,
        );
        assert!(
            out.is_empty(),
            "controls must wait for session_id before writing to stdin"
        );

        // Complete initialize (id=1).
        let init_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": 1,
                "agentInfo": { "name": "stub" },
                "agentCapabilities": {}
            }
        });
        drv.on_stdout(format!("{init_reply}\n").as_bytes(), &mut out);
        let after_init: Vec<Value> = out
            .drain(..)
            .filter_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => serde_json::from_slice(&bytes).ok(),
                _ => None,
            })
            .collect();
        assert_eq!(after_init.len(), 1);
        assert_eq!(after_init[0]["method"], "session/new");
        let new_id = after_init[0]["id"].as_u64().expect("session/new id");

        // Complete session/new with real sessionId and effort configOption.
        let new_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": new_id,
            "result": {
                "sessionId": "real-sid-42",
                "configOptions": [{
                    "id": "thought_opt",
                    "category": "thought_level",
                    "currentValue": "low",
                    "options": [{ "value": "low", "name": "Low" }, { "value": "high", "name": "High" }]
                }]
            }
        });
        drv.on_stdout(format!("{new_reply}\n").as_bytes(), &mut out);
        let methods: Vec<(String, String)> = out
            .iter()
            .filter_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    Some((
                        v["method"].as_str()?.to_string(),
                        v["params"]["sessionId"].as_str()?.to_string(),
                    ))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            methods,
            vec![
                ("session/set_model".into(), "real-sid-42".into()),
                ("session/set_config_option".into(), "real-sid-42".into()),
                ("_qwen/a2ui".into(), "real-sid-42".into()),
            ]
        );
        // `session/prompt` waits behind the in-flight `session/set_model` barrier until it replies.
        let set_model_id = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "session/set_model")
                        .then(|| v["id"].as_u64())
                        .flatten()
                }
                _ => None,
            })
            .expect("session/set_model id");
        out.clear();
        let set_model_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": set_model_id,
            "result": {}
        });
        drv.on_stdout(format!("{set_model_reply}\n").as_bytes(), &mut out);
        let flushed: Vec<(String, String)> = out
            .iter()
            .filter_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    Some((
                        v["method"].as_str()?.to_string(),
                        v["params"]["sessionId"].as_str()?.to_string(),
                    ))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            flushed,
            vec![("session/prompt".into(), "real-sid-42".into())]
        );
    }

    #[test]
    fn auth_resolved_only_emitted_on_successful_authenticate_reply() {
        let mut drv = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: std::path::PathBuf::from("/tmp"),
                ..Default::default()
            },
            &mut out,
        );
        let init_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "protocolVersion": 1, "agentInfo": { "name": "test" } }
        });
        out.clear();
        drv.on_stdout(format!("{init_reply}\n").as_bytes(), &mut out);

        // Sending authenticate must NOT emit auth_resolved yet.
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Authenticate {
                    method_id: "oauth".into(),
                },
            },
            &mut out,
        );
        let has_auth_resolved = |actions: &[DriverAction]| {
            actions.iter().any(|a| {
                matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::Notice { severity, message },
                        ..
                    } if severity == "internal" && message == "auth_resolved"
                )
            })
        };
        assert!(!has_auth_resolved(&out));
        let req_id: u64 = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "authenticate").then(|| v["id"].as_u64())?
                }
                _ => None,
            })
            .expect("authenticate RPC sent");

        // Error reply must NOT emit auth_resolved.
        out.clear();
        let err_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": { "code": -32000, "message": "denied" }
        });
        drv.on_stdout(format!("{err_reply}\n").as_bytes(), &mut out);
        assert!(!has_auth_resolved(&out));

        // Second authenticate with Ok reply MUST emit auth_resolved.
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Authenticate {
                    method_id: "oauth".into(),
                },
            },
            &mut out,
        );
        let req_id2: u64 = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "authenticate").then(|| v["id"].as_u64())?
                }
                _ => None,
            })
            .expect("second authenticate RPC sent");
        out.clear();
        let ok_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": req_id2,
            "result": {}
        });
        drv.on_stdout(format!("{ok_reply}\n").as_bytes(), &mut out);
        assert!(has_auth_resolved(&out));
    }

    #[test]
    fn authenticate_retries_blocked_session_new_and_flushes_queued_prompt() {
        let mut drv = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: std::path::PathBuf::from("/tmp"),
                ..Default::default()
            },
            &mut out,
        );
        let init_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "protocolVersion": 1, "agentInfo": { "name": "test" } }
        });
        out.clear();
        drv.on_stdout(format!("{init_reply}\n").as_bytes(), &mut out);
        let new_id: u64 = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "session/new").then(|| v["id"].as_u64())?
                }
                _ => None,
            })
            .expect("session/new sent");

        // session/new fails with auth error (-32000 + authMethods).
        out.clear();
        let auth_err = serde_json::json!({
            "jsonrpc": "2.0",
            "id": new_id,
            "error": {
                "code": -32000,
                "message": "login required",
                "data": { "authMethods": [{ "id": "oauth", "name": "OAuth" }] }
            }
        });
        drv.on_stdout(format!("{auth_err}\n").as_bytes(), &mut out);

        // Queue a prompt while waiting for login.
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "hello after login".into(),
                images: vec![],
            },
            &mut out,
        );

        // User runs authenticate -> Ok -> driver must emit auth_resolved AND resend session/new.
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Authenticate {
                    method_id: "oauth".into(),
                },
            },
            &mut out,
        );
        let auth_req_id: u64 = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "authenticate").then(|| v["id"].as_u64())?
                }
                _ => None,
            })
            .expect("authenticate sent");
        out.clear();
        drv.on_stdout(
            format!(
                "{}\n",
                serde_json::json!({ "jsonrpc": "2.0", "id": auth_req_id, "result": {} })
            )
            .as_bytes(),
            &mut out,
        );
        let retry_new_id: u64 = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "session/new").then(|| v["id"].as_u64())?
                }
                _ => None,
            })
            .expect("session/new retried after authenticate");

        // Completing retried session/new flushes the queued prompt.
        out.clear();
        drv.on_stdout(
            format!(
                "{}\n",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": retry_new_id,
                    "result": { "sessionId": "sid-after-auth" }
                })
            )
            .as_bytes(),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes)
                    .ok()
                    .is_some_and(|v| v["method"] == "session/prompt" && v["params"]["sessionId"] == "sid-after-auth")
        )));
    }

    #[test]
    fn cancel_and_turn_end_resolve_pending_elicitation_and_permission() {
        let mut drv = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: std::path::PathBuf::from("/tmp"),
                ..Default::default()
            },
            &mut out,
        );
        let init_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "protocolVersion": 1, "agentInfo": { "name": "test" } }
        });
        out.clear();
        drv.on_stdout(format!("{init_reply}\n").as_bytes(), &mut out);
        let new_id: u64 = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "session/new").then(|| v["id"].as_u64())?
                }
                _ => None,
            })
            .expect("session/new sent");
        out.clear();
        drv.on_stdout(
            format!(
                "{}\n",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": new_id,
                    "result": { "sessionId": "sid-1" }
                })
            )
            .as_bytes(),
            &mut out,
        );

        // Agent sends elicitation/create and session/request_permission.
        out.clear();
        drv.on_stdout(
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 100,
                    "method": "elicitation/create",
                    "params": { "message": "pick", "requestedSchema": { "type": "object" } }
                }),
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 101,
                    "method": "session/request_permission",
                    "params": {
                        "toolCall": { "toolCallId": "tc1", "title": "Bash", "kind": "execute", "rawInput": {} },
                        "options": [{ "optionId": "0", "name": "Allow", "kind": "allow_once" }]
                    }
                })
            )
            .as_bytes(),
            &mut out,
        );
        assert_eq!(drv.pending_elicitations.len(), 1);
        assert_eq!(drv.pending_permissions.len(), 1);
        let el_rid = drv
            .pending_elicitations
            .keys()
            .next()
            .cloned()
            .expect("el id");
        let perm_rid = drv
            .pending_permissions
            .keys()
            .next()
            .cloned()
            .expect("perm id");

        out.clear();
        drv.on_command(DriverCommand::Cancel, &mut out);
        assert!(drv.pending_elicitations.is_empty());
        assert!(drv.pending_permissions.is_empty());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes)
                    .ok()
                    .is_some_and(|v| v["id"] == 100 && v["result"]["action"] == "cancel")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes)
                    .ok()
                    .is_some_and(|v| v["id"] == 101 && v["result"]["outcome"]["outcome"] == "cancelled")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "internal" && message == &format!("elicitation_resolved:{el_rid}")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::PermissionResolved { request_id, outcome },
                ..
            } if request_id == &perm_rid && outcome == "cancelled"
        )));
    }

    #[test]
    fn auth_error_on_session_prompt_cancels_pending_requests() {
        let mut drv = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: std::path::PathBuf::from("/tmp"),
                ..Default::default()
            },
            &mut out,
        );
        let init_reply = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "protocolVersion": 1, "agentInfo": { "name": "test" } }
        });
        out.clear();
        drv.on_stdout(format!("{init_reply}\n").as_bytes(), &mut out);
        let new_id: u64 = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "session/new").then(|| v["id"].as_u64())?
                }
                _ => None,
            })
            .expect("session/new sent");
        out.clear();
        drv.on_stdout(
            format!(
                "{}\n",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": new_id,
                    "result": { "sessionId": "sid-auth-cancel" }
                })
            )
            .as_bytes(),
            &mut out,
        );

        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "go".into(),
                images: vec![],
            },
            &mut out,
        );
        let prompt_id: u64 = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "session/prompt").then(|| v["id"].as_u64())?
                }
                _ => None,
            })
            .expect("session/prompt sent");

        // Open both an elicitation and a permission request mid-turn.
        out.clear();
        drv.on_stdout(
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 200,
                    "method": "elicitation/create",
                    "params": { "message": "pick", "requestedSchema": { "type": "object" } }
                }),
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 201,
                    "method": "session/request_permission",
                    "params": {
                        "toolCall": { "toolCallId": "tc2", "title": "Bash", "kind": "execute", "rawInput": {} },
                        "options": [{ "optionId": "0", "name": "Allow", "kind": "allow_once" }]
                    }
                })
            )
            .as_bytes(),
            &mut out,
        );
        let el_rid = drv
            .pending_elicitations
            .keys()
            .next()
            .cloned()
            .expect("el id");
        let perm_rid = drv
            .pending_permissions
            .keys()
            .next()
            .cloned()
            .expect("perm id");

        // Prompt fails with auth error -> must cancel/clear both pending requests.
        out.clear();
        drv.on_stdout(
            format!(
                "{}\n",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": prompt_id,
                    "error": {
                        "code": -32000,
                        "message": "auth expired",
                        "data": { "authMethods": [{ "id": "oauth", "name": "OAuth" }] }
                    }
                })
            )
            .as_bytes(),
            &mut out,
        );
        assert!(drv.pending_elicitations.is_empty());
        assert!(drv.pending_permissions.is_empty());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes)
                    .ok()
                    .is_some_and(|v| v["id"] == 200 && v["result"]["action"] == "cancel")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes)
                    .ok()
                    .is_some_and(|v| v["id"] == 201 && v["result"]["outcome"]["outcome"] == "cancelled")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "internal" && message == &format!("elicitation_resolved:{el_rid}")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::PermissionResolved { request_id, outcome },
                ..
            } if request_id == &perm_rid && outcome == "cancelled"
        )));
    }

    #[test]
    fn terminal_callbacks_gate_correlate_and_bound_in_flight() {
        let mut disabled = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        disabled.on_start(&StartContext::default(), &mut out);
        out.clear();
        disabled.on_stdout(
            br#"{"jsonrpc":"2.0","id":7,"method":"terminal/create","params":{"command":"echo"}}"#,
            &mut out,
        );
        disabled.on_stdout(b"\n", &mut out);
        assert!(
            !out.iter()
                .any(|a| matches!(a, DriverAction::HostCall { .. })),
            "disabled terminal callbacks must not emit HostCall"
        );
        let reply: Value = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => serde_json::from_slice(bytes).ok(),
                _ => None,
            })
            .expect("error reply");
        assert_eq!(reply["id"], 7);
        assert_eq!(reply["error"]["code"], -32601);

        let cfg = AcpProfileCfg {
            enable_terminal_callbacks: true,
            ..AcpProfileCfg::default()
        };
        let mut drv = AcpDriver::new(cfg);
        out.clear();
        drv.on_start(&StartContext::default(), &mut out);
        out.clear();

        // Numeric and string rpc_id correlation for both Ok and Err replies.
        drv.on_stdout(
            b"{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"terminal/create\",\"params\":{\"command\":\"echo\"}}\n\
              {\"jsonrpc\":\"2.0\",\"id\":\"str-12\",\"method\":\"terminal/output\",\"params\":{\"terminalId\":\"term-1\"}}\n",
            &mut out,
        );
        let calls: Vec<HostCallId> = out
            .iter()
            .filter_map(|a| match a {
                DriverAction::HostCall {
                    id,
                    req: HostCall::Terminal { .. },
                } => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 2);

        out.clear();
        drv.on_host_reply(
            HostReply::Terminal {
                id: calls[0],
                res: HostCallResult::Ok(json!({ "terminalId": "term-1" })),
            },
            &mut out,
        );
        drv.on_host_reply(
            HostReply::Terminal {
                id: calls[1],
                res: HostCallResult::Err {
                    code: -32002,
                    message: "not found".into(),
                },
            },
            &mut out,
        );
        let replies: Vec<Value> = out
            .iter()
            .filter_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => serde_json::from_slice(bytes).ok(),
                _ => None,
            })
            .collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["id"], 11);
        assert_eq!(replies[0]["result"]["terminalId"], "term-1");
        assert_eq!(replies[1]["id"], "str-12");
        assert_eq!(replies[1]["error"]["code"], -32002);
        assert!(drv.pending_host_calls.is_empty());

        // Saturation at MAX_INFLIGHT_RPC rejects cleanly with -32603.
        for i in 0..MAX_INFLIGHT_RPC {
            out.clear();
            let req = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{},\"method\":\"terminal/wait_for_exit\",\"params\":{{\"terminalId\":\"t\"}}}}\n",
                100 + i
            );
            drv.on_stdout(req.as_bytes(), &mut out);
        }
        assert_eq!(drv.pending_host_calls.len(), MAX_INFLIGHT_RPC);
        out.clear();
        drv.on_stdout(
            b"{\"jsonrpc\":\"2.0\",\"id\":999,\"method\":\"terminal/create\",\"params\":{\"command\":\"echo\"}}\n",
            &mut out,
        );
        assert!(
            !out.iter()
                .any(|a| matches!(a, DriverAction::HostCall { .. })),
            "saturated pending_host_calls must reject without emitting HostCall"
        );
        let sat_reply: Value = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => serde_json::from_slice(bytes).ok(),
                _ => None,
            })
            .expect("saturation error reply");
        assert_eq!(sat_reply["id"], 999);
        assert_eq!(sat_reply["error"]["code"], -32603);
    }

    fn init_acp_driver(
        caps: Value,
        cfg: AcpProfileCfg,
        ctx: StartContext,
    ) -> (AcpDriver, Vec<DriverAction>) {
        let mut drv = AcpDriver::new(cfg);
        let mut out = Vec::new();
        drv.on_start(&ctx, &mut out);
        let init_id = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v.get("method").and_then(Value::as_str) == Some("initialize"))
                        .then(|| v.get("id")?.as_i64())
                        .flatten()
                }
                _ => None,
            })
            .expect("initialize rpc");
        out.clear();
        let reply = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "mock", "version": "1.0"},
                "agentCapabilities": caps
            }
        });
        drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
        (drv, out)
    }

    fn finish_session_new(drv: &mut AcpDriver, out: &[DriverAction]) {
        let new_id = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v.get("method").and_then(Value::as_str) == Some("session/new"))
                        .then(|| v.get("id")?.as_i64())
                        .flatten()
                }
                _ => None,
            })
            .expect("session/new rpc");
        let reply = json!({
            "jsonrpc": "2.0",
            "id": new_id,
            "result": {"sessionId": "s-1"}
        });
        let mut tmp = Vec::new();
        drv.on_stdout(format!("{reply}\n").as_bytes(), &mut tmp);
    }

    fn last_rpc_id(out: &[DriverAction], method: &str) -> Option<i64> {
        out.iter().rev().find_map(|a| match a {
            DriverAction::WriteStdin { bytes, .. } => {
                let v: Value = serde_json::from_slice(bytes).ok()?;
                (v.get("method").and_then(Value::as_str) == Some(method))
                    .then(|| v.get("id")?.as_i64())
                    .flatten()
            }
            _ => None,
        })
    }

    #[test]
    fn session_prompt_errors_classify_and_auth_does_not_flush_pending_prompt() {
        let cases = [
            (
                -32603,
                "429 rate limit exceeded",
                TurnErrorKind::RateLimit {
                    retry_after_ms: None,
                },
            ),
            (-32603, "503 overloaded", TurnErrorKind::ProviderOverloaded),
            (
                -32603,
                "maximum context length exceeded",
                TurnErrorKind::ContextOverflow,
            ),
            (-32000, "unauthorized: please login", TurnErrorKind::Auth),
        ];
        for (code, msg, expected) in cases {
            let (mut drv, out) = init_acp_driver(
                json!({"sessionCapabilities": {}}),
                AcpProfileCfg::default(),
                start_ctx(),
            );
            finish_session_new(&mut drv, &out);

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
                    text: "queued".into(),
                    images: vec![],
                },
                &mut out,
            );
            let prompt_id = last_rpc_id(&out, "session/prompt").expect("prompt id");
            out.clear();
            let err = json!({
                "jsonrpc": "2.0",
                "id": prompt_id,
                "error": {"code": code, "message": msg}
            });
            drv.on_stdout(format!("{err}\n").as_bytes(), &mut out);

            let got_kind = out.iter().find_map(|a| match a {
                DriverAction::EmitFeed {
                    event: CanonicalEvent::TurnEnd { error_kind, .. },
                    ..
                } => error_kind.clone(),
                _ => None,
            });
            assert_eq!(got_kind, Some(expected.clone()), "case={msg}");
            let flushed_next = last_rpc_id(&out, "session/prompt").is_some();
            if expected == TurnErrorKind::Auth {
                assert!(out.iter().any(|a| matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::AuthRequired { .. },
                        ..
                    }
                )));
                assert!(!flushed_next, "Auth error must not flush queued prompt");
            } else {
                assert!(flushed_next, "non-Auth error should flush queued prompt");
            }
        }
    }

    #[test]
    fn compact_control_latch_saturation_error_timeout_and_notifications() {
        // Unsupported compaction emits info notice and never latches.
        let (mut drv, out) = init_acp_driver(json!({}), AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        assert!(last_rpc_id(&out, "session/compact").is_none());
        assert!(!drv.compact_in_flight);

        // Supported compaction: Ok, Error, and Timeout all clear latch and flush queued prompt.
        for outcome in ["ok", "err", "timeout"] {
            let (mut drv, out) = init_acp_driver(
                json!({"sessionCapabilities": {"compaction": {}}}),
                AcpProfileCfg::default(),
                start_ctx(),
            );
            finish_session_new(&mut drv, &out);

            let mut out = Vec::new();
            drv.on_command(
                DriverCommand::Control {
                    control: SessionControl::Compact,
                },
                &mut out,
            );
            let compact_id = last_rpc_id(&out, "session/compact").expect("compact rpc");
            assert!(drv.compact_in_flight);

            // Duplicate Compact is deduplicated.
            out.clear();
            drv.on_command(
                DriverCommand::Control {
                    control: SessionControl::Compact,
                },
                &mut out,
            );
            assert!(last_rpc_id(&out, "session/compact").is_none());

            // Queued prompt waits behind compact_in_flight.
            out.clear();
            drv.on_command(
                DriverCommand::Prompt {
                    text: "after compact".into(),
                    images: vec![],
                },
                &mut out,
            );
            assert!(last_rpc_id(&out, "session/prompt").is_none());

            out.clear();
            match outcome {
                "ok" => {
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": compact_id,
                        "result": {"beforeTokens": 9000, "afterTokens": 1200, "summary": "trimmed"}
                    });
                    drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
                    assert!(out.iter().any(|a| matches!(
                        a,
                        DriverAction::EmitFeed {
                            event: CanonicalEvent::Compaction {
                                before_tokens: Some(9000),
                                after_tokens: Some(1200),
                                summary: Some(s),
                            },
                            ..
                        } if s == "trimmed"
                    )));
                }
                "err" => {
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": compact_id,
                        "error": {"code": -32000, "message": "compact failed"}
                    });
                    drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
                }
                "timeout" => {
                    drv.on_tick(1000 + drv.cfg.handshake_timeout_ms + 10, &mut out);
                }
                _ => unreachable!(),
            }
            assert!(!drv.compact_in_flight, "outcome={outcome}");
            assert!(
                last_rpc_id(&out, "session/prompt").is_some(),
                "queued prompt must flush after compact {outcome}"
            );
        }

        // Saturated RPC table must NOT latch compact_in_flight.
        let (mut drv, out) = init_acp_driver(
            json!({"sessionCapabilities": {"compaction": {}}}),
            AcpProfileCfg::default(),
            start_ctx(),
        );
        finish_session_new(&mut drv, &out);
        for i in 0..MAX_INFLIGHT_RPC {
            let mut dummy = Vec::new();
            drv.send_rpc(
                "session/set_model",
                json!({"sessionId": "s-1", "modelId": format!("m{i}")}),
                PendingRpc::Control { label: "set_model" },
                60_000,
                true,
                &mut dummy,
            );
        }
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        assert!(
            !drv.compact_in_flight,
            "RPC saturation must not latch compact_in_flight"
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { message, .. },
                ..
            } if message.contains("RPC table is full")
        )));

        // Compaction update notifications map to CanonicalEvent::Compaction.
        let mut out = Vec::new();
        let notif1 = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "update": {"sessionUpdate": "compaction_update", "beforeTokens": 5000, "afterTokens": 900}
            }
        });
        let notif2 = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "update": {"sessionUpdate": "compaction_summary_chunk", "content": {"type": "text", "text": "summary chunk"}}
            }
        });
        drv.on_stdout(format!("{notif1}\n{notif2}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Compaction {
                    before_tokens: Some(5000),
                    after_tokens: Some(900),
                    ..
                },
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Compaction { summary: Some(s), .. },
                ..
            } if s == "summary chunk"
        )));
    }

    #[test]
    fn post_initialize_mcp_check_blocks_session_and_clears_queues() {
        let mut ctx = start_ctx();
        ctx.required_mcp_transports = vec!["http".into()];
        let mut drv = AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(&ctx, &mut out);
        let init_id = last_rpc_id(&out, "initialize").expect("init id");
        drv.on_command(
            DriverCommand::Prompt {
                text: "queued".into(),
                images: vec![],
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetModel { model: "m".into() },
            },
            &mut out,
        );
        assert_eq!(drv.pending_prompts.len(), 1);
        assert_eq!(drv.pending_controls.len(), 1);

        out.clear();
        let reply = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"mcpCapabilities": {"http": false}}
            }
        });
        drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
        assert!(drv.mcp_blocked);
        assert!(drv.pending_prompts.is_empty());
        assert!(drv.pending_controls.is_empty());
        assert!(last_rpc_id(&out, "session/new").is_none());
        assert!(out.iter().any(|a| matches!(a, DriverAction::CloseStdin)));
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

        // Subsequent commands are dropped while blocked, and refused prompts emit ProtocolFatal.
        out.clear();
        drv.on_command(
            DriverCommand::Prompt {
                text: "late".into(),
                images: vec![],
            },
            &mut out,
        );
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Compact,
            },
            &mut out,
        );
        assert!(drv.pending_prompts.is_empty());
        assert!(drv.pending_controls.is_empty());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { message, .. },
                ..
            } if message.contains("blocked")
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
            } if stop_reason == "mcp_unsupported"
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::Turn(TurnSignal::Ended { stop_reason }) if stop_reason == "mcp_unsupported"
        )));
    }

    #[test]
    fn set_model_barrier_blocks_prompt_until_reply_error_or_timeout_and_skips_saturation() {
        for (use_config_opt, outcome) in [
            (false, "ok"),
            (true, "ok"),
            (false, "err"),
            (false, "timeout"),
        ] {
            let (mut drv, out) = init_acp_driver(json!({}), AcpProfileCfg::default(), start_ctx());
            finish_session_new(&mut drv, &out);
            if use_config_opt {
                drv.last_config_options =
                    vec![protoagent_protocol::events::NormalizedConfigOption {
                        id: "model-opt".into(),
                        label: "Model".into(),
                        category: "model".into(),
                        current_value: Some("m0".into()),
                        choices: vec![],
                    }];
            }
            let expected_method = if use_config_opt {
                "session/set_config_option"
            } else {
                "session/set_model"
            };
            let mut out = Vec::new();
            drv.on_command(
                DriverCommand::Control {
                    control: SessionControl::SetModel {
                        model: "backup-m".into(),
                    },
                },
                &mut out,
            );
            let rpc_id = last_rpc_id(&out, expected_method).expect("set model rpc");
            assert_eq!(drv.model_barriers_in_flight, 1);

            out.clear();
            drv.on_command(
                DriverCommand::Prompt {
                    text: "after model".into(),
                    images: vec![],
                },
                &mut out,
            );
            assert!(
                last_rpc_id(&out, "session/prompt").is_none(),
                "prompt must wait for {expected_method} barrier"
            );

            out.clear();
            match outcome {
                "ok" => {
                    let reply = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": {} });
                    drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
                }
                "err" => {
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "error": {"code": -32603, "message": "boom"}
                    });
                    drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
                }
                "timeout" => {
                    drv.on_tick(1000 + drv.cfg.handshake_timeout_ms + 10, &mut out);
                }
                _ => unreachable!(),
            }
            assert_eq!(drv.model_barriers_in_flight, 0);
            assert!(
                last_rpc_id(&out, "session/prompt").is_some(),
                "prompt must flush after {expected_method} {outcome}"
            );
        }

        // RPC saturation must not increment model_barriers_in_flight.
        let (mut drv, out) = init_acp_driver(json!({}), AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        for i in 0..MAX_INFLIGHT_RPC {
            let mut dummy = Vec::new();
            drv.send_rpc(
                "session/set_model",
                json!({"sessionId": "s-1", "modelId": format!("m{i}")}),
                PendingRpc::Control { label: "set_model" },
                60_000,
                true,
                &mut dummy,
            );
        }
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::SetModel {
                    model: "m-sat".into(),
                },
            },
            &mut out,
        );
        assert_eq!(drv.model_barriers_in_flight, 0);
    }

    #[test]
    fn auth_error_on_compact_and_set_model_releases_barriers_for_post_auth_prompts() {
        for is_compact in [false, true] {
            for prequeue_prompt in [false, true] {
                let (mut drv, out) = init_acp_driver(
                    json!({"sessionCapabilities": {"compaction": {}}}),
                    AcpProfileCfg::default(),
                    start_ctx(),
                );
                finish_session_new(&mut drv, &out);

                let mut out = Vec::new();
                let (ctrl, expected_method) = if is_compact {
                    (SessionControl::Compact, "session/compact")
                } else {
                    (
                        SessionControl::SetModel {
                            model: "backup-m".into(),
                        },
                        "session/set_model",
                    )
                };
                drv.on_command(DriverCommand::Control { control: ctrl }, &mut out);
                let rpc_id = last_rpc_id(&out, expected_method).expect("barrier rpc");
                if is_compact {
                    assert!(drv.compact_in_flight);
                } else {
                    assert_eq!(drv.model_barriers_in_flight, 1);
                }

                if prequeue_prompt {
                    out.clear();
                    drv.on_command(
                        DriverCommand::Prompt {
                            text: "queued-before-auth".into(),
                            images: vec![],
                        },
                        &mut out,
                    );
                    assert!(last_rpc_id(&out, "session/prompt").is_none());
                }

                // Auth-matching -32000 error with data.authMethods must release the barrier
                // without flushing any pre-queued prompt before authenticate succeeds.
                out.clear();
                let auth_err = json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "error": {
                        "code": -32000,
                        "message": "login required",
                        "data": { "authMethods": [{ "id": "oauth", "name": "OAuth" }] }
                    }
                });
                drv.on_stdout(format!("{auth_err}\n").as_bytes(), &mut out);
                assert!(out.iter().any(|a| matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::AuthRequired { message, .. },
                        ..
                    } if message == "login required"
                )));
                assert!(!drv.compact_in_flight, "compact barrier wedged");
                assert_eq!(drv.model_barriers_in_flight, 0, "set_model barrier wedged");
                assert!(
                    last_rpc_id(&out, "session/prompt").is_none(),
                    "must not flush prompt during auth error"
                );

                // Authenticate succeeds -> pre-queued prompt flushes, or subsequent prompt sends.
                out.clear();
                drv.on_command(
                    DriverCommand::Control {
                        control: SessionControl::Authenticate {
                            method_id: "oauth".into(),
                        },
                    },
                    &mut out,
                );
                let auth_rpc_id = last_rpc_id(&out, "authenticate").expect("authenticate rpc");
                out.clear();
                let auth_ok = json!({ "jsonrpc": "2.0", "id": auth_rpc_id, "result": {} });
                drv.on_stdout(format!("{auth_ok}\n").as_bytes(), &mut out);
                if prequeue_prompt {
                    assert!(
                        last_rpc_id(&out, "session/prompt").is_some(),
                        "queued prompt must flush after authenticate ok ({expected_method})"
                    );
                } else {
                    assert!(last_rpc_id(&out, "session/prompt").is_none());
                    out.clear();
                    drv.on_command(
                        DriverCommand::Prompt {
                            text: "after-auth".into(),
                            images: vec![],
                        },
                        &mut out,
                    );
                    assert!(
                        last_rpc_id(&out, "session/prompt").is_some(),
                        "post-auth prompt must deliver after {expected_method} auth error"
                    );
                }
            }
        }
    }

    #[test]
    fn steering_injected_succeeds_without_warning() {
        let caps = json!({"_meta": {"steering": {"supported": true}}});
        let (mut drv, out) = init_acp_driver(caps, AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);

        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "stay focused".into(),
                },
            },
            &mut out,
        );
        let steer_id = last_rpc_id(&out, "_session/steering").expect("steering rpc");
        out.clear();
        let reply = json!({"jsonrpc": "2.0", "id": steer_id, "result": {"outcome": "injected"}});
        drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
        assert!(last_rpc_id(&out, "session/prompt").is_none());
        assert!(!out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, .. },
                ..
            } if severity == "warning" || severity == "error"
        )));
    }

    #[test]
    fn steering_prompt_required_queues_and_flushes_prompt() {
        let caps = json!({"_meta": {"steering": {"supported": true}}});
        // Case A: idle (no running turn) -> immediately sends session/prompt.
        let (mut drv, out) = init_acp_driver(caps.clone(), AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "STEER_IDLE".into(),
                },
            },
            &mut out,
        );
        let steer_id = last_rpc_id(&out, "_session/steering").expect("steering rpc");
        out.clear();
        let reply = json!({
            "jsonrpc": "2.0",
            "id": steer_id,
            "result": {"outcome": "promptRequired", "reason": "noRunningTurn"}
        });
        drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "info" && message.contains("queued as next prompt")
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
                    v["method"] == "session/prompt"
                        && v["params"]["prompt"][0]["text"] == "STEER_IDLE"
                })
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::User { text, .. },
                ..
            } if text == "STEER_IDLE"
        )));
        assert!(out
            .iter()
            .any(|a| matches!(a, DriverAction::Turn(TurnSignal::Started))));

        // Case B: active turn finishing -> queues without overlap, flushes on TurnEnd.
        let (mut drv, out) = init_acp_driver(caps.clone(), AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Prompt {
                text: "turn-1".into(),
                images: vec![],
            },
            &mut out,
        );
        let prompt_id = last_rpc_id(&out, "session/prompt").expect("active prompt");
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "STEER_AFTER_TURN".into(),
                },
            },
            &mut out,
        );
        let steer_id = last_rpc_id(&out, "_session/steering").expect("steering rpc");
        out.clear();
        let reply = json!({
            "jsonrpc": "2.0",
            "id": steer_id,
            "result": {"outcome": "promptRequired", "reason": "noRunningTurn"}
        });
        drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
        assert!(last_rpc_id(&out, "session/prompt").is_none());

        out.clear();
        let done = json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "end_turn"}});
        drv.on_stdout(format!("{done}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
                    v["method"] == "session/prompt"
                        && v["params"]["prompt"][0]["text"] == "STEER_AFTER_TURN"
                })
        )));

        // Case C: pending_prompts full -> emits warning instead of silent drop.
        let (mut drv, out) = init_acp_driver(caps, AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Prompt {
                text: "active".into(),
                images: vec![],
            },
            &mut out,
        );
        for i in 0..MAX_PENDING_PROMPTS {
            out.clear();
            drv.on_command(
                DriverCommand::Prompt {
                    text: format!("q-{i}"),
                    images: vec![],
                },
                &mut out,
            );
        }
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "STEER_FULL".into(),
                },
            },
            &mut out,
        );
        let steer_id = last_rpc_id(&out, "_session/steering").expect("steering rpc");
        out.clear();
        let reply = json!({
            "jsonrpc": "2.0",
            "id": steer_id,
            "result": {"outcome": "promptRequired"}
        });
        drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "warning" && message.contains("queue is full")
        )));
    }

    #[test]
    fn steering_timeout_error_and_unsupported_emit_notices() {
        let caps = json!({"_meta": {"steering": {"supported": true}}});
        // Timeout warning.
        let (mut drv, out) = init_acp_driver(caps.clone(), AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "timeout-me".into(),
                },
            },
            &mut out,
        );
        assert!(last_rpc_id(&out, "_session/steering").is_some());
        out.clear();
        drv.on_tick(1000 + drv.cfg.handshake_timeout_ms + 1, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "warning" && message.contains("ACP steering timed out")
        )));

        // RPC error warning.
        let (mut drv, out) = init_acp_driver(caps.clone(), AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "err-me".into(),
                },
            },
            &mut out,
        );
        let steer_id = last_rpc_id(&out, "_session/steering").expect("steering rpc");
        out.clear();
        let err = json!({
            "jsonrpc": "2.0",
            "id": steer_id,
            "error": {"code": -32602, "message": "invalid steer"}
        });
        drv.on_stdout(format!("{err}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "warning" && message.contains("ACP steering failed (-32602)")
        )));

        // Unsupported steering emits info notice.
        let (mut drv, out) = init_acp_driver(json!({}), AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "no-steer".into(),
                },
            },
            &mut out,
        );
        assert!(last_rpc_id(&out, "_session/steering").is_none());
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "info" && message.contains("steering is not supported")
        )));

        // Unexpected outcome emits warning notice.
        let (mut drv, out) = init_acp_driver(caps, AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "weird-outcome".into(),
                },
            },
            &mut out,
        );
        let steer_id = last_rpc_id(&out, "_session/steering").expect("steering rpc");
        out.clear();
        let reply = json!({
            "jsonrpc": "2.0",
            "id": steer_id,
            "result": {"outcome": "dropped"}
        });
        drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "warning" && message.contains("dropped")
        )));
    }

    #[test]
    fn ext_command_normalizes_leading_underscore_emits_result_and_warns_when_full() {
        let (mut drv, out) = init_acp_driver(json!({}), AcpProfileCfg::default(), start_ctx());
        finish_session_new(&mut drv, &out);
        let mut out = Vec::new();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::ExtCommand {
                    namespace: "_auggie".into(),
                    kind: "enhancePrompt".into(),
                    payload: RawValue::from_string(r#"{"draft":"fix tests"}"#.into()).expect("raw"),
                },
            },
            &mut out,
        );
        let sent: Value = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => serde_json::from_slice(bytes).ok(),
                _ => None,
            })
            .expect("outbound ext RPC");
        assert_eq!(sent["method"], "_auggie/enhancePrompt");
        assert_eq!(sent["params"]["draft"], "fix tests");
        let rpc_id = sent["id"].as_u64().expect("rpc id");

        out.clear();
        let reply = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": { "enhancedPrompt": "Fix the failing unit tests." }
        });
        drv.on_stdout(format!("{reply}\n").as_bytes(), &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Ext { namespace, kind, payload },
                ..
            } if namespace == "_auggie"
                && kind == "enhancePrompt"
                && payload.get().contains("Fix the failing unit tests.")
        )));

        // Saturate RPC table and confirm ExtCommand emits a warning Notice instead of silently dropping.
        for i in 0..MAX_INFLIGHT_RPC {
            let mut sink = Vec::new();
            drv.on_command(
                DriverCommand::Control {
                    control: SessionControl::ExtCommand {
                        namespace: "qwen".into(),
                        kind: "a2ui".into(),
                        payload: RawValue::from_string(format!(r#"{{"i":{i}}}"#)).expect("raw"),
                    },
                },
                &mut sink,
            );
        }
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::ExtCommand {
                    namespace: "qwen".into(),
                    kind: "a2ui".into(),
                    payload: RawValue::from_string(r#"{"overflow":true}"#.into()).expect("raw"),
                },
            },
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "warning" && message.contains("RPC table is full")
        )));
    }
}
