//! Launch settings of the window: the agent and options the next session starts with.

use crate::{persist, NodeId};
use protoagent_core::agent::AgentKind;
use protoagent_protocol::{AgentCatalog, CatalogModel};
use std::collections::{HashMap, HashSet};

/// The launch bar's state (`App::launch`): agent, options and per-node catalogs served by daemons.
pub struct LaunchUi {
    pub agent: String,
    pub opts: persist::LaunchOpts,
    /// Per-node, per-agent dynamic catalogs (`Request::AgentCatalog`). Never falls back to local
    /// catalogs for a remote node.
    pub catalogs: HashMap<NodeId, HashMap<AgentKind, AgentCatalog>>,
    /// Generation counter incremented whenever `catalogs` changes (cache key for composer defaults).
    pub catalog_gen: u64,
    /// Nodes with an automatic background catalog fetch in flight (avoids duplicate ticks).
    pub catalog_pending: HashSet<NodeId>,
}

impl LaunchUi {
    /// Switches the launch bar's agent, clearing any model from another agent family so it
    /// cannot leak into the newly selected CLI.
    pub fn set_agent(&mut self, agent: String) {
        if persist::AgentKind::from_name(&self.agent) != persist::AgentKind::from_name(&agent) {
            self.opts.model.clear();
        }
        self.agent = agent;
        self.opts.sanitize_for_agent(&self.agent);
    }

    /// Returns the catalog map for `node`, if loaded. Never substitutes the local node's catalog
    /// for a remote node.
    pub fn node_catalogs(&self, node: &NodeId) -> Option<&HashMap<AgentKind, AgentCatalog>> {
        self.catalogs.get(node)
    }

    /// Discovered models for `(node, kind)`, or empty when none are loaded for that node.
    pub fn models_for(&self, node: &NodeId, kind: AgentKind) -> &[CatalogModel] {
        self.catalogs
            .get(node)
            .and_then(|m| m.get(&kind))
            .map(|c| c.models.as_slice())
            .unwrap_or(&[])
    }

    /// Discovered custom agent profiles for `(node, kind)`, or empty when none are loaded.
    pub fn custom_agents_for(&self, node: &NodeId, kind: AgentKind) -> &[String] {
        self.catalogs
            .get(node)
            .and_then(|m| m.get(&kind))
            .map(|c| c.custom_agents.as_slice())
            .unwrap_or(&[])
    }

    /// Stores `list` for `node`, incrementing `catalog_gen` only when the node's catalog changes.
    pub fn apply_catalogs(&mut self, node: NodeId, list: Vec<AgentCatalog>) {
        self.catalog_pending.remove(&node);
        let next: HashMap<AgentKind, AgentCatalog> =
            list.into_iter().map(|c| (c.kind, c)).collect();
        if self.catalogs.get(&node) != Some(&next) {
            self.catalogs.insert(node, next);
            self.catalog_gen = self.catalog_gen.wrapping_add(1);
        }
    }
}

impl Default for LaunchUi {
    fn default() -> Self {
        LaunchUi {
            agent: "claude".into(),
            opts: Default::default(),
            catalogs: HashMap::new(),
            catalog_gen: 0,
            catalog_pending: HashSet::new(),
        }
    }
}
