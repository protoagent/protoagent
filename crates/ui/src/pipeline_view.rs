//! View model of the pipeline graph (docs/ui/mockup/pipeline.html): nodes, loop-back arcs,
//! the run header and the graph geometry. Pure code, no iced types; the canvas draws from it.

use crate::model::SessionState;
use protoagent_core::pipeline::{Pipeline, Run, RunState, Step, StepKind, StepState};
use protoagent_core::roles::Role;
use protoagent_core::time::secs;

pub const NODE_W: f32 = 136.0;
pub const NODE_H: f32 = 76.0;
pub const NODE_GAP: f32 = 24.0;

/// Left edge of node `i`: nodes sit on one row.
pub fn node_x(i: usize) -> f32 {
    i as f32 * (NODE_W + NODE_GAP)
}

/// Height of the graph: arcs hang below the row; none leaves no dead band.
pub fn graph_height(arcs: usize) -> f32 {
    match arcs {
        0 => NODE_H,
        n => NODE_H + 20.0 + (n - 1) as f32 * 14.0 + 24.0,
    }
}

/// What sits in the glyph slot: the agent's glyph, `$` for a command, `?` for a gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    /// agent name (`claude`, `opencode`), as `components::primitives::ag` takes it
    Agent(String),
    Run,
    Gate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Pending,
    Done,
    /// the step the run is on, in the session state words
    Current(SessionState),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeView {
    pub id: String,
    pub kind: NodeKind,
    /// status: `not started`, `4m`, `since 6m`, `approved`, the failure reason
    pub line2: String,
    /// what the step is: role name, agent, command or the gate question
    pub line3: String,
    /// (pass, max_attempts) once the step was returned into, as the mockup's `2/3`
    pub attempt: Option<(u32, u32)>,
    pub look: Look,
}

/// A loop-back below the row: step `from` failed and the run went back to `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arc {
    pub from: usize,
    pub to: usize,
    /// returns taken along it; 0 in a pipeline preview
    pub returns: u32,
}

/// Header facts of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunView {
    /// `running`, `waiting` (at a gate), `paused`, `done`, `failed`, `aborted`
    pub state: &'static str,
    /// `38m of 4h` while live (held time not counted), `1h 04m` once over
    pub time: String,
    pub branch: String,
    pub id: String,
}

fn base(step: &Step, roles: &[Role]) -> NodeView {
    let (kind, line3) = match &step.kind {
        StepKind::Role { role } => {
            let r = roles.iter().find(|r| &r.id == role || &r.name == role);
            (
                NodeKind::Agent(r.map_or_else(String::new, |r| r.agent.clone())),
                r.map_or_else(|| role.clone(), |r| r.name.clone()),
            )
        }
        StepKind::Agent { agent, .. } => (NodeKind::Agent(agent.clone()), agent.clone()),
        StepKind::Run { run } => (NodeKind::Run, run.clone()),
        StepKind::Gate { gate } => (NodeKind::Gate, gate.clone()),
    };
    NodeView {
        id: step.id.clone(),
        kind,
        line2: "not started".into(),
        line3,
        attempt: None,
        look: Look::Pending,
    }
}

/// Nodes of a pipeline that has no run: all pending.
pub fn preview_nodes(p: &Pipeline, roles: &[Role]) -> Vec<NodeView> {
    p.steps.iter().map(|s| base(s, roles)).collect()
}

