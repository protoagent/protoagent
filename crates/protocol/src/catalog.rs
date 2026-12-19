//! Node-local per-agent model and custom-agent catalogs served by the daemon.
//!
//! Each daemon reports the CLI models and custom agent profiles installed on its host
//! via `Request::AgentCatalog`, allowing fleet UIs to show accurate options for remote
//! nodes without running local discovery on the UI host.

use crate::AgentKind;
use serde::{Deserialize, Serialize};

/// A deduplicated model family reported by an agent CLI (e.g. `id = "gemini-4-neon"`,
/// `label = "Neon"`, `efforts = ["low", "medium", "high", "xhigh"]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogModel {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
}

/// Discovered models and custom agent profiles for one [`AgentKind`] on a daemon node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCatalog {
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<CatalogModel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_agents: Vec<String>,
}
