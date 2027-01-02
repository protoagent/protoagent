//! Fast synchronous preflight checks for a pipeline before starting a run: verifies agent
//! profiles, CLI binaries in `PATH`, minimum CLI versions, auth/env readiness, MCP transport
//! compatibility, and platform OS sandbox runtime availability.

use super::spec::{find_role, Pipeline, StepKind};
use crate::agent::AgentKind;
use crate::profiles::{resolve, Profile};
use crate::roles::Role;

/// First-class ACP profiles supported in Wave 2A (shown first in the Launch Modal).
pub const FIRST_CLASS_ACP_PROFILES: [&str; 5] = ["agy", "opencode", "gemini", "kimi", "cursor"];

/// Returns whether `name` is a first-class ACP profile.
pub fn is_first_class_acp_profile(name: &str) -> bool {
    FIRST_CLASS_ACP_PROFILES.contains(&name)
}

/// High-level readiness classification for an agent profile before spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileReadiness {
    Ready,
    LoginNeeded(String),
    OutdatedCli { found: String, min: String },
    NotInstalled(String),
}

impl ProfileReadiness {
    /// Human-readable status badge label matching the Launch Modal / Pipeline Studio UI.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::LoginNeeded(_) => "Login needed",
            Self::OutdatedCli { .. } => "Outdated CLI",
            Self::NotInstalled(_) => "Not installed",
        }
    }
}

/// Extracts leading numeric version components from CLI version output (e.g. `"2026.12.23-045d"`
/// or `"cursor-agent 2026.01.28"` -> `[2026, 12, 23]`).
pub fn parse_version_tuple(raw: &str) -> Option<Vec<u64>> {
    for tok in raw.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ':')) {
        let trimmed = tok.trim_start_matches('v');
        if !trimmed.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let mut parts = Vec::new();
        for seg in trimmed.split(['.', '-', '+']) {
            if seg.is_empty() {
                break;
            }
            if seg.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(n) = seg.parse::<u64>() {
                    parts.push(n);
                }
            } else {
                break;
            }
        }
        if !parts.is_empty() {
            return Some(parts);
        }
    }
    None
}

/// Returns `true` when `found` parses to a version tuple `>= min`.
pub fn version_meets_min(found: &str, min: &str) -> bool {
    let (Some(f), Some(m)) = (parse_version_tuple(found), parse_version_tuple(min)) else {
        return false;
    };
    let len = f.len().max(m.len());
    for i in 0..len {
        let fv = f.get(i).copied().unwrap_or(0);
        let mv = m.get(i).copied().unwrap_or(0);
        match fv.cmp(&mv) {
            std::cmp::Ordering::Greater => return true,
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Equal => {}
        }
    }
    true
}

/// Evaluates binary presence, optional minimum CLI version, and auth/env readiness for `prof`.
///
/// Pure with respect to `bin_found`, `detected_version`, and `env_present` so callers can pass
/// live probes or deterministic test doubles.
pub fn check_profile_readiness(
    prof: &Profile,
    bin_found: bool,
    detected_version: Option<&str>,
    env_present: impl Fn(&str) -> bool,
) -> ProfileReadiness {
    let bin = prof
        .acp
        .as_ref()
        .and_then(|a| a.binary.as_deref())
        .filter(|b| !b.is_empty())
        .or_else(|| prof.launch.split_whitespace().next())
        .unwrap_or(prof.name.as_str());
    if !bin.is_empty() && bin != "sh" && !bin_found {
        return ProfileReadiness::NotInstalled(bin.to_string());
    }
    if let Some(min) = prof
        .acp
        .as_ref()
        .and_then(|a| a.min_cli_version.as_deref())
        .filter(|v| !v.is_empty())
    {
        if let Some(found) = detected_version {
            if !version_meets_min(found, min) {
                return ProfileReadiness::OutdatedCli {
                    found: found.to_string(),
                    min: min.to_string(),
                };
            }
        }
    }
    if !prof.sandbox_env.is_empty() && !prof.sandbox_env.iter().any(|k| env_present(k)) {
        let hint = prof
            .acp
            .as_ref()
            .and_then(|a| a.auth_hint.as_deref())
            .filter(|h| !h.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("set one of {}", prof.sandbox_env.join(", ")));
        return ProfileReadiness::LoginNeeded(hint);
    }
    ProfileReadiness::Ready
}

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

