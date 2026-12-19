//! Agent families and static domain capabilities.
//!
//! Each CLI agent family (`Claude`, `Agy`, `Codex`, `Opencode`, `Generic`) declares its CLI mechanics
//! and capabilities in one place (`AgentCaps`). UI labels and model chips live in `protoagent-ui`,
//! not here.

use crate::profiles::{DetectKind, Profile};
use serde::{Deserialize, Serialize};

/// Known CLI agent families. Adding a variant causes the compiler to flag every match across
/// `core`, `daemon`, `cli`, and `ui` that must decide how the new agent behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    Claude,
    Agy,
    Codex,
    Opencode,
    Generic,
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
    /// Whether `--sandbox` is supported.
    pub supports_sandbox: bool,
    /// Whether custom `--agent <name>` profiles are supported.
    pub supports_custom_agent: bool,
    /// Whether `protoagent new -a <agent>` defaults to bypass permissions.
    pub default_bypass: bool,
    /// Whether headless (`stream-json`) mode is supported.
    pub headless: bool,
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
    supports_sandbox: false,
    supports_custom_agent: false,
    default_bypass: true,
    headless: true,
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
    supports_sandbox: true,
    supports_custom_agent: true,
    default_bypass: true,
    headless: true,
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
    supports_sandbox: false,
    supports_custom_agent: false,
    default_bypass: false,
    headless: false,
    pipeline_add_dir: false,
    pipeline_allowed_tools: false,
    has_transcript: true,
    movable: false,
    echoes_input: false,
    control_requests: false,
    osc7501_turns: false,
};

const OPENCODE_CAPS: AgentCaps = AgentCaps {
    prompt_arg: PromptArg::None,
    user_prompt: false,
    permissions: None,
    supports_model: false,
    supports_effort: false,
    supports_sandbox: false,
    supports_custom_agent: false,
    default_bypass: false,
    headless: false,
    pipeline_add_dir: false,
    pipeline_allowed_tools: false,
    has_transcript: false,
    movable: false,
    echoes_input: false,
    control_requests: false,
    osc7501_turns: false,
};

