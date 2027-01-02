//! Flat canonical v1 event stream shared across ACP, Codex App Server, and Pi RPC drivers.
//!
//! Lives in `protoagent-protocol` so Protocol v3 schemas, external SDKs, daemon, and UI share
//! one wire contract with zero `protocol -> core` dependency (`ARCH-01`).
//!
//! [`CanonicalEnvelope`] uses a hand-written [`Serialize`] / [`Deserialize`] rather than
//! `#[serde(flatten)]` + `#[serde(tag = "event")]` so `Ext` captures `"data"` directly as
//! `Box<RawValue>` (no `serde_json` `Content` buffering) and unknown event tags skip `"data"`
//! via [`serde::de::IgnoredAny`] into [`CanonicalEvent::Unknown`].

use crate::control::PermissionScope;
use crate::types::BlobRef;
use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use serde_json::Value;
use std::fmt;

/// Typed capability snapshot emitted in [`CanonicalEvent::Init`].
///
/// UI gates controls strictly on these booleans rather than on `AgentKind` or profile names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCapabilities {
    #[serde(default)]
    pub can_steer: bool,
    #[serde(default)]
    pub can_fork: bool,
    #[serde(default)]
    pub can_resume: bool,
    #[serde(default)]
    pub can_list: bool,
    #[serde(default)]
    pub can_set_model: bool,
    #[serde(default)]
    pub can_set_mode: bool,
    #[serde(default)]
    pub can_set_effort: bool,
    #[serde(default)]
    pub supports_images: bool,
    #[serde(default)]
    pub supports_audio: bool,
    #[serde(default)]
    pub supports_elicitation: bool,
    #[serde(default)]
    pub supports_subagents: bool,
    #[serde(default)]
    pub has_approval_gate: bool,
    #[serde(default)]
    pub can_compact: bool,
    #[serde(default)]
    pub mcp_http: bool,
    #[serde(default)]
    pub mcp_sse: bool,
}

impl SessionCapabilities {
    /// Strict allowlist check for whether an MCP transport is supported by this session.
    ///
    /// Returns `false` whenever `drops_mcp_servers` is true or `transport` is unknown.
    pub fn supports_mcp_transport(&self, transport: &str, drops_mcp_servers: bool) -> bool {
        if drops_mcp_servers {
            return false;
        }
        match transport {
            "stdio" => true,
            "http" => self.mcp_http,
            "sse" => self.mcp_sse,
            _ => false,
        }
    }
}

/// Whether a [`TokenUsage`] report represents a single-turn delta or a running session total.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageScope {
    #[default]
    TurnDelta,
    SessionCumulative,
}

/// Normalized token and cost telemetry across headless agent drivers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Strictly excludes `cache_read_tokens` and `cache_write_tokens`.
    #[serde(default)]
    pub uncached_input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub scope: UsageScope,
    #[serde(default)]
    pub context_used: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// True when `cost_usd` was estimated by a pricing catalog instead of reported by the CLI.
    #[serde(default)]
    pub cost_estimated: bool,
}

impl TokenUsage {
    /// Ratio of prompt tokens served from cache (`cache_read / (uncached + read + write)`).
    pub fn cache_hit_ratio(&self) -> Option<f64> {
        let denom = self.uncached_input_tokens + self.cache_read_tokens + self.cache_write_tokens;
        (denom > 0).then_some(self.cache_read_tokens as f64 / denom as f64)
    }

    /// Context window occupancy in `[0.0, ∞)` when both `context_used` and `context_window` exist.
    pub fn context_fill_ratio(&self) -> Option<f64> {
        Some(self.context_used? as f64 / self.context_window?.max(1) as f64)
    }
}

/// Machine-readable classification of a failed or aborted turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnErrorKind {
    Auth,
    RateLimit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
    },
    ProviderOverloaded,
    ContextOverflow,
    ToolFailure,
    LoopAborted,
    BudgetExceeded,
    Cancelled,
    ProtocolFatal,
}

/// Single selectable choice within a [`NormalizedConfigOption`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOptionChoice {
    pub value: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Normalized ACP `configOptions` entry (model, mode, thought_level, etc.).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedConfigOption {
    pub id: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
    #[serde(default)]
    pub choices: Vec<ConfigOptionChoice>,
}

/// Authentication method advertised by an agent CLI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthMethod {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// Single step in an agent's structured plan update.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
}

/// Normalized option on a permission request, carrying both the raw wire `option_id` and its
/// semantic [`PermissionScope`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOption {
    pub option_id: String,
    #[serde(default)]
    pub name: String,
    /// Raw ACP permission option kind (e.g. `"allow_once"`, `"allow_always"`, `"reject_once"`).
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub scope: PermissionScope,
}

