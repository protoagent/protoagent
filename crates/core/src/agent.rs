//! Agent families and static domain capabilities (re-exported from `protoagent-protocol`).
//!
//! Resolution from a loaded [`Profile`] lives here because `Profile` is defined in `protoagent-core`.

use crate::profiles::Profile;
pub use protoagent_protocol::agent::{AgentCaps, AgentKind, EffortArg, PermissionFlags, PromptArg};

/// Resolves the agent family from a loaded [`Profile`], preferring an explicit [`Profile::family`],
/// then `detect.kind`, and finally falling back to `AgentKind::from_name(&profile.name)`.
pub fn for_profile(profile: &Profile) -> AgentKind {
    profile.kind()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{DetectCfg, DetectKind};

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
            for_profile(&Profile::builtin("claude").unwrap()),
            AgentKind::Claude
        );
        assert_eq!(
            for_profile(&Profile::builtin("agy").unwrap()),
            AgentKind::Agy
        );
        assert_eq!(
            for_profile(&Profile::builtin("opencode").unwrap()),
            AgentKind::Opencode
        );
        assert_eq!(
            for_profile(&Profile::builtin("shell").unwrap()),
            AgentKind::Generic
        );
    }

    #[test]
    fn custom_profile_family_overrides_name_and_detect_kind() {
        let with_family = Profile {
            name: "work".into(),
            family: Some(AgentKind::Claude),
            launch: "claude-wrapper".into(),
            detect: DetectCfg {
                kind: DetectKind::None,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(with_family.kind(), AgentKind::Claude);
        assert_eq!(for_profile(&with_family), AgentKind::Claude);

        let with_detect = Profile {
            name: "work".into(),
            family: None,
            launch: "claude-wrapper".into(),
            detect: DetectCfg {
                kind: DetectKind::FileGlob,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(with_detect.kind(), AgentKind::Claude);
        assert_eq!(for_profile(&with_detect), AgentKind::Claude);

        let override_detect = Profile {
            name: "work".into(),
            family: Some(AgentKind::Agy),
            launch: "agy-wrapper".into(),
            detect: DetectCfg {
                kind: DetectKind::FileGlob,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(override_detect.kind(), AgentKind::Agy);
    }

    #[test]
    fn prompt_arg_handles_sh_separately_from_user_prompt() {
        assert_eq!(AgentKind::prompt_arg_for("sh"), PromptArg::Positional);
        assert!(!AgentKind::from_name("sh").caps().user_prompt);
        assert_eq!(AgentKind::prompt_arg_for("claude"), PromptArg::Positional);
        assert_eq!(AgentKind::prompt_arg_for("agy"), PromptArg::Flag("-i"));
        assert_eq!(AgentKind::prompt_arg_for("opencode"), PromptArg::None);
        assert_eq!(
            AgentKind::prompt_arg_for_kind(AgentKind::Claude, "work"),
            PromptArg::Positional
        );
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

    #[test]
    fn capability_flags_match_agent_families() {
        let claude = AgentKind::Claude.caps();
        assert!(claude.headless_images);
        assert!(claude.supports_fork_at);
        assert!(claude.supports_no_settings);
        assert!(!claude.supports_sub_roles);
        assert!(!claude.effort_requires_model);

        let agy = AgentKind::Agy.caps();
        assert!(!agy.headless_images);
        assert!(!agy.supports_fork_at);
        assert!(!agy.supports_no_settings);
        assert!(agy.supports_sub_roles);
        assert!(agy.effort_requires_model);

        let codex = AgentKind::Codex.caps();
        assert!(codex.headless);
        assert!(codex.headless_images);
        assert!(codex.supports_fork_at);
        assert!(codex.control_requests);
        assert!(!codex.supports_no_settings);
        assert!(!codex.supports_sub_roles);
        assert!(!codex.effort_requires_model);

        for kind in [AgentKind::Opencode, AgentKind::Generic] {
            let caps = kind.caps();
            assert!(!caps.headless_images);
            assert!(!caps.supports_fork_at);
            assert!(!caps.supports_no_settings);
            assert!(!caps.supports_sub_roles);
            assert!(!caps.effort_requires_model);
        }
    }

    #[test]
    fn config_client_name_maps_all_agent_kinds() {
        assert_eq!(AgentKind::Claude.config_client_name(), "claude");
        assert_eq!(AgentKind::Agy.config_client_name(), "agy");
        assert_eq!(AgentKind::Codex.config_client_name(), "codex");
        assert_eq!(AgentKind::Opencode.config_client_name(), "opencode");
        assert_eq!(AgentKind::Generic.config_client_name(), "protoagent");
    }

    #[test]
    fn effort_arg_and_reports_cost_match_agent_families() {
        assert!(AgentKind::Claude.caps().reports_cost);
        assert_eq!(
            AgentKind::Claude.caps().effort_arg,
            Some(EffortArg::Flag("--effort"))
        );

        assert!(!AgentKind::Agy.caps().reports_cost);
        assert_eq!(
            AgentKind::Agy.caps().effort_arg,
            Some(EffortArg::Flag("--effort"))
        );

        assert!(!AgentKind::Codex.caps().reports_cost);
        assert_eq!(
            AgentKind::Codex.caps().effort_arg,
            Some(EffortArg::ConfigPrefix("-c", "model_reasoning_effort="))
        );

        for kind in [AgentKind::Opencode, AgentKind::Generic] {
            assert!(!kind.caps().reports_cost);
            assert_eq!(kind.caps().effort_arg, None);
        }
    }

    #[test]
    fn accepts_model_and_effort_isolate_family_values() {
        for kind in [
            AgentKind::Claude,
            AgentKind::Agy,
            AgentKind::Codex,
            AgentKind::Opencode,
            AgentKind::Generic,
        ] {
            assert!(kind.accepts_model(""));
            assert!(kind.accepts_effort(""));
        }

        assert!(AgentKind::Claude.accepts_model("opus"));
        assert!(!AgentKind::Claude.accepts_model("gemini-4-neon"));
        assert!(!AgentKind::Claude.accepts_model("gpt-5"));
        assert!(!AgentKind::Claude.accepts_model("bad model"));
        assert!(AgentKind::Claude.accepts_effort("xhigh"));
        assert!(AgentKind::Claude.accepts_effort("max"));

        assert!(AgentKind::Agy.accepts_model("gemini-4-neon"));
        assert!(AgentKind::Agy.accepts_model("claude-opus-5-5"));
        assert!(!AgentKind::Agy.accepts_model("opus"));
        assert!(!AgentKind::Agy.accepts_model("gpt-5"));
        assert!(!AgentKind::Agy.accepts_model("Gemini 4 Neon"));
        assert!(AgentKind::Agy.accepts_effort("xhigh"));
        assert!(AgentKind::Agy.accepts_effort("max"));

        assert!(AgentKind::Codex.accepts_model("gpt-5-codex"));
        assert!(!AgentKind::Codex.accepts_model("opus"));
        assert!(!AgentKind::Codex.accepts_model("gemini-4-neon"));
        assert!(!AgentKind::Codex.accepts_model("claude-opus-5-5"));
        assert!(AgentKind::Codex.accepts_effort("high"));
        assert!(!AgentKind::Codex.accepts_effort("xhigh"));
        assert!(!AgentKind::Codex.accepts_effort("max"));

        for kind in [AgentKind::Opencode, AgentKind::Generic] {
            assert!(!kind.accepts_model("opus"));
            assert!(!kind.accepts_model("gpt-5"));
        }
    }
}