/// Nodes of a run at `now` (unix seconds).
pub fn nodes(run: &Run, now: i64) -> Vec<NodeView> {
    let steps = &run.pipeline.steps;
    steps
        .iter()
        .zip(&run.steps)
        .map(|(step, sr)| {
            let mut n = base(step, &run.roles);
            let ago = |t: &str| secs(t).map_or_else(String::new, |t| dur(now - t));
            (n.look, n.line2) = match &sr.state {
                StepState::Pending => (Look::Pending, n.line2),
                StepState::Starting { .. } => {
                    (Look::Current(SessionState::Running), "starting".into())
                }
                StepState::Running { since, .. } => {
                    (Look::Current(SessionState::Running), ago(since))
                }
                StepState::Gate { since } => (
                    Look::Current(SessionState::Waiting),
                    format!("since {}", ago(since)),
                ),
                StepState::Done {
                    assignment,
                    ended_at,
                } => (
                    Look::Done,
                    match (&n.kind, assignment) {
                        (NodeKind::Gate, _) => "approved".into(),
                        (_, None) => "skipped".into(),
                        _ => took(run, &step.id, ended_at),
                    },
                ),
                StepState::Failed { reason, .. } => {
                    (Look::Current(SessionState::Error), reason.clone())
                }
            };
            if sr.attempt > 0 {
                let max = steps
                    .iter()
                    .filter(|s| s.on_fail.as_deref() == Some(&step.id))
                    .filter_map(|s| s.max_attempts)
                    .max()
                    .unwrap_or(0);
                // the last return still reads `3/3` (the mockup), not `4/3`
                let pass = sr.attempt + 1;
                n.attempt = Some((if max > 0 { pass.min(max) } else { pass }, max));
            }
            n
        })
        .collect()
}

/// Time from the step's last `started` to `ended_at`; empty when the history lost it.
fn took(run: &Run, id: &str, ended_at: &str) -> String {
    let start = run
        .history
        .iter()
        .rev()
        .find(|h| h.step == id && h.event == "started")
        .and_then(|h| secs(&h.at));
    match (start, secs(ended_at)) {
        (Some(a), Some(b)) => dur(b - a),
        _ => String::new(),
    }
}

/// Loop-backs a run took: the `returned` history items (`step` = target, `detail` = from).
pub fn arcs(run: &Run) -> Vec<Arc> {
    let idx = |id: &str| run.pipeline.steps.iter().position(|s| s.id == id);
    let mut out: Vec<Arc> = Vec::new();
    for h in run.history.iter().filter(|h| h.event == "returned") {
        let (Some(from), Some(to)) = (idx(&h.detail), idx(&h.step)) else {
            continue;
        };
        match out.iter_mut().find(|a| a.from == from && a.to == to) {
            Some(a) => a.returns += 1,
            None => out.push(Arc {
                from,
                to,
                returns: 1,
            }),
        }
    }
    out
}

/// Every `on_fail` of a pipeline: the loops it may take.
pub fn preview_arcs(p: &Pipeline) -> Vec<Arc> {
    p.steps
        .iter()
        .enumerate()
        .filter_map(|(from, s)| {
            let to = p
                .steps
                .iter()
                .position(|t| Some(&t.id) == s.on_fail.as_ref())?;
            Some(Arc {
                from,
                to,
                returns: 0,
            })
        })
        .collect()
}

/// Header facts of a run at `now` (unix seconds).
pub fn run_view(run: &Run, now: i64) -> RunView {
    let live = matches!(run.state, RunState::Running | RunState::Paused);
    let state = match run.state {
        RunState::Running
            if matches!(
                run.steps.get(run.cursor).map(|s| &s.state),
                Some(StepState::Gate { .. })
            ) =>
        {
            "waiting"
        }
        RunState::Running => "running",
        RunState::Paused => "paused",
        RunState::Done => "done",
        RunState::Failed => "failed",
        RunState::Aborted => "aborted",
    };
    // a finished run's clock stopped at the last `Now` it saw
    let end = if live { None } else { secs(&run.now) }.unwrap_or(now);
    let holding = secs(&run.held_since).map_or(0, |h| (end - h).max(0));
    let used = secs(&run.created_at).map_or(0, |c| end - c - run.held_secs - holding);
    let time = if live {
        format!(
            "{} of {}",
            dur(used),
            dur(i64::from(run.pipeline.max_minutes) * 60)
        )
    } else {
        dur(used)
    };
    RunView {
        state,
        time,
        branch: run.branch.clone(),
        id: run.id.clone(),
    }
}

