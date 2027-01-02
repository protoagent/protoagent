//! Agent families and static domain capabilities shared across wire protocol, daemon, CLI, and UI.
//!
//! Each CLI agent family (`Claude`, `Agy`, `Codex`, `Opencode`, `Generic`) declares its CLI mechanics
//! and capabilities in one place (`AgentCaps`). UI labels and model chips live in `protoagent-ui`,
//! not here.

use serde::{Deserialize, Serialize};

/// Known CLI agent families. Adding a variant causes the compiler to flag every match across
/// `protocol`, `core`, `daemon`, `cli`, and `ui` that must decide how the new agent behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    Claude,
    Agy,
    Codex,
    Opencode,
    Acp,
    Generic,
}

/// Headless wire transport used by a profile or driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HeadlessTransport {
    #[default]
    StreamJson,
    Acp,
    CodexAppServer,
    PiRpc,
}

/// How an assignment's `prompt` is passed on the agent's command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptArg {
    /// Agent does not accept an initial prompt on its command line.
    None,
    /// Positional argument before other args (Claude Code, `sh -c`).
    Positional,
    /// Positional argument after the other args and `--` (Codex): a prompt starting with `-`
    /// stays a prompt.
    Trailing,
    /// Flag followed by the prompt value (e.g. Agy `-i <prompt>`).
    Flag(&'static str),
}

/// Permission mode flags supported by an agent CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionFlags {
    /// Pair of tokens for accept-edits mode (e.g. `("--permission-mode", "acceptEdits")`).
    pub accept_edits: (&'static str, &'static str),
    /// Optional pair of tokens for auto mode (e.g. Agy `("--mode", "auto")`).
    pub auto_mode: Option<(&'static str, &'static str)>,
    /// Optional pair of tokens for scoped/dontAsk mode (e.g. Claude `("--permission-mode", "dontAsk")`).
    pub dont_ask_mode: Option<(&'static str, &'static str)>,
    /// Single token for bypass mode (e.g. `"--dangerously-skip-permissions"`).
    pub bypass: &'static str,
}

/// How reasoning effort is encoded on the agent CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffortArg {
    /// Standard `--effort <value>` flag.
    Flag(&'static str),
    /// Key-value config override pair such as `("-c", "model_reasoning_effort=")`.
    ConfigPrefix(&'static str, &'static str),
}

/// Domain capabilities of an agent family. UI labels and chip lists live in `protoagent-ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentCaps {
    /// How `Assignment::prompt` is formatted in `cmd_suffix`.
    pub prompt_arg: PromptArg,
    /// Whether users can set a "First message" in the UI / roles / pipelines.
    pub user_prompt: bool,
    /// Permission mode flags, if the agent supports Ask / AcceptEdits / Bypass.
    pub permissions: Option<PermissionFlags>,
    /// Whether `--model <v>` is supported.
    pub supports_model: bool,
    /// Whether `--effort <v>` is supported.
    pub supports_effort: bool,
    /// CLI flag format for passing reasoning effort, if supported.
    pub effort_arg: Option<EffortArg>,
    /// Whether `--sandbox` is supported.
    pub supports_sandbox: bool,
    /// Whether custom `--agent <name>` profiles are supported.
    pub supports_custom_agent: bool,
    /// Whether `protoagent new -a <agent>` defaults to bypass permissions.
    pub default_bypass: bool,
    /// Whether headless (`stream-json`) mode is supported.
    pub headless: bool,
    /// Whether headless stdin accepts multimodal base64 image blocks (vs pasting saved file paths).
    pub headless_images: bool,
    /// Whether the agent reports USD spend for pipeline `max_usd` tracking.
    pub reports_cost: bool,
    /// Whether `--resume-session-at` partial-conversation forks are supported.
    pub supports_fork_at: bool,
    /// Whether `--setting-sources ""` (disable hooks/plugins/settings) is supported.
    pub supports_no_settings: bool,
    /// Whether composite/orchestrator models expose sub-role overrides (planner + worker).
    pub supports_sub_roles: bool,
    /// Whether `--effort` requires an explicit `--model` selection on the CLI.
    pub effort_requires_model: bool,
    /// Whether pipeline steps can pass `--add-dir <run_dir>`.
    pub pipeline_add_dir: bool,
    /// Whether pipeline steps pass Claude's `--allowedTools`.
    pub pipeline_allowed_tools: bool,
    /// Whether the agent writes a transcript that Activity / extract can read.
    pub has_transcript: bool,
    /// Whether sessions of this agent can move between nodes (`moves.rs`).
    pub movable: bool,
    /// Whether the agent reports turns natively via OSC 7501.
    pub osc7501_turns: bool,
    /// Headless: the CLI writes the user's messages back to stdout (Claude's
    /// `--replay-user-messages`). Without it the daemon echoes them into the session's output,
    /// so the feed shows them and a replay of the log has them.
    pub echoes_input: bool,
    /// Headless: the CLI takes `control_request`s on stdin (interrupt, model, permission mode,
    /// `rewind_files`); the feed offers Stop, the pickers, Undo files and Fork only then.
    pub control_requests: bool,
}

