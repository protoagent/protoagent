//! Pipeline spec: the TOML a project keeps in `.protoagent/pipelines/<name>.toml`.

use crate::acp::{EffortTier, ModelIntent};
use crate::profiles::Profile;
use crate::roles::Role;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};
use std::time::Duration;

/// Allowed MCP transport names accepted in `Step::required_mcp_transports`.
pub const ALLOWED_MCP_TRANSPORTS: [&str; 3] = ["stdio", "http", "sse"];

/// Node-level pipeline governor settings read from `<home>/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodePipelineConfig {
    /// Maximum simultaneous local agent steps across all active runs on this node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_agents: Option<usize>,
}

/// Loads node-level pipeline governor configuration from `<home>/config.toml`.
///
/// Accepts either top-level `max_concurrent_agents` or `[pipeline].max_concurrent_agents`.
/// Missing/malformed files fall back to defaults; `0` is rejected with a warning so it can
/// never deadlock agent scheduling.
pub fn load_node_config(home: &Path) -> NodePipelineConfig {
    let path = home.join("config.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return NodePipelineConfig::default();
    };
    let table: toml::Table = match text.parse() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[pipeline] ignoring malformed {}: {e}", path.display());
            return NodePipelineConfig::default();
        }
    };
    let raw = table
        .get("pipeline")
        .and_then(|v| v.get("max_concurrent_agents"))
        .or_else(|| table.get("max_concurrent_agents"));
    let max_concurrent_agents = match raw {
        None => None,
        Some(v) => match v.as_integer().and_then(|n| usize::try_from(n).ok()) {
            Some(n) if n >= 1 => Some(n),
            _ => {
                eprintln!(
                    "[pipeline] ignoring invalid max_concurrent_agents `{v}` in {} (expected integer >= 1)",
                    path.display()
                );
                None
            }
        },
    };
    NodePipelineConfig {
        max_concurrent_agents,
    }
}

/// Resolves effective `(model, effort)` for a pipeline step against `profile`'s
/// `acp.intents` table without overriding explicit `--model` or `--effort` flags already
/// present in `existing_args`.
pub fn resolve_step_intent(
    profile: &Profile,
    step: &Step,
    existing_args: &[String],
) -> (Option<String>, Option<String>) {
    let has_flag = |flag: &str| {
        let prefix = format!("{flag}=");
        existing_args
            .iter()
            .any(|a| a == flag || a.starts_with(&prefix))
    };
    let has_model = has_flag("--model");
    let has_effort = has_flag("--effort")
        || existing_args.windows(2).any(|w| {
            w[0] == "-c"
                && w[1].starts_with("model_reasoning_effort=")
                && w[1].len() > "model_reasoning_effort=".len()
        });
    let model = if has_model {
        None
    } else {
        step.model.clone().or_else(|| {
            step.model_intent.and_then(|intent| {
                profile
                    .acp
                    .as_ref()
                    .and_then(|a| a.intents.resolve_model(intent))
                    .map(str::to_string)
            })
        })
    };
    let effort = if has_effort {
        None
    } else {
        step.effort.map(|tier| {
            profile
                .acp
                .as_ref()
                .map(|a| a.intents.resolve_effort(tier).to_string())
                .unwrap_or_else(|| tier.as_str().to_string())
        })
    };
    (model, effort)
}

fn default_max_minutes() -> u32 {
    240
}

fn is_default_join(j: &JoinPolicy) -> bool {
    *j == JoinPolicy::Collect
}

/// How a contiguous `parallel` step group evaluates member outcomes at the join barrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinPolicy {
    /// Wait for all members, merge handoffs/findings, and always advance to the fan-in step.
    #[default]
    Collect,
    /// Wait for all members; any failure/reject triggers `on_fail` with merged feedback.
    AllOk,
    /// Wait for all members; succeeds when strictly more than half passed (`ok * 2 > total`).
    Majority,
}

/// A pipeline: an ordered list of steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pipeline {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// one worktree + branch `pa/<slug>` per run
    #[serde(default)]
    pub worktree: bool,
    /// limit of the whole run
    #[serde(default = "default_max_minutes")]
    pub max_minutes: u32,
    /// cost limit of one execution of the run, in USD; compared with the cost the agents report
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_usd: Option<f64>,
    /// Optional per-pipeline limit on simultaneous local agent steps (shell/gate steps are never throttled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_agents: Option<usize>,
    #[serde(rename = "step")]
    pub steps: Vec<Step>,
}

/// One step: an id, its kind and the failure policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// unique in the pipeline, `[a-z0-9-]+`
    pub id: String,
    #[serde(flatten)]
    pub kind: StepKind,
    /// `parse` fills the kind's default (agent 120m, run 30m); None for a gate
    #[serde(
        default,
        with = "duration_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout: Option<Duration>,
    /// id of an earlier step to return to on failure
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_fail: Option<String>,
    /// returns allowed via `on_fail`; `parse` fills 3 when `on_fail` is set
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    /// Agent step runs without its TUI (NDJSON `stream-json`) in a run whose client allowed it
    /// (`Run::headless`); else in its terminal. Defaults to `true` for agents with
    /// `AgentCaps::headless` unless `headless = false` is set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub headless: bool,
    /// ids of earlier steps that must be done and fresh on the current tree before this step starts
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// agent/role step must finish with an explicit structured verdict (`ok` or `reject`)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verdict: bool,
    /// Override OS sandboxing for this step (`Some(true)` enforces sandbox; `Some(false)` marks a trusted unsandboxed step).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<bool>,
    /// Optional parallel fan-out group name (`[a-z0-9-]+`). Contiguous steps sharing the same
    /// group name run concurrently on the same worktree tree and join before advancing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<String>,
    /// Join barrier policy for a `parallel` group (defaults to `collect`).
    #[serde(default, skip_serializing_if = "is_default_join")]
    pub join: JoinPolicy,
    /// Optional model override passed to the agent backend's `CliAdapter::model_args`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional portable model capability intent resolved via `AcpProfileCfg::intents`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_intent: Option<ModelIntent>,
    /// Optional portable reasoning-effort tier resolved via `AcpProfileCfg::intents`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortTier>,
    /// Optional fallback agent profile used once on `TurnErrorKind::ProviderOverloaded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_agent: Option<String>,
    /// Optional fallback model used once on `TurnErrorKind::ProviderOverloaded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,
    /// Optional cross-step context selector (`"handoff:<earlier-step-id>"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Optional byte budget cap for `PortableHandoff` rendering on this step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_max_bytes: Option<usize>,
    /// a pass is reused by later runs on the same tree, base, spec, script and role ([`super::cache`])
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cacheable: bool,
    /// run steps only: directory of hidden acceptance checks, mounted read-only for this step and
    /// hidden from the agents of the pipeline. A relative path starts at the project directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holdout_dir: Option<String>,
    /// fleet node that runs this agent or run step (`docs/components/fleet.md`); None: this machine
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// MCP transports required by this step (e.g. `["stdio"]`, `["http"]`); preflight fails fast
    /// when the chosen agent profile silently drops `mcpServers`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_mcp_transports: Vec<String>,
}