/// `14s`, `2m 40s`, `12m`, `4h`, `1h 04m`.
fn dur(s: i64) -> String {
    let s = s.max(0);
    match s {
        0..60 => format!("{s}s"),
        60..600 if s % 60 != 0 => format!("{}m {}s", s / 60, s % 60),
        60..3600 => format!("{}m", s / 60),
        _ if s / 60 % 60 == 0 => format!("{}h", s / 3600),
        _ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::pipeline::HistoryItem;
    use protoagent_core::project::ProjectSnapshot;

    fn fixture(name: &str) -> Run {
        let p = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../core/tests/fixtures/pipeline/"
        );
        let text = std::fs::read_to_string(format!("{p}{name}")).expect("fixture");
        serde_json::from_str(&text).expect("run fixture")
    }

    /// The node of the first step in `state` (the serde tag).
    fn node_in(r: &Run, state: &str) -> NodeView {
        let i = r
            .steps
            .iter()
            .position(|s| serde_json::to_value(&s.state).expect("state")["state"] == state)
            .expect("fixture has the state");
        nodes(r, 0).swap_remove(i)
    }

    #[test]
    fn every_step_state_has_its_look() {
        use SessionState::*;
        let want = [
            ("run-step-pending.json", Look::Pending),
            ("run-step-starting.json", Look::Current(Running)),
            ("run-step-running.json", Look::Current(Running)),
            ("run-step-gate.json", Look::Current(Waiting)),
            ("run-step-done.json", Look::Done),
            ("run-step-failed.json", Look::Current(Error)),
        ];
        for (name, look) in want {
            let state = &name["run-step-".len()..name.len() - ".json".len()];
            assert_eq!(node_in(&fixture(name), state).look, look, "{name}");
        }
    }

    #[test]
    fn running_fixture_nodes() {
        let r = fixture("run-running.json");
        let n = nodes(&r, secs("2026-11-05T10:46:00Z").unwrap_or(0));
        assert_eq!(n[0].kind, NodeKind::Agent("claude".into()));
        assert_eq!(n[0].line3, "Planner");
        assert_eq!(n[0].line2, "10m");
        assert_eq!(n[1].kind, NodeKind::Gate);
        assert_eq!(n[1].line2, "approved");
        assert_eq!(n[4].kind, NodeKind::Run);
        assert_eq!(n[4].line2, "4m");
        assert_eq!(n[5].line2, "not started");
        let v = run_view(&r, secs("2026-11-05T10:38:00Z").unwrap_or(0));
        assert_eq!(
            (v.state, v.time.as_str(), v.branch.as_str()),
            ("running", "38m of 4h", "pa/add-json-flag")
        );
    }

    #[test]
    fn arcs_only_for_taken_loops() {
        let mut r = fixture("run-running.json");
        assert!(arcs(&r).is_empty());
        assert_eq!(preview_arcs(&r.pipeline).len(), 3);
        for _ in 0..2 {
            r.history.push(HistoryItem {
                at: "2026-11-05T10:44:00Z".into(),
                step: "code".into(),
                attempt: 1,
                event: "returned".into(),
                detail: "test".into(),
            });
        }
        assert_eq!(
            arcs(&r),
            [Arc {
                from: 4,
                to: 2,
                returns: 2
            }]
        );
        r.steps[2].attempt = 1;
        assert_eq!(nodes(&r, 0)[2].attempt, Some((2, 3)));
        r.steps[2].attempt = 3;
        assert_eq!(
            nodes(&r, 0)[2].attempt,
            Some((3, 3)),
            "returns spent: 3/3, not 4/3"
        );
    }

    #[test]
    fn held_time_is_not_counted() {
        let mut r = fixture("run-running.json");
        r.held_secs = 600;
        r.held_since = "2026-11-05T10:50:00Z".into();
        let v = run_view(&r, secs("2026-11-05T11:00:00Z").unwrap_or(0));
        assert_eq!(v.time, "40m of 4h");
    }

    #[test]
    fn snapshot_without_runs_still_reads() {
        let json = r#"{"path": "/p", "info": {}, "assignments": []}"#;
        let s: ProjectSnapshot = serde_json::from_str(json).expect("old snapshot");
        assert!(s.runs.is_empty() && s.pipelines.is_empty());
    }

    #[test]
    fn durations() {
        let got: Vec<_> = [14, 160, 720, 14_400, 3840].map(dur).into();
        assert_eq!(got, ["14s", "2m 40s", "12m", "4h", "1h 04m"]);
    }
}