const CLAUDE_CAPS: AgentCaps = AgentCaps {
    prompt_arg: PromptArg::Positional,
    user_prompt: true,
    permissions: Some(PermissionFlags {
        accept_edits: ("--permission-mode", "acceptEdits"),
        auto_mode: None,
        dont_ask_mode: Some(("--permission-mode", "dontAsk")),
        bypass: "--dangerously-skip-permissions",
    }),
    supports_model: true,
    supports_effort: true,
    effort_arg: Some(EffortArg::Flag("--effort")),
    supports_sandbox: false,
    supports_custom_agent: false,
    default_bypass: true,
    headless: true,
    headless_images: true,
    reports_cost: true,
    supports_fork_at: true,
    supports_no_settings: true,
    supports_sub_roles: false,
    effort_requires_model: false,
    pipeline_add_dir: true,
    pipeline_allowed_tools: true,
    has_transcript: true,
    movable: true,
    echoes_input: true,
    control_requests: true,
    osc7501_turns: false,
};

const AGY_CAPS: AgentCaps = AgentCaps {
    prompt_arg: PromptArg::Flag("-i"),
    user_prompt: true,
    permissions: Some(PermissionFlags {
        accept_edits: ("--mode", "accept-edits"),
        auto_mode: Some(("--mode", "auto")),
        dont_ask_mode: None,
        bypass: "--dangerously-skip-permissions",
    }),
    supports_model: true,
    supports_effort: true,
    effort_arg: Some(EffortArg::Flag("--effort")),
    supports_sandbox: true,
    supports_custom_agent: true,
    default_bypass: true,
    headless: true,
    headless_images: false,
    reports_cost: false,
    supports_fork_at: false,
    supports_no_settings: false,
    supports_sub_roles: true,
    effort_requires_model: true,
    pipeline_add_dir: true,
    pipeline_allowed_tools: false,
    has_transcript: true,
    movable: true,
    echoes_input: false,
    control_requests: false,
    osc7501_turns: true,
};

/// OpenAI Codex CLI: effort goes as `-c model_reasoning_effort=<v>` (`LaunchOpts::args`).
const CODEX_CAPS: AgentCaps = AgentCaps {
    prompt_arg: PromptArg::Trailing,
    user_prompt: true,
    permissions: Some(PermissionFlags {
        accept_edits: ("--sandbox", "workspace-write"),
        auto_mode: Some(("--ask-for-approval", "on-request")),
        dont_ask_mode: None,
        bypass: "--dangerously-bypass-approvals-and-sandbox",
    }),
    supports_model: true,
    supports_effort: true,
    effort_arg: Some(EffortArg::ConfigPrefix("-c", "model_reasoning_effort=")),
    supports_sandbox: false,
    supports_custom_agent: false,
    default_bypass: false,
    headless: true,
    headless_images: true,
    reports_cost: false,
    supports_fork_at: true,
    supports_no_settings: false,
    supports_sub_roles: false,
    effort_requires_model: false,
    pipeline_add_dir: false,
    pipeline_allowed_tools: false,
    has_transcript: true,
    movable: false,
    echoes_input: false,
    control_requests: true,
    osc7501_turns: false,
};

