//! Table tests of the pure run automaton `pipeline::next` (T3): events in, states and actions
//! out, no IO. `drive` plays the engine's part: it writes `Starting`/`Running` as it would when
//! executing `CreateStep` / `OpenStep`.

use protoagent_core::pipeline::metrics::aggregate;
use protoagent_core::pipeline::{
    hand_over, next, render_prompt, Action, Event, Pipeline, Run, RunState, Step, StepKind,
    StepRun, StepState,
};
use protoagent_core::roles::Role;
use std::time::Duration;

const T0: &str = "2026-11-05T10:00:00Z";

fn step(id: &str, kind: StepKind) -> Step {
    Step {
        id: id.into(),
        kind,
        timeout: None,
        on_fail: None,
        max_attempts: None,
        headless: false,
        requires: Vec::new(),
        verdict: false,
        sandbox: None,
        parallel: None,
        join: protoagent_core::pipeline::JoinPolicy::Collect,
        model: None,
        model_intent: None,
        effort: None,
        fallback_agent: None,
        fallback_model: None,
        context: None,
        handoff_max_bytes: None,
        cacheable: false,
        holdout_dir: None,
        node: None,
        required_mcp_transports: Vec::new(),
    }
}

fn agent(id: &str) -> Step {
    step(
        id,
        StepKind::Agent {
            agent: "claude".into(),
            args: vec!["--model".into(), "opus".into()],
            prompt: "Task {task}; prev {handoff}; fb {feedback}".into(),
            mem_max: String::new(),
        },
    )
}

fn cmd(id: &str, run: &str) -> Step {
    step(id, StepKind::Run { run: run.into() })
}

fn gate(id: &str) -> Step {
    step(
        id,
        StepKind::Gate {
            gate: "Approve?".into(),
        },
    )
}

fn on_fail(mut s: Step, target: &str, max: u32) -> Step {
    s.on_fail = Some(target.into());
    s.max_attempts = Some(max);
    s
}