/// Probes `bin --version` with a bounded `1500 ms` timeout (returning the first non-empty line).
///
/// Only called by [`check_pipeline`] when a profile declares `acp.min_cli_version` and `bin`
/// exists in `PATH`.
pub fn probe_cli_version(bin: &str) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut child = Command::new(bin)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(1500);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    if out.trim().is_empty() {
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut out);
        }
    }
    out.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

/// Runs fast synchronous checks across all steps of `pipeline` without spawning agents.
pub fn check_pipeline(
    pipeline: &Pipeline,
    roles: &[Role],
    profiles: &[Profile],
) -> Vec<PreflightIssue> {
    check_pipeline_with(
        pipeline,
        roles,
        profiles,
        |bin| protoagent_sys::find_in_path(bin).is_some(),
        probe_cli_version,
        |var| std::env::var_os(var).is_some_and(|v| !v.is_empty()),
    )
}

/// Validates MCP transport compatibility for every local step declaring `required_mcp_transports`,
/// covering both the primary agent profile and any configured `fallback_agent`.
pub fn check_mcp_transports(
    pipeline: &Pipeline,
    roles: &[Role],
    profiles: &[Profile],
) -> Vec<PreflightIssue> {
    let mut issues = Vec::new();
    for step in &pipeline.steps {
        if step.node.is_some() || step.required_mcp_transports.is_empty() {
            continue;
        }
        for tr in &step.required_mcp_transports {
            if !super::spec::ALLOWED_MCP_TRANSPORTS.contains(&tr.as_str()) {
                issues.push(PreflightIssue {
                    level: PreflightLevel::Error,
                    step: step.id.clone(),
                    message: format!(
                        "unknown MCP transport `{tr}`; expected one of {}",
                        super::spec::ALLOWED_MCP_TRANSPORTS.join(", ")
                    ),
                });
            }
        }
        let primary = match &step.kind {
            StepKind::Role { role } => find_role(roles, role).map(|r| r.agent.as_str()),
            StepKind::Agent { agent, .. } => Some(agent.as_str()),
            StepKind::Run { .. } | StepKind::Gate { .. } => None,
        };
        let candidates = primary.into_iter().chain(step.fallback_agent.as_deref());
        for agent in candidates {
            let Ok(prof) = resolve(profiles, agent) else {
                issues.push(PreflightIssue {
                    level: PreflightLevel::Error,
                    step: step.id.clone(),
                    message: format!("unknown agent profile `{agent}`"),
                });
                continue;
            };
            if let Some(acp) = prof.acp.as_ref() {
                if acp.drops_mcp_servers {
                    issues.push(PreflightIssue {
                        level: PreflightLevel::Error,
                        step: step.id.clone(),
                        message: format!(
                            "profile `{agent}` drops mcpServers, cannot satisfy required_mcp_transports ({})",
                            step.required_mcp_transports.join(", ")
                        ),
                    });
                    continue;
                }
                if let Some(supported) = acp.supported_mcp_transports.as_deref() {
                    let missing: Vec<&str> = step
                        .required_mcp_transports
                        .iter()
                        .map(String::as_str)
                        .filter(|req| !supported.iter().any(|s| s == req))
                        .collect();
                    if !missing.is_empty() {
                        issues.push(PreflightIssue {
                            level: PreflightLevel::Error,
                            step: step.id.clone(),
                            message: format!(
                                "profile `{agent}` does not support required_mcp_transports ({})",
                                missing.join(", ")
                            ),
                        });
                    }
                }
            }
        }
    }
    issues
}

