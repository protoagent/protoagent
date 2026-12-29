//! View model of the pipeline graph (docs/ui/mockup/pipeline.html): nodes, loop-back arcs,
//! the run header and the graph geometry. Pure code, no iced types; the canvas draws from it.

use crate::model::SessionState;
use protoagent_core::pipeline::{
    Pipeline, Run, RunState, Step, StepKind, StepRun, StepSpend, StepState,
};
use protoagent_core::roles::Role;
use protoagent_core::time::secs;

pub const NODE_W: f32 = 168.0;
pub const NODE_H: f32 = 82.0;
pub const NODE_GAP: f32 = 24.0;
/// Distance from the bottom of a column to the first loop-back arc lane.
pub const ARC_FIRST_DROP: f32 = 24.0;
/// Vertical pitch between stacked loop-back arc lanes so pill labels never collide.
pub const ARC_LANE_GAP: f32 = 28.0;
/// Breathing room below the deepest arc lane (room for the lower half of its pill label).
pub const ARC_BOTTOM_PAD: f32 = 20.0;

/// Gap beside a `parallel` column: room for its frame and for the edges to fork and join.
const FORK_GAP: f32 = 48.0;
/// Vertical gap between the stacked members of a `parallel` group.
pub const ROW_GAP: f32 = 12.0;
/// The frame of a `parallel` group stands this far off its nodes.
const FRAME_PAD: f32 = 8.0;
/// Room above a frame for its label.
const FRAME_LABEL: f32 = 18.0;

/// A `parallel` group's frame: its box and what it is called.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupFrame {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub label: String,
}

/// An edge from the right side of a node to the left side of node `to`; it turns at `mid`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edge {
    pub to: usize,
    pub start: (f32, f32),
    pub end: (f32, f32),
    pub mid: f32,
}

/// Where the graph draws everything. Steps run left to right, one column each; the members of a
/// `parallel` group share a column.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub columns: Vec<std::ops::Range<usize>>,
    /// top left corner per node
    pub nodes: Vec<(f32, f32)>,
    /// per node, the y its loop-back arcs leave from: the bottom of its column
    pub foot: Vec<f32>,
    pub frames: Vec<GroupFrame>,
    pub edges: Vec<Edge>,
    pub w: f32,
    /// height without the arcs, which hang below it
    pub h: f32,
}

/// Contiguous steps of one `parallel` group make one column; any other step is its own.
fn columns(nodes: &[NodeView]) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        match out.last_mut() {
            Some(c) if n.parallel.is_some() && nodes[c.start].parallel == n.parallel => {
                c.end = i + 1;
            }
            _ => out.push(i..i + 1),
        }
    }
    out
}

/// Lays the graph out. Without a group of two or more this is one row at `NODE_GAP`.
pub fn layout(nodes: &[NodeView]) -> Layout {
    let columns = columns(nodes);
    let tall = |k: usize| k as f32 * NODE_H + k.saturating_sub(1) as f32 * ROW_GAP;
    let rows = columns.iter().map(|c| c.len()).max().unwrap_or(1);
    let (top, bottom) = if rows > 1 {
        (FRAME_LABEL + FRAME_PAD, FRAME_PAD)
    } else {
        (0.0, 0.0)
    };
    let mut l = Layout {
        nodes: Vec::with_capacity(nodes.len()),
        foot: Vec::with_capacity(nodes.len()),
        frames: Vec::new(),
        edges: Vec::new(),
        w: 0.0,
        h: top + tall(rows) + bottom,
        columns,
    };
    for (k, c) in l.columns.iter().enumerate() {
        let group = c.len() > 1;
        l.w += match k.checked_sub(1).map(|p| l.columns[p].len() > 1) {
            None if group => FRAME_PAD,
            None => 0.0,
            Some(before) if before || group => FORK_GAP,
            Some(_) => NODE_GAP,
        };
        let (x, h) = (l.w, tall(c.len()));
        let y = top + (tall(rows) - h) / 2.0;
        for row in 0..c.len() {
            l.nodes.push((x, y + row as f32 * (NODE_H + ROW_GAP)));
            l.foot.push(y + h + if group { FRAME_PAD } else { 0.0 });
        }
        if let (true, Some(name)) = (group, &nodes[c.start].parallel) {
            l.frames.push(GroupFrame {
                x: x - FRAME_PAD,
                y: y - FRAME_PAD,
                w: NODE_W + 2.0 * FRAME_PAD,
                h: h + 2.0 * FRAME_PAD,
                label: format!("parallel: {name}"),
            });
        }
        l.w += NODE_W;
    }
    if l.columns.last().is_some_and(|c| c.len() > 1) {
        l.w += FRAME_PAD;
    }
    for pair in l.columns.windows(2) {
        for from in pair[0].clone() {
            for to in pair[1].clone() {
                let start = (l.nodes[from].0 + NODE_W, l.nodes[from].1 + NODE_H / 2.0);
                let end = (l.nodes[to].0, l.nodes[to].1 + NODE_H / 2.0);
                l.edges.push(Edge {
                    to,
                    start,
                    end,
                    mid: (start.0 + end.0) / 2.0,
                });
            }
        }
    }
    l
}

