//! Launch settings of the window: the agent and options the next session starts with.

use crate::persist;

/// The launch bar's state (`App::launch`): agent, options and what the agent offers.
pub struct LaunchUi {
    pub agent: String,
    pub opts: persist::LaunchOpts,
    /// dynamically discovered `agy models` entries; empty falls back to built-in list
    pub agy_models: Vec<protoagent_core::detect::AgyModel>,
    /// generation counter incremented whenever `agy_models` changes (cache key for composer defaults)
    pub agy_models_gen: u64,
    /// custom `--agent <name>` definitions available in the current launch/role modal
    pub agy_custom_agents: Vec<String>,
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
}

impl Default for LaunchUi {
    fn default() -> Self {
        LaunchUi {
            agent: "claude".into(),
            opts: Default::default(),
            agy_models: Vec::new(),
            agy_models_gen: 0,
            agy_custom_agents: Vec::new(),
        }
    }
}
