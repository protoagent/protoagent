//! Pipeline requests (docs/components/pipeline.md §6). The engine lands in T6; until then
//! every method answers [`NotImplemented`], sent as `ERR_NOT_IMPLEMENTED`.

use crate::manager::Manager;
use protoagent_protocol::RunVerb;

/// The daemon knows the request but has no pipeline engine yet.
#[derive(Debug, thiserror::Error)]
#[error("pipelines are not implemented in this daemon")]
pub struct NotImplemented;

// shortcut: every method is a stub, replace with the engine in T6 (#175)
impl Manager {
    pub fn pipelines(&self, _workdir: &str) -> anyhow::Result<serde_json::Value> {
        Err(NotImplemented.into())
    }

    pub fn run_start(
        &self,
        _workdir: &str,
        _pipeline: &str,
        _task: &str,
        _trust: bool,
    ) -> anyhow::Result<serde_json::Value> {
        Err(NotImplemented.into())
    }

    pub fn runs(&self, _workdir: &str) -> anyhow::Result<serde_json::Value> {
        Err(NotImplemented.into())
    }

    pub fn run_action(
        &self,
        _workdir: &str,
        _run: &str,
        _verb: RunVerb,
        _reason: &str,
    ) -> anyhow::Result<()> {
        Err(NotImplemented.into())
    }

    pub fn run_delete(&self, _workdir: &str, _run: &str) -> anyhow::Result<()> {
        Err(NotImplemented.into())
    }

    pub fn handoff(&self, _name: &str, _blocked: Option<String>) -> anyhow::Result<()> {
        Err(NotImplemented.into())
    }
}