impl Pipeline {
    /// The `holdout_dir` of every step that has one.
    pub fn holdout_dirs(&self) -> impl Iterator<Item = &str> {
        self.steps.iter().filter_map(|s| s.holdout_dir.as_deref())
    }

    /// `step` runs in the OS sandbox whatever its `sandbox` and profile say: without it an agent
    /// could read a holdout directory, and the holdout step could change it.
    pub fn holdout_needs_sandbox(&self, step: &Step) -> bool {
        step.holdout_dir.is_some()
            || (matches!(step.kind, StepKind::Role { .. } | StepKind::Agent { .. })
                && self.holdout_dirs().next().is_some())
    }
}

/// Exactly one of `role` / `agent` / `run` / `gate`; validated by `parse`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StepKind {
    /// agent step from a role in `roles.json` (id or name)
    Role { role: String },
    /// agent step with inline `Role` fields
    Agent {
        agent: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        prompt: String,
        #[serde(default)]
        mem_max: String,
    },
    /// command for `sh -c` in the run's worktree
    Run { run: String },
    /// question to the human
    Gate { gate: String },
}

/// Why a pipeline TOML was rejected. Step variants name the step.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum SpecError {
    #[error("invalid pipeline TOML: {0}")]
    Toml(String),
    #[error("pipeline has no steps")]
    NoSteps,
    #[error("step `{0}`: invalid id, expected [a-z0-9-]+")]
    BadId(String),
    #[error("step `{0}`: duplicate id")]
    DuplicateId(String),
    #[error("step `{0}`: none of role / agent / run / gate is set")]
    NoKind(String),
    #[error("step `{0}`: more than one of role / agent / run / gate is set")]
    ManyKinds(String),
    #[error("step `{step}`: on_fail `{target}` is not an earlier step")]
    OnFailForward { step: String, target: String },
    #[error("step `{step}`: unknown role `{role}`")]
    UnknownRole { step: String, role: String },
    #[error("step `{step}`: invalid timeout `{value}`, expected e.g. 90s, 20m, 2h (> 0)")]
    BadTimeout { step: String, value: String },
    #[error("step `{0}`: headless is only supported for agents with headless mode")]
    HeadlessNotClaude(String),
    #[error("step `{step}`: requires `{target}` is not an earlier step")]
    BadRequires { step: String, target: String },
    #[error("step `{0}`: verdict is only supported on agent/role steps")]
    VerdictNotAgent(String),
    #[error("step `{step}`: invalid parallel group `{group}`: {reason}")]
    BadParallel {
        step: String,
        group: String,
        reason: String,
    },
    #[error("step `{0}`: model is only valid on agent/role steps")]
    ModelNotAgent(String),
    #[error("step `{0}`: cacheable is not supported on a gate")]
    CacheableGate(String),
    #[error("step `{0}`: holdout_dir is only valid on run steps")]
    HoldoutNotRun(String),
    #[error(
        "step `{step}`: invalid holdout_dir `{value}`, expected a directory path without `..`"
    )]
    BadHoldoutDir { step: String, value: String },
    #[error("step `{0}`: cacheable is not supported with holdout_dir, whose files are not in the cache key")]
    HoldoutCacheable(String),
    #[error("step `{0}`: sandbox = false is not allowed here, the pipeline has a holdout_dir")]
    HoldoutUnsandboxed(String),
    #[error("step `{step}`: invalid node `{value}`, expected [a-zA-Z0-9_-]+")]
    BadNode { step: String, value: String },
    #[error("step `{0}`: node is not supported on a gate")]
    NodeGate(String),
    #[error("step `{0}`: node is not allowed here, holdout_dir is enforced only on this machine")]
    NodeHoldout(String),
    #[error("invalid max_usd `{0}`, expected a number > 0")]
    BadMaxUsd(String),
    #[error("invalid max_concurrent_agents `{0}`, expected an integer >= 1")]
    BadMaxConcurrentAgents(String),
    #[error("step `{0}`: model_intent is only valid on agent/role steps")]
    ModelIntentNotAgent(String),
    #[error("step `{0}`: effort is only valid on agent/role steps")]
    EffortNotAgent(String),
    #[error("step `{0}`: fallback_agent/fallback_model are only valid on agent/role steps")]
    FallbackNotAgent(String),
    #[error("step `{step}`: invalid fallback_agent `{value}`, expected a non-empty profile name without whitespace")]
    BadFallbackAgent { step: String, value: String },
    #[error("step `{0}`: required_mcp_transports is only valid on agent/role steps")]
    McpNotAgent(String),
    #[error("step `{step}`: invalid MCP transport `{value}`, expected one of stdio, http, sse")]
    BadMcpTransport { step: String, value: String },
    #[error("step `{0}`: context is only valid on agent/role steps")]
    ContextNotAgent(String),
    #[error("step `{step}`: invalid context `{value}`, expected `handoff:<earlier-step-id>`")]
    BadContext { step: String, value: String },
    #[error("step `{step}`: invalid handoff_max_bytes `{value}`, expected an integer >= 1")]
    BadHandoffMaxBytes { step: String, value: String },
}

