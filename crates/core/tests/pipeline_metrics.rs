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
        spent: Default::default(),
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
    assert_eq!(m.failures["exit code"], 1);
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
    assert_eq!(m.failures["exit code"], 1);
    assert_eq!(m.failures["too vague"], 1);
    assert_eq!(aggregate(&[]), Default::default());
}

#[test]
fn verdicts_stale_skips_and_prefix_grouped_failures() {
    use protoagent_core::pipeline::metrics::VerdictMetrics;

    let mut run = fixtures().into_iter().next().expect("a fixture");
    run.history = vec![
        item("2026-11-05T10:00:00Z", "review", "started", ""),
        item(
            "2026-11-05T10:01:00Z",
            "review",
            "verdict_reject",
            "verdict: rejected\n- bug 1",
        ),
        item(
            "2026-11-05T10:01:00Z",
            "review",
            "failed",
            "verdict: rejected\n- bug 1",
        ),
        item("2026-11-05T10:02:00Z", "review", "verdict_ok", ""),
        item("2026-11-05T10:02:00Z", "review", "handoff", ""),
        item(
            "2026-11-05T10:03:00Z",
            "merge",
            "failed",
            "stale: gate was checked on aaaaaaa, the tree is now bbbbbbb",
        ),
        item(
            "2026-11-05T10:04:00Z",
            "merge",
            "failed",
            "stale: review was checked on 1111111, the tree is now 2222222",
        ),
        item(
            "2026-11-05T10:05:00Z",
            "merge",
            "failed",
            "missing: gate is not done",
        ),
        item("2026-11-05T10:06:00Z", "test", "failed", "exit code 1"),
        item("2026-11-05T10:07:00Z", "test", "failed", "exit code 127"),
        item(
            "2026-11-05T10:08:00Z",
            "test",
            "failed",
            "timeout after 30 min",
        ),
        item("2026-11-05T10:09:00Z", "review", "failed", "no verdict"),
        item("2026-11-05T10:10:00Z", "critical", "skipped", ""),
        item("2026-11-05T10:11:00Z", "critical", "skipped", ""),
    ];
    let m = aggregate(&[run]);
    assert_eq!(m.verdicts["review"], VerdictMetrics { ok: 1, rejected: 1 });
    assert_eq!(m.stale, 2);
    assert_eq!(m.skips["critical"], 2);
    assert_eq!(m.failures["verdict"], 1);
    assert_eq!(m.failures["stale"], 2);
    assert_eq!(m.failures["missing"], 1);
    assert_eq!(m.failures["exit code"], 2);
    assert_eq!(m.failures["timeout"], 1);
    assert_eq!(m.failures["no verdict"], 1);
}

#[test]
fn ticket_pr_and_cost_aggregates_serialize() {
    let mut r1 = fixtures().into_iter().next().expect("a fixture");
    r1.ticket = "https://github.com/o/r/issues/10".into();
    r1.links
        .insert("pr".into(), "https://github.com/o/r/pull/20".into());
    r1.steps[0].spend.cost_usd = 1.50;

    let mut r2 = fixtures().into_iter().next().expect("a fixture");
    r2.ticket.clear();
    r2.links.clear();
    r2.steps[0].spend.cost_usd = 0.50;

    let m = aggregate(&[r1, r2]);
    assert_eq!(m.runs, 2);
    assert_eq!(m.ticket_runs, 1);
    assert_eq!(m.pr_runs, 1);
    assert_eq!(m.total_micro_usd, 2_000_000);
    assert_eq!(m.avg_micro_usd, 1_000_000);
    assert!((m.total_usd() - 2.0).abs() < 1e-9);
    assert!((m.avg_usd() - 1.0).abs() < 1e-9);

    let json = serde_json::to_value(&m).expect("serialize metrics");
    assert_eq!(json["ticket_runs"], 1);
    assert_eq!(json["pr_runs"], 1);
    assert_eq!(json["total_micro_usd"], 2_000_000);
}
