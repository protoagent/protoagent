//! Pure view-model helpers for the full-lifecycle Pipeline Studio (`1B` creation presets,
//! `2B` step entity pills & broken-reference detection, and `3B` merged parallel-audit findings
//! with consensus filtering and human triage). No iced widgets or I/O.

use protoagent_core::pipeline::verdict::{cluster_findings, Finding, FindingSource, MergedFinding};
use protoagent_core::pipeline::{Run, Step, StepKind};
use protoagent_core::profiles::Profile;
use protoagent_core::roles::Role;
use std::collections::BTreeSet;

/// Starter templates shown in the Create Pipeline modal (`1B`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelinePreset {
    QuickFix,
    FullShip,
    ParallelAuditAndFix,
    Blank,
}

impl PipelinePreset {
    pub const ALL: [Self; 4] = [
        Self::QuickFix,
        Self::FullShip,
        Self::ParallelAuditAndFix,
        Self::Blank,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::QuickFix => "Quick Fix",
            Self::FullShip => "Full Ship",
            Self::ParallelAuditAndFix => "Parallel Audit & Fix",
            Self::Blank => "Blank",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::QuickFix => "code → test → gate",
            Self::FullShip => "code → test → review (verdict) → pr",
            Self::ParallelAuditAndFix => "code → (claude ‖ codex) → synthesize & fix → test",
            Self::Blank => "Single shell step",
        }
    }

    /// Generates valid pipeline TOML accepted by `protoagent_core::pipeline::parse`.
    pub fn to_toml(self, name: &str) -> String {
        let name = if name.trim().is_empty() {
            "pipeline"
        } else {
            name.trim()
        };
        match self {
            Self::QuickFix => format!(
                r#"name = "{name}"
worktree = true

[[step]]
id = "code"
agent = "claude"
model = "opus"
sandbox = true
prompt = "Base commit: {{base}}. Implement the task and write a summary to {{handoff}}."

[[step]]
id = "test"
sandbox = true
run = "cargo test"
on_fail = "code"

[[step]]
id = "check"
gate = "Tests passed. Inspect the branch and approve to finish."
"#
            ),
            Self::FullShip => format!(
                r#"name = "{name}"
worktree = true

[[step]]
id = "code"
agent = "claude"
model = "opus"
sandbox = true
prompt = "Base commit: {{base}}. Implement the task and write a summary to {{handoff}}."

[[step]]
id = "test"
sandbox = true
run = "cargo test --workspace"
on_fail = "code"

[[step]]
id = "review"
agent = "codex"
model = "gpt-5.4"
sandbox = true
verdict = true
requires = ["test"]
prompt = "Review diff against {{base}}. Context: {{handoff}}. Finish with protoagent handoff --verdict ok|reject."
on_fail = "code"

[[step]]
id = "pr"
sandbox = false
requires = ["test", "review"]
run = ".protoagent/steps/pr.sh"
"#
            ),
            Self::ParallelAuditAndFix => format!(
                r#"name = "{name}"
worktree = true

[[step]]
id = "code"
agent = "claude"
model = "opus"
sandbox = true
prompt = "Base commit: {{base}}. Implement the task and write a summary to {{handoff}}."

[[step]]
id = "audit-claude"
agent = "claude"
model = "opus"
parallel = "audit"
join = "collect"
sandbox = true
verdict = true
requires = ["code"]
prompt = "Audit git diff against {{base}}. Context: {{handoff}}. Finish with protoagent handoff --verdict ok|reject."

[[step]]
id = "audit-codex"
agent = "codex"
model = "gpt-5.4"
parallel = "audit"
join = "collect"
sandbox = true
verdict = true
requires = ["code"]
prompt = "Audit git diff against {{base}}. Context: {{handoff}}. Finish with protoagent handoff --verdict ok|reject."

[[step]]
id = "synthesize-fix"
agent = "claude"
model = "opus"
sandbox = true
prompt = "Read both audits:\n{{handoffs}}\n\nMerged findings:\n{{findings}}\n\nSynthesize and fix all valid issues."

[[step]]
id = "test"
sandbox = true
run = "cargo test"
on_fail = "synthesize-fix"
"#
            ),
            Self::Blank => format!(
                r#"name = "{name}"
worktree = true

[[step]]
id = "run"
sandbox = true
run = "echo ok"
"#
            ),
        }
    }
}

