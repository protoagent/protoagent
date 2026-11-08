//! `pipeline::metrics::aggregate` over the T1 run fixtures (§9 T11).

use protoagent_core::pipeline::metrics::aggregate;
use protoagent_core::pipeline::{HistoryItem, Run};
use std::path::PathBuf;

fn fixtures() -> Vec<Run> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pipeline");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .expect("fixture dir")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|p| serde_json::from_str(&std::fs::read_to_string(p).expect("fixture")).expect("run"))
        .collect()
}

fn item(at: &str, step: &str, event: &str, detail: &str) -> HistoryItem {
    HistoryItem {
        at: at.into(),
        step: step.into(),
        attempt: 0,
        event: event.into(),
        detail: detail.into(),
    }
}

#[test]
fn aggregate_fixtures() {
    let m = aggregate(&fixtures());
    assert_eq!(m.runs, 11);
    assert_eq!(m.states["running"], 7);
    assert_eq!(m.states["paused"], 1);
    // seven fixtures log `started` → `handoff` for plan, 10 min each
    assert_eq!(m.steps["plan"].secs, 7 * 600);
    assert_eq!(m.steps["plan"].attempts, 10);
    // run-paused.json: test returned 3 times → 4 executions
    assert_eq!(m.steps["test"].max_attempts, 4);
    assert_eq!(m.steps["lint"].failures, 1);
    assert_eq!(m.failures["exit code 1"], 1);
    assert_eq!(m.pauses, 1);
    // still paused and no `now`: the open pause has no end to measure against
    assert_eq!(m.paused_secs, 0);
    assert!(!m.steps.contains_key("nope"));
}

#[test]
fn pauses_failures_and_spans() {
    let mut run = fixtures().into_iter().next().expect("a fixture");
    run.history = vec![
        item("2026-11-05T10:00:00Z", "plan", "started", ""),
        item("2026-11-05T10:05:00Z", "plan", "failed", "exit code 1"),
        item("2026-11-05T10:05:00Z", "", "paused", "exit code 1"),
        item("2026-11-05T10:15:00Z", "", "resumed", ""),
        item("2026-11-05T10:15:00Z", "plan", "started", ""),
        item("2026-11-05T10:25:00Z", "plan", "handoff", ""),
        item("2026-11-05T10:25:00Z", "approve-plan", "gate", ""),
        item(
            "2026-11-05T10:30:00Z",
            "approve-plan",
            "rejected",
            "too vague",
        ),
        item(
            "2026-11-05T10:30:00Z",
            "approve-plan",
            "failed",
            "too vague",
        ),
        item("2026-11-05T10:30:00Z", "", "paused", "too vague"),
    ];
    run.now = "2026-11-05T11:00:00Z".into();
    let m = aggregate(&[run]);
    assert_eq!(m.pauses, 2);
    // 10 min until `resumed`, then 30 min of the open pause until `now`
    assert_eq!(m.paused_secs, 40 * 60);
    assert_eq!(m.steps["plan"].secs, 15 * 60);
    assert_eq!(m.steps["plan"].failures, 1);
    assert_eq!(m.steps["approve-plan"].secs, 5 * 60);
    assert_eq!(m.steps["approve-plan"].failures, 1);
    assert_eq!(m.failures["exit code 1"], 1);
    assert_eq!(m.failures["too vague"], 1);
    assert_eq!(aggregate(&[]), Default::default());
}
