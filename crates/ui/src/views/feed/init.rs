//! The agent's `initialize` reply: the models and slash commands it offers.

use super::*;

/// The models of an `initialize` reply, for the picker.
pub(crate) fn models(init: &Value) -> Vec<crate::workspace::ModelOpt> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    (init["models"].as_array().into_iter().flatten())
        .map(|m| {
            let mut effort_levels: Vec<String> = m["supportedEffortLevels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if effort_levels.is_empty() && m["supportsEffort"].as_bool().unwrap_or(false) {
                effort_levels = vec!["low".into(), "medium".into(), "high".into()];
            }
            crate::workspace::ModelOpt {
                value: s(&m["value"]),
                resolved: s(&m["resolvedModel"]),
                label: s(&m["displayName"]),
                effort_levels,
                sub_roles: &[],
            }
        })
        .collect()
}

/// The slash commands of an `initialize` reply, for the `/` autocomplete menu.
pub(crate) fn commands(init: &Value) -> Vec<crate::workspace::SlashCmd> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    (init["commands"].as_array().into_iter().flatten())
        .filter_map(|c| {
            let name = s(&c["name"]).trim_start_matches('/').to_string();
            (!name.is_empty()).then(|| crate::workspace::SlashCmd {
                name,
                description: s(&c["description"]),
                argument_hint: s(&c["argumentHint"]),
            })
        })
        .collect()
}
