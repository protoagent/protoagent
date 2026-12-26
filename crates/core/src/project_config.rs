//! Project agent configuration discovery, entity cross-reference resolution, and `.env.proto`
//! integration secret status. Runs synchronously on the node that holds the project so local and
//! remote clients see the same structured view without ever receiving secret values over the wire.

use crate::pipeline::{Pipeline, StepKind};
use crate::roles::Role;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Maximum directory depth walked inside a skill bundle (relative to the skill root).
const MAX_SKILL_DEPTH: usize = 4;
/// Maximum number of files recorded per skill bundle.
const MAX_SKILL_FILES: usize = 64;
/// Maximum directory depth walked under `.claude/rules/`.
const MAX_RULES_DEPTH: usize = 2;
/// Maximum length (chars) of an instruction file's summary line.
const MAX_SUMMARY_CHARS: usize = 140;
/// Maximum accepted secret key length in `.env.proto`.
const MAX_SECRET_KEY_LEN: usize = 128;
/// TTL for cached user-home (`~`) skill and hook scans during `ProjectSnapshot` refreshes.
const USER_CACHE_TTL: Duration = Duration::from_secs(5);
/// Maximum number of distinct `user_home` entries retained in each user-home scan cache.
const USER_CACHE_MAX: usize = 16;

/// Directories relative to `user_home` whose metadata invalidates cached user skills/commands/agents.
const USER_SKILL_DIRS: [&str; 6] = [
    ".claude/skills",
    ".claude/commands",
    ".claude/agents",
    ".gemini/antigravity-cli/skills",
    ".gemini/antigravity-cli/builtin/skills",
    ".codex/skills",
];

/// Files relative to `user_home` whose metadata invalidates cached user hooks.
const USER_HOOK_FILES: [&str; 3] = [
    ".claude/settings.json",
    ".gemini/antigravity-cli/settings.json",
    ".codex/config.toml",
];

type PathSig = Option<(SystemTime, u64)>;

struct UserCacheEntry<const N: usize, T> {
    sigs: [PathSig; N],
    cached_at: Instant,
    value: T,
}

struct UserScanCache<const N: usize, T> {
    inner: Mutex<Option<BTreeMap<PathBuf, UserCacheEntry<N, T>>>>,
}

impl<const N: usize, T: Clone> UserScanCache<N, T> {
    const fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    fn get_or_scan(
        &self,
        home: &Path,
        rels: &[&str; N],
        ttl: Duration,
        max_entries: usize,
        scan: impl FnOnce(&Path) -> T,
    ) -> T {
        let sigs = path_sigs(home, rels);
        let now = Instant::now();
        {
            let guard = self.inner.lock().unwrap();
            if let Some(map) = guard.as_ref() {
                if let Some(entry) = map.get(home) {
                    if entry.sigs == sigs && now.saturating_duration_since(entry.cached_at) < ttl {
                        return entry.value.clone();
                    }
                }
            }
        }
        // Release the cache mutex before walking the filesystem.
        let value = scan(home);
        let inserted_at = Instant::now();
        let mut guard = self.inner.lock().unwrap();
        let map = guard.get_or_insert_with(BTreeMap::new);
        map.retain(|_, entry| inserted_at.saturating_duration_since(entry.cached_at) < ttl);
        if max_entries == 0 {
            return value;
        }
        while map.len() >= max_entries && !map.contains_key(home) {
            let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.cached_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest_key);
        }
        map.insert(
            home.to_path_buf(),
            UserCacheEntry {
                sigs,
                cached_at: inserted_at,
                value: value.clone(),
            },
        );
        value
    }
}

fn path_sigs<const N: usize>(home: &Path, rels: &[&str; N]) -> [PathSig; N] {
    std::array::from_fn(|i| {
        let meta = std::fs::metadata(home.join(rels[i])).ok()?;
        let modified = meta.modified().ok()?;
        Some((modified, meta.len()))
    })
}

fn cached_user_skills(home: &Path) -> Vec<SkillEntry> {
    static CACHE: UserScanCache<{ USER_SKILL_DIRS.len() }, Vec<SkillEntry>> = UserScanCache::new();
    CACHE.get_or_scan(
        home,
        &USER_SKILL_DIRS,
        USER_CACHE_TTL,
        USER_CACHE_MAX,
        |home| {
            let mut seen = BTreeMap::new();
            scan_user_skills(home, &mut seen);
            seen.into_values().collect()
        },
    )
}

fn cached_user_hooks(home: &Path) -> Vec<HookEntry> {
    static CACHE: UserScanCache<{ USER_HOOK_FILES.len() }, Vec<HookEntry>> = UserScanCache::new();
    CACHE.get_or_scan(
        home,
        &USER_HOOK_FILES,
        USER_CACHE_TTL,
        USER_CACHE_MAX,
        |home| {
            let mut out = Vec::new();
            scan_user_hooks(home, &mut out);
            out
        },
    )
}

/// Directory names skipped during recursive bundle and rule scans.
const SKIP_DIRS: &[&str] = &[".git", "__pycache__", "node_modules", "target", ".venv"];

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

/// Serializes read-modify-write updates to `.env.proto`.
static ENV_WRITE: Mutex<()> = Mutex::new(());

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

struct NodeClientSpec {
    id: &'static str,
    label: &'static str,
    short_label: &'static str,
    bin: &'static str,
    config_rel: &'static str,
}

const NODE_CLIENT_SPECS: &[NodeClientSpec] = &[
    NodeClientSpec {
        id: "claude",
        label: "Claude Code",
        short_label: "Claude Code",
        bin: "claude",
        config_rel: ".claude/settings.json",
    },
    NodeClientSpec {
        id: "agy",
        label: "Antigravity CLI",
        short_label: "Antigravity",
        bin: "agy",
        config_rel: ".gemini/antigravity-cli/settings.json",
    },
    NodeClientSpec {
        id: "codex",
        label: "OpenAI Codex CLI",
        short_label: "Codex",
        bin: "codex",
        config_rel: ".codex/config.toml",
    },
    NodeClientSpec {
        id: "opencode",
        label: "OpenCode TUI",
        short_label: "OpenCode",
        bin: "opencode",
        config_rel: ".config/opencode/opencode.json",
    },
    NodeClientSpec {
        id: "shell",
        label: "Login shell",
        short_label: "Shell",
        bin: "sh",
        config_rel: "$SHELL",
    },
];

/// Probes built-in CLI agent binaries in the current process `PATH` (and `$SHELL`).
pub fn probe_installed_clients() -> Vec<ClientBinaryProbe> {
    probe_installed_clients_in(
        std::env::var_os("PATH").as_deref(),
        std::env::var("SHELL").ok().as_deref(),
    )
}

/// Deterministic variant of [`probe_installed_clients`] taking explicit `PATH` and `SHELL` values.
pub fn probe_installed_clients_in(
    path_env: Option<&std::ffi::OsStr>,
    shell_env: Option<&str>,
) -> Vec<ClientBinaryProbe> {
    let timeout = std::time::Duration::from_millis(1500);
    NODE_CLIENT_SPECS
        .iter()
        .map(|spec| {
            let bin_name = if spec.id == "shell" {
                shell_env.filter(|s| !s.is_empty()).unwrap_or("/bin/sh")
            } else {
                spec.bin
            };
            let found = protoagent_sys::find_in_path_in(bin_name, path_env);
            let Some(bin_path) = found else {
                return ClientBinaryProbe {
                    id: spec.id.into(),
                    installed: false,
                    binary_path: None,
                    version: None,
                };
            };
            let version = probe_binary_version(&bin_path, spec.id, timeout);
            ClientBinaryProbe {
                id: spec.id.into(),
                installed: true,
                binary_path: Some(bin_path.to_string_lossy().into_owned()),
                version,
            }
        })
        .collect()
}

fn probe_binary_version(
    bin: &Path,
    client_id: &str,
    timeout: std::time::Duration,
) -> Option<String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("--version");
    let out = protoagent_sys::output_timeout(&mut cmd, timeout)
        .ok()
        .flatten()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    if !out.status.success() && line.len() > 40 {
        return None;
    }
    Some(clean_version_line(client_id, bin, line))
}

fn clean_version_line(client_id: &str, bin: &Path, raw: &str) -> String {
    let trimmed = raw.trim();
    let cleaned = if client_id == "shell" {
        let name = bin.file_name().and_then(|n| n.to_str()).unwrap_or("sh");
        if let Some((_, ver)) = trimmed.split_once("version ") {
            let short = ver.split([' ', '(', '-']).next().unwrap_or(ver).trim();
            format!("{name} {short}")
        } else {
            trimmed.to_string()
        }
    } else if let Some((first, _)) = trimmed.split_once(" (") {
        first.trim().to_string()
    } else {
        trimmed.to_string()
    };
    let mut s = cleaned;
    if s.chars().count() > 32 {
        s = s.chars().take(31).collect::<String>() + "…";
    }
    s
}

