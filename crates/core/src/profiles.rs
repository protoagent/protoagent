use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Agent profile: how to launch, resume, and detect session id.
/// Data, not code: built-in claude/opencode profiles are TOML in the binary,
/// overrides live in `~/.protoagent/agents.d/` and `<project>/.protoagent/agents.d/`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Optional explicit agent family overriding `detect.kind` and profile-name prefix heuristics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<crate::agent::AgentKind>,
    pub launch: String,
    #[serde(default)]
    pub resume: String,
    /// fork another (live) conversation into a copy with a new id; empty = unsupported
    #[serde(default)]
    pub fork: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub shell: Option<String>,
    // no serde default: a profile without [detect] stays rejected, as before
    pub detect: DetectCfg,
    #[serde(default)]
    pub budgets: Budgets,
    #[serde(default)]
    pub extract: ExtractCfg,
    /// Run sessions of this profile in the OS sandbox (`None` = inherit / unsandboxed default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<bool>,
    /// Extra writable paths when `sandbox = true` (relative paths resolve under `$HOME`;
    /// absolute paths are used as-is).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sandbox_writable: Vec<String>,
    /// Extra host env var names permitted through the sandbox allowlist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sandbox_env: Vec<String>,
    /// Optional ACP / headless RPC configuration (`[acp]` table).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<crate::acp::AcpProfileCfg>,
}

