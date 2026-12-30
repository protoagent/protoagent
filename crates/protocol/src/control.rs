//! Agent-agnostic semantic permission decisions and session control requests.
//!
//! These types replace raw Claude Code JSON payloads on the daemon wire protocol
//! (`Request::SessionPermission` and `Request::SessionControl`). Backends translate
//! them into their CLI's native wire format; clients targeting older daemons without
//! [`crate::cap::SEMANTIC_CONTROL`] fall back via [`PermissionDecision::to_legacy_claude`]
//! and [`SessionControl::to_legacy_claude`].

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{json, Value};

/// Semantic scope of a permission option advertised by a headless agent.
///
/// Lets the UI and `PermissionPolicy` distinguish single-call or session-prefix grants from
/// persistent workspace-wide or unknown broad grants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    #[default]
    Once,
    CommandPrefix,
    ToolKindSession,
    WorkspacePersistent,
    UnknownWide,
}

/// Semantic reply to a headless agent's pending permission question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PermissionDecision {
    /// Permit the tool call, optionally replacing its input and/or saving a permission rule.
    Allow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_input: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remember: Option<Value>,
    },
    /// Refuse the tool call with a human message; `interrupt` also stops the current turn.
    Deny {
        message: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
    },
    /// Select a specific ACP permission option by its exact wire `option_id`.
    SelectOption { option_id: String },
}

impl PermissionDecision {
    /// Encodes this decision into Claude Code's `control_response` payload format.
    ///
    /// ACP-only variants (`SelectOption`) have no legacy Claude equivalent and return
    /// [`Value::Null`] as a non-panicking fallback.
    pub fn to_legacy_claude(&self) -> Value {
        match self {
            Self::Allow {
                updated_input,
                remember,
            } => {
                let mut map = serde_json::Map::new();
                map.insert("behavior".into(), Value::String("allow".into()));
                map.insert(
                    "updatedInput".into(),
                    updated_input.clone().unwrap_or(Value::Null),
                );
                if let Some(save) = remember {
                    map.insert("updatedPermissions".into(), save.clone());
                }
                Value::Object(map)
            }
            Self::Deny { message, interrupt } => {
                let mut map = serde_json::Map::new();
                map.insert("behavior".into(), Value::String("deny".into()));
                map.insert("message".into(), Value::String(message.clone()));
                if *interrupt {
                    map.insert("interrupt".into(), Value::Bool(true));
                }
                Value::Object(map)
            }
            Self::SelectOption { .. } => Value::Null,
        }
    }
}

/// Semantic control command sent to a running headless session.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "control", rename_all = "snake_case")]
pub enum SessionControl {
    Interrupt,
    Initialize,
    SetModel {
        model: String,
    },
    SetEffort {
        effort: String,
    },
    SetPermissionMode {
        mode: String,
    },
    GetContextUsage,
    RewindFiles {
        user_message_id: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dry_run: bool,
    },
    FileSuggestions {
        #[serde(default)]
        query: String,
    },
    SetMaxThinkingTokens {
        max_thinking_tokens: Option<u64>,
    },
    McpStatus,
    StopTask {
        task_id: String,
    },
    /// Sets a negotiated ACP `configOptions` entry (`session/set_config_option`).
    SetConfigOption {
        config_id: String,
        value: Value,
    },
    /// Sends mid-turn steering input to an active turn (gated by `can_steer`).
    Steer {
        text: String,
    },
    /// Triggers manual context compaction (gated by `can_compact`).
    Compact,
    /// Runs an agent-advertised authentication method by ID.
    Authenticate {
        method_id: String,
    },
    /// Replies to an agent-initiated elicitation request.
    ElicitationReply {
        request_id: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<Value>,
    },
    /// Bidirectional command routed to an agent-specific extension handler.
    ExtCommand {
        namespace: String,
        kind: String,
        #[serde(deserialize_with = "deserialize_raw_value")]
        payload: Box<RawValue>,
    },
}

/// Deserializes `Box<RawValue>` even inside internally-tagged `#[serde(tag = ...)]` enums
/// (`SessionControl` and `Request`), where serde buffers fields through `Content`.
fn deserialize_raw_value<'de, D>(de: D) -> Result<Box<RawValue>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(de)?;
    let s = serde_json::to_string(&val).map_err(serde::de::Error::custom)?;
    RawValue::from_string(s).map_err(serde::de::Error::custom)
}