/// Scans user-level (`~`) agent configurations on a node and merges them with binary probes.
pub fn scan_node_config(user_home: &Path, probes: &[ClientBinaryProbe]) -> NodeAgentConfig {
    let mut instructions = Vec::new();
    scan_user_instructions(user_home, &mut instructions);
    instructions.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let mut skills_seen = BTreeMap::new();
    scan_user_skills(user_home, &mut skills_seen);
    let skills: Vec<SkillEntry> = skills_seen.into_values().collect();

    let mut hooks = Vec::new();
    scan_user_hooks(user_home, &mut hooks);
    hooks.sort_by(|a, b| {
        a.event
            .cmp(&b.event)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut client_configs = Vec::new();
    scan_user_client_configs(user_home, &mut client_configs);
    client_configs.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let clients = NODE_CLIENT_SPECS
        .iter()
        .map(|spec| {
            let probe = probes.iter().find(|p| p.id == spec.id);
            let (config_path, config_rel_path, config_exists) = if spec.id == "shell" {
                let shell = probe
                    .and_then(|p| p.binary_path.as_deref())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let exists = shell.is_some();
                (shell, "$SHELL".to_string(), exists)
            } else {
                let abs = user_home.join(spec.config_rel);
                let exists = abs.is_file();
                (
                    exists.then(|| abs.to_string_lossy().into_owned()),
                    format!("~/{}", spec.config_rel),
                    exists,
                )
            };
            InstalledClient {
                id: spec.id.into(),
                label: spec.label.into(),
                short_label: spec.short_label.into(),
                installed: probe.is_some_and(|p| p.installed),
                binary_path: probe.and_then(|p| p.binary_path.clone()),
                version: probe.and_then(|p| p.version.clone()),
                config_path,
                config_rel_path,
                config_exists,
                instruction_count: instructions.iter().filter(|i| i.client == spec.id).count(),
                skill_count: skills.iter().filter(|s| s.client == spec.id).count(),
                hook_count: hooks.iter().filter(|h| h.client == spec.id).count(),
                settings_count: client_configs
                    .iter()
                    .filter(|c| c.client == spec.id)
                    .count(),
            }
        })
        .collect();

    NodeAgentConfig {
        home: user_home.to_string_lossy().into_owned(),
        clients,
        instructions,
        skills,
        hooks,
        client_configs,
    }
}

struct BuiltinIntegration {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    keys: &'static [(&'static str, &'static str, bool)],
}

const BUILTIN_INTEGRATIONS: &[BuiltinIntegration] = &[BuiltinIntegration {
    id: "linear",
    name: "Linear",
    description: "Issue status cards and links in the session inspector",
    keys: &[(crate::linear::KEY_VAR, "API key", true)],
}];

/// Scans all 5 config categories for `project_dir` (and the process `HOME` if present), then
/// resolves role/pipeline cross-references and reverse `used_by` links.
pub fn scan(
    project_dir: &Path,
    roles: &[Role],
    pipelines: &[(String, std::result::Result<Pipeline, String>)],
) -> ProjectConfig {
    let user_home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    scan_with_home(project_dir, user_home.as_deref(), roles, pipelines)
}

/// Deterministic variant of [`scan`] taking an explicit `user_home` (useful in tests).
pub fn scan_with_home(
    project_dir: &Path,
    user_home: Option<&Path>,
    roles: &[Role],
    pipelines: &[(String, std::result::Result<Pipeline, String>)],
) -> ProjectConfig {
    // Skip user-home (~) scans for instructions and client configs because they are not used
    // in role/pipeline cross-linking below and all `ConfigScope::User` entries are filtered out.
    let instructions = scan_instructions(project_dir, None);
    let mut skills = scan_skills(project_dir, user_home);
    let mut hooks = scan_hooks(project_dir, user_home);
    let client_configs = scan_client_configs(project_dir, None);
    let integrations = scan_integrations(project_dir);

    let mut role_refs: BTreeMap<String, Vec<EntityRef>> = BTreeMap::new();
    let mut pipeline_refs: BTreeMap<String, Vec<EntityRef>> = BTreeMap::new();

    for role in roles {
        let refs = resolve_role_refs(role, &skills, &hooks, project_dir);
        record_used_by(&role.name, &refs, &mut skills, &mut hooks);
        role_refs.insert(role.id.clone(), refs);
    }

    for (stem, res) in pipelines {
        if let Ok(pipeline) = res {
            let refs = resolve_pipeline_refs(pipeline, roles, &skills, &hooks, project_dir);
            let owner = format!("pipeline: {}", pipeline.name);
            record_used_by(&owner, &refs, &mut skills, &mut hooks);
            pipeline_refs.insert(stem.clone(), refs);
        }
    }

    for s in &mut skills {
        s.used_by.sort();
        s.used_by.dedup();
    }
    for h in &mut hooks {
        h.used_by.sort();
        h.used_by.dedup();
    }

    // Keep ProjectConfig strictly project-scoped; user (~) configs live on the Node screen.
    // Role/pipeline cross-links above still see user skills/hooks so global refs never break.
    ProjectConfig {
        instructions: instructions
            .into_iter()
            .filter(|e| e.scope == ConfigScope::Project)
            .collect(),
        skills: skills
            .into_iter()
            .filter(|e| e.scope == ConfigScope::Project)
            .collect(),
        hooks: hooks
            .into_iter()
            .filter(|e| e.scope == ConfigScope::Project)
            .collect(),
        client_configs: client_configs
            .into_iter()
            .filter(|e| e.scope == ConfigScope::Project)
            .collect(),
        integrations,
        role_refs,
        pipeline_refs,
    }
}

/// Reads `<workdir>/.env.proto` and returns integration statuses containing only key names and
/// `configured: bool` flags (never secret values).
pub fn scan_integrations(workdir: &Path) -> Vec<IntegrationStatus> {
    let env_path = workdir.join(crate::linear::ENV_FILE);
    let configured_keys = std::fs::read_to_string(env_path)
        .map(|txt| parse_env_keys(&txt))
        .unwrap_or_default();
    build_integration_statuses(&configured_keys)
}

/// Atomically sets (`Some(val)`) or clears (`None`) a single key in `<workdir>/.env.proto` with
/// mode `0o600`, preserving comments and unrelated keys. Returns the updated integration statuses
/// without ever returning or logging the secret value.
pub fn set_project_secret(
    workdir: &Path,
    key: &str,
    value: Option<&str>,
) -> Result<Vec<IntegrationStatus>> {
    validate_secret_key(key)?;
    if let Some(val) = value {
        if val.is_empty() {
            bail!("secret value cannot be empty; pass null to clear");
        }
        if val.contains(['\n', '\r', '\0']) {
            bail!("secret value cannot contain newlines or NUL bytes");
        }
    }

    let _guard = ENV_WRITE.lock().unwrap();
    let path = workdir.join(crate::linear::ENV_FILE);
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };

    let updated = update_env_text(&existing, key, value);
    write_private_atomic(&path, updated.as_bytes())?;
    Ok(build_integration_statuses(&parse_env_keys(&updated)))
}

/// Resolves skills, commands, agents, hooks, model, effort, and worktree references from a role.
pub fn resolve_role_refs(
    role: &Role,
    skills: &[SkillEntry],
    hooks: &[HookEntry],
    project_dir: &Path,
) -> Vec<EntityRef> {
    let mut out = Vec::new();
    resolve_prompt_and_args(
        &role.prompt,
        &role.args,
        skills,
        hooks,
        project_dir,
        &mut out,
    );
    if role.worktree {
        push_unique_ref(
            &mut out,
            EntityRef {
                kind: EntityRefKind::Worktree,
                label: "worktree".into(),
                target_path: None,
                broken: false,
            },
        );
    }
    out
}

/// Resolves role references, transitive role skill/hook links, and inline agent step references
/// across a pipeline.
pub fn resolve_pipeline_refs(
    pipeline: &Pipeline,
    roles: &[Role],
    skills: &[SkillEntry],
    hooks: &[HookEntry],
    project_dir: &Path,
) -> Vec<EntityRef> {
    let mut out = Vec::new();
    for step in &pipeline.steps {
        match &step.kind {
            StepKind::Role { role: role_key } => {
                if let Some(r) = roles
                    .iter()
                    .find(|r| r.id == *role_key || r.name == *role_key)
                {
                    push_unique_ref(
                        &mut out,
                        EntityRef {
                            kind: EntityRefKind::Role,
                            label: r.name.clone(),
                            target_path: None,
                            broken: false,
                        },
                    );
                    for transitive in resolve_role_refs(r, skills, hooks, project_dir) {
                        if matches!(
                            transitive.kind,
                            EntityRefKind::Skill
                                | EntityRefKind::Command
                                | EntityRefKind::Agent
                                | EntityRefKind::Hook
                                | EntityRefKind::Broken
                        ) {
                            push_unique_ref(&mut out, transitive);
                        }
                    }
                } else {
                    push_unique_ref(
                        &mut out,
                        EntityRef {
                            kind: EntityRefKind::Broken,
                            label: format!("role: {role_key} · missing"),
                            target_path: None,
                            broken: true,
                        },
                    );
                }
            }
            StepKind::Agent { prompt, args, .. } => {
                resolve_prompt_and_args(prompt, args, skills, hooks, project_dir, &mut out);
            }
            StepKind::Run { .. } | StepKind::Gate { .. } => {}
        }
    }
    out
}

fn resolve_prompt_and_args(
    prompt: &str,
    args: &[String],
    skills: &[SkillEntry],
    hooks: &[HookEntry],
    project_dir: &Path,
    out: &mut Vec<EntityRef>,
) {
    for raw in prompt.split_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(c, ',' | ';' | ':' | '(' | ')' | '[' | ']' | '"' | '\'')
        });
        if let Some(name) = tok.strip_prefix('/') {
            if !valid_entity_token(name) {
                continue;
            }
            if BUILTIN_SLASH_COMMANDS.contains(&tok) {
                continue;
            }
            if let Some(found) = find_skill(skills, name, &[SkillKind::Skill, SkillKind::Command]) {
                let kind = match found.kind {
                    SkillKind::Command => EntityRefKind::Command,
                    SkillKind::Skill => EntityRefKind::Skill,
                    SkillKind::Agent => EntityRefKind::Agent,
                };
                push_unique_ref(
                    out,
                    EntityRef {
                        kind,
                        label: tok.to_string(),
                        target_path: Some(found.entry_path.clone()),
                        broken: false,
                    },
                );
            } else {
                push_unique_ref(
                    out,
                    EntityRef {
                        kind: EntityRefKind::Broken,
                        label: format!("{tok} · missing"),
                        target_path: None,
                        broken: true,
                    },
                );
            }
        } else if let Some(name) = tok.strip_prefix('@') {
            if !valid_entity_token(name) {
                continue;
            }
            if let Some(found) = find_skill(skills, name, &[SkillKind::Agent]) {
                push_unique_ref(
                    out,
                    EntityRef {
                        kind: EntityRefKind::Agent,
                        label: tok.to_string(),
                        target_path: Some(found.entry_path.clone()),
                        broken: false,
                    },
                );
            } else {
                push_unique_ref(
                    out,
                    EntityRef {
                        kind: EntityRefKind::Broken,
                        label: format!("{tok} · missing"),
                        target_path: None,
                        broken: true,
                    },
                );
            }
        }
    }

    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--settings" => {
                let Some(raw_path) = it.next() else {
                    continue;
                };
                let resolved = resolve_against(project_dir, raw_path);
                let file_name = Path::new(raw_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(raw_path.as_str());
                let matched_hook = hooks
                    .iter()
                    .find(|h| paths_match(&h.source_path, &resolved));
                if let Some(h) = matched_hook {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Hook,
                            label: format!("hook: {file_name}"),
                            target_path: Some(h.source_path.clone()),
                            broken: false,
                        },
                    );
                } else if resolved.is_file() {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Hook,
                            label: format!("hook: {file_name}"),
                            target_path: Some(resolved.to_string_lossy().into_owned()),
                            broken: false,
                        },
                    );
                } else {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Broken,
                            label: format!("hook: {file_name} · missing"),
                            target_path: None,
                            broken: true,
                        },
                    );
                }
            }
            "--model" => {
                if let Some(m) = it.next() {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Model,
                            label: m.clone(),
                            target_path: None,
                            broken: false,
                        },
                    );
                }
            }
            "--effort" => {
                if let Some(e) = it.next() {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Effort,
                            label: e.clone(),
                            target_path: None,
                            broken: false,
                        },
                    );
                }
            }
            "--agent" => {
                let Some(name) = it.next() else {
                    continue;
                };
                if let Some(found) = find_skill(skills, name, &[SkillKind::Agent]) {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Agent,
                            label: format!("@{name}"),
                            target_path: Some(found.entry_path.clone()),
                            broken: false,
                        },
                    );
                } else {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Broken,
                            label: format!("@{name} · missing"),
                            target_path: None,
                            broken: true,
                        },
                    );
                }
            }
            _ => {}
        }
    }
}