/// Slash command advertised by an agent CLI (`available_commands_update`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_hint: Option<String>,
}

/// Flat canonical v1 envelope emitted by ACP, Codex App Server, and Pi RPC drivers.
///
/// Wire shape:
/// `{"v":1,"proto":"acp","ts_ms":1735480000000,"event":"text_delta","data":{"text":"hi"}}`
/// with optional `"scope_id"` (omitted when `None`).
#[derive(Debug, Clone)]
pub struct CanonicalEnvelope {
    pub v: u8,
    pub proto: String,
    /// Unix epoch milliseconds stamped once per emitted burst (`0` for older logs).
    pub ts_ms: u64,
    /// Optional subagent scope ID (`None` for the root session; omitted on wire when `None`).
    pub scope_id: Option<String>,
    pub event: CanonicalEvent,
}

impl CanonicalEnvelope {
    /// Current envelope wire version.
    pub const V1: u8 = 1;
    /// Canonical protocol discriminator string (`"proto": "acp"`).
    pub const PROTO_ACP: &'static str = "acp";

    /// Convenience constructor for a v1 ACP canonical envelope.
    pub fn acp(ts_ms: u64, scope_id: Option<String>, event: CanonicalEvent) -> Self {
        Self {
            v: Self::V1,
            proto: Self::PROTO_ACP.into(),
            ts_ms,
            scope_id,
            event,
        }
    }
}

/// Semantic event payload carried by [`CanonicalEnvelope`].
#[derive(Debug, Clone)]
pub enum CanonicalEvent {
    Init {
        agent_name: String,
        agent_version: Option<String>,
        session_id: String,
        capabilities: SessionCapabilities,
        config_options: Vec<NormalizedConfigOption>,
        auth_methods: Vec<AuthMethod>,
    },
    AuthRequired {
        message: String,
        auth_methods: Vec<AuthMethod>,
        terminal_cmd: Option<String>,
    },
    User {
        text: String,
        attachments: Vec<BlobRef>,
    },
    TextDelta {
        text: String,
        message_id: Option<String>,
    },
    ThoughtDelta {
        text: String,
        message_id: Option<String>,
    },
    ToolCall {
        id: String,
        title: String,
        kind: String,
        input: Value,
        locations: Vec<String>,
        patch: Option<String>,
        patch_blob: Option<BlobRef>,
    },
    ToolUpdate {
        id: String,
        status: Option<String>,
        output: Option<String>,
        output_blob: Option<BlobRef>,
        is_error: bool,
        patch: Option<String>,
        patch_blob: Option<BlobRef>,
    },
    Plan {
        entries: Vec<PlanEntry>,
    },
    PermissionRequest {
        request_id: String,
        tool_call_id: String,
        title: String,
        kind: String,
        input: Value,
        patch: Option<String>,
        patch_blob: Option<BlobRef>,
        options: Vec<PermissionOption>,
    },
    PermissionResolved {
        request_id: String,
        outcome: String,
    },
    ElicitationRequest {
        request_id: String,
        message: String,
        schema: Value,
    },
    SubagentScope {
        subagent_id: String,
        state: String,
        summary: Option<String>,
    },
    ConfigUpdate {
        config_options: Vec<NormalizedConfigOption>,
    },
    CommandsUpdate {
        commands: Vec<SlashCommandInfo>,
    },
    Usage(TokenUsage),
    Compaction {
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
        summary: Option<String>,
    },
    Notice {
        severity: String,
        message: String,
    },
    TurnReplace {
        turn_idx: u64,
    },
    FeedReset {
        epoch: u64,
        source: String,
    },
    TurnEnd {
        stop_reason: String,
        error: Option<String>,
        error_kind: Option<TurnErrorKind>,
        usage: Option<TokenUsage>,
    },
    Stderr {
        text: String,
    },
    /// Lossless vendor extension envelope with zero `Value` tree allocation.
    Ext {
        namespace: String,
        kind: String,
        payload: Box<RawValue>,
    },
    /// Forward-compatibility catch-all for unrecognized event tags.
    Unknown,
}

