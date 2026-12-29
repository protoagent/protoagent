//! Fast synchronous preflight checks for a pipeline before starting a run: verifies agent
//! profiles, CLI binaries in `PATH`, and platform OS sandbox runtime availability.

use super::spec::{find_role, Pipeline, StepKind};
use crate::agent::AgentKind;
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

        // its profile, binary and sandbox are those of the node
        if step.node.is_some() {
            continue;
        }

        let mut step_sandbox = step.sandbox;
        if let Some(agent) = agent_name {
            match resolve(profiles, agent) {
                Ok(prof) => {
                    step_sandbox = step_sandbox.or(prof.sandbox);
                    if let Some(message) = blind_to_max_usd(pipeline, step.headless, agent, &prof) {
                        issues.push(PreflightIssue {
                            level: PreflightLevel::Warning,
                            step: step.id.clone(),
                            message,
                        });
                    }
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

        if step_sandbox == Some(true) || pipeline.holdout_needs_sandbox(step) {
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

/// Why `max_usd` cannot stop a step of `agent` while it works; None when it can or is not set.
fn blind_to_max_usd(
    pipeline: &Pipeline,
    headless: bool,
    agent: &str,
    prof: &Profile,
) -> Option<String> {
    pipeline.max_usd?;
    if !prof.kind().caps().reports_cost {
        return Some(format!(
            "max_usd does not count `{agent}`: it reports no cost"
        ));
    }
    if headless {
        return None;
    }
    let name_caps = AgentKind::from_name(agent).caps();
    let hint = if name_caps.reports_cost && name_caps.headless {
        ": set headless = true"
    } else {
        ""
    };
    Some(format!(
        "max_usd counts this step only once its session ends{hint}"
    ))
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

    #[test]
    fn a_step_of_another_node_is_not_checked_here() {
        let toml = "name = \"pf\"\n[[step]]\nid = \"s\"\nagent = \"only-there\"\n";
        let local = parse(toml, &[]).expect("parse");
        assert_eq!(check_pipeline(&local, &[], &[]).len(), 1);
        let remote = parse(&format!("{toml}node = \"gpu\"\n"), &[]).expect("parse");
        assert!(check_pipeline(&remote, &[], &[]).is_empty());
    }

    #[test]
    fn max_usd_warns_about_steps_it_cannot_stop() {
        let mut profiles: Vec<Profile> = ["claude", "codex", "agy"]
            .iter()
            .map(|n| Profile::builtin(n).expect("builtin"))
            .collect();
        let mut work = Profile::builtin("claude").expect("builtin");
        work.name = "work".into();
        work.family = Some(AgentKind::Claude);
        profiles.push(work);
        let mut fake_claude = Profile::builtin("codex").expect("builtin");
        fake_claude.name = "claude-custom".into();
        fake_claude.family = Some(AgentKind::Codex);
        profiles.push(fake_claude);
        let roles = [Role {
            id: "rev".into(),
            name: "rev".into(),
            agent: "claude".into(),
            ..Default::default()
        }];
        let warnings = |max: &str, step: &str| -> Vec<String> {
            let toml = format!("name = \"p\"\n{max}\n[[step]]\nid = \"s\"\n{step}\n");
            let p = parse(&toml, &roles).expect("parse");
            // what is installed on this machine does not matter here
            check_pipeline(&p, &roles, &profiles)
                .into_iter()
                .filter(|i| i.message.contains("max_usd"))
                .map(|i| {
                    assert_eq!((i.level, i.step.as_str()), (PreflightLevel::Warning, "s"));
                    i.message
                })
                .collect()
        };
        let max = "max_usd = 5.0";
        for step in ["agent = \"claude\"", "agent = \"codex\"", "role = \"rev\""] {
            assert!(warnings("", step).is_empty(), "no limit: {step}");
        }
        for step in [
            "agent = \"claude\"",
            "role = \"rev\"",
            "agent = \"claude\"\nheadless = true",
            "run = \"true\"",
            "gate = \"ok?\"",
        ] {
            assert!(warnings(max, step).is_empty(), "{step}");
        }
        for step in [
            "agent = \"claude\"\nheadless = false",
            "role = \"rev\"\nheadless = false",
        ] {
            let w = warnings(max, step);
            assert!(w.len() == 1 && w[0].contains("headless = true"), "{w:?}");
        }
        for step in ["agent = \"codex\"", "agent = \"agy\"\nheadless = true"] {
            let w = warnings(max, step);
            assert!(w.len() == 1 && w[0].contains("reports no cost"), "{w:?}");
        }
        let w = warnings(max, "agent = \"work\"");
        assert!(
            w.len() == 1
                && w[0].contains("once its session ends")
                && !w[0].contains("reports no cost")
                && !w[0].contains("headless = true"),
            "{w:?}"
        );
        let w = warnings(max, "agent = \"claude-custom\"\nheadless = true");
        assert!(w.len() == 1 && w[0].contains("reports no cost"), "{w:?}");
    }
}
