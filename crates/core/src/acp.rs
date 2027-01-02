//! Minimal pre-spawn ACP profile config, unconditional defensive normalizers,
//! and turn-level `session/load` replay reconciliation.

use protoagent_protocol::agent::HeadlessTransport;
use protoagent_protocol::events::{
    CanonicalEvent, ConfigOptionChoice, NormalizedConfigOption, PermissionOption,
    SessionCapabilities,
};
use protoagent_protocol::PermissionScope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Default handshake timeout for ACP `initialize` + `session/new|load|resume`.
pub const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 10_000;

/// Known URI prefix emitted by some ACP agents (e.g. Copilot) for session mode IDs.
const SESSION_MODE_URI_PREFIX: &str = "https://agentclientprotocol.com/protocol/session-modes#";

/// Prefix emitted by Gemini CLI inside text chunks when the mode changes.
const MODE_UPDATE_PREFIX: &str = "[MODE_UPDATE] ";

/// Compact recovery anchor persisted in session metadata (O(1) load, immune to log rotation).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRecoveryState {
    #[serde(default)]
    pub base_turn_idx: u64,
    #[serde(default)]
    pub turn_fingerprints: Vec<[u8; 16]>,
    /// True if the last persisted event was not `TurnEnd` (e.g. daemon killed mid-turn).
    #[serde(default)]
    pub in_progress_turn: bool,
}

/// Rule matching an agent JSON-RPC error code (and optional substring) to `AuthRequired`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAuthMatcher {
    pub code: i64,
    #[serde(default)]
    pub contains: Option<String>,
}

impl AcpAuthMatcher {
    /// Returns true if an RPC error `(code, message)` matches this authentication rule.
    pub fn matches(&self, code: i64, message: &str) -> bool {
        if self.code != code {
            return false;
        }
        match &self.contains {
            Some(needle) => message.contains(needle.as_str()),
            None => true,
        }
    }
}

/// Portable model capability tier used in pipeline step specs and mapped via [`ModelIntentMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelIntent {
    Fast,
    Balanced,
    Deep,
}

impl ModelIntent {
    /// Canonical lowercase key used in TOML and [`ModelIntentMap::models`].
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Deep => "deep",
        }
    }
}

/// Portable reasoning-effort tier used in pipeline step specs and mapped via [`ModelIntentMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffortTier {
    Low,
    Medium,
    High,
    Max,
}

impl EffortTier {
    /// Canonical lowercase key used in TOML and [`ModelIntentMap::efforts`].
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

/// Optional per-profile mapping from portable model/effort intents to vendor option values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelIntentMap {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub efforts: BTreeMap<String, String>,
}

