//! Agent-agnostic semantic permission decisions and session control requests.
//!
//! These types replace raw Claude Code JSON payloads on the daemon wire protocol
//! (`Request::SessionPermission` and `Request::SessionControl`). Backends translate
//! them into their CLI's native wire format; clients targeting older daemons without
//! [`crate::cap::SEMANTIC_CONTROL`] fall back via [`PermissionDecision::to_legacy_claude`]
//! and [`SessionControl::to_legacy_claude`].

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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
}

impl PermissionDecision {
    /// Encodes this decision into Claude Code's `control_response` payload format.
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
        }
    }
}

/// Semantic control command sent to a running headless session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
        }
    }

    /// Encodes this control command into Claude Code's `control_request.request` JSON object.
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
        }
    }
}
