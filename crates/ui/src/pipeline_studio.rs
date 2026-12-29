//! Pure view-model helpers for the full-lifecycle Pipeline Studio (`1B` creation presets,
//! `2B` step entity pills, broken-reference detection & step edits written back to the TOML, and
//! `3B` merged parallel-audit findings with consensus filtering and human triage). No iced
//! widgets or I/O.

use protoagent_core::pipeline::verdict::{cluster_findings, Finding, FindingSource, MergedFinding};
use protoagent_core::pipeline::{parse, JoinPolicy, Pipeline, Run, Step, StepKind};
use protoagent_core::profiles::Profile;
use protoagent_core::roles::Role;
use std::collections::BTreeSet;
use std::time::Duration;
use toml_edit::{DocumentMut, Item, Table, Value};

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
            Self::ParallelAuditAndFix => "code → (claude + codex) → synthesize & fix → test",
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

/// Indexes of the `names` the sidebar's search shows: every word of `query` is in the name.
pub fn matching<'a>(query: &str, names: impl Iterator<Item = &'a str>) -> Vec<usize> {
    let query = query.to_lowercase();
    names
        .enumerate()
        .filter(|(_, n)| {
            let n = n.to_lowercase();
            query.split_whitespace().all(|w| n.contains(w))
        })
        .map(|(i, _)| i)
        .collect()
}

/// The editable fields of a step as the Step Inspector (`2B`) shows them; empty text: not set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepDraft {
    /// id of the step; not editable
    pub id: String,
    /// `agent` of an agent step
    pub client: String,
    pub model: String,
    pub sandbox: Option<bool>,
    pub verdict: bool,
    pub parallel: String,
    /// of the whole `parallel` group: its first step's `join` decides
    pub join: JoinPolicy,
    pub on_fail: String,
    /// `90s`, `20m`, `2h`
    pub timeout: String,
}

impl StepDraft {
    /// The draft of step `i` as `p` has it.
    pub fn of(p: &Pipeline, i: usize) -> Option<Self> {
        let s = p.steps.get(i)?;
        let first = match &s.parallel {
            Some(g) => (p.steps.iter()).find(|x| x.parallel.as_ref() == Some(g)),
            None => None,
        };
        Some(Self {
            id: s.id.clone(),
            client: match &s.kind {
                StepKind::Agent { agent, .. } => agent.clone(),
                _ => String::new(),
            },
            model: s.model.clone().unwrap_or_default(),
            sandbox: s.sandbox,
            verdict: s.verdict,
            parallel: s.parallel.clone().unwrap_or_default(),
            join: first.unwrap_or(s).join,
            on_fail: s.on_fail.clone().unwrap_or_default(),
            timeout: s.timeout.map_or_else(String::new, timeout_text),
        })
    }
}