/// Height of the graph over `h` of nodes: arcs hang below them; none leaves no dead band.
pub fn graph_height(h: f32, arcs: usize) -> f32 {
    match arcs {
        0 => h,
        n => h + ARC_FIRST_DROP + (n - 1) as f32 * ARC_LANE_GAP + ARC_BOTTOM_PAD,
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
    /// Optional parallel fan-out group name (`Step.parallel`).
    pub parallel: Option<String>,
    /// Optional model override (`Step.model`).
    pub model: Option<String>,
    /// Recorded verdict summary `(ok, finding_count)`.
    pub verdict_label: Option<(bool, usize)>,
    /// True when a `Done` step was checked on a different `PROTOAGENT_TREE`.
    pub stale: bool,
    /// Explicit sandbox flag from the step spec.
    pub sandbox: Option<bool>,
    /// What a finished step's sessions reported: `$0.12`, or tokens from an agent without costs.
    pub cost: Option<String>,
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
    /// `$1.23 of $5.00`; None while nothing was reported and the pipeline has no `max_usd`
    pub cost: Option<String>,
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
        parallel: step.parallel.clone(),
        model: step.model.clone(),
        verdict_label: None,
        stale: false,
        sandbox: step.sandbox,
        cost: None,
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
        .enumerate()
        .map(|(i, (step, sr))| {
            let mut n = base(step, &run.roles);
            let ago = |t: &str| secs(t).map_or_else(String::new, |t| growing(now - t));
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
                        (_, None) if cached(run, step, sr) => "cached".into(),
                        (_, None) => "skipped".into(),
                        _ => took(run, i, ended_at),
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
            n.verdict_label = sr.verdict.as_ref().map(|v| (v.ok, v.findings.len()));
            n.stale = matches!(sr.state, StepState::Done { .. })
                && !run.tree.is_empty()
                && !sr.tree.is_empty()
                && sr.tree != run.tree;
            if n.look == Look::Done {
                n.cost = spend_short(&sr.spend);
            }
            n
        })
        .collect()
}

/// Time from the step's last `started` to `ended_at`. The history is capped and may have lost
/// that item: then the step started when the step before it ended (or the run was created).
fn took(run: &Run, i: usize, ended_at: &str) -> String {
    let id = &run.pipeline.steps[i].id;
    let started = run
        .history
        .iter()
        .rev()
        .find(|h| &h.step == id && h.event == "started")
        .map(|h| h.at.as_str());
    let before = run.steps[..i].iter().rev().find_map(|s| match &s.state {
        StepState::Done { ended_at, .. } => Some(ended_at.as_str()),
        _ => None,
    });
    let start = started.or(before).unwrap_or(&run.created_at);
    match (secs(start), secs(ended_at)) {
        (Some(a), Some(b)) => dur(b - a),
        _ => String::new(),
    }
}

/// The step's result came from an earlier run (`cacheable`), so it has no session.
fn cached(run: &Run, step: &Step, sr: &StepRun) -> bool {
    !sr.skipped && (run.history.iter()).any(|h| h.step == step.id && h.event == "cached")
}

/// What the panel under the graph shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    /// the step's session works: why, Open terminal, its last lines
    Running,
    /// a gate waits for the human: the question, the handoff before it, Approve / Reject
    Gate,
    /// the run paused on this step's failure: the reason, the log tail, Retry / Skip
    Failed,
    /// the human paused the run here: Resume
    Paused,
    /// a step the user picked that is over or not reached
    Step,
    /// the run is over: how it ended, Delete
    Over,
}

