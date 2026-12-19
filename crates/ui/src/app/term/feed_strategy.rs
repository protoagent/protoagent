//! Strategy pattern for per-agent feed composer defaults and control actions (model, effort, stop).
//!
//! Every agent family resolves to a zero-sized `&'static dyn FeedStrategy` via [`for_agent`]:
//! - [`ControlRequestStrategy`]: live `control_request` over stdin (e.g. Claude)
//! - [`CliRestartStrategy`]: persists updated CLI flags via `LaunchOpts` and restarts the session
//!   (e.g. Agy, Codex)
//! - [`ReadOnlyStrategy`]: no model/effort controls (e.g. Opencode, Generic)

use super::feed_control::{apply_args_and_restart, stop_session};
use super::{control, Assignment, Msg, SessionKey, Task, TermMsg};
use crate::views::feed::ComposerDefaults;
use crate::workspace::{ModelOpt, SubModelRole};
use protoagent_core::agent::AgentKind;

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