/// A timeout as the TOML spells it, in the largest unit that keeps it exact.
fn timeout_text(d: Duration) -> String {
    match d.as_secs() {
        s if s % 3600 == 0 => format!("{}h", s / 3600),
        s if s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// `join` as the TOML spells it.
pub fn join_name(j: JoinPolicy) -> &'static str {
    match j {
        JoinPolicy::Collect => "collect",
        JoinPolicy::AllOk => "all_ok",
        JoinPolicy::Majority => "majority",
    }
}

/// Sets `key` of a step, or removes it on None; the comment after a replaced value stays.
fn set_key(t: &mut Table, key: &str, value: Option<Value>) {
    let Some(mut v) = value else {
        t.remove(key);
        return;
    };
    if let Some(old) = t.get(key).and_then(Item::as_value) {
        *v.decor_mut() = old.decor().clone();
    }
    t[key] = Item::Value(v);
}

/// Writes the fields that differ between `old` and `new` into the pipeline `text`, leaving every
/// other line as it is. Err says why the result would not be a pipeline.
pub fn apply_draft(
    text: &str,
    roles: &[Role],
    old: &StepDraft,
    new: &StepDraft,
) -> Result<(String, Pipeline), String> {
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    let steps = doc
        .get_mut("step")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or("steps are not written as [[step]]: edit the TOML")?;
    let field = |t: &Table, key: &str| t.get(key).and_then(Item::as_str).map(str::to_owned);
    let trimmed = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
    let group = trimmed(&new.parallel);
    let moved = trimmed(&old.parallel) != group;
    // a step that enters a group takes the group's `join`, unless the human picked one
    let mut join = (new.join != old.join || moved).then_some(new.join);
    if moved && new.join == old.join {
        let first = (steps.iter())
            .find(|t| group.is_some() && field(t, "parallel") == group)
            .map(|t| field(t, "join"));
        if let Some(theirs) = first {
            join = [JoinPolicy::AllOk, JoinPolicy::Majority]
                .into_iter()
                .find(|j| theirs.as_deref() == Some(join_name(*j)))
                .or(Some(JoinPolicy::Collect));
        }
    }
    let t = steps
        .iter_mut()
        .find(|t| field(t, "id").as_deref() == Some(&new.id))
        .ok_or_else(|| format!("the file has no step `{}`", new.id))?;
    for (key, was, is) in [
        ("agent", &old.client, &new.client),
        ("model", &old.model, &new.model),
        ("parallel", &old.parallel, &new.parallel),
        ("on_fail", &old.on_fail, &new.on_fail),
        ("timeout", &old.timeout, &new.timeout),
    ] {
        if was != is {
            set_key(t, key, trimmed(is).map(Value::from));
        }
    }
    if old.sandbox != new.sandbox {
        set_key(t, "sandbox", new.sandbox.map(Value::from));
    }
    if old.verdict != new.verdict {
        set_key(t, "verdict", new.verdict.then(|| Value::from(true)));
    }
    if let Some(join) = join {
        let value = (join != JoinPolicy::Collect).then(|| Value::from(join_name(join)));
        if group.is_none() {
            set_key(t, "join", None);
        }
        for t in steps.iter_mut() {
            if group.is_some() && field(t, "parallel") == group {
                set_key(t, "join", value.clone());
            }
        }
    }
    let text = doc.to_string();
    let spec = parse(&text, roles).map_err(|e| e.to_string())?;
    Ok((text, spec))
}

/// Path of a finding's file: absolute as it is, else under `base`, the tree the run worked in.
pub fn finding_path(base: &str, file: &str) -> String {
    if file.starts_with('/') {
        return file.to_owned();
    }
    let rel = file.strip_prefix("./").unwrap_or(file);
    format!("{}/{rel}", base.trim_end_matches('/'))
}

/// The step that fixes `run`'s findings: the picked agent step `sel`, else the one the run
/// itself goes to: `on_fail` of a rejecting step, or the first agent step after the last of them
/// that gives no verdict; else the last such step before them.
pub fn fix_target(run: &Run, sel: Option<usize>) -> Option<usize> {
    let steps = &run.pipeline.steps;
    let agent = |s: &Step| matches!(s.kind, StepKind::Role { .. } | StepKind::Agent { .. });
    if let Some(i) = sel.filter(|&i| steps.get(i).is_some_and(agent)) {
        return Some(i);
    }
    let rejected = |i: &usize| {
        run.steps
            .get(*i)
            .and_then(|s| s.verdict.as_ref())
            .is_some_and(|v| !v.ok)
    };
    let rejecting: Vec<usize> = (0..steps.len()).filter(rejected).collect();
    let last = *rejecting.last()?;
    let on_fail = rejecting.iter().find_map(|&i| steps[i].on_fail.as_ref());
    if let Some(i) = on_fail.and_then(|id| steps.iter().position(|s| &s.id == id)) {
        return Some(i);
    }
    let fixes = |i: &usize| agent(&steps[*i]) && !steps[*i].verdict;
    (last + 1..steps.len())
        .find(fixes)
        .or_else(|| (0..last).rev().find(fixes))
}

/// The feedback "Fix selected" sends: one finding per line.
pub fn fix_feedback(visible: &[(usize, &MergedFinding)]) -> String {
    let lines: Vec<String> = (visible.iter())
        .map(|(_, f)| format!("- {}", f.canonical.to_line()))
        .collect();
    lines.join("\n")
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
    use protoagent_core::pipeline::{RunState, StepRun, StepState};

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

    /// A run of the parallel audit whose two auditors rejected.
    fn audit_run() -> Run {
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
                spend: Default::default(),
                last_feedback_hash: String::new(),
                unverified: vec![],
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
        Run {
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
            replay_base_usd: 0.0,
            replay_stale: vec![],
            ticket: String::new(),
            links: std::collections::BTreeMap::new(),
        }
    }

    const FILE: &str = r#"name = "p"

# writes the code
[[step]]
id = "code"
agent = "claude"
model = "opus" # the strong one
prompt = """
Do it.
"""

[[step]]
id = "audit-a"
agent = "claude"
parallel = "audit"
join = "all_ok"

[[step]]
id = "audit-b"
agent = "codex"
parallel = "audit"
join = "all_ok"

[[step]]
id = "test"
run = "cargo test"
"#;

    /// `FILE` with step `i` edited by `f`.
    fn edited(i: usize, f: impl Fn(&mut StepDraft)) -> Result<(String, Pipeline), String> {
        let old = StepDraft::of(&parse(FILE, &[]).unwrap(), i).unwrap();
        let mut new = old.clone();
        f(&mut new);
        apply_draft(FILE, &[], &old, &new)
    }

    #[test]
    fn a_step_edit_changes_only_its_own_lines() {
        assert_eq!(edited(0, |_| ()).unwrap().0, FILE);
        let (text, p) = edited(0, |d| {
            d.model = "sonnet".into();
            d.sandbox = Some(false);
            d.verdict = true;
            d.timeout = "90s".into();
        })
        .unwrap();
        let s = &p.steps[0];
        assert_eq!(
            (s.model.as_deref(), s.sandbox, s.verdict, s.timeout),
            (
                Some("sonnet"),
                Some(false),
                true,
                Some(Duration::from_secs(90))
            )
        );
        for kept in [
            "# writes the code",
            "model = \"sonnet\" # the strong one",
            "\nDo it.\n",
        ] {
            assert!(text.contains(kept), "{kept}: {text}");
        }
        let after = |t: &str| t.split_once("id = \"audit-a\"").unwrap().1.to_owned();
        assert_eq!(after(&text), after(FILE));
        // cleared fields leave the file
        let (text, p) = edited(0, |d| d.model.clear()).unwrap();
        assert!(!text.contains("model"), "{text}");
        assert_eq!(p.steps[0].model, None);
    }

    #[test]
    fn join_is_written_on_the_whole_group() {
        let (_, p) = edited(2, |d| d.join = JoinPolicy::Majority).unwrap();
        assert_eq!(p.steps[1].join, JoinPolicy::Majority);
        assert_eq!(p.steps[2].join, JoinPolicy::Majority);
        // a step that enters the group does not change how it joins, even as its first member
        let (_, p) = edited(0, |d| d.parallel = "audit".into()).unwrap();
        assert!(p.steps[..3].iter().all(|s| s.join == JoinPolicy::AllOk));
        let (text, p) = edited(2, |d| d.parallel.clear()).unwrap();
        assert_eq!(p.steps[2].join, JoinPolicy::Collect);
        assert_eq!(text.matches("join").count(), 1, "{text}");
    }

    #[test]
    fn an_edit_that_breaks_the_pipeline_is_refused() {
        let e = edited(3, |d| d.on_fail = "test".into()).unwrap_err();
        assert!(e.contains("on_fail"), "{e}");
        assert!(edited(0, |d| d.timeout = "soon".into()).is_err());
        assert!(edited(3, |d| d.model = "opus".into()).is_err());
        assert!(edited(3, |d| d.parallel = "audit".into()).is_ok());
        let old = StepDraft::of(&parse(FILE, &[]).unwrap(), 3).unwrap();
        let gone = FILE.replace("\"test\"", "\"check\"");
        let new = StepDraft {
            timeout: "5m".into(),
            ..old.clone()
        };
        let e = apply_draft(&gone, &[], &old, &new).unwrap_err();
        assert!(e.contains("no step `test`"), "{e}");
    }

    #[test]
    fn the_search_takes_words_in_any_order() {
        let names = ["feature-wave", "bugfix", "wave-audit"];
        let hits = |q: &str| matching(q, names.into_iter());
        assert_eq!(hits("  "), [0, 1, 2]);
        assert_eq!(hits("WAVE"), [0, 2]);
        assert_eq!(hits("wave feat"), [0]);
        assert!(hits("deploy").is_empty());
    }

    #[test]
    fn finding_paths_are_in_the_run_tree() {
        assert_eq!(finding_path("/w/", "src/a.rs"), "/w/src/a.rs");
        assert_eq!(finding_path("/w", "./src/a.rs"), "/w/src/a.rs");
        assert_eq!(finding_path("/w", "/abs/a.rs"), "/abs/a.rs");
    }

    #[test]
    fn findings_go_to_the_step_that_fixes_them() {
        let mut run = audit_run();
        assert_eq!(fix_target(&run, None), Some(3), "synthesize-fix");
        assert_eq!(fix_target(&run, Some(0)), Some(0), "the picked agent step");
        assert_eq!(
            fix_target(&run, Some(4)),
            Some(3),
            "a command fixes nothing"
        );
        run.pipeline.steps[2].on_fail = Some("code".into());
        assert_eq!(fix_target(&run, None), Some(0));
        run.pipeline.steps[2].on_fail = None;
        run.pipeline.steps[3].verdict = true;
        assert_eq!(fix_target(&run, None), Some(0), "nothing after them fixes");

        let merged = merged_findings_for_run(&run);
        let solo: BTreeSet<usize> = (0..merged.len()).filter(|&i| merged[i].consensus).collect();
        let visible = filter_merged_findings(&merged, &FindingsFilter::All, &solo);
        assert_eq!(
            fix_feedback(&visible),
            "- src/a.rs:1 claude nit\n- src/b.rs:5 codex nit"
        );
    }

    #[test]
    fn merged_findings_clusters_and_filters_by_consensus_and_client() {
        let merged = merged_findings_for_run(&audit_run());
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