/// The button Enter presses on the run screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Primary {
    OpenTerminal,
    Approve,
    Retry,
    Resume,
    None,
}

/// The step the panel is about (the picked one, else the run's cursor) and what it shows.
pub fn panel(run: &Run, sel: Option<usize>) -> (usize, Panel) {
    let i = sel
        .filter(|&i| i < run.steps.len())
        .unwrap_or(run.cursor.min(run.steps.len().saturating_sub(1)));
    let over = !matches!(run.state, RunState::Running | RunState::Paused);
    if over && sel.is_none() {
        return (i, Panel::Over);
    }
    let p = match run.steps.get(i).map(|s| &s.state) {
        Some(StepState::Starting { .. } | StepState::Running { .. }) => Panel::Running,
        Some(StepState::Gate { .. }) => Panel::Gate,
        Some(StepState::Failed { .. }) if !over => Panel::Failed,
        _ if run.state == RunState::Paused && i == run.cursor => Panel::Paused,
        _ => Panel::Step,
    };
    (i, p)
}

/// Enter on the run screen: the panel's first button.
pub fn primary(run: &Run, panel: Panel, step: usize) -> Primary {
    match panel {
        Panel::Gate => Primary::Approve,
        Panel::Failed => Primary::Retry,
        Panel::Paused => Primary::Resume,
        Panel::Running | Panel::Step if step_session(run, step).is_some() => Primary::OpenTerminal,
        _ => Primary::None,
    }
}

/// The session of step `i`, if it had one.
pub fn step_session(run: &Run, i: usize) -> Option<&str> {
    match &run.steps.get(i)?.state {
        StepState::Starting { assignment }
        | StepState::Running { assignment, .. }
        | StepState::Done {
            assignment: Some(assignment),
            ..
        }
        | StepState::Failed {
            assignment: Some(assignment),
            ..
        } => Some(assignment),
        _ => None,
    }
}

/// The handoff a gate at step `i` asks about: the nearest earlier step that ended with a
/// session, as `next::render_prompt` picks it. Its file name in the run dir.
pub fn gate_handoff(run: &Run, i: usize) -> Option<String> {
    run.steps[..i.min(run.steps.len())]
        .iter()
        .zip(&run.pipeline.steps)
        .rev()
        .find(|(s, _)| {
            matches!(
                s.state,
                StepState::Done {
                    assignment: Some(_),
                    ..
                }
            ) && s.has_handoff != Some(false)
        })
        .map(|(_, p)| format!("handoff-{}.md", p.id))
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
            growing(used),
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
        cost: run_cost(run),
    }
}

/// What the run spent. A replay starts the `max_usd` count anew, so the limit is compared with
/// the spend since then and the total follows.
fn run_cost(run: &Run) -> Option<String> {
    let total = run.total_usd();
    match run.pipeline.max_usd {
        Some(max) if run.replay_base_usd > 0.0 => Some(format!(
            "${:.2} of ${max:.2} · ${total:.2} in total",
            (total - run.replay_base_usd).max(0.0)
        )),
        Some(max) => Some(format!("${total:.2} of ${max:.2}")),
        None if total > 0.0 => Some(format!("${total:.2}")),
        None => None,
    }
}

