//! Strategy pattern for per-agent feed composer defaults and control actions (model, effort, stop).
//!
//! Every agent family resolves to a zero-sized `&'static dyn FeedStrategy` via [`for_transport`]
//! or [`for_agent`]:
//! - [`AcpFeedStrategy`]: capability-driven strategy for `HeadlessTransport::Acp | CodexAppServer | PiRpc`
//!   (reads `SessionCapabilities`, `config_options`, and `commands_update` from `Init`; zero `AgentKind`
//!   branching; `16 ms` coalescing, hidden-tab sleep, active-item incremental markdown, `scope_id`
//!   grouping, `TurnReplace`/`FeedReset`, lazy `BlobGet`/`BlobPut`)
//! - [`ControlRequestStrategy`]: live `control_request` over stdin (e.g. Claude)
//! - [`CliRestartStrategy`]: persists updated CLI flags via `LaunchOpts` and restarts the session
//!   (e.g. Agy, Codex)
//! - [`ReadOnlyStrategy`]: no model/effort controls (e.g. Opencode, Generic)

use super::feed_control::{apply_args_and_restart, stop_session};
use super::{control, Assignment, Msg, SessionKey, Task, TermMsg};
use crate::views::feed::ComposerDefaults;
use crate::workspace::{ModelOpt, SubModelRole};
use protoagent_core::agent::AgentKind;
use protoagent_core::feed::{Feed, Item};
use protoagent_protocol::agent::HeadlessTransport;
use protoagent_protocol::events::{NormalizedConfigOption, SessionCapabilities};
use std::time::Duration;

/// Frame-paced coalescing interval (`16 ms`, `<= 60 Hz`) for streaming ACP deltas.
pub(crate) const ACP_COALESCE_INTERVAL: Duration = Duration::from_millis(16);

/// Borrowed per-node dynamic model catalogs owned by `App::launch`.
///
/// Passed to [`FeedStrategy::composer_defaults`] so adding a new client's dynamic model cache
/// does not change the trait signature.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelCatalogs<'a> {
    pub node: Option<&'a std::collections::HashMap<AgentKind, protoagent_protocol::AgentCatalog>>,
}

impl<'a> ModelCatalogs<'a> {
    pub fn models(&self, kind: AgentKind) -> &'a [protoagent_protocol::CatalogModel] {
        self.node
            .and_then(|m| m.get(&kind))
            .map(|c| c.models.as_slice())
            .unwrap_or(&[])
    }
}

/// Per-agent strategy for feed composer catalog derivation and session control actions.
pub(crate) trait FeedStrategy: Sync {
    /// Whether this client fetches a live model/command catalog over `control_request`.
    fn supports_live_catalog(&self) -> bool {
        false
    }

    /// Purely derives composer model catalog and CLI defaults from resolved `kind` + `Assignment`.
    fn composer_defaults(
        &self,
        kind: AgentKind,
        assignment: &Assignment,
        catalogs: ModelCatalogs<'_>,
    ) -> ComposerDefaults {
        default_cli_catalog(kind, assignment, catalogs)
    }

    /// Applies a model change for the given session.
    fn set_model(
        &self,
        kind: AgentKind,
        session: SessionKey,
        workdir: &str,
        assignment: &Assignment,
        model: String,
    ) -> Task<Msg>;

    /// Applies an effort level change for the given session.
    fn set_effort(
        &self,
        kind: AgentKind,
        session: SessionKey,
        workdir: &str,
        assignment: &Assignment,
        level: String,
    ) -> Task<Msg>;

    /// Applies a sub-role model+effort override for a composite model.
    fn set_sub_model(
        &self,
        _kind: AgentKind,
        _session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        _role: SubModelRole,
        _model: String,
    ) -> Task<Msg> {
        Task::none()
    }

    /// Interrupts the active turn (defaults to SIGINT for non-control-request agents).
    fn stop(&self, session: SessionKey) -> Task<Msg> {
        stop_session(session, false)
    }
}