impl CanonicalEvent {
    /// Wire `"event"` tag string for this variant.
    pub const fn tag(&self) -> &'static str {
        match self {
            Self::Init { .. } => "init",
            Self::AuthRequired { .. } => "auth_required",
            Self::User { .. } => "user",
            Self::TextDelta { .. } => "text_delta",
            Self::ThoughtDelta { .. } => "thought_delta",
            Self::ToolCall { .. } => "tool_call",
            Self::ToolUpdate { .. } => "tool_update",
            Self::Plan { .. } => "plan",
            Self::PermissionRequest { .. } => "permission_request",
            Self::PermissionResolved { .. } => "permission_resolved",
            Self::ElicitationRequest { .. } => "elicitation_request",
            Self::SubagentScope { .. } => "subagent_scope",
            Self::ConfigUpdate { .. } => "config_update",
            Self::CommandsUpdate { .. } => "commands_update",
            Self::Usage(_) => "usage",
            Self::Compaction { .. } => "compaction",
            Self::Notice { .. } => "notice",
            Self::TurnReplace { .. } => "turn_replace",
            Self::FeedReset { .. } => "feed_reset",
            Self::TurnEnd { .. } => "turn_end",
            Self::Stderr { .. } => "stderr",
            Self::Ext { .. } => "ext",
            Self::Unknown => "unknown",
        }
    }
}

// Per-variant serde data structs avoid serde(flatten) / Content buffering.
#[derive(Serialize, Deserialize)]
struct InitData {
    agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_version: Option<String>,
    session_id: String,
    #[serde(default)]
    capabilities: SessionCapabilities,
    #[serde(default)]
    config_options: Vec<NormalizedConfigOption>,
    #[serde(default)]
    auth_methods: Vec<AuthMethod>,
}