/// `950`, `12k`, `1.4M`
fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..999_500 => format!("{:.0}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// A node's spend: the cost, else the tokens of an agent that reports none.
fn spend_short(s: &StepSpend) -> Option<String> {
    if s.cost_usd > 0.0 {
        return Some(format!("${:.2}", s.cost_usd));
    }
    (s.input + s.output > 0).then(|| format!("{} tok", tokens(s.input + s.output)))
}

/// The step panel's spend: `$0.12 · 12k in / 3k out`.
pub fn spend_text(s: &StepSpend) -> Option<String> {
    let usd = (s.cost_usd > 0.0).then(|| format!("${:.2}", s.cost_usd));
    let tok = (s.input + s.output > 0)
        .then(|| format!("{} in / {} out", tokens(s.input), tokens(s.output)));
    match (usd, tok) {
        (Some(u), Some(t)) => Some(format!("{u} · {t}")),
        (u, t) => u.or(t),
    }
}

/// The cost of each round of step `i`: `rounds $3.10 + $0.90`. None for a single round, and for
/// an agent that reports no cost.
pub fn rounds_text(run: &Run, i: usize) -> Option<String> {
    let rounds = run.rounds(i);
    if rounds.len() < 2 || rounds.iter().all(|r| r.cost_usd <= 0.0) {
        return None;
    }
    let usd: Vec<_> = (rounds.iter())
        .map(|r| format!("${:.2}", r.cost_usd))
        .collect();
    Some(format!("rounds {}", usd.join(" + ")))
}

/// What the run's closed steps could not verify, as `step: check`; at most `max` lines, the last
/// one then counts the rest.
pub fn unverified_lines(run: &Run, max: usize) -> Vec<String> {
    let mut lines: Vec<_> = (run.unverified())
        .map(|(step, check)| format!("{step}: {check}"))
        .collect();
    if lines.len() > max {
        let rest = lines.len() - (max - 1);
        lines.truncate(max - 1);
        lines.push(format!("and {rest} more in run.json"));
    }
    lines
}

/// A duration that still grows, in whole minutes (`now` under one): the screen changes once a
/// minute, not every second (SYSTEM.md §9).
fn growing(s: i64) -> String {
    match s {
        ..60 => "now".into(),
        _ => dur(s / 60 * 60),
    }
}

/// `14s`, `2m 40s`, `12m`, `4h`, `1h 04m`.
pub fn dur(s: i64) -> String {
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
    fn a_step_without_a_session_reads_cached_or_skipped() {
        let mut r = fixture("run-running.json");
        let i = (r.pipeline.steps.iter())
            .position(|s| !matches!(s.kind, StepKind::Gate { .. }))
            .expect("a step with a session");
        r.steps[i].state = StepState::Done {
            assignment: None,
            ended_at: "2026-11-05T10:44:00Z".into(),
        };
        assert_eq!(nodes(&r, 0)[i].line2, "skipped");
        r.history.push(HistoryItem {
            at: "2026-11-05T10:44:00Z".into(),
            step: r.pipeline.steps[i].id.clone(),
            attempt: 0,
            event: "cached".into(),
            detail: "from run r0".into(),
            spent: Default::default(),
        });
        assert_eq!(nodes(&r, 0)[i].line2, "cached");
        r.steps[i].skipped = true;
        assert_eq!(nodes(&r, 0)[i].line2, "skipped", "skipped after a replay");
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
                spent: Default::default(),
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
    fn panel_and_primary_per_fixture() {
        let want = [
            ("run-running.json", Panel::Running, Primary::OpenTerminal),
            ("run-step-gate.json", Panel::Gate, Primary::Approve),
            ("run-paused.json", Panel::Failed, Primary::Retry),
            ("run-done.json", Panel::Over, Primary::None),
            ("run-aborted.json", Panel::Over, Primary::None),
        ];
        for (name, p, prim) in want {
            let r = fixture(name);
            let (i, got) = panel(&r, None);
            assert_eq!((got, primary(&r, got, i)), (p, prim), "{name}");
        }
        let r = fixture("run-done.json");
        assert_eq!(panel(&r, Some(0)), (0, Panel::Step), "a picked step");
        assert_eq!(primary(&r, Panel::Step, 0), Primary::OpenTerminal);
        assert_eq!(
            primary(&r, Panel::Step, 1),
            Primary::None,
            "a gate has no session"
        );
        let mut r = fixture("run-running.json");
        r.state = RunState::Paused;
        r.steps[4].state = StepState::Pending;
        assert_eq!(panel(&r, None).1, Panel::Paused);
        assert_eq!(primary(&r, Panel::Paused, 4), Primary::Resume);
        assert_eq!(gate_handoff(&r, 1).as_deref(), Some("handoff-plan.md"));
    }

    #[test]
    fn done_time_without_started_in_history() {
        let n = nodes(&fixture("run-done.json"), 0);
        assert_eq!(n[2].line2, "28m", "code: from approve-plan's end");
        assert_eq!(n[6].line2, "10m");
    }

    /// Nodes named by position, in the given `parallel` groups.
    fn grouped(groups: &[Option<&str>]) -> Vec<NodeView> {
        let steps: String = groups
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let g = g.map_or_else(String::new, |g| format!("parallel = \"{g}\"\n"));
                format!("[[step]]\nid = \"s{i}\"\nrun = \"true\"\n{g}")
            })
            .collect();
        let p = protoagent_core::pipeline::parse(&format!("name = \"p\"\n{steps}"), &[]);
        preview_nodes(&p.expect("pipeline parses"), &[])
    }

    #[test]
    fn a_pipeline_without_groups_is_one_row() {
        // a group of one has nothing to run beside it: no frame
        let step_pitch = NODE_W + NODE_GAP;
        for groups in [[None, None, None], [None, Some("solo"), None]] {
            let l = layout(&grouped(&groups));
            assert_eq!(
                l.nodes,
                [(0.0, 0.0), (step_pitch, 0.0), (step_pitch * 2.0, 0.0)]
            );
            assert_eq!((l.w, l.h), (NODE_W * 3.0 + NODE_GAP * 2.0, NODE_H));
            assert_eq!(l.foot, [NODE_H; 3]);
            assert!(l.frames.is_empty());
            assert!(l.edges.iter().all(|e| e.start.1 == e.end.1));
            assert_eq!(l.edges.len(), 2);
        }
        assert_eq!(graph_height(NODE_H, 0), NODE_H);
        assert_eq!(
            graph_height(NODE_H, 3),
            NODE_H + ARC_FIRST_DROP + 2.0 * ARC_LANE_GAP + ARC_BOTTOM_PAD
        );
    }

    #[test]
    fn a_group_forks_and_joins() {
        let g = Some("audit");
        let l = layout(&grouped(&[None, g, g, g, None]));
        assert_eq!(l.columns, [0..1, 1..4, 4..5]);
        let x: Vec<f32> = l.nodes.iter().map(|n| n.0).collect();
        let fork_pitch = NODE_W + FORK_GAP;
        assert_eq!(
            x,
            [0.0, fork_pitch, fork_pitch, fork_pitch, fork_pitch * 2.0]
        );
        assert_eq!(l.nodes[2].1 - l.nodes[1].1, NODE_H + ROW_GAP);
        assert_eq!(l.nodes[0].1, l.nodes[2].1, "level with the middle member");
        // three edges fork to the members, three join on the last step
        let to: Vec<usize> = l.edges.iter().map(|e| e.to).collect();
        assert_eq!(to, [1, 2, 3, 4, 4, 4]);
        let f = &l.frames[0];
        assert_eq!((l.frames.len(), f.label.as_str()), (1, "parallel: audit"));
        for &(x, y) in &l.nodes[1..4] {
            assert!(x > f.x && y > f.y && x + NODE_W < f.x + f.w && y + NODE_H < f.y + f.h);
        }
        assert!(l.edges.iter().all(|e| e.start.0 < e.mid && e.mid < e.end.0));
        assert_eq!(l.foot[1..4], [f.y + f.h; 3], "arcs start under the frame");
        assert!(l.foot.iter().all(|&y| y <= l.h));
    }

    #[test]
    fn groups_at_both_ends_keep_their_frames_inside() {
        let (a, b) = (Some("a"), Some("b"));
        let l = layout(&grouped(&[a, a, b, b, b]));
        assert_eq!(l.edges.len(), 6, "every member of b waits for all of a");
        for f in &l.frames {
            assert!(f.x >= 0.0 && f.y >= FRAME_LABEL && f.x + f.w <= l.w && f.y + f.h <= l.h);
        }
        assert!(l.frames[0].x + l.frames[0].w < l.frames[1].x);
    }

    #[test]
    fn spend_is_shown_once_reported() {
        let mut r = fixture("run-done.json");
        assert_eq!(run_view(&r, 0).cost, None);
        assert_eq!(nodes(&r, 0)[0].cost, None);
        r.steps[0].spend.cost_usd = 1.234;
        r.steps[0].spend.input = 12_300;
        r.steps[0].spend.output = 1_400_000;
        r.steps[2].spend.output = 950;
        let n = nodes(&r, 0);
        assert_eq!(n[0].cost.as_deref(), Some("$1.23"));
        assert_eq!(n[2].cost.as_deref(), Some("950 tok"));
        assert_eq!(
            spend_text(&r.steps[0].spend).as_deref(),
            Some("$1.23 · 12k in / 1.4M out")
        );
        assert_eq!(run_view(&r, 0).cost.as_deref(), Some("$1.23"));
        r.pipeline.max_usd = Some(5.0);
        assert_eq!(run_view(&r, 0).cost.as_deref(), Some("$1.23 of $5.00"));
        r.replay_base_usd = 1.0;
        assert_eq!(
            run_view(&r, 0).cost.as_deref(),
            Some("$0.23 of $5.00 · $1.23 in total")
        );
        assert_eq!(tokens(999_600), "1.0M");
    }

    #[test]
    fn rounds_and_unverified_checks() {
        let mut r = fixture("run-done.json");
        let id = r.pipeline.steps[0].id.clone();
        let spent = |usd: f64| StepSpend {
            cost_usd: usd,
            ..Default::default()
        };
        r.steps[0].spend = spent(4.0);
        assert_eq!(rounds_text(&r, 0), None);
        for (event, usd) in [("started", 0.0), ("handoff", 0.0), ("started", 3.1)] {
            r.history.push(HistoryItem {
                at: "2026-11-05T10:44:00Z".into(),
                step: id.clone(),
                attempt: 0,
                event: event.into(),
                detail: String::new(),
                spent: spent(usd),
            });
        }
        let text = rounds_text(&r, 0).unwrap_or_default();
        assert!(text.ends_with("$3.10 + $0.90"), "{text}");

        assert!(unverified_lines(&r, 3).is_empty());
        r.steps[0].unverified = vec!["a".into(), "b".into(), "c".into(), "d".into()];
        assert_eq!(unverified_lines(&r, 4).len(), 4);
        let lines = unverified_lines(&r, 3);
        assert_eq!(lines[0], format!("{id}: a"));
        assert_eq!(lines[2], "and 2 more in run.json");
    }

    #[test]
    fn durations() {
        let got: Vec<_> = [14, 160, 720, 14_400, 3840].map(dur).into();
        assert_eq!(got, ["14s", "2m 40s", "12m", "4h", "1h 04m"]);
        let got: Vec<_> = [14, 160, 3840].map(growing).into();
        assert_eq!(got, ["now", "2m", "1h 04m"]);
    }
}