/// Entity pill displayed on step cards and the Step Inspector (`2B`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepPill {
    Client(String),
    Model(String),
    Role(String),
    Skill(String),
    Broken(String),
}

/// Extracts `/skill` references from a prompt template (ignoring paths like `crates/core/`).
fn extract_skills(prompt: &str) -> Vec<String> {
    let mut out = Vec::new();
    for tok in
        prompt.split(|c: char| c.is_whitespace() || matches!(c, '`' | ',' | ';' | ':' | '(' | ')'))
    {
        if let Some(rest) = tok.strip_prefix('/') {
            let valid = !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if valid && !out.iter().any(|s: &String| s == tok) {
                out.push(tok.to_string());
            }
        }
    }
    out
}

/// Builds the entity pills for `step` using resolved `roles` and known `profiles`.
pub fn step_pills(step: &Step, roles: &[Role], profiles: &[Profile]) -> Vec<StepPill> {
    let mut pills = Vec::new();
    let known_profile = |name: &str| profiles.is_empty() || profiles.iter().any(|p| p.name == name);
    match &step.kind {
        StepKind::Role { role } => {
            if let Some(r) = roles.iter().find(|r| &r.id == role || &r.name == role) {
                pills.push(StepPill::Role(r.name.clone()));
                if known_profile(&r.agent) {
                    pills.push(StepPill::Client(r.agent.clone()));
                } else {
                    pills.push(StepPill::Broken(format!("client: {}", r.agent)));
                }
                if let Some(m) = &step.model {
                    pills.push(StepPill::Model(m.clone()));
                }
                for sk in extract_skills(&r.prompt) {
                    pills.push(StepPill::Skill(sk));
                }
            } else {
                pills.push(StepPill::Broken(format!("role: {role}")));
            }
        }
        StepKind::Agent { agent, prompt, .. } => {
            if known_profile(agent) {
                pills.push(StepPill::Client(agent.clone()));
            } else {
                pills.push(StepPill::Broken(format!("client: {agent}")));
            }
            if let Some(m) = &step.model {
                pills.push(StepPill::Model(m.clone()));
            }
            for sk in extract_skills(prompt) {
                pills.push(StepPill::Skill(sk));
            }
        }
        StepKind::Run { .. } | StepKind::Gate { .. } => {}
    }
    pills
}

/// Filter applied to the Merged Findings panel in the Run Results screen (`3B`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FindingsFilter {
    #[default]
    All,
    ConsensusOnly,
    ByClient(String),
}

/// Clusters structured findings across all steps of `run` that recorded a rejecting verdict.
pub fn merged_findings_for_run(run: &Run) -> Vec<MergedFinding> {
    let mut owned: Vec<(FindingSource, Vec<Finding>)> = Vec::new();
    for (spec, sr) in run.pipeline.steps.iter().zip(&run.steps) {
        let Some(v) = &sr.verdict else {
            continue;
        };
        if v.ok || v.findings.is_empty() {
            continue;
        }
        let client = match &spec.kind {
            StepKind::Role { role } => run
                .roles
                .iter()
                .find(|r| &r.id == role || &r.name == role)
                .map(|r| r.agent.clone())
                .unwrap_or_else(|| role.clone()),
            StepKind::Agent { agent, .. } => agent.clone(),
            StepKind::Run { .. } | StepKind::Gate { .. } => continue,
        };
        let src = FindingSource {
            step: spec.id.clone(),
            client,
            model: spec.model.clone().unwrap_or_default(),
        };
        let parsed: Vec<Finding> = v
            .findings
            .iter()
            .map(|line| Finding::parse_plain(line))
            .collect();
        owned.push((src, parsed));
    }
    let refs: Vec<(FindingSource, &[Finding])> = owned
        .iter()
        .map(|(s, items)| (s.clone(), items.as_slice()))
        .collect();
    cluster_findings(&refs)
}

