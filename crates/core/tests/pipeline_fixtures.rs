//! The pipeline fixtures (`tests/fixtures/pipeline/`) match the contract types; T2, T3 and
//! T8 build on them.

use protoagent_core::pipeline::{Pipeline, Run, RunState, StepKind, StepState};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pipeline")
}

fn runs() -> Vec<(String, String)> {
    let mut v: Vec<_> = std::fs::read_dir(dir())
        .expect("fixture dir")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .map(|p| {
            let text = std::fs::read_to_string(&p).expect("fixture");
            (p.file_name().unwrap().to_string_lossy().into_owned(), text)
        })
        .collect();
    v.sort();
    v
}

#[test]
fn run_fixtures_round_trip() {
    let all = runs();
    assert!(!all.is_empty());
    for (name, text) in all {
        let run: Run = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let again: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(run, again, "{name}");
        assert_eq!(run.v, 1, "{name}");
        assert_eq!(run.steps.len(), run.pipeline.steps.len(), "{name}");
        assert!(run.cursor < run.steps.len(), "{name}");
    }
}

#[test]
fn run_fixtures_cover_every_state() {
    let mut run_states = BTreeSet::new();
    let mut step_states = BTreeSet::new();
    for (_, text) in runs() {
        let run: Run = serde_json::from_str(&text).unwrap();
        run_states.insert(format!("{:?}", run.state));
        for s in &run.steps {
            step_states.insert(match s.state {
                StepState::Pending => "pending",
                StepState::Starting { .. } => "starting",
                StepState::Running { .. } => "running",
                StepState::Gate { .. } => "gate",
                StepState::Done { .. } => "done",
                StepState::Failed { .. } => "failed",
            });
        }
    }
    let want_run: BTreeSet<_> = [
        RunState::Running,
        RunState::Paused,
        RunState::Done,
        RunState::Failed,
        RunState::Aborted,
    ]
    .iter()
    .map(|s| format!("{s:?}"))
    .collect();
    assert_eq!(run_states, want_run);
    assert_eq!(step_states.len(), 6, "{step_states:?}");
}

#[test]
fn feature_toml_deserializes() {
    let text = std::fs::read_to_string(dir().join("feature.toml")).unwrap();
    let p: Pipeline = toml::from_str(&text).unwrap();
    assert_eq!(p.name, "feature");
    assert!(p.worktree);
    assert_eq!(p.max_minutes, 240);
    let ids: Vec<_> = p.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        ["plan", "approve-plan", "code", "lint", "test", "pr", "ci"]
    );
    assert_eq!(
        p.steps[0].kind,
        StepKind::Role {
            role: "planner".into()
        }
    );
    assert!(matches!(p.steps[1].kind, StepKind::Gate { .. }));
    assert!(matches!(&p.steps[2].kind, StepKind::Agent { args, .. } if args.len() == 4));
    assert!(matches!(p.steps[3].kind, StepKind::Run { .. }));
    assert_eq!(p.steps[4].timeout, Some(Duration::from_secs(20 * 60)));
    assert_eq!(p.steps[4].max_attempts, Some(3));
    assert_eq!(p.steps[3].on_fail.as_deref(), Some("code"));

    // TOML round trip of the spec itself
    let again: Pipeline = toml::from_str(&toml::to_string(&p).unwrap()).unwrap();
    assert_eq!(p, again);
}