const KINDS: [&str; 4] = ["role", "agent", "run", "gate"];

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_node(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Attempts of a step with `on_fail` and no `max_attempts`.
pub(crate) const DEFAULT_MAX_ATTEMPTS: u32 = 3;
/// `timeout` of an agent (or role) step without one.
pub(crate) const AGENT_TIMEOUT: Duration = Duration::from_secs(120 * 60);
/// `timeout` of a run step without one.
pub(crate) const RUN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// A role by id or name.
pub(crate) fn find_role<'a>(roles: &'a [Role], key: &str) -> Option<&'a Role> {
    roles.iter().find(|r| r.id == key || r.name == key)
}

/// A `holdout_dir` names a directory and does not climb: `""`, `.`, `/` and `a/../b` do not pass.
fn valid_holdout_dir(dir: &str) -> bool {
    let mut parts = Path::new(dir).components();
    !dir.trim().is_empty()
        && parts.clone().any(|c| matches!(c, Component::Normal(_)))
        && !parts.any(|c| c == Component::ParentDir)
}

fn toml_err(e: toml::de::Error) -> SpecError {
    SpecError::Toml(e.to_string())
}

fn resolve_step_agent_caps(agent: &str, profiles: &[Profile]) -> &'static crate::agent::AgentCaps {
    if let Some(p) = profiles.iter().find(|p| p.name == agent) {
        return p.kind().caps();
    }
    if let Some(p) = Profile::builtin(agent) {
        return p.kind().caps();
    }
    crate::agent::AgentKind::from_name(agent).caps()
}

/// Parses and validates using `profiles` (when provided) to resolve agent families for
/// `headless` validation and defaults.
pub fn parse(toml: &str, roles: &[Role]) -> Result<Pipeline, SpecError> {
    parse_with_profiles(toml, roles, &[])
}

