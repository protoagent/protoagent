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
use crate::workspace::ModelOpt;
use protoagent_core::agent::AgentKind;

/// Borrowed dynamic model catalogs owned by `App::launch`.
///
/// Passed to [`FeedStrategy::composer_defaults`] so adding a new client's dynamic model cache
/// does not change the trait signature.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelCatalogs<'a> {
    pub agy: &'a [(String, String)],
}

/// Per-agent strategy for feed composer catalog derivation and session control actions.
pub(crate) trait FeedStrategy: Sync {
    /// Whether this client fetches a live model/command catalog over `control_request`.
    fn supports_live_catalog(&self) -> bool {
        false
    }

    /// Purely derives composer model catalog and CLI defaults from `Assignment` + cached catalogs.
    fn composer_defaults(
        &self,
        assignment: &Assignment,
        catalogs: ModelCatalogs<'_>,
    ) -> ComposerDefaults {
        default_cli_catalog(assignment, catalogs)
    }

    /// Applies a model change for the given session.
    fn set_model(
        &self,
        session: SessionKey,
        workdir: &str,
        assignment: &Assignment,
        model: String,
    ) -> Task<Msg>;

    /// Applies an effort level change for the given session.
    fn set_effort(
        &self,
        session: SessionKey,
        workdir: &str,
        assignment: &Assignment,
        level: String,
    ) -> Task<Msg>;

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
        session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        model: String,
    ) -> Task<Msg> {
        let req = serde_json::json!({ "subtype": "set_model", "model": model });
        control(session, req, TermMsg::FeedControlled)
    }

    fn set_effort(
        &self,
        session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        level: String,
    ) -> Task<Msg> {
        let req = serde_json::json!({
            "subtype": "apply_flag_settings",
            "settings": { "effortLevel": level },
        });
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
        session: SessionKey,
        workdir: &str,
        assignment: &Assignment,
        model: String,
    ) -> Task<Msg> {
        let caps = AgentKind::from_name(&assignment.agent).caps();
        if !caps.supports_model {
            return Task::none();
        }
        let mut opts = crate::persist::LaunchOpts::from_args(&assignment.args, &assignment.agent);
        opts.model = model.clone();
        let new_args = opts.args(&assignment.agent);
        apply_args_and_restart(session, workdir.to_string(), new_args, move |s, r| {
            TermMsg::FeedControlled(s, r.map(|_| serde_json::json!({ "model": model })))
        })
    }

    fn set_effort(
        &self,
        session: SessionKey,
        workdir: &str,
        assignment: &Assignment,
        level: String,
    ) -> Task<Msg> {
        let caps = AgentKind::from_name(&assignment.agent).caps();
        if !caps.supports_effort {
            return Task::none();
        }
        let mut opts = crate::persist::LaunchOpts::from_args(&assignment.args, &assignment.agent);
        opts.effort = level.clone();
        let new_args = opts.args(&assignment.agent);
        apply_args_and_restart(session, workdir.to_string(), new_args, move |s, r| {
            TermMsg::FeedEffortSet(s, level, r.map(|_| serde_json::Value::Null))
        })
    }
}

/// Strategy for agents without model/effort controls (e.g. Opencode, Generic).
struct ReadOnlyStrategy;

impl FeedStrategy for ReadOnlyStrategy {
    fn composer_defaults(
        &self,
        _assignment: &Assignment,
        _catalogs: ModelCatalogs<'_>,
    ) -> ComposerDefaults {
        ComposerDefaults::default()
    }

    fn set_model(
        &self,
        _session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        _model: String,
    ) -> Task<Msg> {
        Task::none()
    }

    fn set_effort(
        &self,
        _session: SessionKey,
        _workdir: &str,
        _assignment: &Assignment,
        _level: String,
    ) -> Task<Msg> {
        Task::none()
    }
}

/// Shared pure derivation of model catalog, effort levels, and CLI defaults from `modal` +
/// `LaunchOpts::from_args`.
fn default_cli_catalog(assignment: &Assignment, catalogs: ModelCatalogs<'_>) -> ComposerDefaults {
    let kind = AgentKind::from_name(&assignment.agent);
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
    let models: Vec<ModelOpt> = if caps.supports_model {
        crate::modal::model_chips(kind, catalogs.agy)
            .into_iter()
            .filter(|(v, _)| !v.is_empty())
            .map(|(value, label)| ModelOpt {
                resolved: value.clone(),
                value,
                label,
                effort_levels: effort_levels.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };
    let parsed = crate::persist::LaunchOpts::from_args(&assignment.args, &assignment.agent);
    ComposerDefaults {
        models,
        model: (!parsed.model.is_empty()).then_some(parsed.model),
        effort: (!parsed.effort.is_empty()).then_some(parsed.effort),
    }
}