const GENERIC_CAPS: AgentCaps = AgentCaps {
    prompt_arg: PromptArg::None,
    user_prompt: false,
    permissions: None,
    supports_model: false,
    supports_effort: false,
    supports_sandbox: false,
    supports_custom_agent: false,
    default_bypass: false,
    headless: false,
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

    /// Resolves the agent family from a loaded [`Profile`].
    pub fn for_profile(profile: &Profile) -> Self {
        match profile.detect.kind {
            DetectKind::FileGlob => Self::Claude,
            DetectKind::Agy => Self::Agy,
            DetectKind::Codex => Self::Codex,
            DetectKind::Sqlite => Self::Opencode,
            DetectKind::None => Self::from_name(&profile.name),
        }
    }

    /// Static domain capabilities of this agent family.
    pub const fn caps(self) -> &'static AgentCaps {
        match self {
            Self::Claude => &CLAUDE_CAPS,
            Self::Agy => &AGY_CAPS,
            Self::Codex => &CODEX_CAPS,
            Self::Opencode => &OPENCODE_CAPS,
            Self::Generic => &GENERIC_CAPS,
        }
    }

    /// Whether `model` is a composite/orchestrator model that delegates to sub-roles
    /// (planner + worker) rather than taking a single `--effort` flag.
    pub fn model_has_sub_roles(self, model: &str) -> bool {
        matches!(self, Self::Agy) && model.contains("orchestrator")
    }

    /// Whether `model` supports `--effort` for this agent family.
    ///
    /// For `agy`, default (`""`) and orchestrator models reject `--effort` on the CLI.
    pub fn model_supports_effort(self, model: &str) -> bool {
        if !self.caps().supports_effort || self.model_has_sub_roles(model) {
            return false;
        }
        match self {
            Self::Agy => !model.is_empty(),
            _ => true,
        }
    }

    /// How `Assignment::prompt` is placed on the command line for `agent` (special-casing `sh`,
    /// which carries pipeline `run` commands via `Assignment::prompt` as a positional argument,
    /// and an unset `""` agent in test fixtures).
    pub fn prompt_arg_for(agent: &str) -> PromptArg {
        if agent.is_empty() || agent == "sh" {
            PromptArg::Positional
        } else {
            Self::from_name(agent).caps().prompt_arg
        }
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
            Self::Codex | Self::Opencode | Self::Generic => &[],
        }
    }

    /// CLI flags for a single-turn headless pipeline step (`stream-json` stdout).
    pub const fn headless_pipeline_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["-p", "--output-format", "stream-json", "--verbose"],
            Self::Agy => &["--output-format", "stream-json"],
            Self::Codex | Self::Opencode | Self::Generic => &[],
        }
    }

    /// One NDJSON user message line written to stdin of an interactive headless session.
    pub fn headless_user_message(self, text: &str) -> String {
        self.headless_user_message_with_images(text, &[])
    }

    /// One NDJSON user message line, optionally carrying base64-encoded images
    /// `(media_type, base64_data)` for agents that support multimodal content blocks (Claude).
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
            _ if images.is_empty() => serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": text},
                "parent_tool_use_id": null,
                "session_id": "",
            }),
            _ => {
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
        };
        format!("{msg}\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_by_name_and_profile() {
        assert_eq!(AgentKind::from_name("claude"), AgentKind::Claude);
        assert_eq!(AgentKind::from_name("claude-work"), AgentKind::Claude);
        assert_eq!(AgentKind::from_name("agy"), AgentKind::Agy);
        assert_eq!(AgentKind::from_name("agy-fast"), AgentKind::Agy);
        assert_eq!(AgentKind::from_name("opencode"), AgentKind::Opencode);
        assert_eq!(AgentKind::from_name("shell"), AgentKind::Generic);
        assert_eq!(AgentKind::from_name("sh"), AgentKind::Generic);
        assert_eq!(AgentKind::from_name("agyle"), AgentKind::Generic);

        assert_eq!(
            AgentKind::for_profile(&Profile::builtin("claude").unwrap()),
            AgentKind::Claude
        );
        assert_eq!(
            AgentKind::for_profile(&Profile::builtin("agy").unwrap()),
            AgentKind::Agy
        );
        assert_eq!(
            AgentKind::for_profile(&Profile::builtin("opencode").unwrap()),
            AgentKind::Opencode
        );
        assert_eq!(
            AgentKind::for_profile(&Profile::builtin("shell").unwrap()),
            AgentKind::Generic
        );
    }

    #[test]
    fn prompt_arg_handles_sh_separately_from_user_prompt() {
        assert_eq!(AgentKind::prompt_arg_for("sh"), PromptArg::Positional);
        assert!(!AgentKind::from_name("sh").caps().user_prompt);
        assert_eq!(AgentKind::prompt_arg_for("claude"), PromptArg::Positional);
        assert_eq!(AgentKind::prompt_arg_for("agy"), PromptArg::Flag("-i"));
        assert_eq!(AgentKind::prompt_arg_for("opencode"), PromptArg::None);
    }

    #[test]
    fn headless_user_message_encodes_images_for_claude() {
        let imgs = vec![("image/png".to_string(), "AAAA".to_string())];
        let line = AgentKind::Claude.headless_user_message_with_images("see this", &imgs);
        let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        let blocks = v["message"]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "image");
        assert_eq!(blocks[0]["source"]["data"], "AAAA");
        assert_eq!(blocks[1]["type"], "text");
        assert_eq!(blocks[1]["text"], "see this");
    }

    #[test]
    fn model_sub_roles_and_effort_isolated_per_agent() {
        assert!(AgentKind::Agy.model_has_sub_roles("gemini-pro-orchestrator-neon"));
        assert!(!AgentKind::Agy.model_supports_effort("gemini-pro-orchestrator-neon"));
        assert!(!AgentKind::Agy.model_supports_effort(""));
        assert!(AgentKind::Agy.model_supports_effort("gemini-4-neon"));

        // Other agents are unaffected even if a model string happens to contain "orchestrator".
        assert!(!AgentKind::Claude.model_has_sub_roles("orchestrator"));
        assert!(AgentKind::Claude.model_supports_effort("orchestrator"));
        assert!(!AgentKind::Codex.model_has_sub_roles("orchestrator"));
        assert!(AgentKind::Codex.model_supports_effort("orchestrator"));
        assert!(!AgentKind::Opencode.model_has_sub_roles("orchestrator"));
        assert!(!AgentKind::Opencode.model_supports_effort("orchestrator"));
    }
}
