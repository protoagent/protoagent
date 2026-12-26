//! Project agent configuration discovery, entity cross-reference resolution, and `.env.proto`
//! integration secret status. Runs synchronously on the node that holds the project so local and
//! remote clients see the same structured view without ever receiving secret values over the wire.

mod cache;
mod edit;
mod scan;
#[cfg(test)]
mod tests;

pub use edit::{scan_integrations, set_project_secret};
pub use scan::{
    probe_installed_clients, probe_installed_clients_in, resolve_pipeline_refs, resolve_role_refs,
    scan, scan_node_config, scan_with_home,
};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum directory depth walked inside a skill bundle (relative to the skill root).
pub(super) const MAX_SKILL_DEPTH: usize = 4;
/// Maximum number of files recorded per skill bundle.
pub(super) const MAX_SKILL_FILES: usize = 64;
/// Maximum directory depth walked under `.claude/rules/`.
pub(super) const MAX_RULES_DEPTH: usize = 2;
/// Maximum length (chars) of an instruction file's summary line.
pub(super) const MAX_SUMMARY_CHARS: usize = 140;
/// Maximum accepted secret key length in `.env.proto`.
pub(super) const MAX_SECRET_KEY_LEN: usize = 128;

/// Directory names skipped during recursive bundle and rule scans.
pub(super) const SKIP_DIRS: &[&str] = &[".git", "__pycache__", "node_modules", "target", ".venv"];

/// CLI slash commands that should not be treated as missing project skills/commands.
const BUILTIN_SLASH_COMMANDS: &[&str] = &[
    "/loop",
    "/clear",
    "/compact",
    "/help",
    "/model",
    "/resume",
    "/exit",
    "/status",
    "/cost",
    "/login",
    "/logout",
    "/config",
    "/init",
    "/review",
    "/bug",
    "/memory",
    "/permissions",
    "/mcp",
    "/doctor",
    "/vim",
    "/terminal-setup",
    "/fast",
];

/// Where a discovered configuration entry lives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigScope {
    #[default]
    Project,
    User,
}

/// Role of a file inside a multi-file skill bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillFileKind {
    Entry,
    Script,
    Reference,
    Asset,
}

/// One file inside a skill bundle directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillFile {
    pub rel_path: String,
    pub abs_path: String,
    pub size: u64,
    pub kind: SkillFileKind,
}

/// An instruction or rule Markdown file (`CLAUDE.md`, `AGENTS.md`, `.claude/rules/*.md`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionEntry {
    pub name: String,
    pub path: String,
    pub rel_path: String,
    pub scope: ConfigScope,
    pub client: String,
    pub lines: usize,
    pub size: u64,
    pub summary: String,
}

/// Kind of reusable prompt entity under client config folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillKind {
    Skill,
    Command,
    Agent,
}

/// A discovered skill bundle, slash command, or custom subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    pub kind: SkillKind,
    pub scope: ConfigScope,
    pub client: String,
    pub dir_path: String,
    pub entry_path: String,
    pub rel_path: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub files: Vec<SkillFile>,
    #[serde(default)]
    pub used_by: Vec<String>,
}

/// A discovered hook rule from Claude settings, `.protoagent/hooks/*.json`, or Codex `notify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookEntry {
    pub id: String,
    pub event: String,
    #[serde(default)]
    pub matcher: String,
    pub command: String,
    pub source_path: String,
    pub rel_path: String,
    #[serde(default)]
    pub script_path: Option<String>,
    pub scope: ConfigScope,
    pub client: String,
    #[serde(default)]
    pub used_by: Vec<String>,
}

/// Kind of client configuration, MCP manifest, or protoagent agent profile file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientConfigKind {
    Settings,
    Mcp,
    Profile,
}

/// Structural metadata for a client settings file, MCP config, or profile TOML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientConfigEntry {
    pub name: String,
    pub kind: ClientConfigKind,
    pub path: String,
    pub rel_path: String,
    pub scope: ConfigScope,
    pub client: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub servers: Vec<String>,
}

/// Presence status of a single secret key in `<project>/.env.proto` (never carries its value).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretKeyStatus {
    pub key: String,
    pub label: String,
    pub configured: bool,
    pub required: bool,
}

/// Presence status of an integration descriptor or grouped custom `.env.proto` keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationStatus {
    pub id: String,
    pub name: String,
    pub description: String,
    pub configured: bool,
    #[serde(default)]
    pub keys: Vec<SecretKeyStatus>,
    #[serde(default)]
    pub builtin: bool,
}

/// Category of an entity reference parsed from a role or pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityRefKind {
    Skill,
    Command,
    Agent,
    Hook,
    Role,
    Model,
    Effort,
    Worktree,
    Broken,
}

/// One resolved (or broken) entity cross-link attached to a role or pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityRef {
    pub kind: EntityRefKind,
    pub label: String,
    #[serde(default)]
    pub target_path: Option<String>,
    #[serde(default)]
    pub broken: bool,
}

/// Structured agent configuration snapshot attached to `ProjectSnapshot`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConfig {
    #[serde(default)]
    pub instructions: Vec<InstructionEntry>,
    #[serde(default)]
    pub skills: Vec<SkillEntry>,
    #[serde(default)]
    pub hooks: Vec<HookEntry>,
    #[serde(default)]
    pub client_configs: Vec<ClientConfigEntry>,
    #[serde(default)]
    pub integrations: Vec<IntegrationStatus>,
    #[serde(default)]
    pub role_refs: BTreeMap<String, Vec<EntityRef>>,
    #[serde(default)]
    pub pipeline_refs: BTreeMap<String, Vec<EntityRef>>,
}

/// Result of probing a single CLI agent binary on the node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientBinaryProbe {
    pub id: String,
    pub installed: bool,
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

/// Installed CLI agent client summary shown in the Node `Agents` sidebar and header card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledClient {
    pub id: String,
    pub label: String,
    pub short_label: String,
    pub installed: bool,
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub config_path: Option<String>,
    pub config_rel_path: String,
    pub config_exists: bool,
    #[serde(default)]
    pub instruction_count: usize,
    #[serde(default)]
    pub skill_count: usize,
    #[serde(default)]
    pub hook_count: usize,
    #[serde(default)]
    pub settings_count: usize,
}

impl InstalledClient {
    /// Total number of user-level configuration items belonging to this client.
    pub fn total_items(&self) -> usize {
        self.instruction_count + self.skill_count + self.hook_count + self.settings_count
    }
}

/// Node-level snapshot of installed CLI clients and user (`~`) agent configurations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeAgentConfig {
    pub home: String,
    #[serde(default)]
    pub clients: Vec<InstalledClient>,
    #[serde(default)]
    pub instructions: Vec<InstructionEntry>,
    #[serde(default)]
    pub skills: Vec<SkillEntry>,
    #[serde(default)]
    pub hooks: Vec<HookEntry>,
    #[serde(default)]
    pub client_configs: Vec<ClientConfigEntry>,
}

impl NodeAgentConfig {
    /// Total number of user-level configuration items across all clients on the node.
    pub fn total_config_items(&self) -> usize {
        self.instructions.len() + self.skills.len() + self.hooks.len() + self.client_configs.len()
    }
}
