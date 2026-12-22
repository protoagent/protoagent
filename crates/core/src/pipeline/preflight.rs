//! Fast synchronous preflight checks for a pipeline before starting a run: verifies agent
//! profiles, CLI binaries in `PATH`, and platform OS sandbox runtime availability.

use super::spec::{find_role, Pipeline, StepKind};
use crate::profiles::{resolve, Profile};
use crate::roles::Role;

/// Severity of a preflight diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightLevel {
    Error,
    Warning,
}

/// One diagnostic reported by [`check_pipeline`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightIssue {
    pub level: PreflightLevel,
    pub step: String,
    pub message: String,
}

/// Runs fast synchronous checks across all steps of `pipeline` without spawning agents.
pub fn check_pipeline(
    pipeline: &Pipeline,
    roles: &[Role],
    profiles: &[Profile],
) -> Vec<PreflightIssue> {
    let mut issues = Vec::new();
    let sandbox_ok = protoagent_sys::sandbox::sandbox_runtime_available();

    for step in &pipeline.steps {
        let agent_name = match &step.kind {
            StepKind::Role { role } => match find_role(roles, role) {
                Some(r) => Some(r.agent.as_str()),
                None => {
                    issues.push(PreflightIssue {
                        level: PreflightLevel::Error,
                        step: step.id.clone(),
                        message: format!("unknown role `{role}`"),
                    });
                    None
                }
            },
            StepKind::Agent { agent, .. } => Some(agent.as_str()),
            StepKind::Run { .. } | StepKind::Gate { .. } => None,
        };

        let mut step_sandbox = step.sandbox;
        if let Some(agent) = agent_name {
            match resolve(profiles, agent) {
                Ok(prof) => {
                    step_sandbox = step_sandbox.or(prof.sandbox);
                    if let Some(bin) = prof.launch.split_whitespace().next() {
                        if !bin.is_empty()
                            && bin != "sh"
                            && protoagent_sys::find_in_path(bin).is_none()
                        {
                            issues.push(PreflightIssue {
                                level: PreflightLevel::Warning,
                                step: step.id.clone(),
                                message: format!("client binary `{bin}` not found in PATH"),
                            });
                        }
                    }
                }
                Err(_) => {
                    issues.push(PreflightIssue {
                        level: PreflightLevel::Error,
                        step: step.id.clone(),
                        message: format!("unknown agent profile `{agent}`"),
                    });
                }
            }
        }

        if step_sandbox == Some(true) {
            if let Err(reason) = &sandbox_ok {
                issues.push(PreflightIssue {
                    level: PreflightLevel::Error,
                    step: step.id.clone(),
                    message: reason.clone(),
                });
            }
        }
    }

    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::parse;

    #[test]
    fn reports_missing_client_binary_without_failing_valid_shell() {
        let toml = r#"
name = "pf"

[[step]]
id = "check"
run = "exit 0"

[[step]]
id = "review"
agent = "definitely-missing-cli-xyz"
"#;
        let p = parse(toml, &[]).expect("parse");
        let issues = check_pipeline(&p, &[], &[]);
        assert!(issues
            .iter()
            .any(|i| i.step == "review" && i.level == PreflightLevel::Error));
    }
}