/// Parses and validates: unique ids, one kind per step, `on_fail` names an earlier step,
/// `role` exists in `roles` (id or name), timeouts > 0. Fills defaults: `max_attempts = 3`
/// where `on_fail` is set, `timeout` agent 120m / run 30m.
///
/// Two passes: the raw `toml::Table` gives step-named errors that `untagged` cannot, then serde.
pub fn parse_with_profiles(
    toml: &str,
    roles: &[Role],
    profiles: &[Profile],
) -> Result<Pipeline, SpecError> {
    let table: toml::Table = toml.parse().map_err(toml_err)?;
    let raw_steps = match table.get("step") {
        None => return Err(SpecError::NoSteps),
        Some(toml::Value::Array(a)) if a.is_empty() => return Err(SpecError::NoSteps),
        Some(toml::Value::Array(a)) => a,
        Some(_) => return Err(SpecError::Toml("`step` must be an array of tables".into())),
    };
    if let Some(v) = table.get("max_usd") {
        let usd = v.as_float().or_else(|| v.as_integer().map(|n| n as f64));
        if !usd.is_some_and(|n| n.is_finite() && n > 0.0) {
            return Err(SpecError::BadMaxUsd(v.to_string()));
        }
    }
    if let Some(v) = table.get("max_concurrent_agents") {
        if !v
            .as_integer()
            .and_then(|n| usize::try_from(n).ok())
            .is_some_and(|n| n >= 1)
        {
            return Err(SpecError::BadMaxConcurrentAgents(v.to_string()));
        }
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut seen_meta: Vec<(&str, bool, Option<&str>)> = Vec::new();
    let mut pending_contexts: Vec<(&str, &str, Option<&str>)> = Vec::new();
    let mut explicit_headless: Vec<bool> = Vec::with_capacity(raw_steps.len());
    let mut closed_groups: Vec<&str> = Vec::new();
    let mut cur_group: Option<&str> = None;
    for (i, raw) in raw_steps.iter().enumerate() {
        let t = raw
            .as_table()
            .ok_or_else(|| SpecError::Toml(format!("step #{}: not a table", i + 1)))?;
        let id = t
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| SpecError::Toml(format!("step #{}: missing string `id`", i + 1)))?;
        if !valid_id(id) {
            return Err(SpecError::BadId(id.into()));
        }
        if seen.contains(&id) {
            return Err(SpecError::DuplicateId(id.into()));
        }
        match KINDS.iter().filter(|k| t.contains_key(**k)).count() {
            0 => return Err(SpecError::NoKind(id.into())),
            1 => {}
            _ => return Err(SpecError::ManyKinds(id.into())),
        }
        if let Some(role) = t.get("role").and_then(|v| v.as_str()) {
            if find_role(roles, role).is_none() {
                return Err(SpecError::UnknownRole {
                    step: id.into(),
                    role: role.into(),
                });
            }
        }
        explicit_headless.push(t.contains_key("headless"));
        if t.get("headless").and_then(|v| v.as_bool()) == Some(true) {
            let agent = (t.get("agent").and_then(|v| v.as_str()))
                .or_else(|| find_role(roles, t.get("role")?.as_str()?).map(|r| r.agent.as_str()));
            if !agent.is_some_and(|a| resolve_step_agent_caps(a, profiles).headless) {
                return Err(SpecError::HeadlessNotClaude(id.into()));
            }
        }
        // `seen` holds only earlier steps, so self and forward references both fail here.
        if let Some(target) = t.get("on_fail").and_then(|v| v.as_str()) {
            if !seen.contains(&target) {
                return Err(SpecError::OnFailForward {
                    step: id.into(),
                    target: target.into(),
                });
            }
        }
        if let Some(req_val) = t.get("requires") {
            let arr = req_val.as_array().ok_or_else(|| {
                SpecError::Toml(format!(
                    "step `{id}`: `requires` must be an array of strings"
                ))
            })?;
            for item in arr {
                let target = item.as_str().ok_or_else(|| {
                    SpecError::Toml(format!("step `{id}`: `requires` entries must be strings"))
                })?;
                if !seen.contains(&target) {
                    return Err(SpecError::BadRequires {
                        step: id.into(),
                        target: target.into(),
                    });
                }
            }
        }
        if t.get("verdict").and_then(|v| v.as_bool()) == Some(true)
            && !t.contains_key("role")
            && !t.contains_key("agent")
        {
            return Err(SpecError::VerdictNotAgent(id.into()));
        }
        let is_agent_kind = t.contains_key("role") || t.contains_key("agent");
        if t.contains_key("model") && !is_agent_kind {
            return Err(SpecError::ModelNotAgent(id.into()));
        }
        if t.contains_key("model_intent") && !is_agent_kind {
            return Err(SpecError::ModelIntentNotAgent(id.into()));
        }
        if t.contains_key("effort") && !is_agent_kind {
            return Err(SpecError::EffortNotAgent(id.into()));
        }
        if (t.contains_key("fallback_agent") || t.contains_key("fallback_model")) && !is_agent_kind
        {
            return Err(SpecError::FallbackNotAgent(id.into()));
        }
        if let Some(v) = t.get("fallback_agent") {
            let ok = v.as_str().is_some_and(|s| {
                !s.is_empty()
                    && !s
                        .bytes()
                        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
            });
            if !ok {
                return Err(SpecError::BadFallbackAgent {
                    step: id.into(),
                    value: v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                });
            }
        }
        if let Some(v) = t.get("required_mcp_transports") {
            if !is_agent_kind {
                return Err(SpecError::McpNotAgent(id.into()));
            }
            let arr = v.as_array().ok_or_else(|| {
                SpecError::Toml(format!(
                    "step `{id}`: `required_mcp_transports` must be an array of strings"
                ))
            })?;
            for item in arr {
                let tr = item.as_str().ok_or_else(|| SpecError::BadMcpTransport {
                    step: id.into(),
                    value: item.to_string(),
                })?;
                if !ALLOWED_MCP_TRANSPORTS.contains(&tr) {
                    return Err(SpecError::BadMcpTransport {
                        step: id.into(),
                        value: tr.to_string(),
                    });
                }
            }
        }
        if let Some(v) = t.get("context") {
            if !is_agent_kind {
                return Err(SpecError::ContextNotAgent(id.into()));
            }
            let ctx = v.as_str().ok_or_else(|| SpecError::BadContext {
                step: id.into(),
                value: v.to_string(),
            })?;
            let Some(target) = ctx.strip_prefix("handoff:") else {
                return Err(SpecError::BadContext {
                    step: id.into(),
                    value: ctx.to_string(),
                });
            };
            if !seen.contains(&target) {
                return Err(SpecError::BadContext {
                    step: id.into(),
                    value: ctx.to_string(),
                });
            }
            pending_contexts.push((id, ctx, Some(target)));
        }
        if let Some(v) = t.get("handoff_max_bytes") {
            if !v
                .as_integer()
                .and_then(|n| usize::try_from(n).ok())
                .is_some_and(|n| n >= 1)
            {
                return Err(SpecError::BadHandoffMaxBytes {
                    step: id.into(),
                    value: v.to_string(),
                });
            }
        }
        if t.get("cacheable").and_then(|v| v.as_bool()) == Some(true) && t.contains_key("gate") {
            return Err(SpecError::CacheableGate(id.into()));
        }
        if let Some(v) = t.get("holdout_dir") {
            if !t.contains_key("run") {
                return Err(SpecError::HoldoutNotRun(id.into()));
            }
            if !v.as_str().is_some_and(valid_holdout_dir) {
                return Err(SpecError::BadHoldoutDir {
                    step: id.into(),
                    value: v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                });
            }
            if t.get("cacheable").and_then(|v| v.as_bool()) == Some(true) {
                return Err(SpecError::HoldoutCacheable(id.into()));
            }
        }
        if let Some(v) = t.get("node") {
            if t.contains_key("gate") {
                return Err(SpecError::NodeGate(id.into()));
            }
            if !v.as_str().is_some_and(valid_node) {
                return Err(SpecError::BadNode {
                    step: id.into(),
                    value: v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                });
            }
        }
        let step_group = match t.get("parallel") {
            Some(v) => {
                let g = v.as_str().ok_or_else(|| SpecError::BadParallel {
                    step: id.into(),
                    group: v.to_string(),
                    reason: "must be a string".into(),
                })?;
                if !valid_id(g) {
                    return Err(SpecError::BadParallel {
                        step: id.into(),
                        group: g.into(),
                        reason: "expected [a-z0-9-]+".into(),
                    });
                }
                if closed_groups.contains(&g) {
                    return Err(SpecError::BadParallel {
                        step: id.into(),
                        group: g.into(),
                        reason: "group steps must be contiguous".into(),
                    });
                }
                Some(g)
            }
            None => None,
        };
        if let Some(prev) = cur_group {
            if step_group != Some(prev) {
                closed_groups.push(prev);
            }
        }
        cur_group = step_group;
        if let Some(v) = t.get("timeout") {
            let ok = v
                .as_str()
                .and_then(duration_opt::from_str)
                .is_some_and(|d| !d.is_zero());
            if !ok {
                return Err(SpecError::BadTimeout {
                    step: id.into(),
                    value: v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                });
            }
        }
        if let Some((_, ctx, Some(target))) = pending_contexts
            .last()
            .copied()
            .filter(|(sid, _, _)| *sid == id)
        {
            let Some((_, target_is_gate, target_group)) =
                seen_meta.iter().copied().find(|(sid, _, _)| *sid == target)
            else {
                return Err(SpecError::BadContext {
                    step: id.into(),
                    value: ctx.to_string(),
                });
            };
            if target_is_gate || (step_group.is_some() && target_group == step_group) {
                return Err(SpecError::BadContext {
                    step: id.into(),
                    value: ctx.to_string(),
                });
            }
        }
        seen_meta.push((id, t.contains_key("gate"), step_group));
        seen.push(id);
    }
    let mut p: Pipeline = toml::Value::Table(table).try_into().map_err(toml_err)?;
    if let Some(s) =
        (p.steps.iter()).find(|s| s.sandbox == Some(false) && p.holdout_needs_sandbox(s))
    {
        return Err(SpecError::HoldoutUnsandboxed(s.id.clone()));
    }
    if let Some(s) = (p.steps.iter()).find(|s| s.node.is_some() && p.holdout_needs_sandbox(s)) {
        return Err(SpecError::NodeHoldout(s.id.clone()));
    }
    for (s, explicit) in p.steps.iter_mut().zip(explicit_headless) {
        if !explicit {
            let agent = match &s.kind {
                StepKind::Agent { agent, .. } => Some(agent.as_str()),
                StepKind::Role { role } => find_role(roles, role).map(|r| r.agent.as_str()),
                StepKind::Run { .. } | StepKind::Gate { .. } => None,
            };
            s.headless = agent.is_some_and(|a| resolve_step_agent_caps(a, profiles).headless);
        }
        if s.on_fail.is_some() && s.max_attempts.is_none() {
            s.max_attempts = Some(DEFAULT_MAX_ATTEMPTS);
        }
        if s.timeout.is_none() {
            s.timeout = match s.kind {
                StepKind::Role { .. } | StepKind::Agent { .. } => Some(AGENT_TIMEOUT),
                StepKind::Run { .. } => Some(RUN_TIMEOUT),
                StepKind::Gate { .. } => None,
            };
        }
    }
    Ok(p)
}

