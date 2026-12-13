//! Launch settings of the window: the agent and options the next session starts with.

use crate::persist;

/// The launch bar's state (`App::launch`): agent, options and what the agent offers.
pub struct LaunchUi {
    pub agent: String,
    pub opts: persist::LaunchOpts,
    /// dynamically discovered `agy models` pairs `(id, label)`; empty falls back to built-in list
    pub agy_models: Vec<(String, String)>,
    /// custom `--agent <name>` definitions available in the current launch/role modal
    pub agy_custom_agents: Vec<String>,
}

impl Default for LaunchUi {
    fn default() -> Self {
        LaunchUi {
            agent: "claude".into(),
            opts: Default::default(),
            agy_models: Vec::new(),
            agy_custom_agents: Vec::new(),
        }
    }
}