/// Filters merged findings by consensus / client and excludes triaged (dismissed) indices.
pub fn filter_merged_findings<'a>(
    findings: &'a [MergedFinding],
    filter: &FindingsFilter,
    dismissed: &BTreeSet<usize>,
) -> Vec<(usize, &'a MergedFinding)> {
    findings
        .iter()
        .enumerate()
        .filter(|(idx, f)| {
            if dismissed.contains(idx) {
                return false;
            }
            match filter {
                FindingsFilter::All => true,
                FindingsFilter::ConsensusOnly => f.consensus,
                FindingsFilter::ByClient(c) => f.found_by.iter().any(|s| &s.client == c),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::pipeline::verdict::Verdict;
    use protoagent_core::pipeline::{parse, RunState, StepRun, StepState};

    #[test]
    fn all_presets_parse_cleanly() {
        for preset in PipelinePreset::ALL {
            let toml = preset.to_toml("demo");
            let parsed = parse(&toml, &[]).unwrap_or_else(|e| panic!("{preset:?}: {e}\n{toml}"));
            assert_eq!(parsed.name, "demo");
            assert!(!parsed.steps.is_empty());
        }
        let par = parse(&PipelinePreset::ParallelAuditAndFix.to_toml("audit"), &[]).unwrap();
        assert_eq!(par.steps[1].parallel.as_deref(), Some("audit"));
        assert_eq!(par.steps[2].parallel.as_deref(), Some("audit"));
        assert_eq!(par.steps[1].model.as_deref(), Some("opus"));
        assert_eq!(par.steps[2].model.as_deref(), Some("gpt-5.4"));
    }

    #[test]
    fn step_pills_extracts_client_model_skills_and_broken_refs() {
        let p = parse(&PipelinePreset::ParallelAuditAndFix.to_toml("audit"), &[]).unwrap();
        let mut s = p.steps[2].clone();
        if let StepKind::Agent { prompt, .. } = &mut s.kind {
            *prompt = "Use /rust-engineer and check crates/core/src/lib.rs".into();
        }
        let profiles = vec![Profile::builtin("claude").expect("claude")];
        let pills = step_pills(&s, &[], &profiles);
        assert!(pills.contains(&StepPill::Broken("client: codex".into())));
        assert!(pills.contains(&StepPill::Model("gpt-5.4".into())));
        assert!(pills.contains(&StepPill::Skill("/rust-engineer".into())));
    }

    #[test]
    fn merged_findings_clusters_and_filters_by_consensus_and_client() {
        let pipeline =
            parse(&PipelinePreset::ParallelAuditAndFix.to_toml("audit"), &[]).expect("parse");
        let mut steps: Vec<StepRun> = pipeline
            .steps
            .iter()
            .map(|_| StepRun {
                attempt: 0,
                state: StepState::Pending,
                prev_assignment: None,
                pending_input: None,
                has_handoff: None,
                waiting_since: String::new(),
                tree: String::new(),
                skipped: false,
                verdict: None,
            })
            .collect();
        steps[1].verdict = Some(Verdict {
            ok: false,
            findings: vec![
                "src/lib.rs:42 missing check".into(),
                "src/a.rs:1 claude nit".into(),
            ],
        });
        steps[2].verdict = Some(Verdict {
            ok: false,
            findings: vec![
                "src/lib.rs:44 bounds issue".into(),
                "src/b.rs:5 codex nit".into(),
            ],
        });
        let run = Run {
            v: 1,
            id: "r1".into(),
            pipeline,
            roles: vec![],
            workdir: "/p".into(),
            worktree: String::new(),
            branch: String::new(),
            base: String::new(),
            tree: String::new(),
            state: RunState::Running,
            cursor: 3,
            steps,
            history: vec![],
            created_at: "2026-12-22T00:00:00Z".into(),
            now: String::new(),
            held_secs: 0,
            held_since: String::new(),
            headless: false,
        };
        let merged = merged_findings_for_run(&run);
        assert_eq!(merged.len(), 3);
        assert!(merged[0].consensus);
        let dismissed = BTreeSet::new();
        assert_eq!(
            filter_merged_findings(&merged, &FindingsFilter::ConsensusOnly, &dismissed).len(),
            1
        );
        assert_eq!(
            filter_merged_findings(
                &merged,
                &FindingsFilter::ByClient("codex".into()),
                &dismissed
            )
            .len(),
            2
        );
    }
}