const OPENCODE_CAPS: AgentCaps = AgentCaps {
    prompt_arg: PromptArg::None,
    user_prompt: false,
    permissions: None,
    supports_model: false,
    supports_effort: false,
    effort_arg: None,
    supports_sandbox: false,
    supports_custom_agent: false,
    default_bypass: false,
    headless: false,
    headless_images: false,
    reports_cost: false,
    supports_fork_at: false,
    supports_no_settings: false,
    supports_sub_roles: false,
    effort_requires_model: false,
    pipeline_add_dir: false,
    pipeline_allowed_tools: false,
    has_transcript: false,
    movable: false,
    echoes_input: false,
    control_requests: false,
    osc7501_turns: false,
};

const ACP_CAPS: AgentCaps = AgentCaps {
    prompt_arg: PromptArg::None,
    user_prompt: true,
    permissions: None,
    supports_model: true,
    supports_effort: true,
    effort_arg: None,
    supports_sandbox: false,
    supports_custom_agent: false,
    default_bypass: false,
    headless: true,
    headless_images: true,
    reports_cost: true,
    supports_fork_at: false,
    supports_no_settings: false,
    supports_sub_roles: false,
    effort_requires_model: false,
    pipeline_add_dir: false,
    pipeline_allowed_tools: false,
    has_transcript: false,
    movable: false,
    echoes_input: false,
    control_requests: true,
    osc7501_turns: false,
};

const GENERIC_CAPS: AgentCaps = AgentCaps {
    prompt_arg: PromptArg::None,
    user_prompt: false,
    permissions: None,
    supports_model: false,
    supports_effort: false,
    effort_arg: None,
    supports_sandbox: false,
    supports_custom_agent: false,
    default_bypass: false,
    headless: false,
    headless_images: false,
    reports_cost: false,
    supports_fork_at: false,
    supports_no_settings: false,
    supports_sub_roles: false,
    effort_requires_model: false,
    pipeline_add_dir: false,
    pipeline_allowed_tools: false,
    has_transcript: false,
    movable: false,
    echoes_input: false,
    control_requests: false,
    osc7501_turns: false,
};

impl AgentKind {
    /// Resolves the agent family from a profile or assignment name.
    pub fn from_name(name: &str) -> Self {
        if name.starts_with("claude") {
            Self::Claude
        } else if name == "agy" || name.starts_with("agy-") || name.starts_with("agy_") {
            Self::Agy
        } else if name == "codex" || name.starts_with("codex-") || name.starts_with("codex_") {
            Self::Codex
        } else if name.starts_with("opencode") {
            Self::Opencode
        } else {
            Self::Generic
        }
    }

    /// Parses a wire kebab-case agent family string, falling back to `Generic` for unknown
    /// future values so older clients remain compatible with newer daemons.
    pub fn from_wire_lossy(value: &str) -> Self {
        match value {
            "claude" => Self::Claude,
            "agy" => Self::Agy,
            "codex" => Self::Codex,
            "opencode" => Self::Opencode,
            "acp" => Self::Acp,
            "generic" => Self::Generic,
            _ => Self::Generic,
        }
    }