/// Testable core of [`check_pipeline`] accepting injected binary, version, and env probes.
pub fn check_pipeline_with(
    pipeline: &Pipeline,
    roles: &[Role],
    profiles: &[Profile],
    bin_found: impl Fn(&str) -> bool,
    version_of: impl Fn(&str) -> Option<String>,
    env_present: impl Fn(&str) -> bool,
) -> Vec<PreflightIssue> {
    let mut issues = check_mcp_transports(pipeline, roles, profiles);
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
                    let bin = prof
                        .acp
                        .as_ref()
                        .and_then(|a| a.binary.as_deref())
                        .filter(|b| !b.is_empty())
                        .or_else(|| prof.launch.split_whitespace().next())
                        .unwrap_or("");
                    let found = bin.is_empty() || bin == "sh" || bin_found(bin);
                    let detected_ver = if found && !bin.is_empty() && bin != "sh" {
                        prof.acp
                            .as_ref()
                            .and_then(|a| a.min_cli_version.as_deref())
                            .and_then(|_| version_of(bin))
                    } else {
                        None
                    };
                    match check_profile_readiness(
                        &prof,
                        found,
                        detected_ver.as_deref(),
                        &env_present,
                    ) {
                        ProfileReadiness::Ready => {}
                        ProfileReadiness::NotInstalled(missing) => {
                            issues.push(PreflightIssue {
                                level: PreflightLevel::Warning,
                                step: step.id.clone(),
                                message: format!("client binary `{missing}` not found in PATH"),
                            });
                        }
                        ProfileReadiness::OutdatedCli { found, min } => {
                            issues.push(PreflightIssue {
                                level: PreflightLevel::Error,
                                step: step.id.clone(),
                                message: format!(
                                    "Outdated CLI `{bin}` ({found}); requires >= {min}"
                                ),
                            });
                        }
                        ProfileReadiness::LoginNeeded(hint) => {
                            issues.push(PreflightIssue {
                                level: PreflightLevel::Warning,
                                step: step.id.clone(),
                                message: format!("Login needed for `{agent}` ({hint})"),
                            });
                        }
                    }
                }
                Err(_) => {
                    if step.required_mcp_transports.is_empty() {
                        issues.push(PreflightIssue {
                            level: PreflightLevel::Error,
                            step: step.id.clone(),
                            message: format!("unknown agent profile `{agent}`"),
                        });
                    }
                }
            }
        }
        if let Some(fb) = step.fallback_agent.as_deref() {
            match resolve(profiles, fb) {
                Ok(prof) => {
                    let bin = prof
                        .acp
                        .as_ref()
                        .and_then(|a| a.binary.as_deref())
                        .filter(|b| !b.is_empty())
                        .or_else(|| prof.launch.split_whitespace().next())
                        .unwrap_or("");
                    let found = bin.is_empty() || bin == "sh" || bin_found(bin);
                    let detected_ver = if found && !bin.is_empty() && bin != "sh" {
                        prof.acp
                            .as_ref()
                            .and_then(|a| a.min_cli_version.as_deref())
                            .and_then(|_| version_of(bin))
                    } else {
                        None
                    };
                    match check_profile_readiness(
                        &prof,
                        found,
                        detected_ver.as_deref(),
                        &env_present,
                    ) {
                        ProfileReadiness::Ready => {}
                        ProfileReadiness::NotInstalled(missing) => {
                            issues.push(PreflightIssue {
                                level: PreflightLevel::Warning,
                                step: step.id.clone(),
                                message: format!(
                                    "fallback client binary `{missing}` not found in PATH"
                                ),
                            });
                        }
                        ProfileReadiness::OutdatedCli { found, min } => {
                            issues.push(PreflightIssue {
                                level: PreflightLevel::Error,
                                step: step.id.clone(),
                                message: format!(
                                    "Outdated fallback CLI `{bin}` ({found}); requires >= {min}"
                                ),
                            });
                        }
                        ProfileReadiness::LoginNeeded(hint) => {
                            issues.push(PreflightIssue {
                                level: PreflightLevel::Warning,
                                step: step.id.clone(),
                                message: format!("Login needed for fallback `{fb}` ({hint})"),
                            });
                        }
                    }
                }
                Err(_) if step.required_mcp_transports.is_empty() => {
                    issues.push(PreflightIssue {
                        level: PreflightLevel::Error,
                        step: step.id.clone(),
                        message: format!("unknown fallback agent profile `{fb}`"),
                    });
                }
                Err(_) => {}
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

    #[test]
    fn version_comparison_and_profile_readiness_cover_cursor_min_and_auth() {
        assert!(version_meets_min("2026.12.23-045d656", "2026.12"));
        assert!(version_meets_min("cursor-agent 2026.12.0", "2026.12"));
        assert!(!version_meets_min("2026.01.28", "2026.12"));
        assert!(!version_meets_min("unknown", "2026.12"));

        let cursor = Profile::builtin("cursor").expect("cursor");
        assert_eq!(
            check_profile_readiness(&cursor, false, None, |_| true),
            ProfileReadiness::NotInstalled("cursor-agent".into())
        );
        assert_eq!(
            check_profile_readiness(&cursor, false, None, |_| true).label(),
            "Not installed"
        );
        assert_eq!(
            check_profile_readiness(&cursor, true, Some("2026.01.28"), |_| true),
            ProfileReadiness::OutdatedCli {
                found: "2026.01.28".into(),
                min: "2026.12".into(),
            }
        );
        assert_eq!(
            check_profile_readiness(&cursor, true, Some("2026.12.23-045d656"), |_| false).label(),
            "Login needed"
        );
        assert_eq!(
            check_profile_readiness(&cursor, true, Some("2026.12.23-045d656"), |k| k
                == "CURSOR_API_KEY"),
            ProfileReadiness::Ready
        );
    }

    #[test]
    fn preflight_flags_outdated_cli_login_needed_and_drops_mcp_servers() {
        let mut cursor = Profile::builtin("cursor").expect("cursor");
        cursor.acp.as_mut().expect("cursor acp").min_cli_version = Some("2026.12".into());
        let mut cline = Profile::builtin("gemini").expect("gemini");
        cline.name = "cline".into();
        cline.launch = "cline".into();
        cline.acp.as_mut().expect("acp").drops_mcp_servers = true;
        let profiles = vec![cursor, cline];

        let toml = r#"
name = "acp-pf"

[[step]]
id = "cur"
agent = "cursor"

[[step]]
id = "cln"
agent = "cline"
required_mcp_transports = ["stdio"]
"#;
        let p = parse(toml, &[]).expect("parse");
        let issues = check_pipeline_with(
            &p,
            &[],
            &profiles,
            |_| true,
            |bin| (bin == "cursor-agent").then(|| "2026.01.28".into()),
            |_| false,
        );
        assert!(issues.iter().any(|i| i.step == "cur"
            && i.level == PreflightLevel::Error
            && i.message.contains("Outdated CLI")));
        assert!(issues.iter().any(|i| i.step == "cln"
            && i.level == PreflightLevel::Error
            && i.message.contains("drops mcpServers")));
        assert!(issues.iter().any(|i| i.step == "cln"
            && i.level == PreflightLevel::Warning
            && i.message.contains("Login needed")));
    }

    #[test]
    fn check_mcp_transports_checks_primary_fallback_and_skips_remote() {
        let mut drop_prof = Profile::builtin("claude").unwrap();
        drop_prof.name = "dropper".into();
        drop_prof.acp = Some(crate::acp::AcpProfileCfg {
            drops_mcp_servers: true,
            ..Default::default()
        });

        let mut stdio_only = Profile::builtin("claude").unwrap();
        stdio_only.name = "stdio-only".into();
        stdio_only.acp = Some(crate::acp::AcpProfileCfg {
            supported_mcp_transports: Some(vec!["stdio".into()]),
            ..Default::default()
        });

        let mut full = Profile::builtin("claude").unwrap();
        full.name = "full-mcp".into();
        full.acp = Some(crate::acp::AcpProfileCfg {
            supported_mcp_transports: Some(vec!["stdio".into(), "http".into()]),
            ..Default::default()
        });

        let profiles = vec![drop_prof, stdio_only, full];
        let p = super::super::spec::parse_with_profiles(
            r#"
name = "mcp"
[[step]]
id = "ok"
agent = "full-mcp"
fallback_agent = "full-mcp"
required_mcp_transports = ["stdio", "http"]

[[step]]
id = "drop"
agent = "dropper"
required_mcp_transports = ["stdio"]

[[step]]
id = "fb-bad"
agent = "full-mcp"
fallback_agent = "stdio-only"
required_mcp_transports = ["http"]

[[step]]
id = "remote"
agent = "dropper"
node = "gpu"
required_mcp_transports = ["http"]
"#,
            &[],
            &profiles,
        )
        .unwrap();

        let issues = check_mcp_transports(&p, &[], &profiles);
        assert!(!issues.iter().any(|i| i.step == "ok"), "{issues:?}");
        assert!(!issues.iter().any(|i| i.step == "remote"), "{issues:?}");
        assert!(issues
            .iter()
            .any(|i| i.step == "drop" && i.message.contains("drops mcpServers")));
        assert!(issues.iter().any(|i| i.step == "fb-bad"
            && i.message.contains("stdio-only")
            && i.message.contains("http")));
    }

    #[test]
    fn generic_acp_profiles_preflight_mcp_and_auth_hints() {
        let profiles: Vec<Profile> = ["cline", "vibe", "goose", "copilot", "auggie", "qwen"]
            .into_iter()
            .map(|n| Profile::builtin(n).expect("builtin generic ACP profile"))
            .collect();
        let p = super::super::spec::parse_with_profiles(
            r#"
name = "generic-acp-pf"
[[step]]
id = "cline-mcp"
agent = "cline"
required_mcp_transports = ["stdio"]

[[step]]
id = "vibe-sse"
agent = "vibe"
required_mcp_transports = ["stdio", "sse"]

[[step]]
id = "goose-sse"
agent = "goose"
required_mcp_transports = ["http", "sse"]

[[step]]
id = "copilot-all"
agent = "copilot"
required_mcp_transports = ["stdio", "http", "sse"]

[[step]]
id = "auggie-all"
agent = "auggie"
required_mcp_transports = ["stdio", "http", "sse"]

[[step]]
id = "qwen-all"
agent = "qwen"
required_mcp_transports = ["stdio", "http", "sse"]
"#,
            &[],
            &profiles,
        )
        .expect("parse");

        let issues = check_pipeline_with(&p, &[], &profiles, |_| true, |_| None, |_| false);
        assert!(issues.iter().any(|i| i.step == "cline-mcp"
            && i.level == PreflightLevel::Error
            && i.message.contains("drops mcpServers")));
        assert!(issues.iter().any(|i| i.step == "vibe-sse"
            && i.level == PreflightLevel::Error
            && i.message.contains("sse")));
        assert!(issues.iter().any(|i| i.step == "goose-sse"
            && i.level == PreflightLevel::Error
            && i.message.contains("sse")));
        assert!(!issues.iter().any(|i| matches!(
            i.step.as_str(),
            "copilot-all" | "auggie-all" | "qwen-all"
        ) && i.level == PreflightLevel::Error));
        for (step, hint) in [
            ("vibe-sse", "vibe"),
            ("goose-sse", "goose configure"),
            ("qwen-all", "qwen --auth-type=openai"),
        ] {
            assert!(
                issues.iter().any(|i| i.step == step
                    && i.level == PreflightLevel::Warning
                    && i.message.contains("Login needed")
                    && i.message.contains(hint)),
                "missing Login needed ({hint}) for {step}: {issues:?}"
            );
        }
    }
}