/// Resolves the [`FeedStrategy`] for an explicit headless transport.
///
/// Selects [`AcpFeedStrategy`] for `Acp`, `CodexAppServer`, and `PiRpc` regardless of
/// `AgentKind` (capability-driven UI invariant).
pub(crate) fn for_transport(
    transport: Option<HeadlessTransport>,
    kind: AgentKind,
) -> &'static dyn FeedStrategy {
    match transport {
        Some(
            HeadlessTransport::Acp | HeadlessTransport::CodexAppServer | HeadlessTransport::PiRpc,
        ) => &AcpFeedStrategy,
        Some(HeadlessTransport::StreamJson) | None => for_agent(kind),
    }
}

/// Resolves the [`FeedStrategy`] for an agent family.
pub(crate) fn for_agent(kind: AgentKind) -> &'static dyn FeedStrategy {
    let caps = kind.caps();
    if caps.control_requests {
        &ControlRequestStrategy
    } else if caps.supports_model || caps.supports_effort {
        &CliRestartStrategy
    } else {
        &ReadOnlyStrategy
    }
}

/// Capability-driven strategy for canonical ACP / CodexAppServer / PiRpc sessions.
///
/// Never branches on `AgentKind`; reads [`SessionCapabilities`], `config_options`, and
/// `commands_update` strictly from the session's [`Feed`].
pub(crate) struct AcpFeedStrategy;