fn new_run(steps: Vec<Step>) -> Run {
    let n = steps.len();
    Run {
        v: 1,
        id: "r1".into(),
        pipeline: Pipeline {
            name: "p".into(),
            description: String::new(),
            worktree: false,
            max_minutes: 240,
            max_usd: None,
            max_concurrent_agents: None,
            steps,
        },
        roles: vec![],
        workdir: "/w".into(),
        worktree: String::new(),
        branch: String::new(),
        base: String::new(),
        tree: String::new(),
        state: RunState::Running,
        cursor: 0,
        steps: vec![StepRun::default(); n],
        history: vec![],
        created_at: T0.into(),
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

fn a(i: usize) -> String {
    format!("a{i}")
}

/// `next` plus the engine's bookkeeping for `CreateStep` (new assignment `a<step>`) and
/// `OpenStep`, both ending in `Running` since the run's clock.
fn drive(run: &Run, ev: Event) -> (Run, Vec<Action>) {
    let (mut r, acts) = next(run, &ev);
    let since = if r.now.is_empty() {
        r.created_at.clone()
    } else {
        r.now.clone()
    };
    for act in &acts {
        let (step, assignment) = match act {
            Action::CreateStep { step, .. } => (*step, a(*step)),
            Action::OpenStep { step, assignment } => (*step, assignment.clone()),
            _ => continue,
        };
        r.steps[step].state = StepState::Running {
            assignment,
            since: since.clone(),
        };
    }
    (r, acts)
}

fn exited(i: usize, code: i32) -> Event {
    Event::Session {
        assignment: a(i),
        alive: false,
        idle: false,
        waiting: false,
        exit_code: Some(code),
    }
}

fn handoff(i: usize) -> Event {
    Event::Handoff { assignment: a(i) }
}

fn events(r: &Run) -> Vec<String> {
    r.history
        .iter()
        .map(|h| {
            if h.step.is_empty() {
                h.event.clone()
            } else {
                format!("{}#{}:{}", h.step, h.attempt, h.event)
            }
        })
        .collect()
}

fn kinds(acts: &[Action]) -> Vec<&'static str> {
    acts.iter()
        .map(|a| match a {
            Action::CreateWorktree => "worktree",
            Action::CreateStep { .. } => "create",
            Action::OpenStep { .. } => "open",
            Action::Input { .. } => "input",
            Action::Stop { .. } => "stop",
            Action::WriteFeedback { .. } => "feedback",
            Action::Notify(_) => "notify",
            Action::Compact { .. } => "compact",
            Action::SetModel { .. } => "set_model",
            Action::WritePortableHandoff { .. } => "portable_handoff",
        })
        .collect()
}

fn running(i: usize) -> StepState {
    StepState::Running {
        assignment: a(i),
        since: T0.into(),
    }
}

/// Every (run, event) pair the tests below feed: each one applied twice must equal once.
fn replay_check(pairs: &[(Run, Event)]) {
    for (run, ev) in pairs {
        let (once, _) = next(run, ev);
        let (twice, _) = next(&once, ev);
        assert_eq!(once, twice, "event {ev:?} is not idempotent");
    }
}

#[test]
fn linear_agent_gate_run_to_done() {
    let r = new_run(vec![agent("plan"), gate("ok"), cmd("test", "cargo test")]);
    let mut seen = vec![];

    // start: the engine kicks a fresh run with Recover
    seen.push((r.clone(), Event::Recover));
    let (r, acts) = drive(&r, Event::Recover);
    let Action::CreateStep { step: 0, spec } = &acts[0] else {
        panic!("{acts:?}")
    };
    assert_eq!(spec.agent, "claude");
    assert_eq!(spec.name, "p·r1: plan");
    assert!(!spec.worktree);
    assert_eq!(
        spec.args,
        [
            "--model",
            "opus",
            "--add-dir",
            "/w/.protoagent/runs/r1",
            "--allowedTools",
            "Bash(protoagent handoff:*)"
        ]
    );
    assert!(spec
        .prompt
        .starts_with("Task /w/.protoagent/runs/r1/task.md; prev ; fb \n\n"));
    assert!(spec
        .prompt
        .contains("/w/.protoagent/runs/r1/handoff-plan.md` and run `protoagent handoff`"));

    // agent hands off → gate
    seen.push((r.clone(), Event::Now("2026-11-05T10:10:00Z".into())));
    let (r, _) = drive(&r, Event::Now("2026-11-05T10:10:00Z".into()));
    seen.push((r.clone(), handoff(0)));
    let (r, acts) = drive(&r, handoff(0));
    assert_eq!(acts, [Action::Notify("p: Approve?".into())]);
    assert_eq!(
        r.steps[0].state,
        StepState::Done {
            assignment: Some(a(0)),
            ended_at: "2026-11-05T10:10:00Z".into()
        }
    );
    assert_eq!(r.cursor, 1);
    assert_eq!(
        r.steps[1].state,
        StepState::Gate {
            since: "2026-11-05T10:10:00Z".into()
        }
    );

    // approve → run step as an `sh` assignment
    seen.push((r.clone(), Event::Approve));
    let (r, acts) = drive(&r, Event::Approve);
    let Action::CreateStep { step: 2, spec } = &acts[0] else {
        panic!("{acts:?}")
    };
    assert_eq!(
        (spec.agent.as_str(), spec.prompt.as_str()),
        ("sh", "cargo test")
    );
    assert!(spec.args.is_empty());

    // a live session changes nothing
    let alive = Event::Session {
        assignment: a(2),
        alive: true,
        idle: true,
        waiting: false,
        exit_code: None,
    };
    assert_eq!(next(&r, &alive), (r.clone(), vec![]));

    seen.push((r.clone(), exited(2, 0)));
    let (r, acts) = drive(&r, exited(2, 0));
    assert_eq!(r.state, RunState::Done);
    assert_eq!(kinds(&acts), ["stop", "stop", "notify"]);
    assert_eq!(
        acts,
        [
            Action::Stop { assignment: a(0) },
            Action::Stop { assignment: a(2) },
            Action::Notify("p: done".into())
        ]
    );
    assert_eq!(
        events(&r),
        [
            "plan#0:started",
            "plan#0:handoff",
            "ok#0:gate",
            "ok#0:approved",
            "test#0:started",
            "test#0:exited",
            "done"
        ]
    );

    // terminal: nothing moves any more
    for ev in [Event::Recover, Event::Retry, Event::Abort, handoff(0)] {
        assert_eq!(next(&r, &ev), (r.clone(), vec![]));
    }
    replay_check(&seen);
}

#[test]
fn run_step_fails_twice_then_passes() {
    let r = new_run(vec![agent("code"), on_fail(cmd("test", "t"), "code", 3)]);
    let (r, _) = drive(&r, Event::Recover);
    let (mut r, _) = drive(&r, handoff(0));
    let mut seen = vec![];
    for attempt in 1..=2u32 {
        seen.push((r.clone(), exited(1, 1)));
        let (r2, acts) = drive(&r, exited(1, 1));
        assert_eq!(
            acts[..2],
            [
                Action::WriteFeedback {
                    step: 0,
                    attempt,
                    from: "test".into(),
                    reason: "exit code 1".into()
                },
                Action::OpenStep {
                    step: 0,
                    assignment: a(0)
                },
            ]
        );
        assert_eq!(acts.len(), 2, "Input waits for an idle session: {acts:?}");
        let text = r2.steps[0].pending_input.as_deref().unwrap_or_default();
        assert!(text.contains(&format!(
            "/w/.protoagent/runs/r1/feedback-code-{attempt}.md"
        )));
        assert_eq!(r2.cursor, 0);
        assert_eq!(r2.steps[0].attempt, attempt);
        assert_eq!(r2.steps[1].state, StepState::Pending);
        assert_eq!(r2.state, RunState::Running);
        seen.push((r2.clone(), handoff(0)));
        let (r3, acts) = drive(&r2, handoff(0));
        assert_eq!(kinds(&acts), ["open"]);
        r = r3;
    }
    let (r, _) = drive(&r, exited(1, 0));
    assert_eq!(r.state, RunState::Done);
    assert_eq!(r.steps[0].attempt, 2);
    assert!(events(&r).contains(&"code#2:returned".to_string()));
    replay_check(&seen);
}

#[test]
fn max_attempts_exhausted_pauses_then_retry_restarts() {
    let r = new_run(vec![agent("code"), on_fail(cmd("test", "t"), "code", 1)]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (r, _) = drive(&r, exited(1, 1)); // the one allowed return
    let (r, _) = drive(&r, handoff(0));
    let (r, acts) = drive(&r, exited(1, 2));
    assert_eq!(r.state, RunState::Paused);
    assert_eq!(
        acts,
        [Action::Notify("p: step `test` failed: exit code 2".into())]
    );
    assert_eq!(
        r.steps[1].state,
        StepState::Failed {
            assignment: Some(a(1)),
            reason: "exit code 2".into()
        }
    );
    // paused: Resume does not get past a failure; stray events are ignored
    assert_eq!(next(&r, &Event::Resume), (r.clone(), vec![]));
    assert_eq!(next(&r, &Event::Approve), (r.clone(), vec![]));

    let (r2, acts) = next(&r, &Event::Retry);
    assert_eq!(r2.state, RunState::Running);
    assert_eq!(r2.steps[1].state, StepState::Starting { assignment: a(1) });
    assert_eq!(
        acts,
        [Action::OpenStep {
            step: 1,
            assignment: a(1)
        }]
    );
    replay_check(&[(r, Event::Retry)]);
}

#[test]
fn blocked_without_on_fail_pauses_and_skip_advances() {
    let r = new_run(vec![agent("plan"), cmd("lint", "l")]);
    let (r, _) = drive(&r, Event::Recover);
    let blocked = Event::Blocked {
        assignment: a(0),
        reason: "no access".into(),
    };
    // a Blocked from someone else's assignment is a no-op
    let stray = Event::Blocked {
        assignment: "other".into(),
        reason: "x".into(),
    };
    assert_eq!(next(&r, &stray), (r.clone(), vec![]));

    let (p, acts) = drive(&r, blocked.clone());
    assert_eq!(p.state, RunState::Paused);
    assert_eq!(kinds(&acts), ["notify"]);
    assert_eq!(events(&p)[1..], ["plan#0:failed", "paused"]);

    let (s, acts) = drive(&p, Event::Skip);
    assert_eq!(s.state, RunState::Running);
    assert_eq!(
        s.steps[0].state,
        StepState::Done {
            assignment: Some(a(0)),
            ended_at: T0.into()
        }
    );
    assert_eq!(kinds(&acts), ["create"]);
    assert_eq!(s.cursor, 1);
    replay_check(&[(r, blocked), (p, Event::Skip)]);
}

#[test]
fn action_failure_before_assignment_pauses() {
    let r = new_run(vec![cmd("lint", "l")]);
    let (r, _) = next(&r, &Event::Recover); // CreateStep issued, step still Pending
    let ev = Event::Blocked {
        assignment: String::new(),
        reason: "spawn failed".into(),
    };
    let (p, _) = next(&r, &ev);
    assert_eq!(p.state, RunState::Paused);
    assert_eq!(
        p.steps[0].state,
        StepState::Failed {
            assignment: None,
            reason: "spawn failed".into()
        }
    );
    // Retry without an assignment creates a fresh one
    let (r2, acts) = next(&p, &Event::Retry);
    assert_eq!(kinds(&acts), ["create"]);
    assert_eq!(r2.state, RunState::Running);
}

#[test]
fn agent_exit_without_handoff_fails() {
    let r = new_run(vec![agent("plan")]);
    let (r, _) = drive(&r, Event::Recover);
    let (p, _) = drive(&r, exited(0, 0));
    assert_eq!(p.state, RunState::Paused);
    assert!(
        matches!(&p.steps[0].state, StepState::Failed { reason, .. } if reason == "session exited without handoff")
    );
}

#[test]
fn waiting_session_leaves_run_alone() {
    let r = new_run(vec![agent("plan")]);
    let (r, _) = drive(&r, Event::Recover);
    let ev = Event::Session {
        assignment: a(0),
        alive: true,
        idle: false,
        waiting: true,
        exit_code: None,
    };
    let (r2, acts) = next(&r, &ev);
    assert!(acts.is_empty());
    assert_eq!(r2.state, RunState::Running);
    assert_eq!(r2.steps[0].waiting_since, T0);
    replay_check(&[(r, ev)]);
}

#[test]
fn step_timeout_stops_and_fails() {
    let mut s = cmd("test", "t");
    s.timeout = Some(Duration::from_secs(20 * 60));
    let r = new_run(vec![agent("code"), on_fail(s, "code", 3)]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0)); // test Running since T0

    let before = Event::Now("2026-11-05T10:19:59Z".into());
    let (r1, acts) = next(&r, &before);
    assert!(acts.is_empty());
    assert_eq!(r1.steps[1].state, running(1));

    let after = Event::Now("2026-11-05T10:20:00Z".into());
    let (r2, acts) = next(&r1, &after);
    assert_eq!(kinds(&acts), ["stop", "feedback", "open"]);
    assert_eq!(acts[0], Action::Stop { assignment: a(1) });
    assert!(
        matches!(&acts[1], Action::WriteFeedback { reason, .. } if reason == "timeout after 20 min")
    );
    assert_eq!(r2.cursor, 0);
    replay_check(&[(r1, after)]);
}

#[test]
fn default_timeouts_by_kind() {
    // run: 30 min
    let r = new_run(vec![cmd("t", "t")]);
    let (r, _) = drive(&r, Event::Recover);
    let (p, acts) = next(&r, &Event::Now("2026-11-05T10:30:00Z".into()));
    assert_eq!(kinds(&acts), ["stop", "notify"]);
    assert_eq!(p.state, RunState::Paused);
    // agent: 120 min
    let r = new_run(vec![agent("a")]);
    let (r, _) = drive(&r, Event::Recover);
    let (_, acts) = next(&r, &Event::Now("2026-11-05T11:59:59Z".into()));
    assert!(acts.is_empty());
    let (_, acts) = next(&r, &Event::Now("2026-11-05T12:00:00+00:00".into()));
    assert_eq!(kinds(&acts), ["stop", "notify"]);
}

#[test]
fn run_deadline_fails_run() {
    let mut r = new_run(vec![agent("a")]);
    r.pipeline.max_minutes = 60;
    let (r, _) = drive(&r, Event::Recover);
    let ev = Event::Now("2026-11-05T11:00:00Z".into());
    let (f, acts) = next(&r, &ev);
    assert_eq!(f.state, RunState::Failed);
    assert_eq!(kinds(&acts), ["stop", "notify"]);
    assert_eq!(events(&f).last().map(String::as_str), Some("failed"));
    replay_check(&[(r, ev)]);
}

#[test]
fn gate_reject_returns_or_pauses() {
    // with on_fail: back to the agent
    let r = new_run(vec![agent("plan"), on_fail(gate("ok"), "plan", 3)]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let rej = Event::Reject {
        reason: "too vague".into(),
    };
    let (b, acts) = drive(&r, rej.clone());
    assert_eq!(kinds(&acts), ["feedback", "open"]);
    assert_eq!(b.cursor, 0);
    assert_eq!(b.steps[0].attempt, 1);
    assert_eq!(b.steps[1].state, StepState::Pending);
    assert_eq!(
        events(&b)[2..],
        [
            "ok#0:gate",
            "ok#0:rejected",
            "ok#0:failed",
            "plan#1:returned",
            "plan#1:started"
        ]
    );
    // the agent's prompt on a fresh start would name the feedback file
    assert!(render_prompt(&b, 0).contains("fb /w/.protoagent/runs/r1/feedback-plan-1.md"));

    // without on_fail: pause
    let r2 = new_run(vec![agent("plan"), gate("ok")]);
    let (r2, _) = drive(&r2, Event::Recover);
    let (r2, _) = drive(&r2, handoff(0));
    let (p, _) = drive(&r2, rej.clone());
    assert_eq!(p.state, RunState::Paused);
    assert_eq!(
        p.steps[1].state,
        StepState::Failed {
            assignment: None,
            reason: "too vague".into()
        }
    );
    // `rejected` + `failed` in the history count as one failure (#362)
    let m = aggregate(std::slice::from_ref(&p));
    assert_eq!(m.steps["ok"].failures, 1);
    assert_eq!(m.failures["too vague"], 1);
    // Retry reopens the gate
    let (g, acts) = drive(&p, Event::Retry);
    assert!(matches!(g.steps[1].state, StepState::Gate { .. }));
    assert_eq!(kinds(&acts), ["notify"]);
    replay_check(&[(r, rej.clone()), (r2, rej), (p, Event::Retry)]);
}

#[test]
fn pause_resume_abort() {
    let r = new_run(vec![agent("plan"), cmd("lint", "l")]);
    let (r, _) = drive(&r, Event::Recover);
    let (p, acts) = next(&r, &Event::Pause);
    assert!(acts.is_empty());
    assert_eq!(p.state, RunState::Paused);
    // paused: a timeout does not fire, a handoff is kept but does not advance
    assert_eq!(
        next(&p, &Event::Now("2026-11-06T10:00:00Z".into())).1,
        vec![]
    );
    let (h, acts) = next(&p, &handoff(0));
    assert!(acts.is_empty());
    assert_eq!(h.cursor, 0);
    assert!(matches!(h.steps[0].state, StepState::Done { .. }));
    // Resume advances
    let (res, acts) = next(&h, &Event::Resume);
    assert_eq!(res.state, RunState::Running);
    assert_eq!(kinds(&acts), ["create"]);
    assert_eq!(res.cursor, 1);
    // Resume of a pause with the step still running: nothing to do but continue
    let (res2, acts) = next(&p, &Event::Resume);
    assert!(acts.is_empty());
    assert_eq!(res2.steps[0].state, running(0));

    // Abort stops the live session
    let (ab, acts) = next(&r, &Event::Abort);
    assert_eq!(ab.state, RunState::Aborted);
    assert_eq!(acts, [Action::Stop { assignment: a(0) }]);
    assert_eq!(next(&ab, &Event::Resume), (ab.clone(), vec![]));
    replay_check(&[
        (r.clone(), Event::Pause),
        (p.clone(), handoff(0)),
        (h, Event::Resume),
        (p, Event::Resume),
        (r, Event::Abort),
    ]);
}

#[test]
fn recover_in_every_step_state() {
    let base = new_run(vec![agent("plan"), gate("ok")]);
    let with = |i: usize, s: StepState| {
        let mut r = base.clone();
        r.cursor = i;
        r.steps[i].state = s;
        r
    };
    let cases: Vec<(Run, Vec<&str>)> = vec![
        (with(0, StepState::Pending), vec!["create"]),
        (
            with(0, StepState::Starting { assignment: a(0) }),
            vec!["open"],
        ),
        (with(0, running(0)), vec![]),
        (
            with(1, StepState::Gate { since: T0.into() }),
            vec!["notify"],
        ),
        (
            with(
                0,
                StepState::Done {
                    assignment: Some(a(0)),
                    ended_at: T0.into(),
                },
            ),
            vec!["notify"], // advanced into the gate
        ),
        (
            with(
                0,
                StepState::Failed {
                    assignment: Some(a(0)),
                    reason: "x".into(),
                },
            ),
            vec![],
        ),
    ];
    for (r, want) in &cases {
        let (_, acts) = next(r, &Event::Recover);
        assert_eq!(&kinds(&acts), want, "{:?}", r.steps[r.cursor].state);
    }
    // Starting → OpenStep with the stored id
    assert_eq!(
        next(&cases[1].0, &Event::Recover).1,
        [Action::OpenStep {
            step: 0,
            assignment: a(0)
        }]
    );
    replay_check(
        &cases
            .into_iter()
            .map(|(r, _)| (r, Event::Recover))
            .collect::<Vec<_>>(),
    );
}

#[test]
fn stale_events_are_noops() {
    let r = new_run(vec![agent("plan"), agent("code")]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    // replayed handoff of the finished step, its session exit, approve without a gate
    for ev in [
        handoff(0),
        exited(0, 0),
        Event::Approve,
        Event::Retry,
        Event::Skip,
        Event::Resume,
    ] {
        assert_eq!(next(&r, &ev), (r.clone(), vec![]), "{ev:?}");
    }
    // Recover while the step runs re-issues nothing
    let (s, _) = next(&r, &Event::Recover);
    assert_eq!(s, r);
}

#[test]
fn worktree_is_created_before_the_first_step() {
    let mut r = new_run(vec![cmd("a", "x"), cmd("b", "y")]);
    r.pipeline.worktree = true;
    let (r1, acts) = drive(&r, Event::Recover);
    assert_eq!(kinds(&acts), ["worktree", "create"]);
    let mut r1 = r1;
    r1.worktree = "/w/wt".into(); // the engine fills it
    let (_, acts) = drive(&r1, exited(0, 0));
    assert_eq!(kinds(&acts), ["create"]);
}

#[test]
fn role_step_uses_the_snapshot_role() {
    let mut r = new_run(vec![
        cmd("prep", "x"),
        step(
            "plan",
            StepKind::Role {
                role: "Planner".into(),
            },
        ),
    ]);
    r.roles = vec![Role {
        id: "planner".into(),
        name: "Planner".into(),
        agent: "claude".into(),
        prompt: "Plan {task} from {handoff} in {run_dir}".into(),
        args: vec!["--permission-mode".into(), "plan".into()],
        worktree: true,
        mem_max: "4G".into(),
        star: false,
        last_run_at: String::new(),
    }];
    let (r, _) = drive(&r, Event::Recover);
    let (_, acts) = drive(&r, exited(0, 0));
    let Action::CreateStep { step: 1, spec } = &acts[0] else {
        panic!("{acts:?}")
    };
    assert_eq!(spec.role, "planner");
    assert_eq!(spec.mem_max, "4G");
    assert!(!spec.worktree);
    assert_eq!(
        spec.args,
        [
            "--permission-mode",
            "plan",
            "--add-dir",
            "/w/.protoagent/runs/r1",
            "--allowedTools",
            "Bash(protoagent handoff:*)"
        ]
    );
    let d = "/w/.protoagent/runs/r1";
    assert!(spec.prompt.starts_with(&format!(
        "Plan {d}/task.md from {d}/handoff-prep.md in {d}\n\n"
    )));

    // an unknown role (hand-edited run.json) pauses instead of panicking
    let mut bad = new_run(vec![step(
        "x",
        StepKind::Role {
            role: "nope".into(),
        },
    )]);
    bad.roles.clear();
    let (p, _) = next(&bad, &Event::Recover);
    assert_eq!(p.state, RunState::Paused);
}

#[test]
fn history_is_capped() {
    let mut r = new_run(vec![agent("a")]);
    for n in 0..600 {
        r.history.push(protoagent_core::pipeline::HistoryItem {
            at: T0.into(),
            step: String::new(),
            attempt: 0,
            event: format!("e{n}"),
            detail: String::new(),
            spent: Default::default(),
        });
    }
    let (r, _) = next(&r, &Event::Pause);
    assert_eq!(r.history.len(), 500);
    assert_eq!(r.history.last().map(|h| h.event.as_str()), Some("paused"));
}

fn at(min: i64) -> Event {
    Event::Now(format!(
        "2026-11-05T{:02}:{:02}:00Z",
        10 + min / 60,
        min % 60
    ))
}

fn idle(i: usize) -> Event {
    Event::Session {
        assignment: a(i),
        alive: true,
        idle: true,
        waiting: false,
        exit_code: None,
    }
}

#[test]
fn pause_does_not_burn_deadlines() {
    let mut r = new_run(vec![agent("a")]);
    r.pipeline.max_minutes = 600;
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = next(&r, &at(10));
    let (r, _) = next(&r, &Event::Pause);
    let (r, _) = next(&r, &at(310));
    let (r, _) = next(&r, &Event::Resume);
    assert_eq!(r.held_secs, 300 * 60);
    assert!(r.held_since.is_empty());
    assert_eq!(
        r.steps[0].state,
        StepState::Running {
            assignment: a(0),
            since: "2026-11-05T15:00:00Z".into()
        }
    );
    let (r, acts) = next(&r, &at(311));
    assert_eq!(r.state, RunState::Running, "{acts:?}");
    assert!(acts.is_empty());
    // the step's own 120 min still count, from its shifted since
    let (r, acts) = next(&r, &at(300 + 120));
    assert_eq!(kinds(&acts), ["stop", "notify"]);
    assert_eq!(r.state, RunState::Paused);
}

#[test]
fn open_gate_does_not_burn_the_run_deadline() {
    let mut r = new_run(vec![cmd("a", "x"), gate("ok"), agent("b")]);
    r.pipeline.max_minutes = 60;
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, exited(0, 0));
    assert_eq!(r.held_since, T0);
    let (r, acts) = next(&r, &at(300));
    assert_eq!(r.state, RunState::Running, "{acts:?}");
    let (r, acts) = drive(&r, Event::Approve);
    assert_eq!(kinds(&acts), ["create"]);
    assert_eq!(r.held_secs, 300 * 60);
    let (r, acts) = next(&r, &at(330));
    assert_eq!(r.state, RunState::Running, "{acts:?}");
    let (r, _) = next(&r, &at(360));
    assert_eq!(r.state, RunState::Failed);
}

#[test]
fn feedback_input_waits_for_an_idle_session() {
    let r = new_run(vec![agent("code"), on_fail(cmd("test", "t"), "code", 3)]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (r, acts) = drive(&r, exited(1, 1));
    assert!(!kinds(&acts).contains(&"input"));
    let session = |idle, waiting| Event::Session {
        assignment: a(0),
        alive: true,
        idle,
        waiting,
        exit_code: None,
    };
    let (busy_r, acts) = next(&r, &session(false, false));
    assert!(acts.is_empty());
    assert_eq!(busy_r, r);
    let (wait_r, acts) = next(&r, &session(true, true));
    assert!(acts.is_empty());
    assert_eq!(wait_r.steps[0].pending_input, r.steps[0].pending_input);
    assert_eq!(wait_r.steps[0].waiting_since, T0);
    let (r2, acts) = next(&r, &idle(0));
    assert_eq!(kinds(&acts), ["input"]);
    assert_eq!(r2.steps[0].pending_input, None);
    assert_eq!(next(&r2, &idle(0)), (r2.clone(), vec![]));
}

/// A reopened session is told that its step runs again: with only the idle reminder a reviewer
/// repeated the verdict of the pass before.
#[test]
fn steps_after_the_loop_target_are_told_to_run_again() {
    use protoagent_core::pipeline::verdict::Verdict;

    let mut review = on_fail(agent("review"), "code", 3);
    review.verdict = true;
    let r = new_run(vec![agent("code"), agent("docs"), cmd("test", "t"), review]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (r, _) = drive(&r, handoff(1));
    let (r, _) = drive(&r, exited(2, 0));
    let rejected = Event::Verdict {
        assignment: a(3),
        verdict: Verdict {
            ok: false,
            findings: vec!["x.rs:10 unwrap".into()],
            deliverables: vec![],
        },
    };
    let (r, _) = next(&r, &rejected);
    let (back, _) = drive(&r, handoff(3));
    assert_eq!(back.cursor, 0);
    let text = |i: usize| back.steps[i].pending_input.clone().unwrap_or_default();
    assert!(text(0).contains("feedback-code-1.md"), "{}", text(0));
    assert!(text(1).contains("run `protoagent handoff`"), "{}", text(1));
    assert_eq!(text(2), "", "a command gets no message");
    assert!(text(3).contains("out of date"), "{}", text(3));
    assert!(text(3).contains("--verdict ok"), "{}", text(3));
    assert!(!text(3).contains("x.rs:10"), "no old findings to repeat");

    // the message goes in once, when the reopened review is idle
    let (r, _) = drive(&back, handoff(0));
    let (r, _) = drive(&r, handoff(1));
    let (r, acts) = drive(&r, exited(2, 0));
    assert_eq!(kinds(&acts), ["open"]);
    let (r, acts) = next(&r, &idle(3));
    assert_eq!(
        acts,
        [Action::Input {
            assignment: a(3),
            text: text(3)
        }]
    );
    assert_eq!(next(&r, &idle(3)).1, []);
}

#[test]
fn retry_tells_the_reopened_session_and_keeps_unsent_feedback() {
    let mut review = agent("review");
    review.verdict = true;
    let r = new_run(vec![review]);
    let (r, _) = drive(&r, Event::Recover);
    let (paused, _) = drive(&r, handoff(0));
    assert_eq!(paused.state, RunState::Paused);
    let (r, _) = next(&paused, &Event::Retry);
    let text = r.steps[0].pending_input.clone().unwrap_or_default();
    assert!(text.contains("starts again"), "{text}");
    assert!(text.contains("--verdict ok"), "{text}");

    let mut unsent = paused;
    unsent.steps[0].pending_input = Some("feedback".into());
    let (r, _) = next(&unsent, &Event::Retry);
    assert_eq!(r.steps[0].pending_input.as_deref(), Some("feedback"));
}

#[test]
fn loops_reuse_one_assignment_per_step() {
    let r = new_run(vec![
        agent("code"),
        cmd("lint", "l"),
        on_fail(cmd("test", "t"), "code", 5),
    ]);
    let (mut r, acts) = drive(&r, Event::Recover);
    let mut created = kinds(&acts).iter().filter(|k| **k == "create").count();
    for _ in 0..3 {
        for ev in [handoff(0), exited(1, 0), exited(2, 1)] {
            let (r2, acts) = drive(&r, ev);
            created += kinds(&acts).iter().filter(|k| **k == "create").count();
            r = r2;
        }
    }
    assert_eq!(created, 3);
    assert_eq!(r.steps[0].attempt, 3);
}

#[test]
fn step_name_carries_the_run() {
    let mut r = new_run(vec![cmd("lint", "l")]);
    r.id = "abcdef".into();
    let (_, acts) = next(&r, &Event::Recover);
    let Action::CreateStep { spec, .. } = &acts[0] else {
        panic!("{acts:?}")
    };
    assert_eq!(spec.name, "p·abcd: lint");
}

/// Every event of the table, in each live state: applying it twice leaves the run as once.
#[test]
fn every_event_is_idempotent() {
    let base = new_run(vec![
        agent("code"),
        gate("ok"),
        on_fail(cmd("test", "t"), "code", 3),
    ]);
    let (r0, _) = drive(&base, Event::Recover);
    let (r0, _) = next(&r0, &at(5));
    let (gate_r, _) = drive(&r0, handoff(0));
    let (test_r, _) = drive(&gate_r, Event::Approve);
    // test fails → back to code with feedback pending
    let (fed, _) = drive(&test_r, exited(2, 1));
    let (paused, _) = next(&r0, &Event::Pause);
    let (paused_gate, _) = next(&gate_r, &Event::Pause);
    // attempts used up → the failed step pauses the run
    let mut spent = test_r.clone();
    spent.steps[0].attempt = 3;
    let (failed, _) = drive(&spent, exited(2, 1));
    assert_eq!(failed.state, RunState::Paused);
    let states = [r0, gate_r, test_r, fed, paused, paused_gate, failed];
    let mut evs = vec![
        Event::Approve,
        Event::Reject {
            reason: "no".into(),
        },
        Event::Retry,
        Event::Skip,
        Event::Pause,
        Event::Resume,
        Event::Abort,
        Event::Recover,
        at(30),
        at(600),
    ];
    for i in 0..3 {
        evs.extend([
            handoff(i),
            idle(i),
            exited(i, 0),
            exited(i, 1),
            Event::Blocked {
                assignment: a(i),
                reason: "x".into(),
            },
        ]);
    }
    for r in &states {
        for ev in &evs {
            let (once, _) = next(r, ev);
            let (twice, _) = next(&once, ev);
            assert_eq!(once, twice, "{ev:?} at {:?}", r.steps[r.cursor].state);
        }
    }
}

/// A step marked headless sets `spec.headless = true` (stream-json pipes, feed pane, and
/// permission prompts routed to the queue) only in a run whose client allowed it; without that
/// it runs in its terminal, as an ordinary step.
#[test]
fn a_headless_step_needs_the_runs_consent() {
    use protoagent_core::pipeline::HEADLESS_CONTRACT;
    let mut s = agent("plan");
    s.headless = true;
    let start = |headless: bool| {
        let mut r = new_run(vec![s.clone()]);
        r.headless = headless;
        let (_, acts) = drive(&r, Event::Recover);
        let Action::CreateStep { spec, .. } = &acts[0] else {
            panic!("{acts:?}")
        };
        spec.clone()
    };
    let off = start(false);
    assert!(!off.headless);
    assert!(!off.prompt.contains(HEADLESS_CONTRACT));

    let on = start(true);
    assert!(on.headless);
    assert_eq!(on.args[..2], ["--model", "opus"]);
    assert!(on.prompt.ends_with(HEADLESS_CONTRACT), "{}", on.prompt);
}

#[test]
fn render_prompt_substitutes_base_and_respects_has_handoff() {
    let mut s2 = agent("code");
    if let StepKind::Agent { prompt, .. } = &mut s2.kind {
        *prompt = "Base={base}; prev={handoff}".into();
    }
    let mut r = new_run(vec![
        agent("plan"),
        cmd("test", "cargo test"),
        on_fail(s2, "plan", 3),
    ]);
    r.base = "deadbeef1234".into();
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (mut r, _) = drive(&r, exited(1, 0));

    // When `test` has no handoff file, `{handoff}` skips back to `plan`.
    r.steps[0].has_handoff = Some(true);
    r.steps[1].has_handoff = Some(false);
    let p = render_prompt(&r, 2);
    assert!(
        p.starts_with("Base=deadbeef1234; prev=/w/.protoagent/runs/r1/handoff-plan.md\n\n"),
        "{p}"
    );

    // When a run step wrote a handoff file, it is picked as the nearest handoff.
    r.steps[1].has_handoff = Some(true);
    let p = render_prompt(&r, 2);
    assert!(
        p.starts_with("Base=deadbeef1234; prev=/w/.protoagent/runs/r1/handoff-test.md\n\n"),
        "{p}"
    );

    // When no earlier step has a handoff file, `{handoff}` is empty.
    r.steps[0].has_handoff = Some(false);
    r.steps[1].has_handoff = Some(false);
    let p = render_prompt(&r, 2);
    assert!(p.starts_with("Base=deadbeef1234; prev=\n\n"), "{p}");

    // Empty base substitutes empty string.
    r.base.clear();
    let p = render_prompt(&r, 2);
    assert!(p.starts_with("Base=; prev=\n\n"), "{p}");

    // Loop-back resets `has_handoff` to `None` on cleared steps.
    r.steps[1].has_handoff = Some(true);
    r.steps[2].has_handoff = Some(false);
    let (back, _) = drive(
        &r,
        Event::Blocked {
            assignment: a(2),
            reason: "retry".into(),
        },
    );
    assert_eq!(back.cursor, 0);
    assert_eq!(back.steps[1].has_handoff, None);
    assert_eq!(back.steps[2].has_handoff, None);
}

#[test]
fn terminal_states_stop_all_step_assignments() {
    let base = new_run(vec![agent("plan"), agent("code"), agent("review")]);
    let (r, _) = drive(&base, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (r, _) = drive(&r, handoff(1));

    // Done stops all 3 step assignments.
    let (done, acts) = next(&r, &handoff(2));
    assert_eq!(done.state, RunState::Done);
    assert_eq!(
        acts,
        [
            Action::Stop { assignment: a(0) },
            Action::Stop { assignment: a(1) },
            Action::Stop { assignment: a(2) },
            Action::Notify("p: done".into()),
        ]
    );

    // Abort stops all 3 step assignments.
    let (aborted, acts) = next(&r, &Event::Abort);
    assert_eq!(aborted.state, RunState::Aborted);
    assert_eq!(
        acts,
        [
            Action::Stop { assignment: a(0) },
            Action::Stop { assignment: a(1) },
            Action::Stop { assignment: a(2) },
        ]
    );

    // Run deadline Failed stops all 3 step assignments.
    let mut short = r.clone();
    short.pipeline.max_minutes = 60;
    let (failed, acts) = next(&short, &at(60));
    assert_eq!(failed.state, RunState::Failed);
    assert_eq!(kinds(&acts), ["stop", "stop", "stop", "notify"]);
    assert_eq!(
        &acts[..3],
        &[
            Action::Stop { assignment: a(0) },
            Action::Stop { assignment: a(1) },
            Action::Stop { assignment: a(2) },
        ]
    );

    // Duplicate assignment across state and prev_assignment is emitted only once.
    let mut dup = r;
    dup.steps[0].prev_assignment = Some(a(0));
    let (_, acts) = next(&dup, &Event::Abort);
    assert_eq!(acts.len(), 3, "{acts:?}");
}

#[test]
fn waiting_pauses_step_timeout_and_run_deadline() {
    let mut r = new_run(vec![agent("a")]);
    r.pipeline.max_minutes = 240;
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = next(&r, &at(10));
    let wait_ev = Event::Session {
        assignment: a(0),
        alive: true,
        idle: true,
        waiting: true,
        exit_code: None,
    };
    let (r, acts) = next(&r, &wait_ev);
    assert!(acts.is_empty());
    assert_eq!(r.steps[0].waiting_since, "2026-11-05T10:10:00Z");

    // 5 hours in a permission prompt: neither step timeout (120m) nor run deadline (240m) fires.
    let (r, acts) = next(&r, &at(310));
    assert_eq!(r.state, RunState::Running);
    assert!(acts.is_empty(), "{acts:?}");

    // Leaving waiting shifts step `since` and adds held_secs once.
    let (r, acts) = next(&r, &idle(0));
    assert!(acts.is_empty());
    assert!(r.steps[0].waiting_since.is_empty());
    assert_eq!(r.held_secs, 300 * 60);
    assert_eq!(
        r.steps[0].state,
        StepState::Running {
            assignment: a(0),
            since: "2026-11-05T15:00:00Z".into(),
        }
    );

    // 119m after shifted since: still running; at 120m: times out.
    let (r, acts) = next(&r, &at(419));
    assert_eq!(r.state, RunState::Running);
    assert!(acts.is_empty());
    let (r, acts) = next(&r, &at(420));
    assert_eq!(r.state, RunState::Paused);
    assert_eq!(kinds(&acts), ["stop", "notify"]);

    // Pausing while waiting does not double-count held time.
    let mut pw = new_run(vec![agent("b")]);
    pw.pipeline.max_minutes = 240;
    let (pw, _) = drive(&pw, Event::Recover);
    let (pw, _) = next(&pw, &at(10));
    let (pw, _) = next(&pw, &wait_ev);
    let (pw, _) = next(&pw, &at(40)); // 30m waiting
    let (pw, _) = next(&pw, &Event::Pause);
    assert!(pw.steps[0].waiting_since.is_empty());
    assert_eq!(pw.held_secs, 30 * 60);
    let (pw, _) = next(&pw, &at(60)); // 20m paused
    let (pw, _) = next(&pw, &Event::Resume);
    assert_eq!(pw.held_secs, 50 * 60);
}

#[test]
fn requires_blocks_stale_and_missing_and_accepts_fresh_or_skipped() {
    let mut merge = on_fail(cmd("merge", "m"), "code", 2);
    merge.requires = vec!["gate".into()];
    let r = new_run(vec![agent("code"), cmd("gate", "g"), merge]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (r, _) = next(&r, &Event::Tree("aaaaaaa111".into()));
    let (r, _) = next(&r, &exited(1, 0));
    // Wait — exited(1,0) already advanced into merge (step 2) on the same tree; verify fresh start.
    assert_eq!(r.cursor, 2);
    assert_eq!(r.steps[1].tree, "aaaaaaa111");
    assert!(!r.steps[1].skipped);
    assert_eq!(r.state, RunState::Running);

    // Stale with on_fail routes back to code and resets gate.
    let mut merge_s = on_fail(cmd("merge", "m"), "code", 2);
    merge_s.requires = vec!["gate".into()];
    let mut rs = new_run(vec![agent("code"), cmd("gate", "g"), merge_s]);
    let (rs2, _) = drive(&rs, Event::Recover);
    let (rs2, _) = drive(&rs2, handoff(0));
    let (mut rs2, _) = next(&rs2, &Event::Tree("aaaaaaa111".into()));
    rs2.steps[1].state = StepState::Done {
        assignment: Some(a(1)),
        ended_at: T0.into(),
    };
    rs2.steps[1].tree = "aaaaaaa111".into();
    rs2.cursor = 2;
    rs2.steps[2].state = StepState::Pending;
    let ev_tree = Event::Tree("bbbbbbb222".into());
    let (rs2, _) = next(&rs2, &ev_tree);
    let (rs_back, acts) = drive(&rs2, Event::Recover);
    assert_eq!(rs_back.cursor, 0);
    assert_eq!(rs_back.steps[0].attempt, 1);
    assert_eq!(rs_back.steps[1].state, StepState::Pending);
    assert!(rs_back.steps[1].tree.is_empty());
    assert!(
        matches!(
            &acts[0],
            Action::WriteFeedback { reason, .. }
            if reason == "stale: gate was checked on aaaaaaa, the tree is now bbbbbbb"
        ),
        "{acts:?}"
    );
    // Same fresh tree succeeds.
    rs.steps[0].state = StepState::Done {
        assignment: Some(a(0)),
        ended_at: T0.into(),
    };
    rs.steps[1].state = StepState::Done {
        assignment: Some(a(1)),
        ended_at: T0.into(),
    };
    rs.steps[1].tree = "bbbbbbb222".into();
    rs.tree = "bbbbbbb222".into();
    rs.cursor = 2;
    let (ok, acts) = drive(&rs, Event::Recover);
    assert_eq!(ok.state, RunState::Running);
    assert_eq!(kinds(&acts), ["create"]);

    // Stale without on_fail pauses the run.
    let mut merge_p = cmd("merge", "m");
    merge_p.requires = vec!["gate".into()];
    let mut rp = new_run(vec![cmd("gate", "g"), merge_p]);
    rp.steps[0].state = StepState::Done {
        assignment: Some(a(0)),
        ended_at: T0.into(),
    };
    rp.steps[0].tree = "aaaaaaa111".into();
    rp.tree = "bbbbbbb222".into();
    rp.cursor = 1;
    let (paused, _) = next(&rp, &Event::Recover);
    assert_eq!(paused.state, RunState::Paused);
    assert!(matches!(
        &paused.steps[1].state,
        StepState::Failed { reason, .. }
        if reason == "stale: gate was checked on aaaaaaa, the tree is now bbbbbbb"
    ));

    // Retry cannot bypass stale requires even when the step had an assignment.
    let mut rp_retry = paused.clone();
    rp_retry.steps[1].state = StepState::Failed {
        assignment: Some(a(1)),
        reason: "old".into(),
    };
    let (still_paused, _) = next(&rp_retry, &Event::Retry);
    assert_eq!(still_paused.state, RunState::Paused);
    assert!(matches!(
        &still_paused.steps[1].state,
        StepState::Failed { reason, .. }
        if reason.starts_with("stale: gate was checked on ")
    ));
    replay_check(&[(rs2, ev_tree), (paused, Event::Recover)]);

    // Missing: required step is not done.
    let mut rm = new_run(vec![cmd("gate", "g"), {
        let mut m = cmd("merge", "m");
        m.requires = vec!["gate".into()];
        m
    }]);
    rm.cursor = 1;
    let (missing, _) = next(&rm, &Event::Recover);
    assert_eq!(missing.state, RunState::Paused);
    assert!(matches!(
        &missing.steps[1].state,
        StepState::Failed { reason, .. } if reason == "missing: gate is not done"
    ));

    // Human Skip counts as satisfied for requires.
    let mut rsk = new_run(vec![cmd("gate", "g"), {
        let mut m = cmd("merge", "m");
        m.requires = vec!["gate".into()];
        m
    }]);
    rsk.tree = "ccccccc333".into();
    let (rsk, _) = drive(&rsk, Event::Recover);
    let (rsk, _) = drive(&rsk, exited(0, 1));
    assert_eq!(rsk.state, RunState::Paused);
    let (rsk, acts) = drive(&rsk, Event::Skip);
    assert_eq!(rsk.state, RunState::Running);
    assert!(rsk.steps[0].skipped);
    assert_eq!(rsk.steps[0].tree, "ccccccc333");
    assert_eq!(rsk.cursor, 1);
    assert_eq!(kinds(&acts), ["create"]);
}

#[test]
fn verdict_step_enforces_verdict_and_routes_findings_to_feedback() {
    use protoagent_core::pipeline::verdict::Verdict;

    let mut review = on_fail(agent("review"), "code", 3);
    review.verdict = true;
    let mut merge = cmd("merge", "m");
    merge.requires = vec!["review".into()];
    let r = new_run(vec![agent("code"), review, merge]);
    let (r, _) = drive(&r, Event::Recover);
    assert!(render_prompt(&r, 1).contains("--verdict ok"));
    let (r, _) = drive(&r, handoff(0));

    // Handoff without verdict fails with `no verdict` and returns to code.
    let (no_v, acts) = drive(&r, handoff(1));
    assert_eq!(no_v.cursor, 0);
    assert_eq!(no_v.steps[0].attempt, 1);
    assert!(
        matches!(&acts[0], Action::WriteFeedback { reason, .. } if reason == "no verdict"),
        "{acts:?}"
    );

    // Reject verdict carries findings into WriteFeedback and clears verdict on loop-back.
    let (r2, _) = drive(&no_v, handoff(0));
    let rej_ev = Event::Verdict {
        assignment: a(1),
        verdict: Verdict {
            ok: false,
            findings: vec!["x.rs:10 unwrap".into(), "missing test".into()],
            deliverables: vec![],
        },
    };
    let (r2, _) = next(&r2, &rej_ev);
    let (back, acts) = drive(&r2, handoff(1));
    assert_eq!(back.cursor, 0);
    assert_eq!(back.steps[1].verdict, None);
    assert!(
        matches!(
            &acts[0],
            Action::WriteFeedback { reason, .. }
            if reason == "verdict: rejected\n- x.rs:10 unwrap\n- missing test"
        ),
        "{acts:?}"
    );

    // Ok verdict closes review and lets merge (`requires = ["review"]`) start.
    let (r3, _) = drive(&back, handoff(0));
    let ok_ev = Event::Verdict {
        assignment: a(1),
        verdict: Verdict {
            ok: true,
            findings: vec![],
            deliverables: vec![],
        },
    };
    let (r3, _) = next(&r3, &ok_ev);
    let (r3, acts) = drive(&r3, handoff(1));
    assert_eq!(r3.cursor, 2);
    assert_eq!(kinds(&acts), ["create"]);
    replay_check(&[(r3, ok_ev)]);

    // `requires` rejects a Done verdict step whose verdict is not ok unless skipped.
    let mut bad_req = new_run(vec![
        {
            let mut rv = agent("review");
            rv.verdict = true;
            rv
        },
        {
            let mut m = cmd("merge", "m");
            m.requires = vec!["review".into()];
            m
        },
    ]);
    bad_req.steps[0].state = StepState::Done {
        assignment: Some(a(0)),
        ended_at: T0.into(),
    };
    bad_req.steps[0].verdict = None;
    bad_req.cursor = 1;
    let (paused, _) = next(&bad_req, &Event::Recover);
    assert_eq!(paused.state, RunState::Paused);
    assert!(matches!(
        &paused.steps[1].state,
        StepState::Failed { reason, .. } if reason == "verdict: review did not pass review"
    ));

    // Human Skip bypasses verdict check on `requires`.
    bad_req.steps[0].skipped = true;
    let (ok_skip, acts) = next(&bad_req, &Event::Recover);
    assert_eq!(ok_skip.state, RunState::Running);
    assert_eq!(kinds(&acts), ["create"]);
}

#[test]
fn parallel_group_fans_out_waits_for_join_and_aggregates_handoffs_and_findings() {
    let mut a0 = agent("audit-claude");
    a0.parallel = Some("audit".into());
    a0.join = protoagent_core::pipeline::JoinPolicy::Collect;
    a0.verdict = true;
    a0.model = Some("opus".into());
    let mut a1 = agent("audit-codex");
    a1.parallel = Some("audit".into());
    a1.join = protoagent_core::pipeline::JoinPolicy::Collect;
    a1.verdict = true;
    a1.model = Some("gpt-5.4".into());
    let fix = Step {
        id: "fix".into(),
        kind: StepKind::Agent {
            agent: "claude".into(),
            args: vec![],
            prompt: "Handoffs:\n{handoffs}\nFindings:\n{findings}".into(),
            mem_max: String::new(),
        },
        timeout: None,
        on_fail: None,
        max_attempts: None,
        headless: false,
        requires: vec![],
        verdict: false,
        sandbox: None,
        parallel: None,
        join: protoagent_core::pipeline::JoinPolicy::Collect,
        model: Some("opus".into()),
        model_intent: None,
        effort: None,
        fallback_agent: None,
        fallback_model: None,
        context: None,
        handoff_max_bytes: None,
        cacheable: false,
        holdout_dir: None,
        node: None,
        required_mcp_transports: Vec::new(),
    };
    let r = new_run(vec![a0, a1, fix]);
    let (r, acts) = next(&r, &Event::Recover);
    let creates: Vec<_> = acts
        .iter()
        .filter_map(|x| match x {
            Action::CreateStep { step, spec } => Some((*step, spec)),
            _ => None,
        })
        .collect();
    assert_eq!(
        creates.len(),
        2,
        "both parallel members must start together"
    );
    assert_eq!(creates[0].0, 0);
    assert_eq!(creates[1].0, 1);
    assert!(creates[0]
        .1
        .args
        .windows(2)
        .any(|w| w == ["--model", "opus"]));
    assert!(creates[1]
        .1
        .args
        .windows(2)
        .any(|w| w == ["--model", "gpt-5.4"]));

    // Move both into Running.
    let mut r = r;
    for idx in [0usize, 1] {
        r.steps[idx].state = StepState::Running {
            assignment: a(idx),
            since: T0.into(),
        };
    }

    // audit-codex (idx 1) finishes first with reject -> must WAIT for audit-claude (idx 0)!
    let (r, _) = next(
        &r,
        &Event::Verdict {
            assignment: a(1),
            verdict: protoagent_core::pipeline::verdict::Verdict {
                ok: false,
                findings: vec!["b.rs:20 codex issue".into()],
                deliverables: vec![],
            },
        },
    );
    let (r, acts) = next(&r, &handoff(1));
    assert_eq!(
        r.cursor, 0,
        "group must not advance until all members finish"
    );
    assert!(acts.is_empty(), "{acts:?}");

    // audit-claude (idx 0) finishes second -> join advances to `fix` (idx 2) with deterministic order!
    let (r, _) = next(
        &r,
        &Event::Verdict {
            assignment: a(0),
            verdict: protoagent_core::pipeline::verdict::Verdict {
                ok: false,
                findings: vec!["a.rs:10 claude issue".into()],
                deliverables: vec![],
            },
        },
    );
    let (r, acts) = next(&r, &handoff(0));
    assert_eq!(r.cursor, 2);
    let Action::CreateStep { step: 2, spec } = &acts[0] else {
        panic!("expected CreateStep for fix, got {acts:?}");
    };
    assert!(spec.prompt.contains("handoff-audit-claude.md"));
    assert!(spec.prompt.contains("handoff-audit-codex.md"));
    let pos_claude = spec.prompt.find("a.rs:10 claude issue").unwrap();
    let pos_codex = spec.prompt.find("b.rs:20 codex issue").unwrap();
    assert!(
        pos_claude < pos_codex,
        "findings order must follow step indices, not completion order"
    );
}

#[test]
fn parallel_group_dedups_create_worktree_and_handles_retry_skip_pause_mutation() {
    let mut a0 = agent("a0");
    a0.parallel = Some("audit".into());
    a0.join = protoagent_core::pipeline::JoinPolicy::AllOk;
    let mut a1 = agent("a1");
    a1.parallel = Some("audit".into());
    a1.join = protoagent_core::pipeline::JoinPolicy::AllOk;
    let next_step = cmd("after", "echo ok");

    // 1. CreateWorktree emitted exactly once for a parallel group at step 0.
    let mut r = new_run(vec![a0, a1, next_step]);
    r.pipeline.worktree = true;
    let (r, acts) = next(&r, &Event::Recover);
    let wt_count = acts
        .iter()
        .filter(|x| matches!(x, Action::CreateWorktree))
        .count();
    assert_eq!(wt_count, 1, "{acts:?}");

    // 2. Retry on Paused restarts ONLY the Failed member (idx 1), keeping Done member (idx 0).
    let mut paused = r.clone();
    paused.steps[0].state = StepState::Done {
        assignment: Some(a(0)),
        ended_at: T0.into(),
    };
    paused.steps[1].state = StepState::Failed {
        assignment: Some(a(1)),
        reason: "boom".into(),
    };
    paused.state = RunState::Paused;
    let (retried, acts) = next(&paused, &Event::Retry);
    assert_eq!(retried.state, RunState::Running);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Action::OpenStep { step: 1, .. }));

    // Resume must be ignored while a non-cursor group member is Failed.
    let (still_paused, acts) = next(&paused, &Event::Resume);
    assert_eq!(still_paused.state, RunState::Paused);
    assert!(acts.is_empty());

    // 3. Skip marks all non-Done members of the group as skipped before advancing.
    let (skipped, acts) = next(&paused, &Event::Skip);
    assert_eq!(skipped.cursor, 2);
    assert!(!skipped.steps[0].skipped);
    assert!(skipped.steps[1].skipped);
    assert!(acts
        .iter()
        .any(|x| matches!(x, Action::CreateStep { step: 2, .. })));

    // 4. Worktree mutation detected at join barrier pauses the run.
    let mut mut_r = r;
    mut_r.tree = "tree-before".into();
    mut_r.steps[0].state = StepState::Done {
        assignment: Some(a(0)),
        ended_at: T0.into(),
    };
    mut_r.steps[0].tree = "tree-before".into();
    mut_r.steps[1].state = StepState::Running {
        assignment: a(1),
        since: T0.into(),
    };
    let (mut_r, _) = next(&mut_r, &Event::Tree("tree-after".into()));
    let (mut_r, acts) = next(&mut_r, &handoff(1));
    assert_eq!(mut_r.state, RunState::Paused);
    assert!(
        acts.iter()
            .any(|x| matches!(x, Action::Notify(s) if s.contains("mutated worktree"))),
        "{acts:?}"
    );
}

/// An `all_ok` member of group `audit`.
fn member(id: &str) -> Step {
    Step {
        parallel: Some("audit".into()),
        join: protoagent_core::pipeline::JoinPolicy::AllOk,
        ..agent(id)
    }
}

#[test]
fn a_parallel_member_whose_action_fails_does_not_hold_the_join() {
    let failed = |step: usize| Event::ActionFailed {
        step,
        reason: "no profile".into(),
    };
    let r = new_run(vec![member("x"), member("y")]);
    let (created, _) = next(&r, &Event::Recover);

    // the second one, while the first works
    let mut r = created.clone();
    r.steps[0].state = running(0);
    let (p, _) = next(&r, &failed(1));
    assert_eq!(p.state, RunState::Running, "the join waits for the first");
    assert_eq!(p.steps[0].state, running(0));
    assert_eq!(
        p.steps[1].state,
        StepState::Failed {
            assignment: None,
            reason: "no profile".into()
        }
    );
    replay_check(&[(r, failed(1))]);
    let (p, _) = next(&p, &handoff(0));
    assert_eq!(p.state, RunState::Paused);

    // the first one: the second is still to be created
    let (p, _) = next(&created, &failed(0));
    assert_eq!(p.state, RunState::Running);
    assert!(matches!(p.steps[0].state, StepState::Failed { .. }));
    assert_eq!(p.steps[1].state, StepState::Pending);

    // the worktree: neither can be created
    let no_worktree = Event::Blocked {
        assignment: String::new(),
        reason: "disk full".into(),
    };
    let (p, _) = next(&created, &no_worktree);
    assert_eq!(p.state, RunState::Paused);
    for s in &p.steps {
        assert!(matches!(&s.state, StepState::Failed { reason, .. } if reason == "disk full"));
    }

    // a step that works, or is not at the cursor, has no such action
    let r = new_run(vec![agent("code"), agent("next")]);
    let (r, _) = drive(&r, Event::Recover);
    assert_eq!(next(&r, &failed(0)), (r.clone(), vec![]));
    assert_eq!(next(&r, &failed(1)), (r.clone(), vec![]));
}

/// A pause drops the queued actions of a run, and Resume refuses a group with a failed member.
#[test]
fn retry_starts_the_parallel_members_a_pause_left_behind() {
    let r = new_run(vec![member("x"), member("y"), member("z")]);
    let (mut r, _) = next(&r, &Event::Recover);
    r.steps[0].state = running(0);
    r.steps[2].state = StepState::Starting { assignment: a(2) };
    let (r, _) = next(&r, &Event::Pause);
    let (r, _) = next(&r, &exited(0, 1));
    let (r2, acts) = next(&r, &Event::Retry);
    assert_eq!(r2.state, RunState::Running);
    assert!(
        matches!(
            &acts[..],
            [
                Action::OpenStep { step: 0, .. },
                Action::CreateStep { step: 1, .. },
                Action::OpenStep { step: 2, .. },
            ]
        ),
        "{acts:?}"
    );
}

#[test]
fn a_pause_shifts_every_running_parallel_member() {
    let short = |id: &str| Step {
        timeout: Some(Duration::from_secs(30 * 60)),
        ..member(id)
    };
    let r = new_run(vec![short("x"), short("y")]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = next(&r, &at(10));
    let (r, _) = next(&r, &Event::Pause);
    let (r, _) = next(&r, &at(70));
    let (r, _) = next(&r, &Event::Resume);
    let (r, acts) = next(&r, &at(89));
    assert!(acts.is_empty(), "{acts:?}");
    for i in [0, 1] {
        assert_eq!(
            r.steps[i].state,
            StepState::Running {
                assignment: a(i),
                since: "2026-11-05T11:00:00Z".into()
            }
        );
    }
    let (r, acts) = next(&r, &at(90));
    assert_eq!(kinds(&acts), ["stop", "stop", "notify"]);
    assert_eq!(r.state, RunState::Paused);
}

#[test]
fn waits_of_parallel_members_count_once_for_the_run() {
    let session = |i: usize, waiting: bool| Event::Session {
        assignment: a(i),
        alive: true,
        idle: false,
        waiting,
        exit_code: None,
    };
    let mut r = new_run(vec![member("x"), member("y")]);
    r.pipeline.max_minutes = 60;
    let (r, _) = drive(&r, Event::Recover);

    // one waits from 10, the other from 20; x until 30, y until 40: 30 min together
    for (first, second) in [(0, 1), (1, 0)] {
        let (r, _) = next(&r, &at(10));
        let (r, _) = next(&r, &session(first, true));
        let (r, _) = next(&r, &at(20));
        let (r, _) = next(&r, &session(second, true));
        let (r, _) = next(&r, &at(30));
        let (r, _) = next(&r, &session(0, false));
        let (r, _) = next(&r, &at(40));
        let (r, _) = next(&r, &session(1, false));
        assert_eq!(r.held_secs, 30 * 60, "{first} waited first");
    }

    // a wait of the second member alone holds the run deadline too
    let (r, _) = next(&r, &at(10));
    let (r, _) = next(&r, &session(1, true));
    let (r, _) = next(&r, &at(65));
    assert_eq!(r.state, RunState::Running);
}

/// The return names a member that failed, also when another one brings `on_fail`.
#[test]
fn a_parallel_return_blames_a_member_that_failed() {
    let run = |failing: &[usize], bearers: &[usize]| {
        let mut steps = vec![agent("code"), member("x"), member("y"), member("z")];
        for &i in bearers {
            steps[i] = on_fail(steps[i].clone(), "code", 2);
        }
        let (r, _) = drive(&new_run(steps), Event::Recover);
        let (mut r, _) = drive(&r, handoff(0));
        let mut acts = vec![];
        for i in 1..=3 {
            let ev = if failing.contains(&i) {
                Event::Blocked {
                    assignment: a(i),
                    reason: format!("bug {i}"),
                }
            } else {
                handoff(i)
            };
            (r, acts) = next(&r, &ev);
        }
        assert_eq!((r.state, r.cursor), (RunState::Running, 0));
        for s in &r.steps[1..] {
            assert_eq!(s.state, StepState::Pending, "every member runs again");
        }
        let from = acts.iter().find_map(|x| match x {
            Action::WriteFeedback { from, .. } => Some(from.clone()),
            _ => None,
        });
        let returned = r.history.iter().find(|h| h.event == "returned").unwrap();
        assert_eq!(from.as_deref(), Some(returned.detail.as_str()));
        let text = r.steps[0].pending_input.clone().unwrap_or_default();
        assert!(
            text.starts_with(&format!("Step `{}` failed: [", returned.detail)),
            "{text}"
        );
        returned.detail.clone()
    };
    assert_eq!(run(&[1], &[1, 2, 3]), "x");
    assert_eq!(run(&[3], &[1, 2, 3]), "z");
    assert_eq!(run(&[2, 3], &[1, 2, 3]), "y", "the first of several");
    assert_eq!(run(&[2], &[3]), "y", "only a passing member has `on_fail`");
}

#[test]
fn render_prompt_expands_conditional_feedback_block() {
    let mut s = agent("implement");
    if let StepKind::Agent { prompt, .. } = &mut s.kind {
        *prompt =
            "Read {task}.{?feedback} Fix every reported issue in {feedback}.{/feedback}".into();
    }
    let mut r = new_run(vec![s]);
    let p0 = render_prompt(&r, 0);
    assert!(
        p0.starts_with("Read /w/.protoagent/runs/r1/task.md.\n\n"),
        "{p0}"
    );
    assert!(!p0.contains("{?feedback}") && !p0.contains("{/feedback}"));
    assert!(!p0.contains("Fix every reported issue"));

    r.steps[0].attempt = 1;
    let p1 = render_prompt(&r, 0);
    assert!(
        p1.starts_with(
            "Read /w/.protoagent/runs/r1/task.md. Fix every reported issue in /w/.protoagent/runs/r1/feedback-implement-1.md.\n\n"
        ),
        "{p1}"
    );
    assert!(!p1.contains("{?feedback}") && !p1.contains("{/feedback}"));
}

#[test]
fn render_prompt_instructs_staying_in_worktree_before_headless_contract() {
    use protoagent_core::pipeline::HEADLESS_CONTRACT;
    let mut s = agent("implement");
    s.headless = true;
    let mut r = new_run(vec![s]);
    r.headless = true;
    r.pipeline.worktree = false;

    let without_wt = render_prompt(&r, 0);
    assert!(
        !without_wt.contains("Stay in the worktree directory"),
        "{without_wt}"
    );
    assert!(without_wt.ends_with(HEADLESS_CONTRACT), "{without_wt}");

    r.pipeline.worktree = true;
    let with_wt = render_prompt(&r, 0);
    assert!(
        with_wt.contains(
            "Stay in the worktree directory; read and write files in `/w/.protoagent/runs/r1` by path without changing the shell working directory."
        ),
        "{with_wt}"
    );
    assert!(with_wt.ends_with(HEADLESS_CONTRACT), "{with_wt}");
}

fn replay(step: usize, feedback: &str, min: i64) -> Event {
    let Event::Now(now) = at(min) else {
        unreachable!("`at` makes `Now`")
    };
    Event::Replay {
        step,
        feedback: feedback.into(),
        now,
    }
}

/// code (agent) → test (command) → review (agent), all done.
fn done_run() -> Run {
    let r = new_run(vec![agent("code"), cmd("test", "t"), agent("review")]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (r, _) = drive(&r, exited(1, 0));
    let (r, _) = drive(&r, handoff(2));
    assert_eq!(r.state, RunState::Done);
    r
}

#[test]
fn replay_restarts_from_the_step_and_keeps_the_earlier_ones() {
    let mut r = done_run();
    r.steps[1].attempt = 3;
    let before = r.steps[0].clone();
    let (r, acts) = next(&r, &replay(1, "", 300));
    assert_eq!((r.state, r.cursor), (RunState::Running, 1));
    assert_eq!(r.steps[0], before, "an earlier step is untouched");
    assert_eq!(
        r.steps[1].state,
        StepState::Starting { assignment: a(1) },
        "the command runs again in its own assignment"
    );
    assert_eq!((r.steps[1].attempt, &r.steps[1].pending_input), (0, &None));
    assert_eq!(r.steps[2].state, StepState::Pending);
    assert_eq!(r.steps[2].prev_assignment, Some(a(2)));
    assert!(r.steps[2]
        .pending_input
        .as_deref()
        .is_some_and(|t| t.contains("handoff-review.md")));
    assert_eq!(kinds(&acts), ["open"]);
    assert!(events(&r).contains(&"test#0:replayed".to_string()));
    // 300 min after the start of a 240 min run: the limit counts from the replay
    let (r, _) = next(&r, &at(301));
    assert_eq!(r.state, RunState::Running);
    let (r, _) = next(&r, &at(541));
    assert_eq!(r.state, RunState::Failed);
}

#[test]
fn replay_with_feedback_writes_it_and_tells_the_session() {
    let (r, acts) = next(&done_run(), &replay(0, "src/a.rs:3 leak\nmore", 10));
    assert_eq!(kinds(&acts), ["feedback", "open"]);
    assert!(
        matches!(&acts[0], Action::WriteFeedback { step: 0, attempt: 1, from, reason }
        if from.is_empty() && reason == "src/a.rs:3 leak\nmore")
    );
    assert_eq!(r.steps[0].attempt, 1);
    assert!(render_prompt(&r, 0).contains("feedback-code-1.md"));
    assert!(r.steps[0]
        .pending_input
        .as_deref()
        .is_some_and(|t| t.contains("feedback-code-1.md")));
}

#[test]
fn replay_is_refused_while_running_or_over_unfinished_steps() {
    let r = new_run(vec![agent("code"), cmd("test", "t")]);
    let (r, _) = drive(&r, Event::Recover);
    assert!(r.replay_start(0).is_err(), "running");
    assert_eq!(next(&r, &replay(0, "", 5)).0, r, "a no-op");
    let (r, _) = next(&r, &Event::Abort);
    assert!(r.replay_start(1).is_err_and(|e| e.contains("`code`")));
    assert!(r.replay_start(2).is_err());
    // the aborted step was live: its session goes down before it is opened again
    let (r, acts) = next(&r, &replay(0, "", 5));
    assert_eq!(kinds(&acts), ["stop", "open"]);
    assert_eq!(next(&r, &replay(0, "", 5)).0, r, "twice is once");
}

#[test]
fn replay_of_a_parallel_member_restarts_its_group() {
    let member = |id: &str| Step {
        parallel: Some("audit".into()),
        ..agent(id)
    };
    let r = new_run(vec![agent("code"), member("x"), member("y"), agent("fix")]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let blocked = Event::Blocked {
        assignment: a(1),
        reason: "no".into(),
    };
    let (r, _) = drive(&r, blocked);
    let (r, _) = drive(&r, handoff(2));
    let (r, _) = drive(&r, handoff(3));
    assert_eq!(r.state, RunState::Done, "collect passes a failed member");
    assert_eq!(r.replay_start(2), Ok(1));
    assert_eq!(r.replay_start(3), Ok(3), "a failed member does not block");
    let (r, acts) = next(&r, &replay(2, "", 5));
    assert_eq!(kinds(&acts), ["open", "open"]);
    assert_eq!(r.cursor, 1);
}

fn reading(usd: f64) -> protoagent_core::pipeline::Reading {
    protoagent_core::pipeline::Reading {
        cost_usd: usd,
        input: 100,
        output: 10,
    }
}

fn spend(i: usize, usd: f64) -> Event {
    Event::Spend {
        assignment: a(i),
        reading: reading(usd),
    }
}

#[test]
fn a_late_reading_of_the_earlier_pass_does_not_count_after_a_replay() {
    let mut r = done_run();
    r.pipeline.max_usd = Some(2.0);
    assert!(r.record_spend(&a(0), &reading(1.0)));
    let (r, _) = drive(&r, replay(0, "", 5));
    assert_eq!(r.replay_stale, [a(0), a(2)], "agent sessions only");
    // the session is open again, but its old last turn is what it reports
    assert!(matches!(r.steps[0].state, StepState::Running { .. }));
    let (r, _) = next(&r, &spend(0, 4.0));
    let (r, _) = next(&r, &spend(2, 3.0));
    assert_eq!(r.state, RunState::Running, "spent before the replay");
    assert!((r.total_usd() - 7.0).abs() < 1e-9, "the total has it");
    assert!((r.replay_base_usd - 7.0).abs() < 1e-9);
    let text = serde_json::to_string(&r).expect("run.json");
    let r: Run = serde_json::from_str(&text).expect("a daemon restart keeps it");
    // the message starts the new pass of that session only
    let (r, acts) = next(&r, &idle(0));
    assert_eq!(kinds(&acts), ["input"]);
    assert_eq!(r.replay_stale, [a(2)]);
    let (r, _) = next(&r, &spend(0, 6.0));
    assert_eq!(r.state, RunState::Running, "at the limit");
    let (r, _) = next(&r, &spend(0, 6.5));
    assert_eq!(r.state, RunState::Failed);
    let why = r.history.last().expect("history");
    assert_eq!(why.detail, "run cost $2.50 exceeded max_usd $2.00");
}

#[test]
fn spend_adds_up_over_agent_processes_and_trips_max_usd() {
    let mut r = new_run(vec![agent("code"), agent("review")]);
    r.pipeline.max_usd = Some(2.0);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = next(&r, &spend(0, 0.5));
    let (r, _) = next(&r, &spend(0, 0.9));
    let (again, _) = next(&r, &spend(0, 0.9));
    assert_eq!(again, r, "the same reading adds nothing");
    let (r, _) = drive(&r, handoff(0));
    // the last turn of a step that handed off, then a process that lost its total
    let (r, _) = next(&r, &spend(0, 1.0));
    let (r, _) = next(&r, &spend(0, 0.25));
    assert!((r.steps[0].spend.cost_usd - 1.25).abs() < 1e-9);
    assert_eq!(r.steps[0].spend.input, 100);
    let (r, acts) = next(&r, &spend(1, 0.75));
    assert_eq!(
        (r.state, acts.len()),
        (RunState::Running, 0),
        "at the limit"
    );
    let (r, acts) = next(&r, &spend(1, 0.8));
    assert_eq!(r.state, RunState::Failed);
    assert_eq!(kinds(&acts), ["stop", "stop", "notify"]);
    let why = r.history.last().expect("history");
    assert_eq!(why.detail, "run cost $2.05 exceeded max_usd $2.00");
    // a replay gets a new allowance and keeps the total
    let (r, _) = drive(&r, replay(1, "", 5));
    let (r, _) = next(&r, &idle(1));
    let (r, _) = next(&r, &spend(1, 1.8));
    assert_eq!(r.state, RunState::Running);
    assert!((r.total_usd() - 3.05).abs() < 1e-9);
    let (r, _) = next(&r, &spend(1, 2.9));
    assert_eq!(r.state, RunState::Failed);
}

#[test]
fn link_event_validates_overwrites_and_caps_keys() {
    use protoagent_core::pipeline::MAX_LINKS;

    let r = new_run(vec![agent("code")]);
    let (r, _) = drive(&r, Event::Recover);

    let (r, _) = next(
        &r,
        &Event::Link {
            key: "pr".into(),
            value: "https://github.com/o/r/pull/1".into(),
        },
    );
    assert_eq!(
        r.links.get("pr").map(String::as_str),
        Some("https://github.com/o/r/pull/1")
    );
    assert_eq!(r.history.last().expect("history").event, "linked");

    // overwrite existing key is allowed
    let (r, _) = next(
        &r,
        &Event::Link {
            key: "pr".into(),
            value: "https://github.com/o/r/pull/2".into(),
        },
    );
    assert_eq!(
        r.links.get("pr").map(String::as_str),
        Some("https://github.com/o/r/pull/2")
    );

    // invalid keys/values are ignored
    let (bad, _) = next(
        &r,
        &Event::Link {
            key: "BAD KEY".into(),
            value: "v".into(),
        },
    );
    assert_eq!(bad, r);
    let (bad, _) = next(
        &r,
        &Event::Link {
            key: "empty".into(),
            value: "   ".into(),
        },
    );
    assert_eq!(bad, r);
    let (bad, _) = next(
        &r,
        &Event::Link {
            key: "huge".into(),
            value: "x".repeat(1025),
        },
    );
    assert_eq!(bad, r);

    // fill up to MAX_LINKS, then verify an extra new key is rejected while overwrite still works
    let mut cur = r;
    for i in 0..MAX_LINKS {
        cur = next(
            &cur,
            &Event::Link {
                key: format!("k{i}"),
                value: format!("v{i}"),
            },
        )
        .0;
    }
    assert_eq!(cur.links.len(), MAX_LINKS);
    assert!(!cur.links.contains_key(&format!("k{}", MAX_LINKS - 1)));
    let (updated, _) = next(
        &cur,
        &Event::Link {
            key: "pr".into(),
            value: "https://github.com/o/r/pull/3".into(),
        },
    );
    assert_eq!(updated.links.len(), MAX_LINKS);
    assert_eq!(
        updated.links.get("pr").map(String::as_str),
        Some("https://github.com/o/r/pull/3")
    );
}

fn cache_hit(step: usize) -> Event {
    Event::CacheHit {
        step,
        from_run: "r0".into(),
        verdict: None,
        unverified: vec!["t1: skipped".into()],
    }
}

/// A step reopened by a return can close from the cache too; it keeps its session, and what the
/// reused pass could not verify comes along.
#[test]
fn cache_hit_closes_a_reopened_step() {
    let mut review = on_fail(agent("review"), "code", 3);
    review.requires = vec!["gate".into()];
    let r = new_run(vec![agent("code"), cmd("gate", "g"), review]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (r, _) = drive(&r, exited(1, 0));
    let blocked = Event::Blocked {
        assignment: a(2),
        reason: "bug".into(),
    };
    let (r, _) = drive(&r, blocked);
    assert_eq!(r.cursor, 0);
    let (r, _) = next(&r, &handoff(0));
    assert_eq!(r.steps[1].state, StepState::Starting { assignment: a(1) });
    let (hit, acts) = next(&r, &cache_hit(1));
    assert_eq!(
        hit.steps[1].state,
        StepState::Done {
            assignment: Some(a(1)),
            ended_at: T0.into()
        }
    );
    assert_eq!(
        hit.unverified().collect::<Vec<_>>(),
        [("gate", "t1: skipped")]
    );
    assert_eq!(kinds(&acts), ["open"], "on to the review");
    replay_check(&[(r, cache_hit(1))]);
}

#[test]
fn unverified_checks_last_until_the_step_runs_again() {
    let r = new_run(vec![
        agent("code"),
        cmd("gate", "g"),
        on_fail(gate("ok"), "code", 3),
    ]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let report = Event::Unverified {
        assignment: a(1),
        items: vec!["t1: skipped".into()],
    };
    let (r, acts) = next(&r, &report);
    assert!(acts.is_empty());
    assert_eq!(r.unverified().count(), 0, "the step is not closed yet");
    let (r, _) = drive(&r, exited(1, 0));
    assert_eq!(
        r.unverified().collect::<Vec<_>>(),
        [("gate", "t1: skipped")]
    );
    let json = serde_json::to_string(&r).unwrap();
    assert_eq!(serde_json::from_str::<Run>(&json).unwrap(), r);
    let no = Event::Reject {
        reason: "run them".into(),
    };
    let (r, _) = drive(&r, no);
    assert_eq!(r.unverified().count(), 0);
    assert!(r.steps[1].unverified.is_empty());
}

#[test]
fn rounds_split_the_spend_of_a_step() {
    let r = new_run(vec![agent("code"), on_fail(cmd("test", "t"), "code", 3)]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = next(&r, &spend(0, 3.0));
    assert_eq!(r.rounds(0).len(), 1);
    let (r, _) = drive(&r, handoff(0));
    // the last reading of the first round comes after its handoff
    let (r, _) = next(&r, &spend(0, 3.5));
    let (r, _) = drive(&r, exited(1, 1));
    let (r, _) = next(&r, &spend(0, 4.0));
    let usd: Vec<f64> = r.rounds(0).iter().map(|s| s.cost_usd).collect();
    assert_eq!(usd, [3.5, 0.5]);
    let m = aggregate(std::slice::from_ref(&r));
    assert_eq!(m.steps["code"].micro_usd, 4_000_000);
    assert_eq!(m.steps["code"].rework_micro_usd, 500_000);
}

#[test]
fn cache_hit_closes_a_pending_step_and_advances() {
    use protoagent_core::pipeline::verdict::Verdict;
    let mut review = agent("review");
    review.verdict = true;
    let mut merge = cmd("merge", "m");
    merge.requires = vec!["review".into()];
    let mut r = new_run(vec![review, merge]);
    r.tree = "t1".into();
    let (r, _) = next(&r, &Event::Recover); // CreateStep issued, step still Pending
    let ev = Event::CacheHit {
        step: 0,
        from_run: "r0".into(),
        verdict: Some(Verdict {
            ok: true,
            findings: vec![],
            deliverables: vec![],
        }),
        unverified: vec![],
    };
    let (hit, acts) = next(&r, &ev);
    assert_eq!(
        hit.steps[0].state,
        StepState::Done {
            assignment: None,
            ended_at: T0.into()
        }
    );
    assert_eq!(hit.steps[0].tree, "t1");
    assert!(hit.steps[0].verdict.as_ref().is_some_and(|v| v.ok));
    // `requires` accepts the restored result
    assert_eq!(kinds(&acts), ["create"]);
    assert_eq!(hit.cursor, 1);
    let h = hit.history.iter().find(|h| h.event == "cached");
    assert_eq!(h.map(|h| h.detail.as_str()), Some("from run r0"));

    // no effect on a step with a session, on another step, or in a paused run
    let (live, _) = drive(&r, Event::Recover);
    assert_eq!(next(&live, &ev), (live.clone(), vec![]));
    assert_eq!(next(&r, &cache_hit(1)), (r.clone(), vec![]));
    let (paused, _) = next(&r, &Event::Pause);
    assert_eq!(next(&paused, &ev), (paused.clone(), vec![]));
    replay_check(&[(r, ev)]);
}

#[test]
fn cache_hits_join_a_parallel_group() {
    let member = |id: &str| {
        let mut s = cmd(id, "x");
        s.parallel = Some("g".into());
        s
    };
    let r = new_run(vec![member("a"), member("b"), cmd("end", "e")]);
    let (r, _) = next(&r, &Event::Recover);
    let (r, acts) = next(&r, &cache_hit(0));
    assert!(acts.is_empty(), "waits for the other member: {acts:?}");
    let (r, acts) = next(&r, &cache_hit(1));
    assert_eq!(kinds(&acts), ["create"]);
    assert_eq!(r.cursor, 2);
}

fn reject(finding: &str) -> Event {
    Event::Verdict {
        assignment: a(1),
        verdict: protoagent_core::pipeline::verdict::Verdict {
            ok: false,
            findings: vec![finding.into()],
            deliverables: vec![],
        },
    }
}

/// B6: the same findings after a retry pause the run, new ones send it back again.
#[test]
fn identical_feedback_pauses_and_new_feedback_loops() {
    let mut review = on_fail(agent("review"), "code", 5);
    review.verdict = true;
    let r = new_run(vec![agent("code"), review]);
    let (r, _) = drive(&r, Event::Recover);
    let round = |r: &Run, finding: &str| {
        let (r, _) = drive(r, handoff(0));
        let (r, _) = next(&r, &reject(finding));
        drive(&r, handoff(1))
    };
    let (r, _) = round(&r, "x.rs:1 bug");
    let (r, _) = round(&r, "x.rs:2 other bug");
    assert_eq!((r.state, r.steps[0].attempt), (RunState::Running, 2));

    let (p, acts) = round(&r, "x.rs:2  other bug ");
    assert_eq!(p.state, RunState::Paused);
    assert_eq!(p.steps[0].attempt, 2, "not returned");
    assert!(matches!(p.steps[1].state, StepState::Failed { .. }));
    assert_eq!(kinds(&acts), ["notify"]);
    let last = p.history.last().expect("history");
    assert_eq!(
        (last.event.as_str(), last.detail.as_str()),
        ("paused", "no progress: identical failure feedback")
    );
    // the human decides: Retry runs the failed step again, a replay starts the count anew
    assert_eq!(kinds(&next(&p, &Event::Retry).1), ["open"]);
    let replay = Event::Replay {
        step: 0,
        feedback: String::new(),
        now: T0.into(),
    };
    assert!(next(&p, &replay).0.steps[0].last_feedback_hash.is_empty());
}

/// B6: every failure of a command reads `exit code 1`, so the tree tells whether the retry
/// changed anything.
#[test]
fn a_failed_command_is_no_progress_only_on_the_same_tree() {
    let r = new_run(vec![agent("code"), on_fail(cmd("test", "t"), "code", 5)]);
    let (r, _) = drive(&r, Event::Recover);
    let round = |r: &Run, tree: &str| {
        let (r, _) = next(r, &Event::Tree(tree.into()));
        let (r, _) = drive(&r, handoff(0));
        drive(&r, exited(1, 1)).0
    };
    let r = round(&r, "t1");
    let r = round(&r, "t2");
    assert_eq!((r.state, r.steps[0].attempt), (RunState::Running, 2));
    let r = round(&r, "t2");
    assert_eq!((r.state, r.steps[0].attempt), (RunState::Paused, 2));
}

/// A step on another node has no session here to reopen: every pass is created anew, and no
/// message waits for it.
#[test]
fn a_step_on_a_node_starts_anew_after_a_return_and_a_retry() {
    let on_gpu = |mut s: Step| {
        s.node = Some("gpu".into());
        s
    };
    let mut r = new_run(vec![
        on_gpu(agent("code")),
        on_gpu(on_fail(cmd("test", "make"), "code", 1)),
    ]);
    r.steps[0].state = StepState::Done {
        assignment: Some("gpu:t1".into()),
        ended_at: T0.into(),
    };
    r.steps[1].state = StepState::Running {
        assignment: "gpu:t2".into(),
        since: T0.into(),
    };
    r.steps[0].spend.seen_usd = 1.0;
    r.cursor = 1;
    let (r, acts) = next(
        &r,
        &Event::Blocked {
            assignment: "gpu:t2".into(),
            reason: "exit code 1".into(),
        },
    );
    assert_eq!(r.cursor, 0);
    assert_eq!(r.steps[0].state, StepState::Pending);
    assert_eq!(r.steps[0].spend.seen_usd, 0.0, "a new session, a new meter");
    assert!(r.steps.iter().all(|s| s.pending_input.is_none()), "{r:?}");
    assert!(
        matches!(
            &acts[..],
            [
                Action::WriteFeedback { step: 0, .. },
                Action::Stop { assignment },
                Action::CreateStep { step: 0, .. }
            ] if assignment == "gpu:t1"
        ),
        "{acts:?}"
    );

    // Retry of a step that failed there
    let (r, _) = next(
        &r,
        &Event::Blocked {
            assignment: String::new(),
            reason: "node `gpu` tunnel is not connected".into(),
        },
    );
    assert_eq!(r.state, RunState::Paused);
    let (r, acts) = next(&r, &Event::Retry);
    assert_eq!(r.steps[0].state, StepState::Pending);
    assert!(
        matches!(&acts[..], [Action::CreateStep { step: 0, .. }]),
        "{acts:?}"
    );
}

#[test]
fn hand_over_carries_the_work_and_no_path_of_this_machine() {
    let mut r = new_run(vec![
        agent("plan"),
        on_fail(agent("code"), "plan", 2),
        gate("ok"),
    ]);
    r.pipeline.steps[1].node = Some("gpu".into());
    r.pipeline.steps[1].requires = vec!["plan".into()];
    r.steps[0].state = StepState::Done {
        assignment: Some("a1".into()),
        ended_at: T0.into(),
    };
    let sent = hand_over(&r, 1).expect("an agent step");
    assert_eq!((sent.steps.len(), sent.pipeline.steps.len()), (1, 1));
    let s = &sent.pipeline.steps[0];
    assert_eq!((s.node.clone(), s.on_fail.clone()), (None, None));
    assert!(s.requires.is_empty());
    let StepKind::Agent { prompt, args, .. } = &s.kind else {
        panic!("{s:?}");
    };
    assert_eq!(args, &["--model", "opus"]);
    assert_eq!(
        prompt,
        "Task {run_dir}/task.md; prev {run_dir}/handoff-plan.md; fb "
    );
    let json = serde_json::to_string(&sent).unwrap();
    assert!(!json.contains("/w"), "{json}");
    // the node fills in its own run directory, and the contract
    let there = Run {
        id: "t1".into(),
        workdir: "/node".into(),
        ..sent
    };
    let p = render_prompt(&there, 0);
    assert!(
        p.starts_with("Task /node/.protoagent/runs/t1/task.md; prev /node/"),
        "{p}"
    );
    assert!(
        p.contains("/node/.protoagent/runs/t1/handoff-code.md"),
        "{p}"
    );

    // a template without {feedback} still gets it: no session here can be told
    if let StepKind::Agent { prompt, .. } = &mut r.pipeline.steps[1].kind {
        *prompt = "Do it".into();
    }
    r.steps[1].attempt = 2;
    let again = hand_over(&r, 1).unwrap();
    let StepKind::Agent { prompt, .. } = &again.pipeline.steps[0].kind else {
        panic!();
    };
    assert!(prompt.contains("{run_dir}/feedback-code-2.md"), "{prompt}");
    assert!(hand_over(&r, 2).is_none(), "a gate stays here");
}

#[test]
fn retry_blocked_when_tree_unchanged_after_verdict_reject() {
    let mut review = agent("review");
    review.verdict = true;
    let mut r = new_run(vec![agent("code"), review]);
    r.tree = "tree-v1".into();
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let rej_ev = Event::Verdict {
        assignment: a(1),
        verdict: protoagent_core::pipeline::verdict::Verdict {
            ok: false,
            findings: vec!["policy.rs:10 bypass".into()],
            deliverables: vec![],
        },
    };
    let (r, _) = next(&r, &rej_ev);
    let (r, _) = drive(&r, handoff(1));
    assert_eq!(r.state, RunState::Paused);
    assert_eq!(r.steps[1].tree, "tree-v1");

    // Retrying without changing the tree stays paused and logs `retry_blocked`.
    let (blocked, acts) = next(&r, &Event::Retry);
    assert_eq!(blocked.state, RunState::Paused);
    assert!(acts.is_empty(), "expected no actions, got {acts:?}");
    let last = blocked.history.last().expect("history entry");
    assert_eq!(last.event, "retry_blocked");

    // Changing the tree fingerprint allows Retry to proceed normally.
    let mut changed = blocked;
    changed.tree = "tree-v2".into();
    let (retried, acts) = next(&changed, &Event::Retry);
    assert_eq!(retried.state, RunState::Running);
    assert!(
        acts.iter()
            .any(|act| matches!(act, Action::OpenStep { step: 1, .. })),
        "expected OpenStep for retry, got {acts:?}"
    );
}

fn turn_err(
    i: usize,
    kind: protoagent_protocol::events::TurnErrorKind,
    message: &str,
    can_compact: bool,
    session_alive: bool,
) -> Event {
    Event::TurnError {
        assignment: a(i),
        kind,
        message: message.into(),
        can_compact,
        session_alive,
    }
}

#[test]
fn turn_error_rate_limit_retries_with_backoff_then_pauses_bypassing_on_fail() {
    use protoagent_protocol::events::TurnErrorKind;
    let r = new_run(vec![agent("plan"), on_fail(agent("impl"), "plan", 3)]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (r, _) = next(&r, &Event::Now(T0.into()));

    // First rate limit: retry 1 with 12s Retry-After backoff.
    let (r, _) = next(
        &r,
        &turn_err(
            1,
            TurnErrorKind::RateLimit {
                retry_after_ms: Some(12_000),
            },
            "429",
            false,
            true,
        ),
    );
    assert_eq!(r.state, RunState::Running);
    assert_eq!(r.steps[1].rate_limit_retries, 1);
    assert_eq!(r.steps[1].retry_after, "2026-11-05T10:00:12Z");
    assert!(r.steps[1].pending_input.is_some());

    // Idle session before backoff elapsed must NOT deliver pending_input yet.
    let (r, acts) = next(
        &r,
        &Event::Session {
            assignment: a(1),
            alive: true,
            idle: true,
            waiting: false,
            exit_code: None,
        },
    );
    assert!(acts.is_empty(), "must wait for retry_after: {acts:?}");

    // Advance clock past retry_after -> Input delivered and retry_after cleared.
    let (r, _) = next(&r, &Event::Now("2026-11-05T10:00:12Z".into()));
    let (r, acts) = next(
        &r,
        &Event::Session {
            assignment: a(1),
            alive: true,
            idle: true,
            waiting: false,
            exit_code: None,
        },
    );
    assert_eq!(kinds(&acts), ["input"]);
    assert!(r.steps[1].retry_after.is_empty());

    // Retries 2 and 3 still allowed; 4th pauses bypassing on_fail.
    let (r, _) = next(
        &r,
        &turn_err(
            1,
            TurnErrorKind::RateLimit {
                retry_after_ms: None,
            },
            "429",
            false,
            true,
        ),
    );
    assert_eq!(r.steps[1].rate_limit_retries, 2);
    let (r, _) = next(
        &r,
        &turn_err(
            1,
            TurnErrorKind::RateLimit {
                retry_after_ms: None,
            },
            "429",
            false,
            true,
        ),
    );
    assert_eq!(r.steps[1].rate_limit_retries, 3);
    let (r, _) = next(
        &r,
        &turn_err(
            1,
            TurnErrorKind::RateLimit {
                retry_after_ms: None,
            },
            "429",
            false,
            true,
        ),
    );
    assert_eq!(r.state, RunState::Paused);
    assert_eq!(r.cursor, 1, "must pause in place, bypassing on_fail");
}

#[test]
fn turn_error_provider_overloaded_handles_fallback_agent_model_and_exhaustion() {
    use protoagent_protocol::events::TurnErrorKind;
    // fallback_agent restarts with unique_name=true (auto-disambiguated) and clears retry/pending state.
    let mut s = on_fail(agent("impl"), "plan", 3);
    s.fallback_agent = Some("codex".into());
    s.fallback_model = Some("gpt-5".into());
    let r = new_run(vec![agent("plan"), s]);
    let (r, _) = drive(&r, Event::Recover);
    let (mut r, _) = drive(&r, handoff(0));
    r.steps[1].rate_limit_retries = 2;
    r.steps[1].retry_after = "2026-11-05T10:05:00Z".into();
    r.steps[1].pending_input = Some("stale".into());
    let (r, acts) = next(
        &r,
        &turn_err(1, TurnErrorKind::ProviderOverloaded, "503", false, true),
    );
    assert!(r.steps[1].fallback_used);
    assert_eq!(r.steps[1].rate_limit_retries, 0);
    assert!(r.steps[1].retry_after.is_empty());
    assert!(r.steps[1].pending_input.is_none());
    let created = acts.iter().find_map(|x| match x {
        Action::CreateStep { step: 1, spec } => Some(spec),
        _ => None,
    });
    let spec = created.expect("CreateStep for fallback_agent");
    assert_eq!(spec.agent, "codex");
    assert!(spec.unique_name);

    // Exhausted fallback pauses immediately bypassing on_fail.
    let (mut running, _) = drive(&r, Event::Recover);
    running.steps[1].state = running_state(1);
    let (paused, _) = next(
        &running,
        &turn_err(1, TurnErrorKind::ProviderOverloaded, "503", false, true),
    );
    assert_eq!(paused.state, RunState::Paused);
    assert_eq!(paused.cursor, 1);

    // fallback_model alive -> Action::SetModel; dead -> fresh CreateStep clearing pending_input.
    let mut m = agent("impl");
    m.fallback_model = Some("sonnet".into());
    let r2 = new_run(vec![m]);
    let (r2, _) = drive(&r2, Event::Recover);
    let (r2_alive, acts) = next(
        &r2,
        &turn_err(0, TurnErrorKind::ProviderOverloaded, "503", false, true),
    );
    assert!(r2_alive.steps[0].fallback_used);
    assert!(acts
        .iter()
        .any(|x| matches!(x, Action::SetModel { model, .. } if model == "sonnet")));

    let mut r2_dead = r2;
    r2_dead.steps[0].pending_input = Some("stale".into());
    r2_dead.steps[0].retry_after = "2026-11-05T10:05:00Z".into();
    r2_dead.steps[0].rate_limit_retries = 2;
    let (r2_dead, acts) = next(
        &r2_dead,
        &turn_err(0, TurnErrorKind::ProviderOverloaded, "503", false, false),
    );
    assert!(r2_dead.steps[0].pending_input.is_none());
    assert!(r2_dead.steps[0].retry_after.is_empty());
    assert_eq!(r2_dead.steps[0].rate_limit_retries, 0);
    assert!(acts
        .iter()
        .any(|x| matches!(x, Action::CreateStep { step: 0, spec } if spec.unique_name)));
}

fn running_state(i: usize) -> StepState {
    StepState::Running {
        assignment: a(i),
        since: T0.into(),
    }
}

#[test]
fn turn_error_context_overflow_compacts_or_writes_context_file_then_pauses() {
    use protoagent_protocol::events::TurnErrorKind;
    let r = new_run(vec![agent("impl")]);
    let (r, _) = drive(&r, Event::Recover);

    // can_compact + alive -> Action::Compact.
    let (compacting, acts) = next(
        &r,
        &turn_err(0, TurnErrorKind::ContextOverflow, "too long", true, true),
    );
    assert!(compacting.steps[0].overflow_recovered);
    assert!(acts.iter().any(|x| matches!(x, Action::Compact { .. })));

    // Second overflow exhausts recovery and pauses.
    let (paused, _) = next(
        &compacting,
        &turn_err(
            0,
            TurnErrorKind::ContextOverflow,
            "still too long",
            true,
            true,
        ),
    );
    assert_eq!(paused.state, RunState::Paused);

    // Non-compactable -> WritePortableHandoff to context-<step>.md + fresh restart with hint.
    let (restarted, acts) = next(
        &r,
        &turn_err(0, TurnErrorKind::ContextOverflow, "too long", false, true),
    );
    assert!(restarted.steps[0].overflow_recovered);
    assert!(restarted.steps[0]
        .context_file
        .ends_with("/context-impl.md"));
    assert!(acts.iter().any(|x| matches!(
        x,
        Action::WritePortableHandoff { dest, .. } if dest.ends_with("/context-impl.md")
    )));
    let spec = acts
        .iter()
        .find_map(|x| match x {
            Action::CreateStep { step: 0, spec } => Some(spec),
            _ => None,
        })
        .expect("CreateStep on overflow restart");
    assert!(spec.unique_name);
    assert!(spec.prompt.contains("context-impl.md"), "{}", spec.prompt);
}

#[test]
fn turn_error_terminal_kinds_bypass_on_fail_tool_failure_loops_cancelled_noop_and_resets() {
    use protoagent_protocol::events::TurnErrorKind;
    let terminal = [
        TurnErrorKind::LoopAborted,
        TurnErrorKind::BudgetExceeded,
        TurnErrorKind::Auth,
        TurnErrorKind::ProtocolFatal,
    ];
    for kind in terminal {
        let r = new_run(vec![agent("plan"), on_fail(agent("impl"), "plan", 3)]);
        let (r, _) = drive(&r, Event::Recover);
        let (r, _) = drive(&r, handoff(0));
        let orig_assignment = r.steps[1].state.assignment().unwrap().to_string();
        let (paused, acts) = next(&r, &turn_err(1, kind.clone(), "fatal", false, true));
        assert_eq!(paused.state, RunState::Paused, "{kind:?}");
        assert_eq!(paused.cursor, 1, "{kind:?} must bypass on_fail");
        if kind == TurnErrorKind::ProtocolFatal {
            assert!(
                acts.iter().any(
                    |a| matches!(a, Action::Stop { assignment } if assignment == &orig_assignment)
                ),
                "ProtocolFatal must stop the broken session: {acts:?}"
            );
            assert!(matches!(
                &paused.steps[1].state,
                StepState::Failed { assignment: Some(a), .. } if a == &orig_assignment
            ));

            // Retry must start a fresh assignment (not reopen the dying/blocked session).
            let (retried, retry_acts) = next(&paused, &Event::Retry);
            assert!(retry_acts
                .iter()
                .any(|a| matches!(a, Action::CreateStep { step: 1, .. })));
            assert!(!retry_acts
                .iter()
                .any(|a| matches!(a, Action::OpenStep { step: 1, .. })));
            assert!(retried.steps[1]
                .replaced_assignments
                .contains(&orig_assignment));
            assert!(retried.steps[1].pending_input.is_none());

            // Replay from ProtocolFatal must also start a fresh assignment.
            let (replayed, replay_acts) = next(
                &paused,
                &Event::Replay {
                    step: 1,
                    feedback: String::new(),
                    now: "2026-01-01T00:00:05Z".into(),
                },
            );
            assert!(replay_acts.iter().any(
                |a| matches!(a, Action::Stop { assignment } if assignment == &orig_assignment)
            ));
            assert!(replay_acts
                .iter()
                .any(|a| matches!(a, Action::CreateStep { step: 1, .. })));
            assert!(!replay_acts
                .iter()
                .any(|a| matches!(a, Action::OpenStep { step: 1, .. })));
            assert!(replayed.steps[1]
                .replaced_assignments
                .contains(&orig_assignment));
            assert!(replayed.steps[1].pending_input.is_none());
        }
    }

    // ToolFailure follows on_fail; Cancelled is a no-op.
    let r = new_run(vec![agent("plan"), on_fail(agent("impl"), "plan", 3)]);
    let (r, _) = drive(&r, Event::Recover);
    let (r, _) = drive(&r, handoff(0));
    let (same, acts) = next(
        &r,
        &turn_err(1, TurnErrorKind::Cancelled, "cancelled", false, true),
    );
    assert_eq!(same, r);
    assert!(acts.is_empty());
    let (back, _) = next(
        &r,
        &turn_err(1, TurnErrorKind::ToolFailure, "tool boom", false, true),
    );
    assert_eq!(back.cursor, 0);

    // Retry, Replay, and go_back_from reset all StepRun recovery latches.
    let mut dirty = back;
    dirty.state = RunState::Paused;
    dirty.steps[0].state = StepState::Failed {
        assignment: Some(a(0)),
        reason: "x".into(),
    };
    dirty.steps[0].rate_limit_retries = 2;
    dirty.steps[0].retry_after = "2026-11-05T10:05:00Z".into();
    dirty.steps[0].fallback_used = true;
    dirty.steps[0].overflow_recovered = true;
    dirty.steps[0].context_file = "/tmp/context-plan.md".into();
    let (retried, _) = next(&dirty, &Event::Retry);
    assert_eq!(retried.steps[0].rate_limit_retries, 0);
    assert!(retried.steps[0].retry_after.is_empty());
    assert!(!retried.steps[0].fallback_used);
    assert!(!retried.steps[0].overflow_recovered);
    assert!(retried.steps[0].context_file.is_empty());

    let (replayed, _) = next(
        &dirty,
        &Event::Replay {
            step: 0,
            feedback: String::new(),
            now: T0.into(),
        },
    );
    assert_eq!(replayed.steps[0].rate_limit_retries, 0);
    assert!(!replayed.steps[0].fallback_used);
    assert!(!replayed.steps[0].overflow_recovered);
    assert!(replayed.steps[0].context_file.is_empty());

    // context = "handoff:<target>" emits WritePortableHandoff and overrides {handoff}.
    let mut s2 = agent("review");
    s2.context = Some("handoff:plan".into());
    s2.handoff_max_bytes = Some(512);
    let r = new_run(vec![agent("plan"), s2]);
    let (r, _) = drive(&r, Event::Recover);
    let (_, acts) = drive(&r, handoff(0));
    assert!(acts.iter().any(|x| matches!(
        x,
        Action::WritePortableHandoff {
            step: 1,
            from_step_id,
            dest,
            max_bytes: 512,
            ..
        } if from_step_id == "plan" && dest.ends_with("/portable-handoff-plan.md")
    )));
    let spec = acts
        .iter()
        .find_map(|x| match x {
            Action::CreateStep { step: 1, spec } => Some(spec),
            _ => None,
        })
        .expect("CreateStep for review");
    assert!(
        spec.prompt.contains("portable-handoff-plan.md"),
        "{}",
        spec.prompt
    );
}

#[test]
fn fallback_agent_drops_primary_args_persists_across_recover_and_overflow_reissues_write() {
    use protoagent_protocol::events::TurnErrorKind;
    // Role with vendor-specific Claude args switching to fallback_agent `codex`.
    let mut s = Step {
        id: "impl".into(),
        kind: StepKind::Role {
            role: "coder".into(),
        },
        ..agent("impl")
    };
    s.fallback_agent = Some("codex".into());
    s.fallback_model = Some("gpt-5".into());
    let mut r = new_run(vec![s]);
    r.roles = vec![Role {
        id: "coder".into(),
        name: "coder".into(),
        agent: "claude".into(),
        args: vec![
            "--model".into(),
            "opus".into(),
            "--permission-mode".into(),
            "acceptEdits".into(),
        ],
        prompt: "Do work".into(),
        ..Default::default()
    }];
    let (r, _) = drive(&r, Event::Recover);
    let (r, acts) = next(
        &r,
        &turn_err(0, TurnErrorKind::ProviderOverloaded, "503", false, true),
    );
    assert_eq!(r.steps[0].active_agent.as_deref(), Some("codex"));
    assert_eq!(r.steps[0].active_model.as_deref(), Some("gpt-5"));
    let fb_spec = acts
        .iter()
        .find_map(|x| match x {
            Action::CreateStep { step: 0, spec } => Some(spec),
            _ => None,
        })
        .expect("CreateStep for fallback_agent");
    assert_eq!(fb_spec.agent, "codex");
    assert!(!fb_spec
        .args
        .iter()
        .any(|a| a == "opus" || a == "--permission-mode"));
    assert!(fb_spec.args.windows(2).any(|w| w == ["--model", "gpt-5"]));

    // Recover while Pending keeps persisted fallback agent/model.
    let (r_rec, acts) = next(&r, &Event::Recover);
    let rec_spec = acts
        .iter()
        .find_map(|x| match x {
            Action::CreateStep { step: 0, spec } => Some(spec),
            _ => None,
        })
        .expect("CreateStep on Recover");
    assert_eq!(rec_spec.agent, "codex");
    assert!(rec_spec.args.windows(2).any(|w| w == ["--model", "gpt-5"]));

    // ContextOverflow on the running fallback restarts using the fallback agent/model and
    // persists context_source_assignment so Recover while Pending re-issues WritePortableHandoff.
    let (r_run, _) = drive(&r_rec, Event::Recover);
    let (r_ov, acts) = next(
        &r_run,
        &turn_err(0, TurnErrorKind::ContextOverflow, "too long", false, true),
    );
    assert_eq!(
        r_ov.steps[0].context_source_assignment.as_deref(),
        Some("a0")
    );
    let ov_spec = acts
        .iter()
        .find_map(|x| match x {
            Action::CreateStep { step: 0, spec } => Some(spec),
            _ => None,
        })
        .expect("CreateStep on overflow");
    assert_eq!(ov_spec.agent, "codex");
    assert!(ov_spec.args.windows(2).any(|w| w == ["--model", "gpt-5"]));

    let (_, acts) = next(&r_ov, &Event::Recover);
    assert!(
        acts.iter().any(|x| matches!(
            x,
            Action::WritePortableHandoff {
                step: 0,
                from_assignment,
                dest,
                ..
            } if from_assignment == "a0" && dest.ends_with("/context-impl.md")
        )),
        "expected WritePortableHandoff on Recover while Pending: {acts:?}"
    );
    let rec_ov_spec = acts
        .iter()
        .find_map(|x| match x {
            Action::CreateStep { step: 0, spec } => Some(spec),
            _ => None,
        })
        .expect("CreateStep on overflow Recover");
    assert_eq!(rec_ov_spec.agent, "codex");
}