#[derive(Serialize, Deserialize)]
struct AuthRequiredData {
    message: String,
    #[serde(default)]
    auth_methods: Vec<AuthMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    terminal_cmd: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct UserData {
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<BlobRef>,
}

#[derive(Serialize, Deserialize)]
struct DeltaData {
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ToolCallData {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    input: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    locations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch_blob: Option<BlobRef>,
}

#[derive(Serialize, Deserialize)]
struct ToolUpdateData {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_blob: Option<BlobRef>,
    #[serde(default)]
    is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch_blob: Option<BlobRef>,
}

#[derive(Serialize, Deserialize)]
struct PlanData {
    #[serde(default)]
    entries: Vec<PlanEntry>,
}

#[derive(Serialize, Deserialize)]
struct PermissionRequestData {
    request_id: String,
    #[serde(default)]
    tool_call_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch_blob: Option<BlobRef>,
    #[serde(default)]
    options: Vec<PermissionOption>,
}

#[derive(Serialize, Deserialize)]
struct PermissionResolvedData {
    request_id: String,
    #[serde(default)]
    outcome: String,
}

#[derive(Serialize, Deserialize)]
struct ElicitationRequestData {
    request_id: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    schema: Value,
}

#[derive(Serialize, Deserialize)]
struct SubagentScopeData {
    subagent_id: String,
    #[serde(default)]
    state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ConfigUpdateData {
    #[serde(default)]
    config_options: Vec<NormalizedConfigOption>,
}

#[derive(Serialize, Deserialize)]
struct CommandsUpdateData {
    #[serde(default)]
    commands: Vec<SlashCommandInfo>,
}

#[derive(Serialize, Deserialize)]
struct CompactionData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct NoticeData {
    #[serde(default)]
    severity: String,
    #[serde(default)]
    message: String,
}

#[derive(Serialize, Deserialize)]
struct TurnReplaceData {
    turn_idx: u64,
}

#[derive(Serialize, Deserialize)]
struct FeedResetData {
    epoch: u64,
    #[serde(default)]
    source: String,
}

#[derive(Serialize, Deserialize)]
struct TurnEndData {
    #[serde(default)]
    stop_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_kind: Option<TurnErrorKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usage: Option<TokenUsage>,
}

#[derive(Serialize, Deserialize)]
struct StderrData {
    text: String,
}

#[derive(Serialize, Deserialize)]
struct ExtDataRef<'a> {
    namespace: &'a str,
    kind: &'a str,
    payload: &'a RawValue,
}

#[derive(Deserialize)]
struct ExtDataOwned {
    namespace: String,
    kind: String,
    payload: Box<RawValue>,
}

#[derive(Serialize)]
struct EmptyData {}

fn decode_event_from_raw(tag: &str, raw: &RawValue) -> Result<CanonicalEvent, serde_json::Error> {
    let s = raw.get();
    Ok(match tag {
        "init" => {
            let d: InitData = serde_json::from_str(s)?;
            CanonicalEvent::Init {
                agent_name: d.agent_name,
                agent_version: d.agent_version,
                session_id: d.session_id,
                capabilities: d.capabilities,
                config_options: d.config_options,
                auth_methods: d.auth_methods,
            }
        }
        "auth_required" => {
            let d: AuthRequiredData = serde_json::from_str(s)?;
            CanonicalEvent::AuthRequired {
                message: d.message,
                auth_methods: d.auth_methods,
                terminal_cmd: d.terminal_cmd,
            }
        }
        "user" => {
            let d: UserData = serde_json::from_str(s)?;
            CanonicalEvent::User {
                text: d.text,
                attachments: d.attachments,
            }
        }
        "text_delta" => {
            let d: DeltaData = serde_json::from_str(s)?;
            CanonicalEvent::TextDelta {
                text: d.text,
                message_id: d.message_id,
            }
        }
        "thought_delta" => {
            let d: DeltaData = serde_json::from_str(s)?;
            CanonicalEvent::ThoughtDelta {
                text: d.text,
                message_id: d.message_id,
            }
        }
        "tool_call" => {
            let d: ToolCallData = serde_json::from_str(s)?;
            CanonicalEvent::ToolCall {
                id: d.id,
                title: d.title,
                kind: d.kind,
                input: d.input,
                locations: d.locations,
                patch: d.patch,
                patch_blob: d.patch_blob,
            }
        }
        "tool_update" => {
            let d: ToolUpdateData = serde_json::from_str(s)?;
            CanonicalEvent::ToolUpdate {
                id: d.id,
                status: d.status,
                output: d.output,
                output_blob: d.output_blob,
                is_error: d.is_error,
                patch: d.patch,
                patch_blob: d.patch_blob,
            }
        }
        "plan" => {
            let d: PlanData = serde_json::from_str(s)?;
            CanonicalEvent::Plan { entries: d.entries }
        }
        "permission_request" => {
            let d: PermissionRequestData = serde_json::from_str(s)?;
            CanonicalEvent::PermissionRequest {
                request_id: d.request_id,
                tool_call_id: d.tool_call_id,
                title: d.title,
                kind: d.kind,
                input: d.input,
                patch: d.patch,
                patch_blob: d.patch_blob,
                options: d.options,
            }
        }
        "permission_resolved" => {
            let d: PermissionResolvedData = serde_json::from_str(s)?;
            CanonicalEvent::PermissionResolved {
                request_id: d.request_id,
                outcome: d.outcome,
            }
        }
        "elicitation_request" => {
            let d: ElicitationRequestData = serde_json::from_str(s)?;
            CanonicalEvent::ElicitationRequest {
                request_id: d.request_id,
                message: d.message,
                schema: d.schema,
            }
        }
        "subagent_scope" => {
            let d: SubagentScopeData = serde_json::from_str(s)?;
            CanonicalEvent::SubagentScope {
                subagent_id: d.subagent_id,
                state: d.state,
                summary: d.summary,
            }
        }
        "config_update" => {
            let d: ConfigUpdateData = serde_json::from_str(s)?;
            CanonicalEvent::ConfigUpdate {
                config_options: d.config_options,
            }
        }
        "commands_update" => {
            let d: CommandsUpdateData = serde_json::from_str(s)?;
            CanonicalEvent::CommandsUpdate {
                commands: d.commands,
            }
        }
        "usage" => CanonicalEvent::Usage(serde_json::from_str(s)?),
        "compaction" => {
            let d: CompactionData = serde_json::from_str(s)?;
            CanonicalEvent::Compaction {
                before_tokens: d.before_tokens,
                after_tokens: d.after_tokens,
                summary: d.summary,
            }
        }
        "notice" => {
            let d: NoticeData = serde_json::from_str(s)?;
            CanonicalEvent::Notice {
                severity: d.severity,
                message: d.message,
            }
        }
        "turn_replace" => {
            let d: TurnReplaceData = serde_json::from_str(s)?;
            CanonicalEvent::TurnReplace {
                turn_idx: d.turn_idx,
            }
        }
        "feed_reset" => {
            let d: FeedResetData = serde_json::from_str(s)?;
            CanonicalEvent::FeedReset {
                epoch: d.epoch,
                source: d.source,
            }
        }
        "turn_end" => {
            let d: TurnEndData = serde_json::from_str(s)?;
            CanonicalEvent::TurnEnd {
                stop_reason: d.stop_reason,
                error: d.error,
                error_kind: d.error_kind,
                usage: d.usage,
            }
        }
        "stderr" => {
            let d: StderrData = serde_json::from_str(s)?;
            CanonicalEvent::Stderr { text: d.text }
        }
        "ext" => {
            let d: ExtDataOwned = serde_json::from_str(s)?;
            CanonicalEvent::Ext {
                namespace: d.namespace,
                kind: d.kind,
                payload: d.payload,
            }
        }
        _ => CanonicalEvent::Unknown,
    })
}

fn next_event_from_map<'de, A>(tag: &str, map: &mut A) -> Result<CanonicalEvent, A::Error>
where
    A: MapAccess<'de>,
{
    Ok(match tag {
        "init" => {
            let d: InitData = map.next_value()?;
            CanonicalEvent::Init {
                agent_name: d.agent_name,
                agent_version: d.agent_version,
                session_id: d.session_id,
                capabilities: d.capabilities,
                config_options: d.config_options,
                auth_methods: d.auth_methods,
            }
        }
        "auth_required" => {
            let d: AuthRequiredData = map.next_value()?;
            CanonicalEvent::AuthRequired {
                message: d.message,
                auth_methods: d.auth_methods,
                terminal_cmd: d.terminal_cmd,
            }
        }
        "user" => {
            let d: UserData = map.next_value()?;
            CanonicalEvent::User {
                text: d.text,
                attachments: d.attachments,
            }
        }
        "text_delta" => {
            let d: DeltaData = map.next_value()?;
            CanonicalEvent::TextDelta {
                text: d.text,
                message_id: d.message_id,
            }
        }
        "thought_delta" => {
            let d: DeltaData = map.next_value()?;
            CanonicalEvent::ThoughtDelta {
                text: d.text,
                message_id: d.message_id,
            }
        }
        "tool_call" => {
            let d: ToolCallData = map.next_value()?;
            CanonicalEvent::ToolCall {
                id: d.id,
                title: d.title,
                kind: d.kind,
                input: d.input,
                locations: d.locations,
                patch: d.patch,
                patch_blob: d.patch_blob,
            }
        }
        "tool_update" => {
            let d: ToolUpdateData = map.next_value()?;
            CanonicalEvent::ToolUpdate {
                id: d.id,
                status: d.status,
                output: d.output,
                output_blob: d.output_blob,
                is_error: d.is_error,
                patch: d.patch,
                patch_blob: d.patch_blob,
            }
        }
        "plan" => {
            let d: PlanData = map.next_value()?;
            CanonicalEvent::Plan { entries: d.entries }
        }
        "permission_request" => {
            let d: PermissionRequestData = map.next_value()?;
            CanonicalEvent::PermissionRequest {
                request_id: d.request_id,
                tool_call_id: d.tool_call_id,
                title: d.title,
                kind: d.kind,
                input: d.input,
                patch: d.patch,
                patch_blob: d.patch_blob,
                options: d.options,
            }
        }
        "permission_resolved" => {
            let d: PermissionResolvedData = map.next_value()?;
            CanonicalEvent::PermissionResolved {
                request_id: d.request_id,
                outcome: d.outcome,
            }
        }
        "elicitation_request" => {
            let d: ElicitationRequestData = map.next_value()?;
            CanonicalEvent::ElicitationRequest {
                request_id: d.request_id,
                message: d.message,
                schema: d.schema,
            }
        }
        "subagent_scope" => {
            let d: SubagentScopeData = map.next_value()?;
            CanonicalEvent::SubagentScope {
                subagent_id: d.subagent_id,
                state: d.state,
                summary: d.summary,
            }
        }
        "config_update" => {
            let d: ConfigUpdateData = map.next_value()?;
            CanonicalEvent::ConfigUpdate {
                config_options: d.config_options,
            }
        }
        "commands_update" => {
            let d: CommandsUpdateData = map.next_value()?;
            CanonicalEvent::CommandsUpdate {
                commands: d.commands,
            }
        }
        "usage" => CanonicalEvent::Usage(map.next_value()?),
        "compaction" => {
            let d: CompactionData = map.next_value()?;
            CanonicalEvent::Compaction {
                before_tokens: d.before_tokens,
                after_tokens: d.after_tokens,
                summary: d.summary,
            }
        }
        "notice" => {
            let d: NoticeData = map.next_value()?;
            CanonicalEvent::Notice {
                severity: d.severity,
                message: d.message,
            }
        }
        "turn_replace" => {
            let d: TurnReplaceData = map.next_value()?;
            CanonicalEvent::TurnReplace {
                turn_idx: d.turn_idx,
            }
        }
        "feed_reset" => {
            let d: FeedResetData = map.next_value()?;
            CanonicalEvent::FeedReset {
                epoch: d.epoch,
                source: d.source,
            }
        }
        "turn_end" => {
            let d: TurnEndData = map.next_value()?;
            CanonicalEvent::TurnEnd {
                stop_reason: d.stop_reason,
                error: d.error,
                error_kind: d.error_kind,
                usage: d.usage,
            }
        }
        "stderr" => {
            let d: StderrData = map.next_value()?;
            CanonicalEvent::Stderr { text: d.text }
        }
        "ext" => {
            let d: ExtDataOwned = map.next_value()?;
            CanonicalEvent::Ext {
                namespace: d.namespace,
                kind: d.kind,
                payload: d.payload,
            }
        }
        _ => {
            let _: IgnoredAny = map.next_value()?;
            CanonicalEvent::Unknown
        }
    })
}

impl Serialize for CanonicalEnvelope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let len = if self.scope_id.is_some() { 6 } else { 5 };
        let mut map = serializer.serialize_map(Some(len))?;
        map.serialize_entry("v", &self.v)?;
        map.serialize_entry("proto", &self.proto)?;
        map.serialize_entry("ts_ms", &self.ts_ms)?;
        if let Some(scope_id) = &self.scope_id {
            map.serialize_entry("scope_id", scope_id)?;
        }
        map.serialize_entry("event", self.event.tag())?;
        match &self.event {
            CanonicalEvent::Init {
                agent_name,
                agent_version,
                session_id,
                capabilities,
                config_options,
                auth_methods,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    agent_name: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    agent_version: &'a Option<String>,
                    session_id: &'a str,
                    capabilities: &'a SessionCapabilities,
                    config_options: &'a [NormalizedConfigOption],
                    auth_methods: &'a [AuthMethod],
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        agent_name,
                        agent_version,
                        session_id,
                        capabilities,
                        config_options,
                        auth_methods,
                    },
                )?;
            }
            CanonicalEvent::AuthRequired {
                message,
                auth_methods,
                terminal_cmd,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    message: &'a str,
                    auth_methods: &'a [AuthMethod],
                    #[serde(skip_serializing_if = "Option::is_none")]
                    terminal_cmd: &'a Option<String>,
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        message,
                        auth_methods,
                        terminal_cmd,
                    },
                )?;
            }
            CanonicalEvent::User { text, attachments } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    text: &'a str,
                    #[serde(skip_serializing_if = "<[BlobRef]>::is_empty")]
                    attachments: &'a [BlobRef],
                }
                map.serialize_entry("data", &Ref { text, attachments })?;
            }
            CanonicalEvent::TextDelta { text, message_id }
            | CanonicalEvent::ThoughtDelta { text, message_id } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    text: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    message_id: &'a Option<String>,
                }
                map.serialize_entry("data", &Ref { text, message_id })?;
            }
            CanonicalEvent::ToolCall {
                id,
                title,
                kind,
                input,
                locations,
                patch,
                patch_blob,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    id: &'a str,
                    title: &'a str,
                    kind: &'a str,
                    input: &'a Value,
                    #[serde(skip_serializing_if = "<[String]>::is_empty")]
                    locations: &'a [String],
                    #[serde(skip_serializing_if = "Option::is_none")]
                    patch: &'a Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    patch_blob: &'a Option<BlobRef>,
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        id,
                        title,
                        kind,
                        input,
                        locations,
                        patch,
                        patch_blob,
                    },
                )?;
            }
            CanonicalEvent::ToolUpdate {
                id,
                status,
                output,
                output_blob,
                is_error,
                patch,
                patch_blob,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    id: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    status: &'a Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    output: &'a Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    output_blob: &'a Option<BlobRef>,
                    is_error: bool,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    patch: &'a Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    patch_blob: &'a Option<BlobRef>,
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        id,
                        status,
                        output,
                        output_blob,
                        is_error: *is_error,
                        patch,
                        patch_blob,
                    },
                )?;
            }
            CanonicalEvent::Plan { entries } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    entries: &'a [PlanEntry],
                }
                map.serialize_entry("data", &Ref { entries })?;
            }
            CanonicalEvent::PermissionRequest {
                request_id,
                tool_call_id,
                title,
                kind,
                input,
                patch,
                patch_blob,
                options,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    request_id: &'a str,
                    tool_call_id: &'a str,
                    title: &'a str,
                    kind: &'a str,
                    input: &'a Value,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    patch: &'a Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    patch_blob: &'a Option<BlobRef>,
                    options: &'a [PermissionOption],
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        request_id,
                        tool_call_id,
                        title,
                        kind,
                        input,
                        patch,
                        patch_blob,
                        options,
                    },
                )?;
            }
            CanonicalEvent::PermissionResolved {
                request_id,
                outcome,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    request_id: &'a str,
                    outcome: &'a str,
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        request_id,
                        outcome,
                    },
                )?;
            }
            CanonicalEvent::ElicitationRequest {
                request_id,
                message,
                schema,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    request_id: &'a str,
                    message: &'a str,
                    schema: &'a Value,
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        request_id,
                        message,
                        schema,
                    },
                )?;
            }
            CanonicalEvent::SubagentScope {
                subagent_id,
                state,
                summary,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    subagent_id: &'a str,
                    state: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    summary: &'a Option<String>,
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        subagent_id,
                        state,
                        summary,
                    },
                )?;
            }
            CanonicalEvent::ConfigUpdate { config_options } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    config_options: &'a [NormalizedConfigOption],
                }
                map.serialize_entry("data", &Ref { config_options })?;
            }
            CanonicalEvent::CommandsUpdate { commands } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    commands: &'a [SlashCommandInfo],
                }
                map.serialize_entry("data", &Ref { commands })?;
            }
            CanonicalEvent::Usage(usage) => {
                map.serialize_entry("data", usage)?;
            }
            CanonicalEvent::Compaction {
                before_tokens,
                after_tokens,
                summary,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    #[serde(skip_serializing_if = "Option::is_none")]
                    before_tokens: &'a Option<u64>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    after_tokens: &'a Option<u64>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    summary: &'a Option<String>,
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        before_tokens,
                        after_tokens,
                        summary,
                    },
                )?;
            }
            CanonicalEvent::Notice { severity, message } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    severity: &'a str,
                    message: &'a str,
                }
                map.serialize_entry("data", &Ref { severity, message })?;
            }
            CanonicalEvent::TurnReplace { turn_idx } => {
                map.serialize_entry(
                    "data",
                    &TurnReplaceData {
                        turn_idx: *turn_idx,
                    },
                )?;
            }
            CanonicalEvent::FeedReset { epoch, source } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    epoch: u64,
                    source: &'a str,
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        epoch: *epoch,
                        source,
                    },
                )?;
            }
            CanonicalEvent::TurnEnd {
                stop_reason,
                error,
                error_kind,
                usage,
            } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    stop_reason: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    error: &'a Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    error_kind: &'a Option<TurnErrorKind>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    usage: &'a Option<TokenUsage>,
                }
                map.serialize_entry(
                    "data",
                    &Ref {
                        stop_reason,
                        error,
                        error_kind,
                        usage,
                    },
                )?;
            }
            CanonicalEvent::Stderr { text } => {
                #[derive(Serialize)]
                struct Ref<'a> {
                    text: &'a str,
                }
                map.serialize_entry("data", &Ref { text })?;
            }
            CanonicalEvent::Ext {
                namespace,
                kind,
                payload,
            } => {
                map.serialize_entry(
                    "data",
                    &ExtDataRef {
                        namespace,
                        kind,
                        payload: payload.as_ref(),
                    },
                )?;
            }
            CanonicalEvent::Unknown => {
                map.serialize_entry("data", &EmptyData {})?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for CanonicalEnvelope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EnvelopeVisitor;

        impl<'de> Visitor<'de> for EnvelopeVisitor {
            type Value = CanonicalEnvelope;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a canonical envelope JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut v: Option<u8> = None;
                let mut proto: Option<String> = None;
                let mut ts_ms: u64 = 0;
                let mut scope_id: Option<String> = None;
                let mut event_tag: Option<String> = None;
                let mut event: Option<CanonicalEvent> = None;
                let mut staged_data: Option<Box<RawValue>> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "v" => v = Some(map.next_value()?),
                        "proto" => proto = Some(map.next_value()?),
                        "ts_ms" => ts_ms = map.next_value()?,
                        "scope_id" => scope_id = map.next_value()?,
                        "event" => event_tag = Some(map.next_value()?),
                        "data" => {
                            if let Some(tag) = event_tag.as_deref() {
                                event = Some(next_event_from_map(tag, &mut map)?);
                            } else {
                                // "data" arrived before "event": stage once as RawValue.
                                staged_data = Some(map.next_value()?);
                            }
                        }
                        _ => {
                            let _: IgnoredAny = map.next_value()?;
                        }
                    }
                }

                let event = match (event, staged_data, event_tag.as_deref()) {
                    (Some(ev), _, _) => ev,
                    (None, Some(raw), Some(tag)) => {
                        decode_event_from_raw(tag, &raw).map_err(de::Error::custom)?
                    }
                    (None, None, Some("unknown")) | (None, None, None) => CanonicalEvent::Unknown,
                    (None, None, Some(_tag)) => {
                        return Err(de::Error::missing_field("data"));
                    }
                    (None, Some(_), None) => {
                        return Err(de::Error::missing_field("event"));
                    }
                };

                Ok(CanonicalEnvelope {
                    v: v.unwrap_or(CanonicalEnvelope::V1),
                    proto: proto.unwrap_or_else(|| CanonicalEnvelope::PROTO_ACP.into()),
                    ts_ms,
                    scope_id,
                    event,
                })
            }
        }

        deserializer.deserialize_map(EnvelopeVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_roundtrip_and_optional_scope_id() {
        let env = CanonicalEnvelope::acp(
            1_735_480_000_000,
            None,
            CanonicalEvent::TextDelta {
                text: "hello".into(),
                message_id: Some("m1".into()),
            },
        );
        let json = serde_json::to_string(&env).expect("serialize envelope");
        assert!(
            !json.contains("scope_id"),
            "scope_id should be omitted when None: {json}"
        );
        let back: CanonicalEnvelope = serde_json::from_str(&json).expect("deserialize envelope");
        assert_eq!(back.v, 1);
        assert_eq!(back.proto, "acp");
        assert_eq!(back.ts_ms, 1_735_480_000_000);
        assert_eq!(back.scope_id, None);
        assert!(matches!(
            back.event,
            CanonicalEvent::TextDelta { text, message_id }
                if text == "hello" && message_id.as_deref() == Some("m1")
        ));

        let scoped = CanonicalEnvelope::acp(
            42,
            Some("sub-2".into()),
            CanonicalEvent::Notice {
                severity: "info".into(),
                message: "child".into(),
            },
        );
        let json = serde_json::to_string(&scoped).expect("serialize scoped");
        assert!(json.contains(r#""scope_id":"sub-2""#), "got {json}");
        let back: CanonicalEnvelope = serde_json::from_str(&json).expect("deserialize scoped");
        assert_eq!(back.scope_id.as_deref(), Some("sub-2"));
    }

    #[test]
    fn envelope_handles_data_before_event() {
        let raw = r#"{"data":{"id":"t1","status":"completed","is_error":false},"event":"tool_update","ts_ms":99,"proto":"acp","v":1}"#;
        let back: CanonicalEnvelope = serde_json::from_str(raw).expect("parse out-of-order");
        assert_eq!(back.ts_ms, 99);
        assert!(matches!(
            back.event,
            CanonicalEvent::ToolUpdate { id, status, is_error, .. }
                if id == "t1" && status.as_deref() == Some("completed") && !is_error
        ));
    }

    #[test]
    fn envelope_ext_preserves_raw_value_and_unknown_skips_data() {
        let ext_raw = r#"{"v":1,"proto":"acp","ts_ms":10,"event":"ext","data":{"namespace":"qwen","kind":"a2ui","payload":{"nested":[1,2,3]}}}"#;
        let env: CanonicalEnvelope = serde_json::from_str(ext_raw).expect("parse ext");
        match env.event {
            CanonicalEvent::Ext {
                namespace,
                kind,
                payload,
            } => {
                assert_eq!(namespace, "qwen");
                assert_eq!(kind, "a2ui");
                assert_eq!(payload.get(), r#"{"nested":[1,2,3]}"#);
            }
            other => panic!("expected Ext, got {other:?}"),
        }

        let unk_raw = r#"{"v":1,"proto":"acp","ts_ms":11,"event":"future_event_xyz","data":{"a":1,"b":[true,null]}}"#;
        let env: CanonicalEnvelope = serde_json::from_str(unk_raw).expect("parse unknown");
        assert!(matches!(env.event, CanonicalEvent::Unknown));
    }

    #[test]
    fn token_usage_ratios() {
        let usage = TokenUsage {
            uncached_input_tokens: 200,
            output_tokens: 50,
            cache_read_tokens: 600,
            cache_write_tokens: 200,
            context_used: Some(40_000),
            context_window: Some(100_000),
            ..Default::default()
        };
        assert_eq!(usage.cache_hit_ratio(), Some(0.6));
        assert_eq!(usage.context_fill_ratio(), Some(0.4));
    }

    #[test]
    fn session_capabilities_mcp_transport_allowlist_and_defaults() {
        let legacy: SessionCapabilities =
            serde_json::from_str(r#"{"can_compact":true}"#).expect("legacy caps");
        assert!(legacy.can_compact);
        assert!(!legacy.mcp_http);
        assert!(!legacy.mcp_sse);
        assert!(legacy.supports_mcp_transport("stdio", false));
        assert!(!legacy.supports_mcp_transport("stdio", true));
        assert!(!legacy.supports_mcp_transport("http", false));
        assert!(!legacy.supports_mcp_transport("sse", false));
        assert!(!legacy.supports_mcp_transport("ws", false));

        let caps = SessionCapabilities {
            mcp_http: true,
            mcp_sse: false,
            ..Default::default()
        };
        assert!(caps.supports_mcp_transport("http", false));
        assert!(!caps.supports_mcp_transport("http", true));
        assert!(!caps.supports_mcp_transport("sse", false));
        assert!(!caps.supports_mcp_transport("HTTP", false));
    }
}