/// `<workdir>/.protoagent/pipelines/*.toml` by file stem, sorted; a missing dir gives none.
/// An unreadable file is reported as `SpecError::Toml`.
/// Lists and parses `.protoagent/pipelines/*.toml` without external profiles.
pub fn list(workdir: &Path, roles: &[Role]) -> Vec<(String, Result<Pipeline, SpecError>)> {
    list_with_profiles(workdir, roles, &[])
}

/// Lists and parses `.protoagent/pipelines/*.toml` using `profiles` so custom `family = "acp"`
/// profiles resolve `headless = true` consistently with `run_start`.
pub fn list_with_profiles(
    workdir: &Path,
    roles: &[Role],
    profiles: &[Profile],
) -> Vec<(String, Result<Pipeline, SpecError>)> {
    let Ok(rd) = std::fs::read_dir(workdir.join(".protoagent/pipelines")) else {
        return Vec::new();
    };
    let mut v: Vec<_> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .filter_map(|p| {
            let name = p.file_stem()?.to_string_lossy().into_owned();
            let res = std::fs::read_to_string(&p)
                .map_err(|e| SpecError::Toml(format!("{}: {e}", p.display())))
                .and_then(|text| parse_with_profiles(&text, roles, profiles));
            Some((name, res))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// When each file of [`list`] was last changed, in the milliseconds `write_file` compares.
/// Read it before `list`: a file changed in between then counts as changed, not as seen.
pub fn mtimes(workdir: &Path) -> std::collections::HashMap<String, i64> {
    let rd = std::fs::read_dir(workdir.join(".protoagent/pipelines"));
    (rd.into_iter().flatten().flatten())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .filter_map(|p| {
            let t = std::fs::metadata(&p).ok()?.modified().ok()?;
            let ms = t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64;
            Some((p.file_stem()?.to_string_lossy().into_owned(), ms))
        })
        .collect()
}

/// Snapshot for `Run.roles`: the roles the `role` steps name, in step order, without repeats.
pub fn resolve_roles(p: &Pipeline, roles: &[Role]) -> Vec<Role> {
    let mut out: Vec<Role> = Vec::new();
    for s in &p.steps {
        if let StepKind::Role { role } = &s.kind {
            if let Some(r) = find_role(roles, role) {
                if !out.iter().any(|o| o.id == r.id) {
                    out.push(r.clone());
                }
            }
        }
    }
    out
}

/// Serde for `Option<Duration>` as `"90s"`, `"20m"`, `"2h"`. Serializes in the largest unit
/// that divides the value exactly (`7200s` → `"2h"`, `90s` → `"90s"`).
pub mod duration_opt {
    use serde::{de::Error as _, ser::Error as _, Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    /// `"<n>s"`, `"<n>m"` or `"<n>h"` with decimal digits `n`; None otherwise or on overflow.
    pub fn from_str(s: &str) -> Option<Duration> {
        let unit = match s.as_bytes().last()? {
            b's' => 1,
            b'm' => 60,
            b'h' => 3600,
            _ => return None,
        };
        let n = &s[..s.len() - 1];
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        n.parse::<u64>()
            .ok()?
            .checked_mul(unit)
            .map(Duration::from_secs)
    }

    /// None for a duration with a sub-second part, which the format cannot hold.
    pub fn to_string(d: Duration) -> Option<String> {
        if d.subsec_nanos() != 0 {
            return None;
        }
        let s = d.as_secs();
        Some(match s {
            0 => "0s".into(),
            _ if s.is_multiple_of(3600) => format!("{}h", s / 3600),
            _ if s.is_multiple_of(60) => format!("{}m", s / 60),
            _ => format!("{s}s"),
        })
    }

    pub fn serialize<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            None => s.serialize_none(),
            Some(d) => match to_string(*d) {
                Some(v) => s.serialize_str(&v),
                None => Err(S::Error::custom(format!("{d:?} is not whole seconds"))),
            },
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Duration>, D::Error> {
        match Option::<String>::deserialize(d)? {
            None => Ok(None),
            Some(v) => from_str(&v).map(Some).ok_or_else(|| {
                D::Error::custom(format!(
                    "invalid duration `{v}`, expected e.g. 90s, 20m, 2h"
                ))
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::duration_opt::{from_str, to_string};
    use std::time::Duration;

    #[test]
    fn duration_parse_edges() {
        for (s, secs) in [
            ("90s", 90),
            ("20m", 1200),
            ("2h", 7200),
            ("0s", 0),
            ("0m", 0),
            ("1s", 1),
            ("007m", 420),
        ] {
            assert_eq!(from_str(s), Some(Duration::from_secs(secs)), "{s}");
        }
        for bad in [
            "",
            "s",
            "m",
            "20",
            "20d",
            "-5m",
            "+5m",
            "1.5h",
            " 5m",
            "5 m",
            "5M",
            "５m",
            "99999999999999999999s",
            "6000000000000000h",
        ] {
            assert_eq!(from_str(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn duration_serializes_in_largest_exact_unit() {
        for (secs, s) in [
            (0, "0s"),
            (1, "1s"),
            (59, "59s"),
            (60, "1m"),
            (90, "90s"),
            (3600, "1h"),
            (5400, "90m"),
            (7200, "2h"),
        ] {
            assert_eq!(to_string(Duration::from_secs(secs)).as_deref(), Some(s));
            assert_eq!(from_str(s), Some(Duration::from_secs(secs)));
        }
        assert_eq!(to_string(Duration::from_millis(1500)), None);
    }

    #[test]
    fn holdout_dir_is_for_run_steps_and_does_not_climb() {
        use super::{parse, Role, SpecError};
        let roles = [Role {
            id: "r1".into(),
            name: "coder".into(),
            agent: "claude".into(),
            ..Default::default()
        }];
        let one = |step: &str, dir: &str| {
            let toml = format!("name = \"p\"\n[[step]]\nid = \"s\"\n{step}\nholdout_dir = {dir}\n");
            parse(&toml, &roles)
        };
        for dir in ["holdout", ".protoagent/holdout", "/srv/checks", "a..b"] {
            let p = one("run = \"make\"", &format!("\"{dir}\"")).expect(dir);
            assert_eq!(p.holdout_dirs().collect::<Vec<_>>(), [dir]);
        }
        for kind in ["agent = \"claude\"", "role = \"coder\"", "gate = \"ok?\""] {
            assert_eq!(
                one(kind, "\"holdout\""),
                Err(SpecError::HoldoutNotRun("s".into())),
                "{kind}"
            );
        }
        for dir in ["", " ", ".", "/", "..", "../x", "a/../../x", "/srv/../etc"] {
            assert_eq!(
                one("run = \"make\"", &format!("\"{dir}\"")),
                Err(SpecError::BadHoldoutDir {
                    step: "s".into(),
                    value: dir.into()
                }),
                "{dir:?}"
            );
        }
        assert!(matches!(
            one("run = \"make\"", "1"),
            Err(SpecError::BadHoldoutDir { .. })
        ));
        assert_eq!(
            one("run = \"make\"\ncacheable = true", "\"holdout\""),
            Err(SpecError::HoldoutCacheable("s".into()))
        );
    }

    #[test]
    fn holdout_dir_forbids_unsandboxed_agents_but_not_other_run_steps() {
        use super::{parse, SpecError};
        let toml = |agent: &str, check: &str, pr: &str| {
            format!(
                "name = \"p\"\n[[step]]\nid = \"code\"\nagent = \"claude\"\n{agent}\n\
                 [[step]]\nid = \"check\"\nrun = \"make\"\nholdout_dir = \"h\"\n{check}\n\
                 [[step]]\nid = \"pr\"\nrun = \"gh\"\n{pr}\n"
            )
        };
        let off = "sandbox = false";
        let p = parse(&toml("", "", off), &[]).expect("a trusted run step stays unsandboxed");
        let forced: Vec<bool> = (p.steps.iter())
            .map(|s| p.holdout_needs_sandbox(s))
            .collect();
        assert_eq!(forced, [true, true, false]);
        assert_eq!(
            parse(&toml(off, "", ""), &[]),
            Err(SpecError::HoldoutUnsandboxed("code".into()))
        );
        assert_eq!(
            parse(&toml("", off, ""), &[]),
            Err(SpecError::HoldoutUnsandboxed("check".into()))
        );
        let v = serde_json::to_value(&p).expect("json");
        assert_eq!(v["step"][1]["holdout_dir"], "h");
        assert!(v["step"][0].get("holdout_dir").is_none());
    }

    #[test]
    fn node_is_an_id_on_agent_and_run_steps() {
        use super::{parse, SpecError};
        let one = |step: &str, node: &str| {
            let toml = format!("name = \"p\"\n[[step]]\nid = \"s\"\n{step}\nnode = {node}\n");
            parse(&toml, &[])
        };
        for node in ["gpu", "Mac_mini-2"] {
            for kind in ["run = \"make\"", "agent = \"claude\""] {
                let p = one(kind, &format!("\"{node}\"")).expect(node);
                assert_eq!(p.steps[0].node.as_deref(), Some(node));
                let v = serde_json::to_value(&p).expect("json");
                assert_eq!(v["step"][0]["node"], node);
            }
        }
        for node in ["", " ", "a b", "a/b", "../x", "a.b", "a:b", "хост"] {
            assert_eq!(
                one("run = \"make\"", &format!("\"{node}\"")),
                Err(SpecError::BadNode {
                    step: "s".into(),
                    value: node.into()
                }),
                "{node:?}"
            );
        }
        assert!(matches!(
            one("run = \"make\"", "1"),
            Err(SpecError::BadNode { .. })
        ));
        assert_eq!(
            one("gate = \"ok?\"", "\"gpu\""),
            Err(SpecError::NodeGate("s".into()))
        );
        let p =
            parse("name = \"p\"\n[[step]]\nid = \"s\"\nrun = \"make\"\n", &[]).expect("no node");
        let v = serde_json::to_value(&p).expect("json");
        assert!(v["step"][0].get("node").is_none());
    }

    /// The holdout is hidden by the sandbox of this machine; another node would show it.
    #[test]
    fn node_does_not_mix_with_a_holdout() {
        use super::{parse, SpecError};
        let toml = |code: &str, check: &str, pr: &str| {
            format!(
                "name = \"p\"\n[[step]]\nid = \"code\"\nagent = \"claude\"\n{code}\n\
                 [[step]]\nid = \"check\"\nrun = \"make\"\nholdout_dir = \"h\"\n{check}\n\
                 [[step]]\nid = \"pr\"\nrun = \"gh\"\n{pr}\n"
            )
        };
        let node = "node = \"gpu\"";
        for (t, id) in [(toml(node, "", ""), "code"), (toml("", node, ""), "check")] {
            assert_eq!(parse(&t, &[]), Err(SpecError::NodeHoldout(id.into())));
        }
        assert!(parse(&toml("", "", node), &[]).is_ok());
    }

    #[test]
    fn headless_is_for_claude_agent_steps_only() {
        use super::{parse, Role, SpecError};
        let roles = vec![
            Role {
                id: "r1".into(),
                name: "coder".into(),
                agent: "claude".into(),
                ..Default::default()
            },
            Role {
                id: "r2".into(),
                name: "oc".into(),
                agent: "opencode".into(),
                ..Default::default()
            },
        ];
        let one =
            |step: &str| format!("name = \"p\"\n[[step]]\nid = \"s\"\n{step}\nheadless = true\n");
        let bare = |step: &str| format!("name = \"p\"\n[[step]]\nid = \"s\"\n{step}\n");
        let off =
            |step: &str| format!("name = \"p\"\n[[step]]\nid = \"s\"\n{step}\nheadless = false\n");

        let ok = parse(&one("agent = \"claude\""), &roles).expect("inline claude");
        assert!(ok.steps[0].headless);
        let ok_agy = parse(&one("agent = \"agy\""), &roles).expect("inline agy");
        assert!(ok_agy.steps[0].headless);
        let ok_codex = parse(&one("agent = \"codex\""), &roles).expect("inline codex");
        assert!(ok_codex.steps[0].headless);
        assert!(
            parse(&one("role = \"coder\""), &roles).is_ok(),
            "a claude role"
        );

        // Headless defaults to true for headless-capable agents and roles.
        assert!(parse(&bare("agent = \"claude\""), &roles).unwrap().steps[0].headless);
        assert!(parse(&bare("agent = \"agy\""), &roles).unwrap().steps[0].headless);
        assert!(parse(&bare("agent = \"codex\""), &roles).unwrap().steps[0].headless);
        assert!(parse(&bare("role = \"coder\""), &roles).unwrap().steps[0].headless);

        // Explicit headless = false opts out.
        assert!(!parse(&off("agent = \"claude\""), &roles).unwrap().steps[0].headless);
        assert!(!parse(&off("agent = \"agy\""), &roles).unwrap().steps[0].headless);
        assert!(!parse(&off("agent = \"codex\""), &roles).unwrap().steps[0].headless);
        assert!(!parse(&off("role = \"coder\""), &roles).unwrap().steps[0].headless);

        // Non-headless agents, run, and gate default to false and reject headless = true.
        for bad in [
            "agent = \"opencode\"",
            "role = \"oc\"",
            "run = \"make\"",
            "gate = \"ok?\"",
        ] {
            assert!(
                !parse(&bare(bad), &roles).unwrap().steps[0].headless,
                "default false: {bad}"
            );
            assert_eq!(
                parse(&one(bad), &roles),
                Err(SpecError::HeadlessNotClaude("s".into())),
                "{bad}"
            );
        }
    }

    #[test]
    fn wave3b_knobs_validation_and_v1_compat() {
        use super::*;
        // Legacy v1 TOML still parses with all Wave 3B fields defaulted.
        let legacy = r#"
name = "legacy"
[[step]]
id = "impl"
agent = "claude"
"#;
        let p = parse(legacy, &[]).unwrap();
        assert_eq!(p.max_concurrent_agents, None);
        assert_eq!(p.steps[0].model_intent, None);
        assert_eq!(p.steps[0].effort, None);
        assert_eq!(p.steps[0].fallback_agent, None);
        assert_eq!(p.steps[0].fallback_model, None);
        assert_eq!(p.steps[0].context, None);
        assert_eq!(p.steps[0].handoff_max_bytes, None);
        assert!(p.steps[0].required_mcp_transports.is_empty());

        // Full Wave 3B knobs parse cleanly.
        let full = r#"
name = "full"
max_concurrent_agents = 2
[[step]]
id = "plan"
agent = "claude"
model_intent = "balanced"
effort = "high"
fallback_agent = "codex"
fallback_model = "gpt-5"
required_mcp_transports = ["stdio", "http"]

[[step]]
id = "impl"
agent = "codex"
context = "handoff:plan"
handoff_max_bytes = 4096
"#;
        let p = parse(full, &[]).unwrap();
        assert_eq!(p.max_concurrent_agents, Some(2));
        assert_eq!(p.steps[0].model_intent, Some(ModelIntent::Balanced));
        assert_eq!(p.steps[0].effort, Some(EffortTier::High));
        assert_eq!(p.steps[0].fallback_agent.as_deref(), Some("codex"));
        assert_eq!(p.steps[0].fallback_model.as_deref(), Some("gpt-5"));
        assert_eq!(
            p.steps[0].required_mcp_transports,
            vec!["stdio".to_string(), "http".to_string()]
        );
        assert_eq!(p.steps[1].context.as_deref(), Some("handoff:plan"));
        assert_eq!(p.steps[1].handoff_max_bytes, Some(4096));

        // Reject invalid values.
        assert!(matches!(
            parse(
                "name=\"x\"\nmax_concurrent_agents=0\n[[step]]\nid=\"a\"\nrun=\"true\"\n",
                &[]
            ),
            Err(SpecError::BadMaxConcurrentAgents(_))
        ));
        assert!(matches!(
            parse("name=\"x\"\n[[step]]\nid=\"a\"\nagent=\"claude\"\nrequired_mcp_transports=[\"ws\"]\n", &[]),
            Err(SpecError::BadMcpTransport { .. })
        ));
        assert!(matches!(
            parse("name=\"x\"\n[[step]]\nid=\"a\"\nrun=\"true\"\nrequired_mcp_transports=[\"stdio\"]\n", &[]),
            Err(SpecError::McpNotAgent(_))
        ));
        assert!(matches!(
            parse(
                "name=\"x\"\n[[step]]\nid=\"a\"\nagent=\"claude\"\ncontext=\"handoff:missing\"\n",
                &[]
            ),
            Err(SpecError::BadContext { .. })
        ));
        assert!(matches!(
            parse("name=\"x\"\n[[step]]\nid=\"a\"\nagent=\"claude\"\ncontext=\"handoff:b\"\n[[step]]\nid=\"b\"\nagent=\"codex\"\n", &[]),
            Err(SpecError::BadContext { .. })
        ));
        assert!(matches!(
            parse(
                "name=\"x\"\n[[step]]\nid=\"a\"\nagent=\"claude\"\ncontext=\"raw\"\n",
                &[]
            ),
            Err(SpecError::BadContext { .. })
        ));
        assert!(matches!(
            parse(
                "name=\"x\"\n[[step]]\nid=\"a\"\nrun=\"true\"\ncontext=\"handoff:a\"\n",
                &[]
            ),
            Err(SpecError::ContextNotAgent(_))
        ));
        assert!(matches!(
            parse(
                "name=\"x\"\n[[step]]\nid=\"a\"\nagent=\"claude\"\nhandoff_max_bytes=0\n",
                &[]
            ),
            Err(SpecError::BadHandoffMaxBytes { .. })
        ));
        assert!(matches!(
            parse(
                "name=\"x\"\n[[step]]\nid=\"a\"\nrun=\"true\"\nmodel_intent=\"fast\"\n",
                &[]
            ),
            Err(SpecError::ModelIntentNotAgent(_))
        ));
        assert!(matches!(
            parse(
                "name=\"x\"\n[[step]]\nid=\"a\"\nrun=\"true\"\neffort=\"low\"\n",
                &[]
            ),
            Err(SpecError::EffortNotAgent(_))
        ));
        assert!(matches!(
            parse(
                "name=\"x\"\n[[step]]\nid=\"a\"\nrun=\"true\"\nfallback_agent=\"codex\"\n",
                &[]
            ),
            Err(SpecError::FallbackNotAgent(_))
        ));
    }

    #[test]
    fn load_node_config_supports_top_level_pipeline_section_and_rejects_zero() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("pa-node-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(load_node_config(&dir).max_concurrent_agents, None);

        let cfg = dir.join("config.toml");
        std::fs::write(&cfg, "max_concurrent_agents = 3\n").unwrap();
        assert_eq!(load_node_config(&dir).max_concurrent_agents, Some(3));

        std::fs::write(&cfg, "[pipeline]\nmax_concurrent_agents = 2\n").unwrap();
        assert_eq!(load_node_config(&dir).max_concurrent_agents, Some(2));

        std::fs::write(&cfg, "[pipeline]\nmax_concurrent_agents = 0\n").unwrap();
        assert_eq!(load_node_config(&dir).max_concurrent_agents, None);

        std::fs::write(&cfg, "not valid = [toml").unwrap();
        assert_eq!(load_node_config(&dir).max_concurrent_agents, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_step_intent_maps_intents_and_preserves_explicit_flags() {
        use super::*;
        let mut prof = Profile::builtin("claude").unwrap();
        let mut acp = crate::acp::AcpProfileCfg::default();
        acp.intents
            .models
            .insert("deep".into(), "vendor-deep".into());
        acp.intents.efforts.insert("high".into(), "xhigh".into());
        prof.acp = Some(acp);

        let p = parse(
            "name=\"x\"\n[[step]]\nid=\"s\"\nagent=\"claude\"\nmodel_intent=\"deep\"\neffort=\"high\"\n",
            &[],
        )
        .unwrap();
        assert_eq!(
            resolve_step_intent(&prof, &p.steps[0], &[]),
            (Some("vendor-deep".into()), Some("xhigh".into()))
        );
        // Explicit flags win and are not overridden.
        assert_eq!(
            resolve_step_intent(
                &prof,
                &p.steps[0],
                &["--model".into(), "explicit".into(), "--effort=low".into()]
            ),
            (None, None)
        );
        assert_eq!(
            resolve_step_intent(
                &prof,
                &p.steps[0],
                &["-c".into(), "model_reasoning_effort=medium".into()]
            ),
            (Some("vendor-deep".into()), None)
        );
        // Unmapped intent returns None model, canonical effort fallback.
        let p2 = parse(
            "name=\"x\"\n[[step]]\nid=\"s\"\nagent=\"claude\"\nmodel_intent=\"fast\"\neffort=\"low\"\n",
            &[],
        )
        .unwrap();
        assert_eq!(
            resolve_step_intent(&prof, &p2.steps[0], &[]),
            (None, Some("low".into()))
        );
    }

    #[test]
    fn parse_with_profiles_marks_custom_acp_headless_and_keeps_opencode_false() {
        use super::*;
        let custom = Profile {
            name: "my-acp".into(),
            family: Some(crate::agent::AgentKind::Acp),
            launch: "my-acp".into(),
            ..Default::default()
        };
        let p = parse_with_profiles(
            "name=\"x\"\n[[step]]\nid=\"a\"\nagent=\"my-acp\"\n[[step]]\nid=\"b\"\nagent=\"opencode\"\n",
            &[],
            std::slice::from_ref(&custom),
        )
        .unwrap();
        assert!(
            p.steps[0].headless,
            "custom family=acp must default headless"
        );
        assert!(!p.steps[1].headless, "opencode must remain non-headless");

        // `context = "handoff:<target>"` rejects Gate and same-parallel-group targets.
        assert!(matches!(
            parse(
                "name=\"x\"\n[[step]]\nid=\"g\"\ngate=\"ok?\"\n[[step]]\nid=\"a\"\nagent=\"claude\"\ncontext=\"handoff:g\"\n",
                &[],
            ),
            Err(SpecError::BadContext { .. })
        ));
        assert!(matches!(
            parse(
                "name=\"x\"\n[[step]]\nid=\"a\"\nagent=\"claude\"\nparallel=\"p\"\n[[step]]\nid=\"b\"\nagent=\"codex\"\nparallel=\"p\"\ncontext=\"handoff:a\"\n",
                &[],
            ),
            Err(SpecError::BadContext { .. })
        ));

        // `list_with_profiles` accepts custom family=acp with explicit `headless = true`.
        let dir = std::env::temp_dir().join(format!("pa-list-prof-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".protoagent/pipelines")).unwrap();
        std::fs::write(
            dir.join(".protoagent/pipelines/acp.toml"),
            "name=\"acp\"\n[[step]]\nid=\"a\"\nagent=\"my-acp\"\nheadless=true\n",
        )
        .unwrap();
        let listed = list_with_profiles(&dir, &[], &[custom]);
        assert_eq!(listed.len(), 1);
        assert!(listed[0].1.is_ok(), "{:?}", listed[0].1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