impl AcpFeedStrategy {
    /// Derives composer defaults strictly from `feed.capabilities` and `feed.config_options`.
    pub(crate) fn composer_defaults_from_feed(feed: &Feed) -> ComposerDefaults {
        let caps = feed.capabilities.as_ref();
        let can_model = caps.is_none_or(|c| c.can_set_model);
        let can_effort = caps.is_some_and(|c| c.can_set_effort)
            || feed
                .config_options
                .iter()
                .any(|o| o.category == "thought_level" || o.category == "effort");

        let effort_opt = feed
            .config_options
            .iter()
            .find(|o| o.category == "thought_level" || o.category == "effort");
        let effort_levels: Vec<String> = if can_effort {
            effort_opt
                .map(|o| o.choices.iter().map(|c| c.value.clone()).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let effort = if can_effort {
            effort_opt.and_then(|o| o.current_value.clone())
        } else {
            None
        };

        let model_opt = feed.config_options.iter().find(|o| o.category == "model");
        let models: Vec<ModelOpt> = if can_model {
            model_opt
                .map(|o| {
                    o.choices
                        .iter()
                        .map(|c| ModelOpt {
                            value: c.value.clone(),
                            resolved: c.value.clone(),
                            label: if c.label.is_empty() {
                                c.value.clone()
                            } else {
                                c.label.clone()
                            },
                            effort_levels: effort_levels.clone(),
                            sub_roles: &[],
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let model = if can_model {
            model_opt
                .and_then(|o| o.current_value.clone())
                .or_else(|| (!feed.model.is_empty()).then(|| feed.model.clone()))
        } else {
            None
        };

        ComposerDefaults {
            models,
            model,
            effort,
            effort_requires_model: false,
            sub_model_options: Vec::new(),
            sub_models: std::collections::HashMap::new(),
        }
    }

    /// Chooses `SetConfigOption` when `config_options` exposes `category`, else falls back to
    /// the typed `SetModel` / `SetEffort` variant.
    pub(crate) fn config_control(
        config_options: &[NormalizedConfigOption],
        category: &str,
        value: String,
    ) -> protoagent_protocol::SessionControl {
        if let Some(opt) = config_options.iter().find(|o| o.category == category) {
            protoagent_protocol::SessionControl::SetConfigOption {
                config_id: opt.id.clone(),
                value: serde_json::Value::String(value),
            }
        } else if category == "model" {
            protoagent_protocol::SessionControl::SetModel { model: value }
        } else {
            protoagent_protocol::SessionControl::SetEffort { effort: value }
        }
    }

    /// Returns whether an attachment action is permitted by `SessionCapabilities`.
    pub(crate) fn can_attach_images(caps: Option<&SessionCapabilities>) -> bool {
        caps.is_some_and(|c| c.supports_images)
    }

    /// Returns whether a tab should parse/rebuild markdown now or sleep (`items_rev` only).
    ///
    /// When `tab_visible == false`, increments `hidden_rev` and returns `false` so layout and
    /// markdown work are deferred until focus.
    pub(crate) fn should_rebuild_on_update(tab_visible: bool, hidden_rev: &mut u64) -> bool {
        if !tab_visible {
            *hidden_rev = hidden_rev.wrapping_add(1);
            return false;
        }
        true
    }

    /// Returns the single active trailing item index eligible for incremental markdown parsing.
    pub(crate) fn active_markdown_target(items: &[Item]) -> Option<usize> {
        let idx = items.len().checked_sub(1)?;
        matches!(items.get(idx), Some(Item::Text { .. })).then_some(idx)
    }
}

impl FeedStrategy for AcpFeedStrategy {
    fn supports_live_catalog(&self) -> bool {
        true
    }

    fn set_model(
        &self,
        _kind: AgentKind,
        session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        model: String,
    ) -> Task<Msg> {
        let req = protoagent_protocol::SessionControl::SetModel { model };
        control(session, req, TermMsg::FeedControlled)
    }

    fn set_effort(
        &self,
        _kind: AgentKind,
        session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        level: String,
    ) -> Task<Msg> {
        let req = protoagent_protocol::SessionControl::SetEffort {
            effort: level.clone(),
        };
        control(session, req, move |s, r| {
            TermMsg::FeedEffortSet(s, level, r)
        })
    }

    fn stop(&self, session: SessionKey) -> Task<Msg> {
        stop_session(session, true)
    }
}

/// Strategy for agents supporting live `control_request` over stdin (e.g. Claude).
struct ControlRequestStrategy;

impl FeedStrategy for ControlRequestStrategy {
    fn supports_live_catalog(&self) -> bool {
        true
    }

    fn set_model(
        &self,
        _kind: AgentKind,
        session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        model: String,
    ) -> Task<Msg> {
        let req = protoagent_protocol::SessionControl::SetModel { model };
        control(session, req, TermMsg::FeedControlled)
    }

    fn set_effort(
        &self,
        _kind: AgentKind,
        session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        level: String,
    ) -> Task<Msg> {
        let req = protoagent_protocol::SessionControl::SetEffort {
            effort: level.clone(),
        };
        control(session, req, move |s, r| {
            TermMsg::FeedEffortSet(s, level, r)
        })
    }

    fn stop(&self, session: SessionKey) -> Task<Msg> {
        stop_session(session, true)
    }
}

/// Strategy for agents configured via CLI flags that resume on restart (e.g. Agy, Codex).
struct CliRestartStrategy;

impl FeedStrategy for CliRestartStrategy {
    fn set_model(
        &self,
        kind: AgentKind,
        session: SessionKey,
        workdir: &str,
        assignment: &Assignment,
        model: String,
    ) -> Task<Msg> {
        let caps = kind.caps();
        if !caps.supports_model {
            return Task::none();
        }
        let mut opts = crate::persist::LaunchOpts::from_args_for(&assignment.args, kind);
        opts.model = model.clone();
        opts.sanitize_for_kind(kind);
        let new_args = opts.args_for(kind);
        apply_args_and_restart(session, workdir.to_string(), new_args, move |s, r| {
            TermMsg::FeedControlled(s, r.map(|_| serde_json::json!({ "model": model })))
        })
    }

    fn set_effort(
        &self,
        kind: AgentKind,
        session: SessionKey,
        workdir: &str,
        assignment: &Assignment,
        level: String,
    ) -> Task<Msg> {
        let mut opts = crate::persist::LaunchOpts::from_args_for(&assignment.args, kind);
        if !kind.model_supports_effort(&opts.model) {
            return Task::none();
        }
        opts.effort = level.clone();
        let new_args = opts.args_for(kind);
        apply_args_and_restart(session, workdir.to_string(), new_args, move |s, r| {
            TermMsg::FeedEffortSet(s, level, r.map(|_| serde_json::Value::Null))
        })
    }

    fn set_sub_model(
        &self,
        kind: AgentKind,
        session: SessionKey,
        workdir: &str,
        assignment: &Assignment,
        role: SubModelRole,
        model: String,
    ) -> Task<Msg> {
        let mut opts = crate::persist::LaunchOpts::from_args_for(&assignment.args, kind);
        if !kind.model_has_sub_roles(&opts.model) {
            return Task::none();
        }
        match role {
            SubModelRole::Planner => opts.orchestrator_planner = model,
            SubModelRole::Executor => opts.orchestrator_executor = model,
        }
        opts.sanitize_for_kind(kind);
        let new_args = opts.args_for(kind);
        apply_args_and_restart(session, workdir.to_string(), new_args, |s, r| {
            TermMsg::FeedControlled(s, r.map(|_| serde_json::Value::Null))
        })
    }
}

/// Strategy for agents without model/effort controls (e.g. Opencode, Generic).
struct ReadOnlyStrategy;

impl FeedStrategy for ReadOnlyStrategy {
    fn composer_defaults(
        &self,
        _kind: AgentKind,
        _assignment: &Assignment,
        _catalogs: ModelCatalogs<'_>,
    ) -> ComposerDefaults {
        ComposerDefaults::default()
    }

    fn set_model(
        &self,
        _kind: AgentKind,
        _session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        _model: String,
    ) -> Task<Msg> {
        Task::none()
    }

    fn set_effort(
        &self,
        _kind: AgentKind,
        _session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        _level: String,
    ) -> Task<Msg> {
        Task::none()
    }
}

/// Shared pure derivation of model catalog, effort levels, and CLI defaults from `modal` +
/// `LaunchOpts::from_args_for`.
fn default_cli_catalog(
    kind: AgentKind,
    assignment: &Assignment,
    catalogs: ModelCatalogs<'_>,
) -> ComposerDefaults {
    let caps = kind.caps();
    let effort_levels: Vec<String> = if caps.supports_effort {
        crate::modal::effort_chips(kind)
            .iter()
            .filter(|(v, _)| !v.is_empty())
            .map(|(v, _)| (*v).to_string())
            .collect()
    } else {
        Vec::new()
    };
    let cat_models = catalogs.models(kind);
    let models: Vec<ModelOpt> = if caps.supports_model {
        crate::modal::model_chips(kind, cat_models)
            .into_iter()
            .filter(|(v, _)| !v.is_empty())
            .map(|(value, label)| {
                let model_efforts = if !kind.model_supports_effort(&value) {
                    Vec::new()
                } else {
                    cat_models
                        .iter()
                        .find(|m| m.id == value)
                        .filter(|m| !m.efforts.is_empty())
                        .map(|m| m.efforts.clone())
                        .unwrap_or_else(|| effort_levels.clone())
                };
                let sub_roles: &'static [SubModelRole] = if kind.model_has_sub_roles(&value) {
                    &[SubModelRole::Planner, SubModelRole::Executor]
                } else {
                    &[]
                };
                ModelOpt {
                    resolved: value.clone(),
                    value,
                    label,
                    effort_levels: model_efforts,
                    sub_roles,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let sub_model_options = if models.iter().any(|m| !m.sub_roles.is_empty()) {
        let mut opts = vec![ModelOpt {
            value: String::new(),
            resolved: String::new(),
            label: "Default".into(),
            effort_levels: Vec::new(),
            sub_roles: &[],
        }];
        for m in &models {
            if !m.sub_roles.is_empty() {
                continue;
            }
            for eff in &m.effort_levels {
                let id = format!("{}-{eff}", m.value);
                opts.push(ModelOpt {
                    resolved: id.clone(),
                    value: id,
                    label: format!("{} ({})", m.label, format_effort_label(eff)),
                    effort_levels: Vec::new(),
                    sub_roles: &[],
                });
            }
        }
        opts
    } else {
        Vec::new()
    };
    let parsed = crate::persist::LaunchOpts::from_args_for(&assignment.args, kind);
    let has_model = !parsed.model.is_empty();
    let supports_effort = kind.model_supports_effort(&parsed.model);
    let mut sub_models = std::collections::HashMap::new();
    if kind.model_has_sub_roles(&parsed.model) {
        if !parsed.orchestrator_planner.is_empty() {
            sub_models.insert(SubModelRole::Planner, parsed.orchestrator_planner);
        }
        if !parsed.orchestrator_executor.is_empty() {
            sub_models.insert(SubModelRole::Executor, parsed.orchestrator_executor);
        }
    }
    ComposerDefaults {
        models,
        model: has_model.then_some(parsed.model),
        effort: (!parsed.effort.is_empty() && supports_effort).then_some(parsed.effort),
        effort_requires_model: caps.effort_requires_model,
        sub_model_options,
        sub_models,
    }
}

fn format_effort_label(eff: &str) -> &str {
    match eff {
        "none" => "None",
        "low" => "Low",
        "medium" => "Med",
        "high" => "High",
        "xhigh" => "XHigh",
        "max" => "Max",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_protocol::events::{ConfigOptionChoice, SlashCommandInfo};

    #[test]
    fn feed_strategy_selects_acp_for_canonical_transports() {
        for t in [
            HeadlessTransport::Acp,
            HeadlessTransport::CodexAppServer,
            HeadlessTransport::PiRpc,
        ] {
            let s = for_transport(Some(t), AgentKind::Generic);
            assert!(s.supports_live_catalog());
        }
        assert!(
            for_transport(Some(HeadlessTransport::StreamJson), AgentKind::Claude)
                .supports_live_catalog()
        );
        assert!(!for_transport(None, AgentKind::Opencode).supports_live_catalog());
    }

    #[test]
    fn feed_acp_reads_capabilities_config_options_and_commands_from_init() {
        use protoagent_protocol::events::CanonicalEvent;
        let mut feed = Feed::default();
        let caps = SessionCapabilities {
            can_set_model: true,
            can_set_effort: true,
            supports_images: true,
            ..Default::default()
        };
        let opts = vec![
            NormalizedConfigOption {
                id: "model_id".into(),
                category: "model".into(),
                label: "Model".into(),
                current_value: Some("m2".into()),
                choices: vec![
                    ConfigOptionChoice {
                        value: "m1".into(),
                        label: "Model One".into(),
                        description: None,
                    },
                    ConfigOptionChoice {
                        value: "m2".into(),
                        label: "Model Two".into(),
                        description: None,
                    },
                ],
            },
            NormalizedConfigOption {
                id: "effort_id".into(),
                category: "thought_level".into(),
                label: "Effort".into(),
                current_value: Some("high".into()),
                choices: vec![
                    ConfigOptionChoice {
                        value: "low".into(),
                        label: "Low".into(),
                        description: None,
                    },
                    ConfigOptionChoice {
                        value: "high".into(),
                        label: "High".into(),
                        description: None,
                    },
                ],
            },
        ];
        feed.apply_event(
            None,
            &CanonicalEvent::Init {
                agent_name: "test".into(),
                agent_version: None,
                session_id: "s1".into(),
                capabilities: caps.clone(),
                config_options: opts.clone(),
                auth_methods: vec![],
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::CommandsUpdate {
                commands: vec![SlashCommandInfo {
                    name: "/compact".into(),
                    description: "Compact context".into(),
                    input_hint: None,
                }],
            },
        );
        let defs = AcpFeedStrategy::composer_defaults_from_feed(&feed);
        assert_eq!(defs.model.as_deref(), Some("m2"));
        assert_eq!(defs.effort.as_deref(), Some("high"));
        assert_eq!(defs.models.len(), 2);
        assert_eq!(feed.acp_commands.len(), 1);
        assert_eq!(feed.slash_commands, vec!["/compact"]);
        assert!(AcpFeedStrategy::can_attach_images(
            feed.capabilities.as_ref()
        ));
        assert!(!AcpFeedStrategy::can_attach_images(None));

        let ctrl = AcpFeedStrategy::config_control(&opts, "model", "m1".into());
        assert!(matches!(
            ctrl,
            protoagent_protocol::SessionControl::SetConfigOption { config_id, .. }
                if config_id == "model_id"
        ));
    }

    #[test]
    fn feed_acp_hidden_tab_sleep_and_active_markdown_target() {
        let mut rev = 0;
        assert!(!AcpFeedStrategy::should_rebuild_on_update(false, &mut rev));
        assert_eq!(rev, 1);
        assert!(AcpFeedStrategy::should_rebuild_on_update(true, &mut rev));
        assert_eq!(rev, 1);

        let mut feed = Feed::default();
        feed.apply_event(
            None,
            &protoagent_protocol::events::CanonicalEvent::User {
                text: "q".into(),
                attachments: vec![],
            },
        );
        feed.apply_event(
            None,
            &protoagent_protocol::events::CanonicalEvent::TextDelta {
                text: "a".into(),
                message_id: None,
            },
        );
        assert_eq!(
            AcpFeedStrategy::active_markdown_target(&feed.items),
            Some(1)
        );
        assert_eq!(ACP_COALESCE_INTERVAL, Duration::from_millis(16));
    }
}