    /// Canonical config/client owner identifier for this agent family (`"protoagent"` for `Generic`).
    pub const fn config_client_name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Acp => "acp",
            Self::Generic => "protoagent",
        }
    }

    /// Static domain capabilities of this agent family.
    pub const fn caps(self) -> &'static AgentCaps {
        match self {
            Self::Claude => &CLAUDE_CAPS,
            Self::Agy => &AGY_CAPS,
            Self::Codex => &CODEX_CAPS,
            Self::Opencode => &OPENCODE_CAPS,
            Self::Acp => &ACP_CAPS,
            Self::Generic => &GENERIC_CAPS,
        }
    }

    /// Whether `model` is a composite/orchestrator model that delegates to sub-roles
    /// (planner + worker) rather than taking a single `--effort` flag.
    pub fn model_has_sub_roles(self, model: &str) -> bool {
        self.caps().supports_sub_roles && model.contains("orchestrator")
    }

    /// Whether `model` is syntactically valid and belongs to this agent family.
    ///
    /// An empty string always represents the agent's default model and is accepted.
    pub fn accepts_model(self, model: &str) -> bool {
        if model.is_empty() {
            return true;
        }
        if model.chars().any(char::is_whitespace) {
            return false;
        }
        match self {
            Self::Claude => !model.starts_with("gemini-") && !model.starts_with("gpt-"),
            Self::Agy => {
                !matches!(model, "opus" | "sonnet" | "haiku" | "fable")
                    && !model.starts_with("gpt-")
            }
            Self::Codex => {
                !matches!(model, "opus" | "sonnet" | "haiku" | "fable")
                    && !model.starts_with("gemini-")
                    && !model.starts_with("claude-")
            }
            Self::Acp => true,
            Self::Opencode | Self::Generic => false,
        }
    }

    /// Whether `effort` is supported by this agent family (empty string = default/auto).
    pub fn accepts_effort(self, effort: &str) -> bool {
        if effort.is_empty() {
            return true;
        }
        match self {
            Self::Codex => !matches!(effort, "xhigh" | "max"),
            Self::Claude | Self::Agy | Self::Opencode | Self::Acp | Self::Generic => true,
        }
    }

    /// Whether `model` supports `--effort` for this agent family.
    ///
    /// For agents with `effort_requires_model` (Agy), default (`""`) and orchestrator models
    /// reject `--effort` on the CLI.
    pub fn model_supports_effort(self, model: &str) -> bool {
        let caps = self.caps();
        if !caps.supports_effort || self.model_has_sub_roles(model) {
            return false;
        }
        !(caps.effort_requires_model && model.is_empty())
    }

    /// How `Assignment::prompt` is placed on the command line for a resolved `kind` and
    /// profile name (special-casing `sh`, which carries pipeline `run` commands via
    /// `Assignment::prompt` as a positional argument, and an unset `""` agent in test fixtures).
    pub fn prompt_arg_for_kind(kind: Self, agent: &str) -> PromptArg {
        if agent.is_empty() || agent == "sh" {
            PromptArg::Positional
        } else {
            kind.caps().prompt_arg
        }
    }

    /// How `Assignment::prompt` is placed on the command line when only the profile name is known.
    pub fn prompt_arg_for(agent: &str) -> PromptArg {
        Self::prompt_arg_for_kind(Self::from_name(agent), agent)
    }

    /// CLI flags for an interactive headless session over NDJSON pipes.
    pub const fn headless_interactive_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--replay-user-messages",
                "--include-partial-messages",
                "--permission-prompt-tool",
                "stdio",
            ],
            Self::Agy => &[
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ],
            Self::Codex | Self::Opencode | Self::Acp | Self::Generic => &[],
        }
    }

    /// One NDJSON user message line written to stdin of an interactive headless session.
    pub fn headless_user_message(self, text: &str) -> String {
        self.headless_user_message_with_images(text, &[])
    }

    /// One NDJSON user message line, optionally carrying base64-encoded images
    /// `(media_type, base64_data)` for agents with `AgentCaps::headless_images`.
    pub fn headless_user_message_with_images(
        self,
        text: &str,
        images: &[(String, String)],
    ) -> String {
        let msg = match self {
            Self::Agy => serde_json::json!({
                "event": "user",
                "message": {"content": text},
            }),
            Self::Claude | Self::Codex | Self::Opencode | Self::Acp | Self::Generic => {
                if !self.caps().headless_images || images.is_empty() {
                    serde_json::json!({
                        "type": "user",
                        "message": {"role": "user", "content": text},
                        "parent_tool_use_id": null,
                        "session_id": "",
                    })
                } else {
                    let mut blocks: Vec<serde_json::Value> = images
                        .iter()
                        .map(|(media, data)| {
                            serde_json::json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": media,
                                    "data": data,
                                }
                            })
                        })
                        .collect();
                    if !text.is_empty() {
                        blocks.push(serde_json::json!({"type": "text", "text": text}));
                    }
                    serde_json::json!({
                        "type": "user",
                        "message": {"role": "user", "content": blocks},
                        "parent_tool_use_id": null,
                        "session_id": "",
                    })
                }
            }
        };
        format!("{msg}\n")
    }
}

/// Deserializes an optional [`AgentKind`] lossily on the wire so newer daemons advertising a
/// newly added agent family do not break older clients.
pub(crate) fn deserialize_agent_kind_opt<'de, D>(de: D) -> Result<Option<AgentKind>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(de)?;
    Ok(opt.as_deref().map(AgentKind::from_wire_lossy))
}