impl PartialEq for SessionControl {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Interrupt, Self::Interrupt)
            | (Self::Initialize, Self::Initialize)
            | (Self::GetContextUsage, Self::GetContextUsage)
            | (Self::McpStatus, Self::McpStatus)
            | (Self::Compact, Self::Compact) => true,
            (Self::SetModel { model: a }, Self::SetModel { model: b }) => a == b,
            (Self::SetEffort { effort: a }, Self::SetEffort { effort: b }) => a == b,
            (Self::SetPermissionMode { mode: a }, Self::SetPermissionMode { mode: b }) => a == b,
            (
                Self::RewindFiles {
                    user_message_id: a_id,
                    dry_run: a_dry,
                },
                Self::RewindFiles {
                    user_message_id: b_id,
                    dry_run: b_dry,
                },
            ) => a_id == b_id && a_dry == b_dry,
            (Self::FileSuggestions { query: a }, Self::FileSuggestions { query: b }) => a == b,
            (
                Self::SetMaxThinkingTokens {
                    max_thinking_tokens: a,
                },
                Self::SetMaxThinkingTokens {
                    max_thinking_tokens: b,
                },
            ) => a == b,
            (Self::StopTask { task_id: a }, Self::StopTask { task_id: b }) => a == b,
            (
                Self::SetConfigOption {
                    config_id: a_id,
                    value: a_val,
                },
                Self::SetConfigOption {
                    config_id: b_id,
                    value: b_val,
                },
            ) => a_id == b_id && a_val == b_val,
            (Self::Steer { text: a }, Self::Steer { text: b }) => a == b,
            (Self::Authenticate { method_id: a }, Self::Authenticate { method_id: b }) => a == b,
            (
                Self::ElicitationReply {
                    request_id: a_id,
                    action: a_act,
                    content: a_content,
                },
                Self::ElicitationReply {
                    request_id: b_id,
                    action: b_act,
                    content: b_content,
                },
            ) => a_id == b_id && a_act == b_act && a_content == b_content,
            (
                Self::ExtCommand {
                    namespace: a_ns,
                    kind: a_kind,
                    payload: a_payload,
                },
                Self::ExtCommand {
                    namespace: b_ns,
                    kind: b_kind,
                    payload: b_payload,
                },
            ) => a_ns == b_ns && a_kind == b_kind && a_payload.get() == b_payload.get(),
            _ => false,
        }
    }
}

impl SessionControl {
    /// Short machine-readable name used in error and timeout messages.
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::Initialize => "initialize",
            Self::SetModel { .. } => "set_model",
            Self::SetEffort { .. } => "apply_flag_settings",
            Self::SetPermissionMode { .. } => "set_permission_mode",
            Self::GetContextUsage => "get_context_usage",
            Self::RewindFiles { .. } => "rewind_files",
            Self::FileSuggestions { .. } => "file_suggestions",
            Self::SetMaxThinkingTokens { .. } => "set_max_thinking_tokens",
            Self::McpStatus => "mcp_status",
            Self::StopTask { .. } => "stop_task",
            Self::SetConfigOption { .. } => "set_config_option",
            Self::Steer { .. } => "steer",
            Self::Compact => "compact",
            Self::Authenticate { .. } => "authenticate",
            Self::ElicitationReply { .. } => "elicitation_reply",
            Self::ExtCommand { .. } => "ext_command",
        }
    }

    /// Encodes this control command into Claude Code's `control_request.request` JSON object.
    ///
    /// ACP-only variants (`SetConfigOption`, `Steer`, `Compact`, `Authenticate`,
    /// `ElicitationReply`, `ExtCommand`) have no legacy Claude equivalent and return
    /// [`Value::Null`] as a non-panicking fallback.
    pub fn to_legacy_claude(&self) -> Value {
        match self {
            Self::Interrupt => json!({ "subtype": "interrupt" }),
            Self::Initialize => json!({ "subtype": "initialize" }),
            Self::SetModel { model } => json!({ "subtype": "set_model", "model": model }),
            Self::SetEffort { effort } => json!({
                "subtype": "apply_flag_settings",
                "settings": { "effortLevel": effort },
            }),
            Self::SetPermissionMode { mode } => {
                json!({ "subtype": "set_permission_mode", "mode": mode })
            }
            Self::GetContextUsage => json!({ "subtype": "get_context_usage" }),
            Self::RewindFiles {
                user_message_id,
                dry_run,
            } => {
                let mut v = json!({
                    "subtype": "rewind_files",
                    "user_message_id": user_message_id,
                });
                if *dry_run {
                    v["dry_run"] = Value::Bool(true);
                }
                v
            }
            Self::FileSuggestions { query } => {
                json!({ "subtype": "file_suggestions", "query": query })
            }
            Self::SetMaxThinkingTokens {
                max_thinking_tokens,
            } => json!({
                "subtype": "set_max_thinking_tokens",
                "max_thinking_tokens": max_thinking_tokens,
            }),
            Self::McpStatus => json!({ "subtype": "mcp_status" }),
            Self::StopTask { task_id } => {
                json!({ "subtype": "stop_task", "task_id": task_id })
            }
            Self::SetConfigOption { .. }
            | Self::Steer { .. }
            | Self::Compact
            | Self::Authenticate { .. }
            | Self::ElicitationReply { .. }
            | Self::ExtCommand { .. } => Value::Null,
        }
    }
}