impl ModelIntentMap {
    /// Resolves a portable [`ModelIntent`] to a vendor model identifier, if mapped.
    pub fn resolve_model(&self, intent: ModelIntent) -> Option<&str> {
        self.models
            .get(intent.as_str())
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// Resolves a portable [`EffortTier`] only when explicitly mapped in this profile.
    pub fn resolve_effort_mapped(&self, tier: EffortTier) -> Option<&str> {
        self.efforts
            .get(tier.as_str())
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// Resolves a portable [`EffortTier`], falling back to the canonical tier name.
    pub fn resolve_effort(&self, tier: EffortTier) -> &str {
        self.resolve_effort_mapped(tier)
            .unwrap_or_else(|| tier.as_str())
    }
}

fn default_acp_transport() -> HeadlessTransport {
    HeadlessTransport::Acp
}

fn default_handshake_timeout_ms() -> u64 {
    DEFAULT_HANDSHAKE_TIMEOUT_MS
}

/// Minimal pre-spawn / unnegotiable ACP configuration inside a profile's `[acp]` table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpProfileCfg {
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub binary: Option<String>,
    #[serde(default = "default_acp_transport")]
    pub transport: HeadlessTransport,
    #[serde(default = "default_handshake_timeout_ms")]
    pub handshake_timeout_ms: u64,
    #[serde(default)]
    pub bypass_args: Vec<String>,
    #[serde(default)]
    pub non_bypass_args: Vec<String>,
    #[serde(default)]
    pub auth_matchers: Vec<AcpAuthMatcher>,
    #[serde(default)]
    pub auth_hint: Option<String>,
    #[serde(default)]
    pub steering_method: Option<String>,
    #[serde(default)]
    pub client_meta: Option<Value>,
    #[serde(default)]
    pub enable_fs_callbacks: bool,
    #[serde(default)]
    pub enable_terminal_callbacks: bool,
    /// Maps portable pipeline model/effort intents to agent-specific option values.
    #[serde(default)]
    pub intents: ModelIntentMap,
    /// True for CLIs that silently drop `mcpServers` in `session/new` (e.g. Cline 3.0.77).
    #[serde(default)]
    pub drops_mcp_servers: bool,
    /// Optional explicit allowlist of supported MCP transports (e.g. `["stdio", "http"]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_mcp_transports: Option<Vec<String>>,
    /// Optional minimum CLI version required for ACP support (e.g. `"2026.12"` for `cursor-agent`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cli_version: Option<String>,
    /// When `true`, compatible headless sessions share one server OS process via
    /// `SessionChannel::MultiplexedPeer` keyed by `MultiplexKey`. Defaults to `false`, keeping
    /// `SessionChannel::DedicatedPipe` as the default for non-multiplexed profiles.
    #[serde(default)]
    pub multiplex: bool,
}

impl Default for AcpProfileCfg {
    fn default() -> Self {
        Self {
            args: Vec::new(),
            binary: None,
            transport: default_acp_transport(),
            handshake_timeout_ms: default_handshake_timeout_ms(),
            bypass_args: Vec::new(),
            non_bypass_args: Vec::new(),
            auth_matchers: Vec::new(),
            auth_hint: None,
            steering_method: None,
            client_meta: None,
            enable_fs_callbacks: false,
            enable_terminal_callbacks: false,
            intents: ModelIntentMap::default(),
            drops_mcp_servers: false,
            supported_mcp_transports: None,
            min_cli_version: None,
            multiplex: false,
        }
    }
}

/// Optional agent identity from ACP `initialize` (`agentInfo` may be `null` or omitted).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AgentInfo {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

/// Strips known ACP mode URI prefixes for human display while leaving raw wire IDs intact.
pub fn normalize_mode_label(raw_id: &str, explicit_name: Option<&str>) -> String {
    if let Some(name) = explicit_name.filter(|s| !s.is_empty()) {
        return name.to_string();
    }
    if let Some(suffix) = raw_id.strip_prefix(SESSION_MODE_URI_PREFIX) {
        let mut chars = suffix.chars();
        if let Some(first) = chars.next() {
            return format!("{}{}", first.to_ascii_uppercase(), chars.as_str());
        }
    }
    raw_id.to_string()
}

/// Parses Gemini's inline `"[MODE_UPDATE] <mode>"` text chunk into a mode name.
pub fn parse_mode_update_text(text: &str) -> Option<&str> {
    let rest = text.strip_prefix(MODE_UPDATE_PREFIX)?;
    let mode = rest.trim();
    (!mode.is_empty()).then_some(mode)
}

/// Classifies an ACP permission option `kind` into a semantic [`PermissionScope`].
pub fn classify_permission_scope(kind: &str) -> PermissionScope {
    match kind {
        "allow_once" | "reject_once" => PermissionScope::Once,
        "allow_always" => PermissionScope::WorkspacePersistent,
        "allow_session" | "allow_tool_session" => PermissionScope::ToolKindSession,
        "allow_prefix" | "allow_command_prefix" => PermissionScope::CommandPrefix,
        "reject_always" => PermissionScope::Once,
        _ => PermissionScope::UnknownWide,
    }
}

/// Matches a semantic allow/deny intent against agent permission options strictly by `kind`
/// (handling numeric option IDs like `"0"` / `"1"`).
pub fn select_permission_option(
    options: &[PermissionOption],
    allow: bool,
) -> Option<&PermissionOption> {
    if allow {
        options
            .iter()
            .find(|o| o.kind == "allow_once")
            .or_else(|| options.iter().find(|o| o.kind.starts_with("allow")))
    } else {
        options
            .iter()
            .find(|o| o.kind == "reject_once")
            .or_else(|| options.iter().find(|o| o.kind.starts_with("reject")))
    }
}

/// Extracts normalized [`SessionCapabilities`] tolerating camelCase and snake_case keys and
/// defaulting omitted booleans to `false`.
pub fn normalize_capabilities(init_result: &Value) -> SessionCapabilities {
    let agent_caps = &init_result["agentCapabilities"];
    let agent_caps_alt = &init_result["agent_capabilities"];
    let caps_obj = if agent_caps.is_object() {
        agent_caps
    } else {
        agent_caps_alt
    };

    let get_obj = |camel: &str, snake: &str| {
        if caps_obj[camel].is_object() {
            &caps_obj[camel]
        } else {
            &caps_obj[snake]
        }
    };
    let get_bool = |obj: &Value, camel: &str, snake: &str| {
        obj[camel]
            .as_bool()
            .or_else(|| obj[snake].as_bool())
            .unwrap_or(false)
    };

    let session_caps = get_obj("sessionCapabilities", "session_capabilities");
    let prompt_caps = get_obj("promptCapabilities", "prompt_capabilities");
    let mcp_caps = get_obj("mcpCapabilities", "mcp_capabilities");

    let can_resume =
        session_caps["resume"].is_object() || session_caps["resume"].as_bool() == Some(true);
    let can_fork = session_caps["fork"].is_object() || session_caps["fork"].as_bool() == Some(true);
    let can_list = session_caps["list"].is_object() || session_caps["list"].as_bool() == Some(true);
    let can_compact =
        session_caps["compaction"].is_object() || get_bool(caps_obj, "compaction", "compaction");
    let supports_subagents =
        session_caps["subagents"].is_object() || get_bool(caps_obj, "subagents", "subagents");
    let supports_elicitation =
        caps_obj["elicitation"].is_object() || get_bool(caps_obj, "elicitation", "elicitation");

    SessionCapabilities {
        can_steer: get_bool(caps_obj, "steering", "steering")
            || init_result["_meta"]["steering"]["supported"].as_bool() == Some(true)
            || caps_obj["_meta"]["steering"]["supported"].as_bool() == Some(true),
        can_fork,
        can_resume,
        can_list,
        can_set_model: true,
        can_set_mode: true,
        can_set_effort: false,
        supports_images: get_bool(prompt_caps, "image", "image"),
        supports_audio: get_bool(prompt_caps, "audio", "audio"),
        supports_elicitation,
        supports_subagents,
        has_approval_gate: true,
        can_compact,
        mcp_http: get_bool(mcp_caps, "http", "http"),
        mcp_sse: get_bool(mcp_caps, "sse", "sse"),
    }
}

/// Normalizes `session/new` / `session/load` / `config_option_update` options, preferring
/// `configOptions` and falling back to legacy `modes` and `models` arrays.
pub fn normalize_config_options(val: &Value) -> Vec<NormalizedConfigOption> {
    let raw_opts = val
        .get("configOptions")
        .or_else(|| val.get("config_options"))
        .and_then(Value::as_array);
    if let Some(arr) = raw_opts {
        return arr.iter().filter_map(parse_config_option).collect();
    }

    let mut out = Vec::new();
    if let Some(modes) = val.get("modes") {
        let current = modes
            .get("currentModeId")
            .or_else(|| modes.get("current_mode_id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let choices: Vec<ConfigOptionChoice> = modes
            .get("availableModes")
            .or_else(|| modes.get("available_modes"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|m| {
                        let id = m.get("id").and_then(Value::as_str)?;
                        let label = normalize_mode_label(id, m.get("name").and_then(Value::as_str));
                        Some(ConfigOptionChoice {
                            value: id.to_string(),
                            label,
                            description: m
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !choices.is_empty() || current.is_some() {
            out.push(NormalizedConfigOption {
                id: "mode".into(),
                category: "mode".into(),
                label: "Mode".into(),
                current_value: current,
                choices,
            });
        }
    }

    if let Some(models) = val.get("models") {
        let current = models
            .get("currentModelId")
            .or_else(|| models.get("current_model_id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let choices: Vec<ConfigOptionChoice> = models
            .get("availableModels")
            .or_else(|| models.get("available_models"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|m| {
                        let id = m
                            .get("modelId")
                            .or_else(|| m.get("model_id"))
                            .or_else(|| m.get("id"))
                            .and_then(Value::as_str)?;
                        let label = m
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(id)
                            .to_string();
                        Some(ConfigOptionChoice {
                            value: id.to_string(),
                            label,
                            description: m
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !choices.is_empty() || current.is_some() {
            out.push(NormalizedConfigOption {
                id: "model".into(),
                category: "model".into(),
                label: "Model".into(),
                current_value: current,
                choices,
            });
        }
    }

    out
}

fn parse_config_option(item: &Value) -> Option<NormalizedConfigOption> {
    let id = item.get("id").and_then(Value::as_str)?.to_string();
    let category = item
        .get("category")
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_string();
    let label = item
        .get("name")
        .or_else(|| item.get("label"))
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_string();
    let current_value = item
        .get("currentValue")
        .or_else(|| item.get("current_value"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut choices = Vec::new();
    if let Some(options) = item.get("options").and_then(Value::as_array) {
        for opt in options {
            // Options may be flat entries or grouped `{ options: [...] }`.
            if let Some(nested) = opt.get("options").and_then(Value::as_array) {
                for n in nested {
                    if let Some(c) = parse_config_choice(&category, n) {
                        choices.push(c);
                    }
                }
            } else if let Some(c) = parse_config_choice(&category, opt) {
                choices.push(c);
            }
        }
    }
    Some(NormalizedConfigOption {
        id,
        category,
        label,
        current_value,
        choices,
    })
}

fn parse_config_choice(category: &str, opt: &Value) -> Option<ConfigOptionChoice> {
    let value = opt
        .get("value")
        .or_else(|| opt.get("id"))
        .and_then(Value::as_str)?;
    let raw_name = opt.get("name").and_then(Value::as_str);
    let label = if category == "mode" {
        normalize_mode_label(value, raw_name)
    } else {
        raw_name.unwrap_or(value).to_string()
    };
    Some(ConfigOptionChoice {
        value: value.to_string(),
        label,
        description: opt
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// Reconciles replayed `session/load` turns against persisted [`TurnRecoveryState`] so daemon
/// restarts never duplicate completed or half-written turns.
#[derive(Debug, Clone)]
pub struct LoadReconciler {
    recovery: TurnRecoveryState,
    local_epoch: u64,
}

/// Outcome of reconciling replayed turn fingerprints against [`TurnRecoveryState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcilePlan {
    /// Prefix `[0..skip_turns]` matched cleanly; replay only turns at index `>= skip_turns`.
    ResumeAfter { skip_turns: usize },
    /// Prefix matched and the last persisted turn was incomplete; emit `TurnReplace` first.
    ReplacePartial {
        skip_turns: usize,
        replace_turn_idx: u64,
    },
    /// Local state was empty or diverged; emit `FeedReset` and stream the whole replay.
    Reset { epoch: u64, skip_turns: usize },
}

impl LoadReconciler {
    pub fn new(recovery: TurnRecoveryState, local_epoch: u64) -> Self {
        Self {
            recovery,
            local_epoch,
        }
    }

    /// Computes the reconciliation plan for `replayed_fingerprints` (ordered from `base_turn_idx`).
    pub fn reconcile(&self, replayed_fingerprints: &[[u8; 16]]) -> ReconcilePlan {
        let local = &self.recovery.turn_fingerprints;
        if local.is_empty() {
            return ReconcilePlan::Reset {
                epoch: self.local_epoch.saturating_add(1),
                skip_turns: 0,
            };
        }

        let mut matched = 0usize;
        for (l, r) in local.iter().zip(replayed_fingerprints.iter()) {
            if l == r {
                matched += 1;
            } else {
                break;
            }
        }

        if matched == local.len() {
            if self.recovery.in_progress_turn {
                ReconcilePlan::ReplacePartial {
                    skip_turns: matched,
                    replace_turn_idx: self.recovery.base_turn_idx.saturating_add(matched as u64),
                }
            } else {
                ReconcilePlan::ResumeAfter {
                    skip_turns: matched,
                }
            }
        } else {
            ReconcilePlan::Reset {
                epoch: self.local_epoch.saturating_add(1),
                skip_turns: 0,
            }
        }
    }

    /// Converts a [`ReconcilePlan`] into the boundary [`CanonicalEvent`] to emit, if any.
    pub fn boundary_event(plan: &ReconcilePlan) -> Option<CanonicalEvent> {
        match plan {
            ReconcilePlan::ResumeAfter { .. } => None,
            ReconcilePlan::ReplacePartial {
                replace_turn_idx, ..
            } => Some(CanonicalEvent::TurnReplace {
                turn_idx: *replace_turn_idx,
            }),
            ReconcilePlan::Reset { epoch, .. } => Some(CanonicalEvent::FeedReset {
                epoch: *epoch,
                source: "session/load".into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizers_strip_mode_uri_and_parse_mode_update() {
        assert_eq!(
            normalize_mode_label(
                "https://agentclientprotocol.com/protocol/session-modes#agent",
                None
            ),
            "Agent"
        );
        assert_eq!(
            normalize_mode_label("https://example.com#x", Some("Plan")),
            "Plan"
        );
        assert_eq!(parse_mode_update_text("[MODE_UPDATE] plan"), Some("plan"));
        assert_eq!(parse_mode_update_text("regular text"), None);
    }

    #[test]
    fn permission_selection_uses_kind_for_numeric_ids() {
        let opts = vec![
            PermissionOption {
                option_id: "0".into(),
                name: "Allow once".into(),
                kind: "allow_once".into(),
                scope: classify_permission_scope("allow_once"),
            },
            PermissionOption {
                option_id: "1".into(),
                name: "Reject once".into(),
                kind: "reject_once".into(),
                scope: classify_permission_scope("reject_once"),
            },
        ];
        assert_eq!(
            select_permission_option(&opts, true).map(|o| o.option_id.as_str()),
            Some("0")
        );
        assert_eq!(
            select_permission_option(&opts, false).map(|o| o.option_id.as_str()),
            Some("1")
        );
    }

    #[test]
    fn load_reconciler_resume_replace_and_reset() {
        let fp1 = [1u8; 16];
        let fp2 = [2u8; 16];
        let fp3 = [3u8; 16];

        let clean = LoadReconciler::new(
            TurnRecoveryState {
                base_turn_idx: 10,
                turn_fingerprints: vec![fp1, fp2],
                in_progress_turn: false,
            },
            1,
        );
        let plan = clean.reconcile(&[fp1, fp2, fp3]);
        assert_eq!(plan, ReconcilePlan::ResumeAfter { skip_turns: 2 });
        assert!(LoadReconciler::boundary_event(&plan).is_none());

        let partial = LoadReconciler::new(
            TurnRecoveryState {
                base_turn_idx: 10,
                turn_fingerprints: vec![fp1, fp2],
                in_progress_turn: true,
            },
            1,
        );
        let plan = partial.reconcile(&[fp1, fp2, fp3]);
        assert_eq!(
            plan,
            ReconcilePlan::ReplacePartial {
                skip_turns: 2,
                replace_turn_idx: 12,
            }
        );
        assert!(matches!(
            LoadReconciler::boundary_event(&plan),
            Some(CanonicalEvent::TurnReplace { turn_idx: 12 })
        ));

        let diverged = clean.reconcile(&[fp1, [9u8; 16]]);
        assert_eq!(
            diverged,
            ReconcilePlan::Reset {
                epoch: 2,
                skip_turns: 0,
            }
        );
        assert!(matches!(
            LoadReconciler::boundary_event(&diverged),
            Some(CanonicalEvent::FeedReset { epoch: 2, .. })
        ));
    }
}