fn valid_entity_token(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && name.bytes().any(|b| b.is_ascii_alphanumeric())
}

fn find_skill<'a>(
    skills: &'a [SkillEntry],
    name: &str,
    kinds: &[SkillKind],
) -> Option<&'a SkillEntry> {
    // Prefer project scope over user scope when both exist.
    skills
        .iter()
        .find(|s| s.name == name && kinds.contains(&s.kind) && s.scope == ConfigScope::Project)
        .or_else(|| {
            skills
                .iter()
                .find(|s| s.name == name && kinds.contains(&s.kind))
        })
}

fn record_used_by(
    owner: &str,
    refs: &[EntityRef],
    skills: &mut [SkillEntry],
    hooks: &mut [HookEntry],
) {
    for r in refs {
        if r.broken {
            continue;
        }
        let Some(target) = r.target_path.as_deref() else {
            continue;
        };
        match r.kind {
            EntityRefKind::Skill | EntityRefKind::Command | EntityRefKind::Agent => {
                for s in skills.iter_mut() {
                    if s.entry_path == target {
                        s.used_by.push(owner.to_string());
                    }
                }
            }
            EntityRefKind::Hook => {
                for h in hooks.iter_mut() {
                    if h.source_path == target {
                        h.used_by.push(owner.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

fn push_unique_ref(out: &mut Vec<EntityRef>, item: EntityRef) {
    if !out.contains(&item) {
        out.push(item);
    }
}

fn resolve_against(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

fn paths_match(a: &str, b: &Path) -> bool {
    let pa = Path::new(a);
    if pa == b {
        return true;
    }
    match (std::fs::canonicalize(pa), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

// ── Instructions & Rules ──

fn scan_instructions(project_dir: &Path, user_home: Option<&Path>) -> Vec<InstructionEntry> {
    let mut out = Vec::new();
    let project_files = [
        ("CLAUDE.md", "claude"),
        ("CLAUDE.local.md", "claude"),
        ("AGENTS.md", "shared"),
        (".gemini/GEMINI.md", "agy"),
    ];
    for (rel, client) in project_files {
        let p = project_dir.join(rel);
        if let Some(entry) = read_instruction(&p, rel, ConfigScope::Project, client) {
            out.push(entry);
        }
    }
    collect_rule_files(
        &project_dir.join(".claude/rules"),
        project_dir,
        ConfigScope::Project,
        "claude",
        false,
        0,
        &mut out,
    );

    if let Some(home) = user_home {
        scan_user_instructions(home, &mut out);
    }

    out.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    out
}

fn scan_user_instructions(home: &Path, out: &mut Vec<InstructionEntry>) {
    let user_files = [
        (".claude/CLAUDE.md", "claude"),
        (".codex/AGENTS.md", "codex"),
        (".gemini/GEMINI.md", "agy"),
    ];
    for (rel, client) in user_files {
        let p = home.join(rel);
        let shown = format!("~/{rel}");
        if let Some(entry) = read_instruction(&p, &shown, ConfigScope::User, client) {
            out.push(entry);
        }
    }
    collect_rule_files(
        &home.join(".claude/rules"),
        home,
        ConfigScope::User,
        "claude",
        true,
        0,
        out,
    );
}

fn collect_rule_files(
    dir: &Path,
    root: &Path,
    scope: ConfigScope,
    client: &str,
    tilde_prefix: bool,
    depth: usize,
    out: &mut Vec<InstructionEntry>,
) {
    if depth > MAX_RULES_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let name = e.file_name();
        let name_s = name.to_string_lossy();
        if p.is_dir() {
            if !SKIP_DIRS.contains(&name_s.as_ref()) {
                collect_rule_files(&p, root, scope, client, tilde_prefix, depth + 1, out);
            }
        } else if p.extension().and_then(|x| x.to_str()) == Some("md") && p.is_file() {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let shown = if tilde_prefix {
                format!("~/{rel}")
            } else {
                rel
            };
            if let Some(entry) = read_instruction(&p, &shown, scope, client) {
                out.push(entry);
            }
        }
    }
}

fn read_instruction(
    path: &Path,
    rel_path: &str,
    scope: ConfigScope,
    client: &str,
) -> Option<InstructionEntry> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let lines = raw.lines().count();
    let summary = first_summary_line(&raw);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path)
        .to_string();
    Some(InstructionEntry {
        name,
        path: path.to_string_lossy().into_owned(),
        rel_path: rel_path.to_string(),
        scope,
        client: client.to_string(),
        lines,
        size: meta.len(),
        summary,
    })
}

fn first_summary_line(raw: &str) -> String {
    let mut lines = raw.lines();
    let first = lines.next().map(str::trim);
    let body_lines: Vec<&str> = if first == Some("---") {
        let mut skipped = Vec::new();
        let mut past = false;
        for l in lines {
            if !past {
                if l.trim() == "---" {
                    past = true;
                }
                continue;
            }
            skipped.push(l);
        }
        skipped
    } else {
        raw.lines().collect()
    };
    for line in body_lines {
        let t = line.trim().trim_start_matches('#').trim();
        if !t.is_empty() && !t.starts_with("<!--") {
            return truncate_chars(t, MAX_SUMMARY_CHARS);
        }
    }
    String::new()
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{}…", collected.trim_end())
    } else {
        collected
    }
}

// ── Skills, Commands & Subagents ──

fn scan_skills(project_dir: &Path, user_home: Option<&Path>) -> Vec<SkillEntry> {
    let mut seen: BTreeMap<(ConfigScope, SkillKind, String), SkillEntry> = BTreeMap::new();

    let project_roots = [
        (project_dir.join(".claude"), "claude", false),
        (project_dir.join(".agent"), "agy", false),
        (project_dir.join(".agents"), "shared", false),
    ];
    for (base, client, _) in project_roots {
        scan_skill_root(
            &base,
            project_dir,
            ConfigScope::Project,
            client,
            false,
            &mut seen,
        );
    }

    if let Some(home) = user_home {
        for entry in cached_user_skills(home) {
            seen.entry((entry.scope, entry.kind, entry.name.clone()))
                .or_insert(entry);
        }
    }

    seen.into_values().collect()
}

fn scan_user_skills(
    home: &Path,
    seen: &mut BTreeMap<(ConfigScope, SkillKind, String), SkillEntry>,
) {
    scan_skill_root(
        &home.join(".claude"),
        home,
        ConfigScope::User,
        "claude",
        true,
        seen,
    );
    scan_skill_dir(
        &home.join(".gemini/antigravity-cli/skills"),
        home,
        ConfigScope::User,
        "agy",
        true,
        seen,
    );
    scan_skill_dir(
        &home.join(".gemini/antigravity-cli/builtin/skills"),
        home,
        ConfigScope::User,
        "agy",
        true,
        seen,
    );
    scan_skill_dir(
        &home.join(".codex/skills"),
        home,
        ConfigScope::User,
        "codex",
        true,
        seen,
    );
}

fn scan_skill_root(
    base: &Path,
    display_root: &Path,
    scope: ConfigScope,
    client: &str,
    tilde_prefix: bool,
    seen: &mut BTreeMap<(ConfigScope, SkillKind, String), SkillEntry>,
) {
    scan_skill_dir(
        &base.join("skills"),
        display_root,
        scope,
        client,
        tilde_prefix,
        seen,
    );
    scan_md_entries(
        &base.join("commands"),
        SkillKind::Command,
        display_root,
        scope,
        client,
        tilde_prefix,
        seen,
    );
    scan_md_entries(
        &base.join("agents"),
        SkillKind::Agent,
        display_root,
        scope,
        client,
        tilde_prefix,
        seen,
    );
}

fn scan_skill_dir(
    skills_dir: &Path,
    display_root: &Path,
    scope: ConfigScope,
    client: &str,
    tilde_prefix: bool,
    seen: &mut BTreeMap<(ConfigScope, SkillKind, String), SkillEntry>,
) {
    let Ok(rd) = std::fs::read_dir(skills_dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let dir = e.path();
        if !dir.is_dir() {
            continue;
        }
        let entry = dir.join("SKILL.md");
        if !entry.is_file() {
            continue;
        }
        let Some(name) = e.file_name().to_str().map(String::from) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let key = (scope, SkillKind::Skill, name.clone());
        if seen.contains_key(&key) {
            continue;
        }
        let (description, allowed_tools) = read_frontmatter(&entry);
        let mut files = Vec::new();
        walk_skill_files(&dir, &dir, 0, &mut files);
        files.sort_by(|a, b| {
            a.kind
                .cmp(&b.kind)
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        let rel = entry
            .strip_prefix(display_root)
            .unwrap_or(&entry)
            .to_string_lossy()
            .replace('\\', "/");
        let rel_path = if tilde_prefix {
            format!("~/{rel}")
        } else {
            rel
        };
        seen.insert(
            key,
            SkillEntry {
                name,
                kind: SkillKind::Skill,
                scope,
                client: client.to_string(),
                dir_path: dir.to_string_lossy().into_owned(),
                entry_path: entry.to_string_lossy().into_owned(),
                rel_path,
                description,
                allowed_tools,
                files,
                used_by: Vec::new(),
            },
        );
    }
}

fn scan_md_entries(
    dir: &Path,
    kind: SkillKind,
    display_root: &Path,
    scope: ConfigScope,
    client: &str,
    tilde_prefix: bool,
    seen: &mut BTreeMap<(ConfigScope, SkillKind, String), SkillEntry>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("md") || !p.is_file() {
            continue;
        }
        let Some(name) = p.file_stem().and_then(|s| s.to_str()).map(String::from) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let key = (scope, kind, name.clone());
        if seen.contains_key(&key) {
            continue;
        }
        let (description, allowed_tools) = read_frontmatter(&p);
        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let rel = p
            .strip_prefix(display_root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        let rel_path = if tilde_prefix {
            format!("~/{rel}")
        } else {
            rel
        };
        let file_name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&name)
            .to_string();
        let abs = p.to_string_lossy().into_owned();
        seen.insert(
            key,
            SkillEntry {
                name,
                kind,
                scope,
                client: client.to_string(),
                dir_path: dir.to_string_lossy().into_owned(),
                entry_path: abs.clone(),
                rel_path,
                description,
                allowed_tools,
                files: vec![SkillFile {
                    rel_path: file_name,
                    abs_path: abs,
                    size,
                    kind: SkillFileKind::Entry,
                }],
                used_by: Vec::new(),
            },
        );
    }
}

fn walk_skill_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<SkillFile>) {
    if depth > MAX_SKILL_DEPTH || out.len() >= MAX_SKILL_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if out.len() >= MAX_SKILL_FILES {
            return;
        }
        let p = e.path();
        let name = e.file_name();
        let name_s = name.to_string_lossy();
        if p.is_dir() {
            if !SKIP_DIRS.contains(&name_s.as_ref()) {
                walk_skill_files(root, &p, depth + 1, out);
            }
            continue;
        }
        let Ok(meta) = std::fs::metadata(&p) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let rel = p
            .strip_prefix(root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        let kind = classify_skill_file(&rel);
        out.push(SkillFile {
            rel_path: rel,
            abs_path: p.to_string_lossy().into_owned(),
            size: meta.len(),
            kind,
        });
    }
}

fn classify_skill_file(rel: &str) -> SkillFileKind {
    if rel == "SKILL.md" {
        return SkillFileKind::Entry;
    }
    let ext = Path::new(rel)
        .extension()
        .and_then(|x| x.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if rel.starts_with("scripts/")
        || matches!(
            ext.as_str(),
            "py" | "sh" | "bash" | "zsh" | "js" | "ts" | "rb" | "pl"
        )
    {
        SkillFileKind::Script
    } else if rel.starts_with("references/")
        || rel.starts_with("docs/")
        || matches!(ext.as_str(), "md" | "txt")
    {
        SkillFileKind::Reference
    } else {
        SkillFileKind::Asset
    }
}

fn read_frontmatter(path: &Path) -> (String, Vec<String>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (String::new(), Vec::new());
    };
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (String::new(), Vec::new());
    }
    let mut description = String::new();
    let mut allowed_tools = Vec::new();
    let mut in_tools_list = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if in_tools_list {
            if let Some(item) = trimmed.strip_prefix("- ") {
                let v = item.trim().trim_matches(['"', '\'']);
                if !v.is_empty() {
                    allowed_tools.push(v.to_string());
                }
                continue;
            }
            in_tools_list = false;
        }
        if let Some(rest) = trimmed.strip_prefix("description:") {
            description = rest.trim().trim_matches(['"', '\'']).to_string();
        } else if let Some(rest) = trimmed.strip_prefix("allowed-tools:") {
            let val = rest.trim();
            if val.is_empty() {
                in_tools_list = true;
            } else {
                for part in val.trim_matches(['[', ']']).split(',') {
                    let v = part.trim().trim_matches(['"', '\'']);
                    if !v.is_empty() {
                        allowed_tools.push(v.to_string());
                    }
                }
            }
        }
    }
    (description, allowed_tools)
}

// ── Hooks ──

fn scan_hooks(project_dir: &Path, user_home: Option<&Path>) -> Vec<HookEntry> {
    let mut out = Vec::new();

    for (rel, client) in [
        (".claude/settings.json", "claude"),
        (".claude/settings.local.json", "claude"),
    ] {
        parse_json_hooks(
            &project_dir.join(rel),
            rel,
            project_dir,
            ConfigScope::Project,
            client,
            &mut out,
        );
    }

    let pa_hooks = project_dir.join(".protoagent/hooks");
    if let Ok(rd) = std::fs::read_dir(&pa_hooks) {
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        files.sort();
        for p in files {
            if p.extension().and_then(|x| x.to_str()) == Some("json") && p.is_file() {
                let rel = p
                    .strip_prefix(project_dir)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                parse_json_hooks(
                    &p,
                    &rel,
                    project_dir,
                    ConfigScope::Project,
                    "protoagent",
                    &mut out,
                );
            }
        }
    }

    parse_codex_notify(
        &project_dir.join(".codex/config.toml"),
        ".codex/config.toml",
        project_dir,
        ConfigScope::Project,
        &mut out,
    );

    if let Some(home) = user_home {
        out.extend(cached_user_hooks(home));
    }

    out.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| a.event.cmp(&b.event))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn scan_user_hooks(home: &Path, out: &mut Vec<HookEntry>) {
    for (rel, client) in [
        (".claude/settings.json", "claude"),
        (".gemini/antigravity-cli/settings.json", "agy"),
    ] {
        let shown = format!("~/{rel}");
        parse_json_hooks(
            &home.join(rel),
            &shown,
            home,
            ConfigScope::User,
            client,
            out,
        );
    }
    parse_codex_notify(
        &home.join(".codex/config.toml"),
        "~/.codex/config.toml",
        home,
        ConfigScope::User,
        out,
    );
}

fn parse_json_hooks(
    path: &Path,
    rel_path: &str,
    base_dir: &Path,
    scope: ConfigScope,
    client: &str,
    out: &mut Vec<HookEntry>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    let Some(hooks_obj) = val.get("hooks").and_then(|v| v.as_object()) else {
        return;
    };
    let source_path = path.to_string_lossy().into_owned();
    let mut seq = 0usize;
    for (event, list) in hooks_obj {
        let Some(items) = list.as_array() else {
            continue;
        };
        for item in items {
            let matcher = item
                .get("matcher")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(inner) = item.get("hooks").and_then(|v| v.as_array()) {
                for h in inner {
                    let Some(cmd) = h.get("command").and_then(|c| c.as_str()) else {
                        continue;
                    };
                    if cmd.trim().is_empty() {
                        continue;
                    }
                    seq += 1;
                    out.push(HookEntry {
                        id: format!("{rel_path}#{event}:{seq}"),
                        event: event.clone(),
                        matcher: matcher.clone(),
                        command: cmd.to_string(),
                        source_path: source_path.clone(),
                        rel_path: rel_path.to_string(),
                        script_path: resolve_hook_script(cmd, base_dir),
                        scope,
                        client: client.to_string(),
                        used_by: Vec::new(),
                    });
                }
            } else if let Some(cmd) = item.get("command").and_then(|c| c.as_str()) {
                if cmd.trim().is_empty() {
                    continue;
                }
                seq += 1;
                out.push(HookEntry {
                    id: format!("{rel_path}#{event}:{seq}"),
                    event: event.clone(),
                    matcher,
                    command: cmd.to_string(),
                    source_path: source_path.clone(),
                    rel_path: rel_path.to_string(),
                    script_path: resolve_hook_script(cmd, base_dir),
                    scope,
                    client: client.to_string(),
                    used_by: Vec::new(),
                });
            }
        }
    }
}

fn parse_codex_notify(
    path: &Path,
    rel_path: &str,
    base_dir: &Path,
    scope: ConfigScope,
    out: &mut Vec<HookEntry>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = raw.parse::<toml::Table>() else {
        return;
    };
    let Some(notify) = val.get("notify") else {
        return;
    };
    let command = match notify {
        toml::Value::String(s) => s.trim().to_string(),
        toml::Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => return,
    };
    if command.is_empty() {
        return;
    }
    out.push(HookEntry {
        id: format!("{rel_path}#notify:1"),
        event: "notify".into(),
        matcher: String::new(),
        script_path: resolve_hook_script(&command, base_dir),
        command,
        source_path: path.to_string_lossy().into_owned(),
        rel_path: rel_path.to_string(),
        scope,
        client: "codex".into(),
        used_by: Vec::new(),
    });
}

fn resolve_hook_script(command: &str, base_dir: &Path) -> Option<String> {
    let base_str = base_dir.to_string_lossy();
    for raw in command.split_whitespace() {
        let tok = raw.trim_matches(['"', '\'', ';']);
        let expanded = tok
            .replace("$CLAUDE_PROJECT_DIR", &base_str)
            .replace("${CLAUDE_PROJECT_DIR}", &base_str);
        if expanded.is_empty() || expanded.starts_with('-') {
            continue;
        }
        let candidate = if Path::new(&expanded).is_absolute() {
            PathBuf::from(&expanded)
        } else if expanded.contains('/') {
            base_dir.join(&expanded)
        } else {
            continue;
        };
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

// ── Client Settings, MCP & Profiles ──

fn scan_client_configs(project_dir: &Path, user_home: Option<&Path>) -> Vec<ClientConfigEntry> {
    let mut out = Vec::new();

    let project_specs = [
        (
            ".claude/settings.json",
            ClientConfigKind::Settings,
            "claude",
        ),
        (
            ".claude/settings.local.json",
            ClientConfigKind::Settings,
            "claude",
        ),
        (".mcp.json", ClientConfigKind::Mcp, "claude"),
        (".codex/config.toml", ClientConfigKind::Settings, "codex"),
        ("opencode.json", ClientConfigKind::Settings, "opencode"),
    ];
    for (rel, kind, client) in project_specs {
        if let Some(e) = read_client_config(
            &project_dir.join(rel),
            rel,
            kind,
            ConfigScope::Project,
            client,
        ) {
            out.push(e);
        }
    }
    scan_profile_dir(
        &project_dir.join(".protoagent/agents.d"),
        project_dir,
        ConfigScope::Project,
        false,
        &mut out,
    );

    if let Some(home) = user_home {
        scan_user_client_configs(home, &mut out);
    }

    out.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    out
}

fn scan_user_client_configs(home: &Path, out: &mut Vec<ClientConfigEntry>) {
    for (rel, kind, client) in [
        (
            ".claude/settings.json",
            ClientConfigKind::Settings,
            "claude",
        ),
        (".claude.json", ClientConfigKind::Mcp, "claude"),
        (".codex/config.toml", ClientConfigKind::Settings, "codex"),
        (
            ".gemini/antigravity-cli/settings.json",
            ClientConfigKind::Settings,
            "agy",
        ),
        (
            ".config/opencode/opencode.json",
            ClientConfigKind::Settings,
            "opencode",
        ),
    ] {
        let shown = format!("~/{rel}");
        if let Some(e) =
            read_client_config(&home.join(rel), &shown, kind, ConfigScope::User, client)
        {
            // Skip ~/.claude.json when it carries no MCP servers (avoid noisy UI state file).
            if rel == ".claude.json" && e.servers.is_empty() {
                continue;
            }
            out.push(e);
        }
    }
    scan_profile_dir(
        &home.join(".protoagent/agents.d"),
        home,
        ConfigScope::User,
        true,
        out,
    );
}

fn scan_profile_dir(
    dir: &Path,
    display_root: &Path,
    scope: ConfigScope,
    tilde_prefix: bool,
    out: &mut Vec<ClientConfigEntry>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    files.sort();
    for p in files {
        if p.extension().and_then(|x| x.to_str()) != Some("toml") || !p.is_file() {
            continue;
        }
        let rel = p
            .strip_prefix(display_root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        let shown = if tilde_prefix {
            format!("~/{rel}")
        } else {
            rel
        };
        let client = std::fs::read_to_string(&p)
            .ok()
            .map(|raw| infer_profile_client(&raw))
            .unwrap_or("protoagent");
        if let Some(e) = read_client_config(&p, &shown, ClientConfigKind::Profile, scope, client) {
            out.push(e);
        }
    }
}

fn infer_profile_client(raw: &str) -> &'static str {
    use crate::agent::AgentKind;
    if let Ok(profile) = toml::from_str::<crate::profiles::Profile>(raw) {
        if profile.name == "shell" {
            return "shell";
        }
        return profile.kind().config_client_name();
    }
    if let Ok(val) = toml::from_str::<toml::Value>(raw) {
        if let Some(name) = val.get("name").and_then(toml::Value::as_str) {
            if name == "shell" {
                return "shell";
            }
            return AgentKind::from_name(name).config_client_name();
        }
    }
    "protoagent"
}

fn read_client_config(
    path: &Path,
    rel_path: &str,
    kind: ClientConfigKind,
    scope: ConfigScope,
    client: &str,
) -> Option<ClientConfigEntry> {
    if !path.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let (summary, servers) = match kind {
        ClientConfigKind::Mcp => summarize_mcp_json(&raw),
        ClientConfigKind::Profile => (summarize_profile_toml(&raw), Vec::new()),
        ClientConfigKind::Settings => {
            if path.extension().and_then(|x| x.to_str()) == Some("toml") {
                (summarize_toml_keys(&raw), Vec::new())
            } else {
                summarize_settings_json(&raw)
            }
        }
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path)
        .to_string();
    Some(ClientConfigEntry {
        name,
        kind,
        path: path.to_string_lossy().into_owned(),
        rel_path: rel_path.to_string(),
        scope,
        client: client.to_string(),
        summary,
        servers,
    })
}

fn summarize_mcp_json(raw: &str) -> (String, Vec<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return ("invalid JSON".into(), Vec::new());
    };
    let Some(obj) = val.get("mcpServers").and_then(|v| v.as_object()) else {
        return ("0 MCP servers".into(), Vec::new());
    };
    let mut servers: Vec<String> = obj.keys().cloned().collect();
    servers.sort();
    let summary = if servers.is_empty() {
        "0 MCP servers".into()
    } else {
        format!("{} MCP: {}", servers.len(), servers.join(", "))
    };
    (summary, servers)
}

fn summarize_settings_json(raw: &str) -> (String, Vec<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return ("invalid JSON".into(), Vec::new());
    };
    let Some(obj) = val.as_object() else {
        return (String::new(), Vec::new());
    };
    let mut parts = Vec::new();
    let mut servers = Vec::new();
    if let Some(mcp) = obj.get("mcpServers").and_then(|v| v.as_object()) {
        servers = mcp.keys().cloned().collect();
        servers.sort();
        if !servers.is_empty() {
            parts.push(format!("{} MCP", servers.len()));
        }
    }
    if let Some(hooks) = obj.get("hooks").and_then(|v| v.as_object()) {
        if !hooks.is_empty() {
            parts.push(format!("{} hook events", hooks.len()));
        }
    }
    if let Some(plugins) = obj.get("enabledPlugins").and_then(|v| v.as_object()) {
        if !plugins.is_empty() {
            let on = plugins
                .values()
                .filter(|v| v.as_bool() == Some(true))
                .count();
            parts.push(format!("plugins {on}/{}", plugins.len()));
        }
    }
    if let Some(model) = obj.get("model").and_then(|v| v.as_str()) {
        if !model.is_empty() {
            parts.push(format!("model: {model}"));
        }
    }
    if parts.is_empty() {
        let keys = obj.len();
        parts.push(format!("{keys} keys"));
    }
    (parts.join(" · "), servers)
}

fn summarize_toml_keys(raw: &str) -> String {
    let Ok(val) = raw.parse::<toml::Table>() else {
        return "invalid TOML".into();
    };
    let mut parts = Vec::new();
    if let Some(model) = val.get("model").and_then(|v| v.as_str()) {
        if !model.is_empty() {
            parts.push(format!("model: {model}"));
        }
    }
    if val.contains_key("notify") {
        parts.push("notify hook".into());
    }
    if let Some(mcp) = val.get("mcp_servers").and_then(|v| v.as_table()) {
        if !mcp.is_empty() {
            parts.push(format!("{} MCP", mcp.len()));
        }
    }
    if parts.is_empty() {
        parts.push(format!("{} keys", val.len()));
    }
    parts.join(" · ")
}

fn summarize_profile_toml(raw: &str) -> String {
    let Ok(val) = raw.parse::<toml::Table>() else {
        return "invalid TOML".into();
    };
    let mut parts = Vec::new();
    if let Some(name) = val.get("name").and_then(|v| v.as_str()) {
        parts.push(name.to_string());
    }
    if let Some(budgets) = val.get("budgets").and_then(|v| v.as_table()) {
        if let Some(high) = budgets.get("memory_high").and_then(|v| v.as_str()) {
            parts.push(format!("high={high}"));
        }
        if let Some(max) = budgets.get("memory_max").and_then(|v| v.as_str()) {
            parts.push(format!("max={max}"));
        }
    }
    parts.join(" · ")
}

// ── Integrations & `.env.proto` ──

fn validate_secret_key(key: &str) -> Result<()> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SECRET_KEY_LEN {
        bail!("invalid secret key name");
    }
    let first_ok = bytes[0].is_ascii_uppercase() || bytes[0] == b'_';
    let rest_ok = bytes[1..]
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_');
    if !first_ok || !rest_ok {
        bail!("invalid secret key name `{key}`: expected [A-Z_][A-Z0-9_]*");
    }
    Ok(())
}

fn parse_env_keys(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        let unquoted = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(val);
        if !key.is_empty() && !unquoted.is_empty() {
            out.insert(key.to_string());
        }
    }
    out
}

fn build_integration_statuses(configured_keys: &BTreeSet<String>) -> Vec<IntegrationStatus> {
    let mut known: BTreeSet<&str> = BTreeSet::new();
    let mut out = Vec::new();
    for spec in BUILTIN_INTEGRATIONS {
        let mut keys = Vec::with_capacity(spec.keys.len());
        let mut all_required_set = true;
        for &(key, label, required) in spec.keys {
            known.insert(key);
            let is_set = configured_keys.contains(key);
            if required && !is_set {
                all_required_set = false;
            }
            keys.push(SecretKeyStatus {
                key: key.to_string(),
                label: label.to_string(),
                configured: is_set,
                required,
            });
        }
        out.push(IntegrationStatus {
            id: spec.id.to_string(),
            name: spec.name.to_string(),
            description: spec.description.to_string(),
            configured: all_required_set,
            keys,
            builtin: true,
        });
    }

    let custom_keys: Vec<SecretKeyStatus> = configured_keys
        .iter()
        .filter(|k| !known.contains(k.as_str()))
        .map(|k| SecretKeyStatus {
            key: k.clone(),
            label: k.clone(),
            configured: true,
            required: false,
        })
        .collect();
    if !custom_keys.is_empty() {
        out.push(IntegrationStatus {
            id: "custom".into(),
            name: "Custom keys".into(),
            description: "Additional keys stored in .env.proto".into(),
            configured: true,
            keys: custom_keys,
            builtin: false,
        });
    }
    out
}

fn line_matches_key(line: &str, key: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
    body.split_once('=').is_some_and(|(k, _)| k.trim() == key)
}

fn format_env_value(value: &str) -> String {
    let needs_quote = value
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '#' | '$' | '\'' | '"' | '\\'));
    if !needs_quote {
        return value.to_string();
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn update_env_text(existing: &str, key: &str, value: Option<&str>) -> String {
    let formatted = value.map(|v| format!("{key}={}", format_env_value(v)));
    let mut lines: Vec<String> = Vec::new();
    let mut replaced = false;

    for raw_line in existing.lines() {
        if line_matches_key(raw_line, key) {
            if let Some(ref replacement) = formatted {
                if !replaced {
                    lines.push(replacement.clone());
                    replaced = true;
                }
            }
            continue;
        }
        lines.push(raw_line.to_string());
    }

    if let Some(replacement) = formatted {
        if !replaced {
            lines.push(replacement);
        }
    }

    if lines.is_empty() {
        String::new()
    } else {
        let mut out = lines.join("\n");
        out.push('\n');
        out
    }
}

fn write_private_atomic(path: &Path, data: &[u8]) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}.{seq}", std::process::id()));
    let tmp = PathBuf::from(tmp);

    let res = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{Step, StepKind};
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(prefix: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn project_config_discovers_all_categories_and_skill_bundles() {
        let proj = temp_dir("pa-cfg-proj");
        let home = temp_dir("pa-cfg-home");

        // Instructions
        write_file(
            &proj.join("CLAUDE.md"),
            "# Project Rules\nKeep it minimal.\n",
        );
        write_file(&proj.join("AGENTS.md"), "Shared rules for agents.\n");
        write_file(&proj.join(".claude/rules/rust.md"), "Use clippy.\n");
        write_file(&home.join(".claude/CLAUDE.md"), "Global claude rules.\n");

        // Multi-file skill bundle + skipped dirs + depth bound
        let skill = proj.join(".claude/skills/rust-engineer");
        write_file(
            &skill.join("SKILL.md"),
            "---\ndescription: Idiomatic Rust\nallowed-tools: [Bash, Read]\n---\n# Rust\n",
        );
        write_file(&skill.join("scripts/check.py"), "print('ok')\n");
        write_file(&skill.join("references/async.md"), "# Async\n");
        write_file(&skill.join("assets/logo.txt"), "logo");
        write_file(&skill.join(".git/HEAD"), "ref: refs/heads/main");
        write_file(&skill.join("__pycache__/x.pyc"), "bin");
        write_file(&skill.join("node_modules/pkg/index.js"), "js");
        write_file(&skill.join("a/b/c/d/e/too-deep.md"), "deep");

        // Command & Agent & user skill
        write_file(
            &proj.join(".claude/commands/review.md"),
            "---\ndescription: Code review\n---\nReview.\n",
        );
        write_file(
            &proj.join(".claude/agents/reviewer.md"),
            "---\ndescription: Code reviewer\n---\nReview.\n",
        );
        write_file(
            &home.join(".gemini/antigravity-cli/skills/global-helper/SKILL.md"),
            "---\ndescription: Global helper\n---\n",
        );

        // Hooks: protoagent, claude, codex
        let reflect_script = proj.join(".protoagent/hooks/reflect.py");
        write_file(&reflect_script, "print('reflect')\n");
        write_file(
            &proj.join(".protoagent/hooks/reflect.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"python3 \"$CLAUDE_PROJECT_DIR/.protoagent/hooks/reflect.py\""}]}]}}"#,
        );
        write_file(
            &proj.join(".claude/settings.json"),
            r#"{"enabledPlugins":{"p1":true,"p2":false},"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo guard"}]}]}}"#,
        );
        write_file(
            &proj.join(".codex/config.toml"),
            "model = \"gpt-5-codex\"\nnotify = [\"notify-send\", \"done\"]\n",
        );

        // MCP manifest containing a secret env value (must NOT appear in summary!)
        write_file(
            &proj.join(".mcp.json"),
            r#"{"mcpServers":{"linear":{"command":"npx","env":{"API_KEY":"super_secret_mcp_token"}},"github":{"command":"gh"}}}"#,
        );

        // Profile TOML
        write_file(
            &proj.join(".protoagent/agents.d/budget-claude.toml"),
            "name = \"claude\"\n[budgets]\nmemory_high = \"3G\"\nmemory_max = \"4G\"\n",
        );

        // .env.proto with Linear + custom key
        write_file(
            &proj.join(".env.proto"),
            "# comment\nLINEAR_API_KEY=lin_secret_value\nCUSTOM_TOKEN=abc\n",
        );

        let cfg = scan_with_home(&proj, Some(&home), &[], &[]);

        // ProjectConfig is strictly project-scoped; user (~) entries live on NodeAgentConfig.
        assert!(cfg
            .instructions
            .iter()
            .any(|i| i.rel_path == "CLAUDE.md" && i.scope == ConfigScope::Project));
        assert!(cfg
            .instructions
            .iter()
            .any(|i| i.rel_path == ".claude/rules/rust.md"));
        assert!(cfg
            .instructions
            .iter()
            .all(|i| i.scope == ConfigScope::Project));
        assert!(cfg.skills.iter().all(|s| s.scope == ConfigScope::Project));
        assert!(cfg.hooks.iter().all(|h| h.scope == ConfigScope::Project));
        assert!(cfg
            .client_configs
            .iter()
            .all(|c| c.scope == ConfigScope::Project));

        // NodeAgentConfig collects all user (~) entries and per-client counts.
        write_file(
            &home.join(".protoagent/agents.d/claude-alt.toml"),
            "name = \"claude-alt\"\nfamily = \"claude\"\nlaunch = \"claude\"\n[detect]\nkind = \"none\"\n",
        );
        let probes = vec![
            ClientBinaryProbe {
                id: "claude".into(),
                installed: true,
                binary_path: Some("/usr/local/bin/claude".into()),
                version: Some("2.1.311".into()),
            },
            ClientBinaryProbe {
                id: "agy".into(),
                installed: true,
                binary_path: Some("/usr/local/bin/agy".into()),
                version: Some("0.14.2".into()),
            },
        ];
        let node_cfg = scan_node_config(&home, &probes);
        assert!(node_cfg
            .instructions
            .iter()
            .any(|i| i.rel_path == "~/.claude/CLAUDE.md" && i.scope == ConfigScope::User));
        assert!(node_cfg.skills.iter().any(|s| s.name == "global-helper"
            && s.scope == ConfigScope::User
            && s.client == "agy"));
        assert!(node_cfg
            .client_configs
            .iter()
            .any(|c| c.name == "claude-alt.toml" && c.client == "claude"));
        let claude = node_cfg.clients.iter().find(|c| c.id == "claude").unwrap();
        assert!(claude.installed);
        assert_eq!(claude.version.as_deref(), Some("2.1.311"));
        assert_eq!(claude.instruction_count, 1);
        assert_eq!(claude.settings_count, 1);
        let agy = node_cfg.clients.iter().find(|c| c.id == "agy").unwrap();
        assert_eq!(agy.skill_count, 1);
        let opencode = node_cfg
            .clients
            .iter()
            .find(|c| c.id == "opencode")
            .unwrap();
        assert!(!opencode.installed);
        assert!(!opencode.config_exists);

        // Role referencing a user-home skill still resolves without a broken badge.
        let global_role = Role {
            id: "g1".into(),
            name: "Global".into(),
            agent: "agy".into(),
            prompt: "Run /global-helper".into(),
            ..Default::default()
        };
        let with_global = scan_with_home(&proj, Some(&home), &[global_role], &[]);
        assert!(with_global.role_refs["g1"]
            .iter()
            .any(|r| r.kind == EntityRefKind::Skill && r.label == "/global-helper" && !r.broken));

        // Multi-file skill bundle checks
        let rust_skill = cfg
            .skills
            .iter()
            .find(|s| s.name == "rust-engineer" && s.scope == ConfigScope::Project)
            .unwrap();
        assert_eq!(rust_skill.description, "Idiomatic Rust");
        assert_eq!(rust_skill.allowed_tools, ["Bash", "Read"]);
        let rels: Vec<_> = rust_skill
            .files
            .iter()
            .map(|f| f.rel_path.as_str())
            .collect();
        assert!(rels.contains(&"SKILL.md"));
        assert!(rels.contains(&"scripts/check.py"));
        assert!(rels.contains(&"references/async.md"));
        assert!(!rels.iter().any(|r| r.contains(".git")
            || r.contains("__pycache__")
            || r.contains("node_modules")));
        assert!(!rels.iter().any(|r| r.contains("too-deep.md")));
        assert_eq!(rust_skill.files[0].kind, SkillFileKind::Entry);
        assert_eq!(rust_skill.files[1].kind, SkillFileKind::Script);

        // Hooks
        let reflect = cfg
            .hooks
            .iter()
            .find(|h| h.rel_path.ends_with("reflect.json"))
            .unwrap();
        assert_eq!(reflect.event, "Stop");
        assert_eq!(
            reflect.script_path.as_deref(),
            Some(reflect_script.to_string_lossy().as_ref())
        );
        assert!(cfg
            .hooks
            .iter()
            .any(|h| h.event == "PreToolUse" && h.matcher == "Bash"));
        assert!(cfg
            .hooks
            .iter()
            .any(|h| h.client == "codex" && h.event == "notify"));

        // MCP secret never leaks in summary
        let mcp = cfg
            .client_configs
            .iter()
            .find(|c| c.kind == ClientConfigKind::Mcp)
            .unwrap();
        assert_eq!(mcp.servers, ["github", "linear"]);
        let cfg_json = serde_json::to_string(&cfg).unwrap();
        assert!(!cfg_json.contains("super_secret_mcp_token"));
        assert!(!cfg_json.contains("lin_secret_value"));

        // Integrations
        let linear = cfg.integrations.iter().find(|i| i.id == "linear").unwrap();
        assert!(linear.configured);
        assert!(cfg.integrations.iter().all(|i| i.id != "jira"));
        let custom = cfg.integrations.iter().find(|i| i.id == "custom").unwrap();
        assert_eq!(custom.keys.len(), 1);
        assert_eq!(custom.keys[0].key, "CUSTOM_TOKEN");

        let _ = std::fs::remove_dir_all(&proj);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn project_config_set_project_secret_atomic_private_and_preserves_comments() {
        let proj = temp_dir("pa-cfg-secret");
        let env_path = proj.join(".env.proto");
        write_file(&env_path, "# keep me\nOTHER=1\n");

        let after_set = set_project_secret(&proj, "LINEAR_API_KEY", Some("lin_abc 123")).unwrap();
        assert!(
            after_set
                .iter()
                .find(|i| i.id == "linear")
                .unwrap()
                .configured
        );
        assert!(!serde_json::to_string(&after_set)
            .unwrap()
            .contains("lin_abc"));

        let mode = std::fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let raw = std::fs::read_to_string(&env_path).unwrap();
        assert!(raw.contains("# keep me"));
        assert!(raw.contains("OTHER=1"));
        assert!(raw.contains("LINEAR_API_KEY=\"lin_abc 123\""));

        // Update in place
        let _ = set_project_secret(&proj, "LINEAR_API_KEY", Some("lin_xyz")).unwrap();
        let raw2 = std::fs::read_to_string(&env_path).unwrap();
        assert_eq!(raw2.matches("LINEAR_API_KEY=").count(), 1);
        assert!(raw2.contains("LINEAR_API_KEY=lin_xyz"));

        // Reject bad inputs
        assert!(set_project_secret(&proj, "bad-key", Some("x")).is_err());
        assert!(set_project_secret(&proj, "1BAD", Some("x")).is_err());
        assert!(set_project_secret(&proj, "", Some("x")).is_err());
        assert!(set_project_secret(&proj, "GOOD", Some("line1\nline2")).is_err());
        assert!(set_project_secret(&proj, "GOOD", Some("")).is_err());

        // Clear
        let after_clear = set_project_secret(&proj, "LINEAR_API_KEY", None).unwrap();
        assert!(
            !after_clear
                .iter()
                .find(|i| i.id == "linear")
                .unwrap()
                .configured
        );
        let raw3 = std::fs::read_to_string(&env_path).unwrap();
        assert!(raw3.contains("# keep me"));
        assert!(raw3.contains("OTHER=1"));
        assert!(!raw3.contains("LINEAR_API_KEY"));

        let _ = std::fs::remove_dir_all(&proj);
    }

    #[test]
    fn resolve_refs_extracts_entities_flags_broken_and_used_by() {
        let proj = temp_dir("pa-cfg-refs");
        write_file(
            &proj.join(".claude/skills/issue-loop/SKILL.md"),
            "---\ndescription: loop\n---\n",
        );
        write_file(
            &proj.join(".protoagent/hooks/reflect.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo stop"}]}]}}"#,
        );

        let issue_role = Role {
            id: "r1".into(),
            name: "Issue Loop".into(),
            agent: "claude".into(),
            prompt: "/loop 15m /issue-loop".into(),
            args: vec![
                "--model".into(),
                "opus".into(),
                "--effort".into(),
                "medium".into(),
                "--settings".into(),
                ".protoagent/hooks/reflect.json".into(),
            ],
            worktree: true,
            ..Default::default()
        };
        let broken_role = Role {
            id: "r2".into(),
            name: "Release Check".into(),
            agent: "agy".into(),
            prompt: "/release-check".into(),
            args: vec!["--settings".into(), ".protoagent/hooks/missing.json".into()],
            ..Default::default()
        };
        let pipeline = Pipeline {
            name: "ship".into(),
            description: String::new(),
            worktree: false,
            max_minutes: 60,
            max_usd: None,
            steps: vec![Step {
                id: "fix".into(),
                kind: StepKind::Role { role: "r1".into() },
                timeout: None,
                on_fail: None,
                max_attempts: None,
                headless: false,
                requires: Vec::new(),
                verdict: false,
                sandbox: None,
                parallel: None,
                join: crate::pipeline::JoinPolicy::Collect,
                model: None,
            }],
        };

        let cfg = scan_with_home(
            &proj,
            None,
            &[issue_role, broken_role],
            &[("ship".into(), Ok(pipeline))],
        );

        let r1 = &cfg.role_refs["r1"];
        assert!(r1
            .iter()
            .any(|r| r.kind == EntityRefKind::Skill && r.label == "/issue-loop" && !r.broken));
        assert!(
            !r1.iter().any(|r| r.label == "/loop"),
            "builtin /loop ignored"
        );
        assert!(r1.iter().any(|r| r.kind == EntityRefKind::Hook
            && r.label == "hook: reflect.json"
            && !r.broken));
        assert!(r1
            .iter()
            .any(|r| r.kind == EntityRefKind::Model && r.label == "opus"));
        assert!(r1
            .iter()
            .any(|r| r.kind == EntityRefKind::Effort && r.label == "medium"));
        assert!(r1
            .iter()
            .any(|r| r.kind == EntityRefKind::Worktree && r.label == "worktree"));

        let r2 = &cfg.role_refs["r2"];
        assert!(r2
            .iter()
            .any(|r| r.broken && r.label == "/release-check · missing"));
        assert!(r2
            .iter()
            .any(|r| r.broken && r.label == "hook: missing.json · missing"));

        let pipe = &cfg.pipeline_refs["ship"];
        assert!(pipe
            .iter()
            .any(|r| r.kind == EntityRefKind::Role && r.label == "Issue Loop"));
        assert!(pipe
            .iter()
            .any(|r| r.kind == EntityRefKind::Skill && r.label == "/issue-loop"));
        assert!(pipe
            .iter()
            .any(|r| r.kind == EntityRefKind::Hook && r.label == "hook: reflect.json"));

        let skill = cfg.skills.iter().find(|s| s.name == "issue-loop").unwrap();
        assert_eq!(skill.used_by, ["Issue Loop", "pipeline: ship"]);
        let hook = cfg
            .hooks
            .iter()
            .find(|h| h.rel_path.ends_with("reflect.json"))
            .unwrap();
        assert_eq!(hook.used_by, ["Issue Loop", "pipeline: ship"]);

        let _ = std::fs::remove_dir_all(&proj);
    }

    #[test]
    fn user_scan_cache_hits_invalidates_on_sig_or_ttl_and_bounds_entries() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = temp_dir("pa-cfg-cache");
        let dir_rel = [".claude/skills"];
        let home_a = root.join("home-a");
        std::fs::create_dir_all(home_a.join(".claude/skills")).unwrap();

        let cache: UserScanCache<1, usize> = UserScanCache::new();
        let calls = AtomicUsize::new(0);
        let ttl = Duration::from_secs(5);

        // First call populates the cache; second call with same home and mtime hits.
        let v1 = cache.get_or_scan(&home_a, &dir_rel, ttl, 16, |_| {
            calls.fetch_add(1, Ordering::Relaxed) + 1
        });
        let v2 = cache.get_or_scan(&home_a, &dir_rel, ttl, 16, |_| {
            calls.fetch_add(1, Ordering::Relaxed) + 1
        });
        assert_eq!(v1, 1);
        assert_eq!(v2, 1);
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        // Re-entering the cache lock inside `scan` succeeds (mutex was released before walking).
        let home_reentrant = root.join("home-reentrant");
        std::fs::create_dir_all(home_reentrant.join(".claude/skills")).unwrap();
        let v3 = cache.get_or_scan(&home_reentrant, &dir_rel, ttl, 16, |_| {
            assert!(
                cache.inner.try_lock().is_ok(),
                "cache mutex must not be held during scan"
            );
            calls.fetch_add(1, Ordering::Relaxed) + 1
        });
        assert_eq!(v3, 2);

        // Mutating the tracked directory (new skill subdir) invalidates even within TTL.
        // Force a distinct mtime so coarse filesystem clocks never mask the change.
        let skill_dir = home_a.join(".claude/skills");
        std::thread::sleep(Duration::from_millis(20));
        std::fs::create_dir_all(skill_dir.join("new-skill")).unwrap();
        let v4 = cache.get_or_scan(&home_a, &dir_rel, ttl, 16, |_| {
            calls.fetch_add(1, Ordering::Relaxed) + 1
        });
        assert_eq!(v4, 3);

        // Short TTL expiration forces a rescan even without metadata changes.
        let short_ttl = Duration::from_millis(25);
        std::thread::sleep(Duration::from_millis(35));
        let v5 = cache.get_or_scan(&home_a, &dir_rel, short_ttl, 16, |_| {
            calls.fetch_add(1, Ordering::Relaxed) + 1
        });
        assert_eq!(v5, 4);

        // Bounded MAX = 16 evicts the oldest entry when a 17th home is inserted.
        let bounded: UserScanCache<1, usize> = UserScanCache::new();
        for i in 0..=USER_CACHE_MAX {
            let h = root.join(format!("bound-{i}"));
            bounded.get_or_scan(&h, &dir_rel, ttl, USER_CACHE_MAX, |_| i);
            let len = bounded.inner.lock().unwrap().as_ref().unwrap().len();
            assert!(len <= USER_CACHE_MAX, "cache exceeded max bound: {len}");
        }
        let first_evicted = !bounded
            .inner
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains_key(&root.join("bound-0"));
        assert!(first_evicted, "oldest entry should have been evicted");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn infer_profile_client_maps_profiles_and_fallbacks() {
        assert_eq!(infer_profile_client(r#"name = "claude-alt""#), "claude");
        assert_eq!(infer_profile_client(r#"name = "agy-fast""#), "agy");
        assert_eq!(infer_profile_client(r#"name = "codex""#), "codex");
        assert_eq!(infer_profile_client(r#"name = "opencode""#), "opencode");
        assert_eq!(infer_profile_client(r#"name = "shell""#), "shell");
        assert_eq!(infer_profile_client(r#"name = "custom""#), "protoagent");
        assert_eq!(
            infer_profile_client(
                "name = \"my-wrapper\"\nfamily = \"codex\"\nlaunch = \"codex\"\n[detect]\nkind = \"none\"\n"
            ),
            "codex"
        );
        assert_eq!(
            infer_profile_client("name = \"agy\"\nunknown_broken = [1, 2\n"),
            "protoagent"
        );
        assert_eq!(infer_profile_client("not = valid = toml"), "protoagent");
        assert_eq!(infer_profile_client("other = 123"), "protoagent");
        assert_eq!(
            infer_profile_client("name = \"claude\"\nfamily = 123\n"),
            "claude"
        );
    }
}
