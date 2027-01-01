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

/// Profiles that exist without any `agents.d` file.
pub const BUILTIN: [&str; 9] = [
    "claude", "agy", "codex", "opencode", "gemini", "kimi", "cursor", "shell", "sh",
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
            if out.contains(placeholder) {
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
}