/// How the agent's session id is found. An unknown value fails the profile parse,
/// and `load_all` reports it as a warning naming the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DetectKind {
    Sqlite,
    FileGlob,
    Agy,
    Codex,
    #[default]
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DetectCfg {
    pub kind: DetectKind,
    #[serde(default)]
    pub db: String,
    /// file-glob: directory of Claude's `<session id>.jsonl` files. An old `pattern` key is ignored.
    #[serde(default)]
    pub dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Budgets {
    /// "none" | "2G" | "512M" | bytes. none = observe mode (accounting without limit).
    #[serde(default)]
    pub memory_max: Option<String>,
    #[serde(default)]
    pub memory_high: Option<String>,
    #[serde(default)]
    pub pids_max: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ExtractCfg {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub patterns: Vec<ExtractPattern>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractPattern {
    pub regex: String,
    #[serde(default)]
    pub label: String,
}

pub const CLAUDE_TOML: &str = r#"
name = "claude"
description = "Claude Code"
launch = "claude --session-id {session_id} {hooks}"
resume = "claude --resume {session_id} {hooks}"
fork = "claude --resume {session_id} --fork-session {hooks}"
sandbox_writable = [".claude"]
sandbox_env = ["ANTHROPIC_API_KEY", "CLAUDE_CONFIG_DIR"]

[detect]
kind = "file-glob"
dir = "{claude_dir}/{dir_dash}"
"#;

pub const OPENCODE_TOML: &str = r#"
name = "opencode"
description = "OpenCode TUI"
launch = "opencode"
resume = "opencode --session {session_id}"
sandbox_writable = [".local/share/opencode", ".config/opencode"]

[detect]
kind = "sqlite"
db = "{opencode_db}"

[acp]
args = ["acp"]
enable_fs_callbacks = false
enable_terminal_callbacks = false
client_meta = { "opencode/child-session-updates" = true }
"#;

pub const AGY_TOML: &str = r#"
name = "agy"
description = "Antigravity CLI"
launch = "agy"
resume = "agy --resume {session_id}"
sandbox_writable = [".gemini"]
sandbox_env = ["GEMINI_API_KEY"]

[env]
AGY_CLI_OSC7501 = "on"

[detect]
kind = "agy"
db = "{agy_db}"

[acp]
args = ["acp"]
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// Google Gemini CLI (native ACP).
pub const GEMINI_TOML: &str = r#"
name = "gemini"
description = "Gemini CLI (ACP)"
family = "acp"
launch = "gemini"
sandbox_writable = [".gemini"]
sandbox_env = ["GEMINI_API_KEY"]

[detect]
kind = "none"

[acp]
args = ["--acp"]
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// Kimi Code CLI (native ACP). Note: `--auto` is Never Ask; `--yolo` is Ask When Needed.
pub const KIMI_TOML: &str = r#"
name = "kimi"
description = "Kimi Code CLI (ACP)"
family = "acp"
launch = "kimi"
sandbox_writable = [".kimi-code"]
sandbox_env = ["MOONSHOT_API_KEY", "KIMI_API_KEY"]

[detect]
kind = "none"

[acp]
args = ["acp"]
bypass_args = ["--auto"]
steering_method = "_session/steering"
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// Cursor Agent CLI (native ACP, requires cursor-agent >= 2026.12).
pub const CURSOR_TOML: &str = r#"
name = "cursor"
description = "Cursor Agent CLI (ACP)"
family = "acp"
launch = "cursor-agent"
sandbox_writable = [".cursor"]
sandbox_env = ["CURSOR_API_KEY"]

[detect]
kind = "none"

[acp]
args = ["acp"]
min_cli_version = "2026.12"
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// Cline CLI (native ACP). Upstream `--hooks-dir` / `CLINE_HOOKS_DIR` is unread in 3.0.77, so PTY
/// hooks stay disabled; `mcpServers` is silently dropped in `session/new`, and one-shot CLI
/// defaults to yolo unless `--auto-approve false` is passed.
pub const CLINE_TOML: &str = r#"
name = "cline"
description = "Cline CLI (ACP)"
family = "acp"
launch = "cline"
sandbox_writable = [".cline"]

[detect]
kind = "none"

[acp]
args = ["--acp"]
non_bypass_args = ["--auto-approve", "false"]
auth_hint = "cline auth"
drops_mcp_servers = true
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// Mistral Vibe CLI (native ACP via dedicated `vibe-acp` binary, ~4.2s cold start).
pub const VIBE_TOML: &str = r#"
name = "vibe"
description = "Mistral Vibe CLI (ACP)"
family = "acp"
launch = "vibe-acp"
sandbox_writable = [".vibe"]
sandbox_env = ["MISTRAL_API_KEY"]

[detect]
kind = "none"

[acp]
args = []
handshake_timeout_ms = 15000
auth_hint = "vibe"
supported_mcp_transports = ["stdio", "http"]
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// Block Goose CLI (native ACP via standalone `goose-acp` binary, ~1ms startup).
pub const GOOSE_TOML: &str = r#"
name = "goose"
description = "Block Goose CLI (ACP)"
family = "acp"
launch = "goose-acp"
sandbox_writable = [".config/goose"]
sandbox_env = ["GOOSE_PROVIDER", "GOOSE_MODEL"]

[detect]
kind = "none"

[acp]
args = []
auth_hint = "goose configure"
supported_mcp_transports = ["stdio", "http"]
enable_fs_callbacks = false
enable_terminal_callbacks = false

[[acp.auth_matchers]]
code = -32603
contains = "GOOSE_PROVIDER"
"#;

/// GitHub Copilot CLI (native ACP).
pub const COPILOT_TOML: &str = r#"
name = "copilot"
description = "GitHub Copilot CLI (ACP)"
family = "acp"
launch = "copilot"
sandbox_writable = [".copilot"]

[detect]
kind = "none"

[acp]
args = ["--acp"]
steering_method = "_session/steering"
auth_hint = "copilot login"
supported_mcp_transports = ["stdio", "http", "sse"]
enable_fs_callbacks = false
enable_terminal_callbacks = false

[acp.client_meta."github.com/copilot"]
events = ["assistant.turn_start", "assistant.idle", "session.idle"]
"#;

/// Auggie CLI (native ACP).
pub const AUGGIE_TOML: &str = r#"
name = "auggie"
description = "Auggie CLI (ACP)"
family = "acp"
launch = "auggie"
sandbox_writable = [".augment"]

[detect]
kind = "none"

[acp]
args = ["--acp"]
auth_hint = "auggie auth login"
supported_mcp_transports = ["stdio", "http", "sse"]
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// Qwen Code CLI (native ACP via `--acp` flag, not subcommand).
pub const QWEN_TOML: &str = r#"
name = "qwen"
description = "Qwen Code CLI (ACP)"
family = "acp"
launch = "qwen"
sandbox_writable = [".qwen"]
sandbox_env = ["OPENAI_API_KEY", "DASHSCOPE_API_KEY"]

[detect]
kind = "none"

[acp]
args = ["--acp"]
auth_hint = "qwen --auth-type=openai"
supported_mcp_transports = ["stdio", "http", "sse"]
client_meta = { "qwen.structuredQuestions" = true }
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// OpenAI Codex CLI. Conversations are stored as rollout JSONL files under
/// `~/.codex/sessions/YYYY/MM/DD/rollout-<timestamp>-<id>.jsonl`.
pub const CODEX_TOML: &str = r#"
name = "codex"
description = "OpenAI Codex CLI"
launch = "codex --no-alt-screen {codex_hooks}"
resume = "codex resume {session_id} --no-alt-screen {codex_hooks}"
sandbox_writable = [".codex"]
sandbox_env = ["OPENAI_API_KEY"]

[detect]
kind = "codex"
dir = "{codex_dir}"

[acp]
binary = "codex"
args = ["app-server", "--listen", "stdio://"]
transport = "codex-app-server"
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// A plain terminal: the user's login shell ($SHELL; launchd sets it for GUI apps too).
/// Nothing to resume: a restart opens a fresh shell.
pub const SHELL_TOML: &str = r#"
name = "shell"
description = "Login shell ($SHELL)"
launch = 'exec "${SHELL:-/bin/sh}" -l'
sandbox = false

[detect]
kind = "none"
"#;

/// A pipeline `run` step: the command travels as `prompt` through `Assignment::cmd_suffix`.
pub const SH_TOML: &str = r#"
name = "sh"
description = "Shell command (pipeline run step)"
launch = "sh -c"
resume = ""

[detect]
kind = "none"
"#;

/// Pi Coding Agent (`@earendil-works/pi-coding-agent`, custom JSONL RPC over `--mode rpc`).
pub const PI_TOML: &str = r#"
name = "pi"
description = "Pi Coding Agent (RPC)"
family = "acp"
launch = "pi"
resume = "pi --session {session_id}"
sandbox_writable = [".pi"]
sandbox_env = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"]

[detect]
kind = "none"

[acp]
args = ["--mode", "rpc"]
transport = "pi-rpc"
auth_hint = "export ANTHROPIC_API_KEY or OPENAI_API_KEY"
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#;

/// Profiles that exist without any `agents.d` file.
pub const BUILTIN: [&str; 16] = [
    "claude", "agy", "codex", "opencode", "gemini", "kimi", "cursor", "cline", "vibe", "goose",
    "copilot", "auggie", "qwen", "pi", "shell", "sh",
];

/// Whether a user may pick this profile for a session or a role: `sh` only runs pipeline steps.
pub fn pickable(p: &Profile) -> bool {
    p.name != "sh"
}

impl Profile {
    /// Resolves this profile's agent family: explicit `family` first, then `detect.kind`,
    /// then `AgentKind::from_name(&self.name)`.
    pub fn kind(&self) -> crate::agent::AgentKind {
        use crate::agent::AgentKind;
        if let Some(family) = self.family {
            return family;
        }
        match self.detect.kind {
            DetectKind::FileGlob => AgentKind::Claude,
            DetectKind::Agy => AgentKind::Agy,
            DetectKind::Codex => AgentKind::Codex,
            DetectKind::Sqlite => AgentKind::Opencode,
            DetectKind::None => AgentKind::from_name(&self.name),
        }
    }
    pub fn builtin(name: &str) -> Option<Profile> {
        let toml = match name {
            "claude" => CLAUDE_TOML,
            "agy" => AGY_TOML,
            "codex" => CODEX_TOML,
            "opencode" => OPENCODE_TOML,
            "gemini" => GEMINI_TOML,
            "kimi" => KIMI_TOML,
            "cursor" => CURSOR_TOML,
            "cline" => CLINE_TOML,
            "vibe" => VIBE_TOML,
            "goose" => GOOSE_TOML,
            "copilot" => COPILOT_TOML,
            "auggie" => AUGGIE_TOML,
            "qwen" => QWEN_TOML,
            "pi" => PI_TOML,
            "shell" => SHELL_TOML,
            "sh" => SH_TOML,
            _ => return None,
        };
        let mut p: Profile = toml::from_str(toml).expect("builtin profile parse");
        p.expand_tilde_and_placeholders();
        Some(p)
    }

    pub fn expand_tilde_and_placeholders(&mut self) {
        for v in [&mut self.launch, &mut self.resume] {
            *v = expand_tilde(v);
        }
        self.detect.db = expand_tilde(&self.detect.db)
            .replace(
                "{opencode_db}",
                &crate::paths::opencode_db_path().to_string_lossy(),
            )
            .replace(
                "{agy_db}",
                &crate::paths::agy_summaries_db_path().to_string_lossy(),
            );
        self.detect.dir = expand_tilde(&self.detect.dir);
        self.detect.dir = self
            .detect
            .dir
            .replace("{claude_dir}", &protoagent_core_paths_claude_projects())
            .replace(
                "{codex_dir}",
                &crate::paths::codex_sessions_dir().to_string_lossy(),
            );
        for v in self.env.values_mut() {
            *v = expand_tilde(v);
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.is_empty() {
            bail!("profile: name is required");
        }
        if self.launch.is_empty() {
            bail!("profile {}: launch is required", self.name);
        }
        match self.detect.kind {
            DetectKind::FileGlob | DetectKind::Codex => {
                if self.detect.dir.is_empty() {
                    bail!(
                        "profile {}: {:?} detect requires dir",
                        self.name,
                        self.detect.kind
                    );
                }
            }
            DetectKind::Sqlite | DetectKind::Agy => {
                if self.detect.db.is_empty() {
                    bail!("profile {}: sqlite detect requires db", self.name);
                }
            }
            DetectKind::None => {}
        }
        Ok(())
    }

    /// Profile assigns the new session id itself (`{session_id}` in launch) —
    /// the client generates a UUID before launch, no discovery needed.
    pub fn preassigned_id(&self) -> Option<String> {
        self.launch
            .contains("{session_id}")
            .then(crate::store::new_uuid)
    }

    /// Launch a new session; session_id is needed if the profile assigns it.
    pub fn launch_cmd(&self, session_id: &str) -> String {
        fill(&self.launch, session_id)
    }

    /// Fork conversation `from` (discovery finds the new id). None = profile does not support it.
    pub fn fork_cmd(&self, from: &str) -> Option<String> {
        (!self.fork.is_empty() && !from.is_empty()).then(|| fill(&self.fork, from))
    }

    pub fn resume_cmd(&self, session_id: &str) -> String {
        if session_id.is_empty() || self.resume.is_empty() {
            return self.launch_cmd(session_id);
        }
        fill(&self.resume, session_id)
    }
}

/// session_id comes from files/socket — must be quoted for `sh -c`.
fn fill(template: &str, session_id: &str) -> String {
    let mut out = template
        .replace("{session_id}", &crate::budgets::shell_quote(session_id))
        .replace("{workdir}", "\"$PWD\"");
    for b in crate::backend::all_backends() {
        if let Some(h) = b.hooks() {
            let placeholder = h.placeholder();
            if !placeholder.is_empty() && out.contains(placeholder) {
                out = out.replace(placeholder, &h.expand());
            }
        }
    }
    out
}

/// `{codex_hooks}`: Codex CLI config overrides that report turn completion to `protoagent hook`
/// and enable OSC 9 terminal notifications without touching `~/.codex/config.toml`.
pub fn codex_hooks() -> String {
    let bin = protoagent_protocol::client::sibling_bin("protoagent")
        .ok()
        .filter(|p| p.exists())
        .map_or_else(
            || "protoagent".to_string(),
            |p| p.to_string_lossy().to_string(),
        );
    let notify_val = serde_json::json!([bin, "hook"]).to_string();
    format!(
        "-c {} -c {} -c {} -c {}",
        crate::budgets::shell_quote(&format!("notify={notify_val}")),
        crate::budgets::shell_quote(
            r#"tui.notifications=["agent-turn-complete","approval-requested"]"#
        ),
        crate::budgets::shell_quote(r#"tui.notification_method="osc9""#),
        crate::budgets::shell_quote(r#"tui.notification_condition="always""#),
    )
}

/// `{hooks}`: Claude Code hooks that report waiting to the daemon (`protoagent notify`),
/// passed as `--settings` so the user's settings files stay untouched; Claude merges hooks
/// from `--settings` with the user's and the project's.
pub fn claude_hooks() -> String {
    // the CLI sits next to the daemon binary (protoagentd), as the daemon sits next to the CLI
    let bin = protoagent_protocol::client::sibling_bin("protoagent")
        .ok()
        .filter(|p| p.exists())
        .map_or("protoagent".into(), |p| {
            crate::budgets::shell_quote(&p.to_string_lossy())
        });
    let hook = |matcher: &str| {
        // the baked path can vanish while the session lives (a rebuild of target/): fall back to PATH
        let command = format!("{bin} hook 2>/dev/null || protoagent hook");
        serde_json::json!([{"matcher": matcher, "hooks": [{"type": "command", "command": command}]}])
    };
    // the daemon reads each hook's JSON (`hooks.rs`); `protoagent hook` only forwards it
    let settings = serde_json::json!({"hooks": {
        // every "answer me" type (Claude 2.1.311); not idle_prompt: it fires after 60 s at the
        // prompt, a fresh resume included
        "Notification": hook(
            "permission_prompt|worker_permission_prompt|elicitation_dialog|elicitation_url_dialog|agent_needs_input"
        ),
        // shown permission dialogs, with `agent_id` when a subagent asks: `Notification` has no
        // agent field, so it cannot tell a subagent's prompt from the main agent's
        "PermissionRequest": hook(""),
        "PermissionDenied": hook(""),
        "SubagentStop": hook(""),
        "Stop": hook(""),
        "UserPromptSubmit": hook(""),
    }});
    format!(
        "--settings {}",
        crate::budgets::shell_quote(&settings.to_string())
    )
}

fn protoagent_core_paths_claude_projects() -> String {
    crate::paths::claude_projects_dir()
        .to_string_lossy()
        .to_string()
}

pub fn expand_tilde(s: &str) -> String {
    if s == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return home;
        }
    }
    if let Some(rest) = s.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    s.to_string()
}

/// Load profiles: builtin <- home agents.d <- project agents.d.
/// Returns (profiles, warnings for invalid files).
pub fn load_all(home: &Path, project_dir: Option<&PathBuf>) -> (Vec<Profile>, Vec<String>) {
    let mut profiles: Vec<Profile> = Vec::new();
    let mut warnings = Vec::new();

    for name in BUILTIN {
        if let Some(p) = Profile::builtin(name) {
            profiles.push(p);
        }
    }

    let mut dirs: Vec<PathBuf> = vec![home.join("agents.d")];
    if let Some(d) = project_dir {
        let pd = d.join(".protoagent").join("agents.d");
        if pd != dirs[0] {
            dirs.push(pd); // project == $HOME: that is already the home layer
        }
    }
    for (layer, dir) in dirs.into_iter().enumerate() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        files.sort();
        for f in files {
            if f.extension().and_then(|x| x.to_str()) != Some("toml") {
                continue;
            }
            let content = match std::fs::read_to_string(&f) {
                Ok(c) => c,
                Err(e) => {
                    warnings.push(format!("read {}: {e}", f.display()));
                    continue;
                }
            };
            // project layer (an untrusted repo) cannot replace commands of a known
            // profile — only overlay budgets/extract or add a new profile
            let name = toml::from_str::<toml::Value>(&content)
                .ok()
                .and_then(|v| v.get("name")?.as_str().map(String::from));
            if let Some(existing) = profiles
                .iter_mut()
                .find(|x| layer > 0 && Some(&x.name) == name.as_ref())
            {
                match toml::from_str::<Overlay>(&content) {
                    Ok(o) => o.apply(existing),
                    Err(e) => warnings.push(format!(
                        "{}: project layer may only set budgets/extract of \"{}\": {e}",
                        f.display(),
                        existing.name
                    )),
                }
                continue;
            }
            match toml::from_str::<Profile>(&content) {
                Ok(mut p) => {
                    p.expand_tilde_and_placeholders();
                    if let Err(e) = p.validate() {
                        warnings.push(format!("{}: {e}", f.display()));
                        continue;
                    }
                    profiles.retain(|x| x.name != p.name);
                    profiles.push(p);
                }
                Err(e) => warnings.push(format!("{}: {e}", f.display())),
            }
        }
    }
    (profiles, warnings)
}

/// Project-layer overlay onto a known profile: safe fields only.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Overlay {
    // Accepted so overlay TOML headers pass `#[serde(deny_unknown_fields)]`.
    #[allow(dead_code)]
    name: String,
    // Accepted so overlay TOML headers pass `#[serde(deny_unknown_fields)]`.
    #[serde(default)]
    #[allow(dead_code)]
    description: Option<String>,
    #[serde(default)]
    budgets: Option<Budgets>,
    #[serde(default)]
    extract: Option<ExtractCfg>,
}

impl Overlay {
    fn apply(self, p: &mut Profile) {
        if let Some(b) = self.budgets {
            p.budgets.memory_max = b.memory_max.or(p.budgets.memory_max.take());
            p.budgets.memory_high = b.memory_high.or(p.budgets.memory_high.take());
            p.budgets.pids_max = b.pids_max.or(p.budgets.pids_max);
        }
        if let Some(x) = self.extract {
            p.extract.enabled = x.enabled;
            p.extract.patterns.extend(x.patterns);
        }
    }
}

/// Write a budget into the project layer (`agents.d/budget-<agent>.toml`) — "Apply" in UI.
pub fn write_project_budget(
    project_dir: &str,
    agent: &str,
    high: &str,
    max: &str,
) -> Result<PathBuf> {
    let path = PathBuf::from(project_dir)
        .join(".protoagent")
        .join("agents.d")
        .join(format!("budget-{agent}.toml"));
    let overlay = toml::toml! {
        name = agent
        [budgets]
        memory_high = high
        memory_max = max
    };
    crate::paths::atomic_write(&path, toml::to_string(&overlay)?.as_bytes())?;
    Ok(path)
}

pub fn resolve(profiles: &[Profile], name: &str) -> Result<Profile> {
    profiles
        .iter()
        .find(|p| p.name == name)
        .cloned()
        .with_context(|| format!("profile \"{name}\" not found"))
}

#[cfg(test)]
mod family_tests {
    use super::*;

    #[test]
    fn profile_family_toml_roundtrip_and_rejects_invalid() {
        let valid = r#"
name = "work"
family = "claude"
launch = "claude-wrapper"

[detect]
kind = "none"
"#;
        let p: Profile = toml::from_str(valid).expect("valid profile with family");
        assert_eq!(p.family, Some(crate::agent::AgentKind::Claude));
        assert_eq!(p.kind(), crate::agent::AgentKind::Claude);

        let invalid = r#"
name = "work"
family = "claudee"
launch = "claude-wrapper"

[detect]
kind = "none"
"#;
        assert!(
            toml::from_str::<Profile>(invalid).is_err(),
            "typo in Profile::family must be rejected"
        );
    }

    #[test]
    fn builtin_and_custom_profiles_carry_sandbox_fields() {
        let claude = Profile::builtin("claude").expect("claude");
        assert_eq!(claude.sandbox_writable, vec![".claude"]);
        assert_eq!(
            claude.sandbox_env,
            vec!["ANTHROPIC_API_KEY", "CLAUDE_CONFIG_DIR"]
        );

        let codex = Profile::builtin("codex").expect("codex");
        assert_eq!(codex.sandbox_writable, vec![".codex"]);
        assert_eq!(codex.sandbox_env, vec!["OPENAI_API_KEY"]);

        let opencode = Profile::builtin("opencode").expect("opencode");
        assert_eq!(
            opencode.sandbox_writable,
            vec![".local/share/opencode", ".config/opencode"]
        );
        assert!(opencode.sandbox_env.is_empty());

        let agy = Profile::builtin("agy").expect("agy");
        assert_eq!(agy.sandbox_writable, vec![".gemini"]);
        assert_eq!(agy.sandbox_env, vec!["GEMINI_API_KEY"]);

        let custom: Profile = toml::from_str(
            r#"
name = "custom-agent"
launch = "custom-agent"
sandbox = true
sandbox_writable = [".custom", "/opt/custom-cache"]
sandbox_env = ["CUSTOM_AGENT_KEY"]

[detect]
kind = "none"
"#,
        )
        .expect("custom profile with sandbox fields");
        assert_eq!(
            custom.sandbox_writable,
            vec![".custom", "/opt/custom-cache"]
        );
        assert_eq!(custom.sandbox_env, vec!["CUSTOM_AGENT_KEY"]);
    }

    #[test]
    fn first_class_acp_profiles_enabled_with_wave_2a_defaults() {
        let first_class = ["agy", "opencode", "gemini", "kimi", "cursor"];
        for name in first_class {
            let prof = Profile::builtin(name).expect("builtin first-class ACP profile");
            prof.validate().expect("profile validates");
            let acp = prof.acp.as_ref().expect("acp config present");
            assert!(
                !acp.enable_fs_callbacks,
                "{name}: enable_fs_callbacks must be false in Wave 2A"
            );
            assert!(
                !acp.enable_terminal_callbacks,
                "{name}: enable_terminal_callbacks must be false in Wave 2A"
            );
            assert_eq!(
                acp.transport,
                protoagent_protocol::agent::HeadlessTransport::Acp,
                "{name}: transport must be Acp"
            );
            assert!(!acp.args.is_empty(), "{name}: acp args must be non-empty");
        }

        let kimi = Profile::builtin("kimi").expect("kimi");
        let kimi_acp = kimi.acp.as_ref().expect("kimi acp");
        assert_eq!(kimi_acp.bypass_args, vec!["--auto"]);
        assert_eq!(
            kimi_acp.steering_method.as_deref(),
            Some("_session/steering")
        );

        let cursor = Profile::builtin("cursor").expect("cursor");
        assert_eq!(cursor.launch, "cursor-agent");
        assert_eq!(cursor.family, Some(crate::agent::AgentKind::Acp));

        let gemini = Profile::builtin("gemini").expect("gemini");
        assert_eq!(gemini.acp.as_ref().expect("gemini acp").args, vec!["--acp"]);
        assert_eq!(gemini.family, Some(crate::agent::AgentKind::Acp));

        let opencode = Profile::builtin("opencode").expect("opencode");
        let oc_meta = opencode
            .acp
            .as_ref()
            .expect("opencode acp")
            .client_meta
            .as_ref()
            .expect("opencode client_meta");
        assert_eq!(
            oc_meta
                .get("opencode/child-session-updates")
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn codex_profile_enables_app_server_and_keeps_pty_fallback() {
        let codex = Profile::builtin("codex").expect("builtin codex profile");
        codex.validate().expect("codex profile validates");
        let acp = codex.acp.as_ref().expect("codex acp config present");
        assert_eq!(
            acp.transport,
            protoagent_protocol::agent::HeadlessTransport::CodexAppServer
        );
        assert_eq!(acp.binary.as_deref(), Some("codex"));
        assert_eq!(acp.args, vec!["app-server", "--listen", "stdio://"]);
        assert!(!acp.enable_fs_callbacks);
        assert!(!acp.enable_terminal_callbacks);
        assert!(codex.launch.contains("{codex_hooks}"));
        assert!(codex.resume.contains("codex resume {session_id}"));
    }

    #[test]
    fn generic_acp_profiles_match_dossiers_and_defaults() {
        let generic = ["cline", "vibe", "goose", "copilot", "auggie", "qwen"];
        assert_eq!(BUILTIN.len(), 16);
        for name in generic {
            assert!(BUILTIN.contains(&name), "{name} missing from BUILTIN");
            let prof = Profile::builtin(name).expect("builtin generic ACP profile");
            prof.validate().expect("profile validates");
            assert_eq!(
                prof.family,
                Some(crate::agent::AgentKind::Acp),
                "{name}: family must be Acp"
            );
            assert!(pickable(&prof), "{name}: must be pickable");
            let acp = prof.acp.as_ref().expect("acp config present");
            assert_eq!(
                acp.transport,
                protoagent_protocol::agent::HeadlessTransport::Acp,
                "{name}: transport must be Acp"
            );
            assert!(
                !acp.enable_fs_callbacks,
                "{name}: enable_fs_callbacks must fail closed"
            );
            assert!(
                !acp.enable_terminal_callbacks,
                "{name}: enable_terminal_callbacks must fail closed"
            );
            assert!(acp.auth_hint.is_some(), "{name}: auth_hint should be set");
        }

        let cline = Profile::builtin("cline").expect("cline");
        assert_eq!(cline.launch, "cline");
        assert!(!cline.launch.contains("--hooks-dir"));
        assert!(!cline.launch.contains("{hooks}"));
        assert!(!cline.launch.contains("CLINE_HOOKS_DIR"));
        assert_eq!(cline.sandbox_writable, vec![".cline"]);
        assert!(cline.sandbox_env.is_empty());
        let cline_acp = cline.acp.as_ref().expect("cline acp");
        assert_eq!(cline_acp.args, vec!["--acp"]);
        assert_eq!(cline_acp.non_bypass_args, vec!["--auto-approve", "false"]);
        assert!(cline_acp.drops_mcp_servers);
        assert_eq!(cline_acp.auth_hint.as_deref(), Some("cline auth"));

        let vibe = Profile::builtin("vibe").expect("vibe");
        assert_eq!(vibe.launch, "vibe-acp");
        assert_eq!(vibe.sandbox_writable, vec![".vibe"]);
        assert_eq!(vibe.sandbox_env, vec!["MISTRAL_API_KEY"]);
        let vibe_acp = vibe.acp.as_ref().expect("vibe acp");
        assert!(vibe_acp.args.is_empty());
        assert_eq!(vibe_acp.handshake_timeout_ms, 15_000);
        assert_eq!(
            vibe_acp.supported_mcp_transports.as_deref(),
            Some(&["stdio".to_string(), "http".to_string()][..])
        );

        let goose = Profile::builtin("goose").expect("goose");
        assert_eq!(goose.launch, "goose-acp");
        assert_eq!(goose.sandbox_writable, vec![".config/goose"]);
        assert_eq!(goose.sandbox_env, vec!["GOOSE_PROVIDER", "GOOSE_MODEL"]);
        let goose_acp = goose.acp.as_ref().expect("goose acp");
        assert!(goose_acp.args.is_empty());
        assert_eq!(goose_acp.auth_hint.as_deref(), Some("goose configure"));
        assert_eq!(goose_acp.auth_matchers.len(), 1);
        assert_eq!(goose_acp.auth_matchers[0].code, -32603);
        assert_eq!(
            goose_acp.auth_matchers[0].contains.as_deref(),
            Some("GOOSE_PROVIDER")
        );
        assert_eq!(
            goose_acp.supported_mcp_transports.as_deref(),
            Some(&["stdio".to_string(), "http".to_string()][..])
        );

        let copilot = Profile::builtin("copilot").expect("copilot");
        assert_eq!(copilot.launch, "copilot");
        assert_eq!(copilot.sandbox_writable, vec![".copilot"]);
        assert!(copilot.sandbox_env.is_empty());
        let copilot_acp = copilot.acp.as_ref().expect("copilot acp");
        assert_eq!(copilot_acp.args, vec!["--acp"]);
        assert_eq!(
            copilot_acp.steering_method.as_deref(),
            Some("_session/steering")
        );
        assert_eq!(
            copilot_acp.supported_mcp_transports.as_deref(),
            Some(&["stdio".to_string(), "http".to_string(), "sse".to_string()][..])
        );
        let cp_meta = copilot_acp
            .client_meta
            .as_ref()
            .expect("copilot client_meta");
        assert!(cp_meta["github.com/copilot"]
            .get("approveReadOnlyShellCommands")
            .is_none());
        assert_eq!(
            cp_meta["github.com/copilot"]["events"],
            serde_json::json!(["assistant.turn_start", "assistant.idle", "session.idle"])
        );

        let auggie = Profile::builtin("auggie").expect("auggie");
        assert_eq!(auggie.launch, "auggie");
        assert_eq!(auggie.sandbox_writable, vec![".augment"]);
        assert!(auggie.sandbox_env.is_empty());
        let auggie_acp = auggie.acp.as_ref().expect("auggie acp");
        assert_eq!(auggie_acp.args, vec!["--acp"]);
        assert_eq!(
            auggie_acp.supported_mcp_transports.as_deref(),
            Some(&["stdio".to_string(), "http".to_string(), "sse".to_string()][..])
        );

        let qwen = Profile::builtin("qwen").expect("qwen");
        assert_eq!(qwen.launch, "qwen");
        assert_eq!(qwen.sandbox_writable, vec![".qwen"]);
        assert_eq!(
            qwen.sandbox_env,
            vec!["OPENAI_API_KEY", "DASHSCOPE_API_KEY"]
        );
        let qwen_acp = qwen.acp.as_ref().expect("qwen acp");
        assert_eq!(qwen_acp.args, vec!["--acp"]);
        assert_eq!(
            qwen_acp
                .client_meta
                .as_ref()
                .and_then(|m| m.get("qwen.structuredQuestions"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            qwen_acp.supported_mcp_transports.as_deref(),
            Some(&["stdio".to_string(), "http".to_string(), "sse".to_string()][..])
        );
    }

    #[test]
    fn pi_profile_uses_pi_rpc_transport_and_strict_defaults() {
        assert!(BUILTIN.contains(&"pi"));
        let pi = Profile::builtin("pi").expect("builtin pi profile");
        pi.validate().expect("pi profile validates");
        assert_eq!(pi.family, Some(crate::agent::AgentKind::Acp));
        assert!(pickable(&pi));
        assert_eq!(pi.launch, "pi");
        assert_eq!(pi.resume_cmd("sess-123"), "pi --session 'sess-123'");
        assert_eq!(pi.sandbox_writable, vec![".pi"]);
        assert_eq!(
            pi.sandbox_env,
            vec!["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"]
        );
        let acp = pi.acp.as_ref().expect("pi acp config present");
        assert_eq!(
            acp.transport,
            protoagent_protocol::agent::HeadlessTransport::PiRpc
        );
        assert_eq!(acp.args, vec!["--mode", "rpc"]);
        assert!(!acp.enable_fs_callbacks);
        assert!(!acp.enable_terminal_callbacks);
        assert!(!acp.multiplex);
        assert!(acp.auth_hint.is_some());
    }
}
