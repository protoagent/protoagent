use super::*;

/// The busiest project's sessions as if they ran on node gpu: a session with a branch.
fn on_gpu(app: &mut App) -> (ProjectKey, SessionKey) {
    let (lp, _) = busiest(app);
    let text = std::fs::read_to_string(fixture()).expect("fixture");
    let rec: Live = serde_json::from_str(&text).expect("fixture parses");
    let snap = (rec.snapshots.into_iter())
        .find(|s| s.path == lp.path)
        .expect("the busiest project has a snapshot");
    let st = data::state_from(&NodeId::new("gpu"), snap, false);
    let gp = st.key();
    let a = (st.assignments.iter())
        .find(|a| !a.branch.is_empty())
        .or(st.assignments.first())
        .expect("the project has a session");
    let s = gp.session(&a.id);
    app.states.insert(gp.clone(), st);
    (gp, s)
}

/// A session on node gpu: its tab and inspector corner show the node's icon, Resources its latency.
#[test]
fn remote_session() {
    use protoagent_core::client::nodes::{Node, NodeState};
    let mut app = live(Screen::Home);
    let (p, s) = on_gpu(&mut app);
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "gpu".into(),
            host: "192.168.31.63".into(),
            socket: "/s".into(),
            label: "GPU box".into(),
            icon: "server".into(),
        },
        state: NodeState::Connected,
        latency_ms: 4,
        machine: None,
        seen: 0,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
        project: p.clone(),
        session: s.clone(),
    }));
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    app.selected = Some((p.clone(), s));
    app.insp.tab = InspectorTab::Resources;
    check("remote-session", &app);
    // Artifacts: node icon sits in the inspector header corner instead of a "Runs on" card
    app.insp.tab = InspectorTab::Artifacts;
    check("remote-session-artifacts", &app);
    // the node's Name and icon dialog, filled from nodes.json
    let _ = app.handle(Msg::Fleet(crate::FleetMsg::LookOpen(NodeId::new("gpu"))));
    check("node-look", &app);
}

/// Move to…: a gpu session to this machine, the dialog with a matched clone, then its progress.
#[test]
fn move_dialog() {
    let mut app = live(Screen::Home);
    let (p, s) = on_gpu(&mut app);
    app.selected = Some((p.clone(), s.clone()));
    app.screen = Screen::Project(p.clone());
    let _ = app.update(Msg::Modal(ModalMsg::Move {
        project: p.clone(),
        session: s.clone(),
    }));
    let plan = protoagent_protocol::MovePlan {
        agent_session_id: "sid".into(),
        remote: "git@github.com:mikeshukshin/cancore-meta.git".into(),
        branch: "pa/pr-review-loop".into(),
        dirty: true,
        bytes: 0,
        ..Default::default()
    };
    let dest = Some("/home/mike/projects/cancore/meta".to_string());
    let _ = app.update(Msg::Session(SessionMsg::MovePlanned(
        s.clone(),
        Ok((plan, dest)),
    )));
    check("move-dialog", &app);
    let phase = protoagent_core::client::moves::MovePhase::Copying {
        done: 12 << 20,
        total: 40 << 20,
    };
    let _ = app.update(Msg::Session(SessionMsg::MoveStep(s, phase)));
    check("move-progress", &app);
}

/// All six SessionStates and all agent families (claude, agy, opencode, shell, generic)
/// visible together in the rail, header, and project table.
#[test]
fn icons_showcase() {
    use protoagent_protocol::{SessionInfo, Status};
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let ids: Vec<String> = (app.states[&p].assignments.iter())
        .take(6)
        .map(|a| a.id.clone())
        .collect();
    assert!(ids.len() >= 6, "busiest project has at least 6 sessions");
    let agents = ["claude", "agy", "opencode", "shell", "codex", "claude"];
    if let Some(st) = app.states.get_mut(&p) {
        for (a, ag) in st.assignments.iter_mut().zip(agents) {
            a.agent = ag.into();
        }
        st.review.clear();
        st.review.insert(ids[2].clone());
    }
    // Mirror agent names onto the rail card too.
    if let Some(node) = app.nodes.get_mut(&NodeId::local()) {
        if let Some(card) = node.home.cards.iter_mut().find(|c| c.path == p.path) {
            for (a, ag) in card.assignments.iter_mut().zip(agents) {
                a.agent = ag.into();
            }
        }
        let ds = std::sync::Arc::make_mut(&mut node.live.daemon_status);
        ds.retain(|i| !ids.contains(&i.name));
        let mk = |id: &str, status: Status| SessionInfo {
            name: id.into(),
            assignment_id: Some(id.into()),
            status,
            rss_kb: 310_000,
            ..Default::default()
        };
        // 0: Waiting (claude)
        let mut s0 = mk(&ids[0], Status::Running);
        s0.waiting_since = "2026-11-28T11:55:00Z".into();
        s0.idle = true;
        // 1: Running (agy)
        let mut s1 = mk(&ids[1], Status::Running);
        s1.idle = false;
        s1.cpu_pct = 420;
        // 2: Ready (opencode) — in st.review
        let mut s2 = mk(&ids[2], Status::Running);
        s2.idle = true;
        s2.idle_since = "2026-11-28T11:40:00Z".into();
        // 3: Error (shell)
        let mut s3 = mk(&ids[3], Status::Failed);
        s3.exit_code = 1;
        s3.finished_at = "2026-11-28T11:30:00Z".into();
        // 4: Done (codex / generic)
        let mut s4 = mk(&ids[4], Status::Running);
        s4.idle = true;
        // 5: Stopped (claude) — omitted from daemon_status
        ds.extend([s0, s1, s2, s3, s4]);
        let synced = std::sync::Arc::clone(&node.live.daemon_status);
        if let Some(st) = app.states.get_mut(&p) {
            st.daemon_status = synced;
        }
    }
    app.selected = Some((p.clone(), SessionKey::local(ids[1].clone())));
    app.screen = Screen::Project(p);
    check("icons-showcase", &app);
}

/// The project's Roles tab on the fixture's real roles.
#[test]
fn project_roles() {
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    app.set_project_tab(p.clone(), ProjectTab::Roles);
    app.screen = Screen::Project(p);
    check("project-roles", &app);
}

/// The project's Pipelines tab using the real pipeline run fixture.
#[test]
fn project_pipelines() {
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures/pipeline/run-running.json");
    let text = std::fs::read_to_string(&path).expect("run-running.json fixture exists");
    let run: protoagent_core::pipeline::Run =
        serde_json::from_str(&text).expect("run-running.json parses");
    let name = run.pipeline.name.clone();
    if let Some(st) = app.states.get_mut(&p) {
        st.pipelines = vec![
            (name, Ok(run.pipeline.clone())),
            ("parallel-audit".into(), Ok(audit())),
            (
                "nightly".into(),
                Err("invalid pipeline TOML: line 3".into()),
            ),
        ];
        st.runs = vec![run];
    }
    app.set_project_tab(p.clone(), ProjectTab::Pipelines);
    app.screen = Screen::Project(p.clone());
    check("project-pipelines", &app);

    // a pipeline that forks, with one of its parallel steps in the inspector
    let _ = app.handle(Msg::Run(RunMsg::Select("parallel-audit".into())));
    let _ = app.handle(Msg::Run(RunMsg::PickPreviewStep(p, Some(1))));
    // what is installed on this machine is not part of the picture
    app.runs.preview_issues.clear();
    check("project-pipelines-parallel", &app);
}

/// The task composer with a grown editor, and with its `/` popover over the graph.
#[test]
fn project_pipelines_composer() {
    use crate::app::TaskMsg;
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    if let Some(st) = app.states.get_mut(&p) {
        st.pipelines = vec![("parallel-audit".into(), Ok(audit()))];
        st.config.skills.clear();
        st.commands = [
            ("design", "Interactive UI design work"),
            ("epic-spec", "Plan and track a multi-PR feature"),
            ("release", "Prepare, merge, tag, and publish a release"),
        ]
        .map(
            |(name, description)| protoagent_core::project::ProjectCommand {
                name: name.into(),
                kind: "skill".into(),
                description: description.into(),
                ..Default::default()
            },
        )
        .into();
    }
    app.set_project_tab(p.clone(), ProjectTab::Pipelines);
    app.screen = Screen::Project(p.clone());
    let text = "Follow /epic-spec for @crates/ui/src/views/run.rs:\n\n\
                - keep the graph above the fold\n- add tests\n\n";
    let _ = app.handle(Msg::Run(RunMsg::Task(TaskMsg::FileLoaded(Ok(text.into())))));
    let end =
        iced::widget::text_editor::Action::Move(iced::widget::text_editor::Motion::DocumentEnd);
    let _ = app.handle(Msg::Run(RunMsg::Task(TaskMsg::Edit(p.clone(), end))));
    let _ = app.handle(Msg::Run(RunMsg::Task(TaskMsg::Insert(p, '/'))));
    check("project-pipelines-composer", &app);
}

/// The parallel audit preset with a limit.
fn audit() -> protoagent_core::pipeline::Pipeline {
    use protoagent_ui_lib::pipeline_studio::PipelinePreset;
    let toml = PipelinePreset::ParallelAuditAndFix.to_toml("parallel-audit");
    let mut p = protoagent_core::pipeline::parse(&toml, &[]).expect("the preset parses");
    p.max_usd = Some(5.0);
    p
}

/// A failed run whose two auditors rejected: merged findings, spend and Replay from here.
#[test]
fn run_with_findings() {
    use protoagent_core::pipeline::verdict::Verdict;
    use protoagent_core::pipeline::{Run, RunState, StepSpend, StepState};
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures/pipeline/run-running.json");
    let text = std::fs::read_to_string(&path).expect("run-running.json fixture exists");
    let mut run: Run = serde_json::from_str(&text).expect("run-running.json parses");
    run.pipeline = audit();
    run.steps.truncate(run.pipeline.steps.len());
    run.history.clear();
    run.state = RunState::Failed;
    run.cursor = 4;
    for (i, (usd, output)) in [(1.2, 41_000), (0.34, 9_000), (0.0, 8_000), (0.9, 30_000)]
        .into_iter()
        .enumerate()
    {
        run.steps[i].state = StepState::Done {
            assignment: Some(format!("a{i}")),
            ended_at: format!("2026-11-05T10:{}:00Z", 20 + i * 6),
        };
        run.steps[i].spend = StepSpend {
            cost_usd: usd,
            input: output * 20,
            output,
            seen_usd: usd,
        };
    }
    let reject = |lines: [&str; 2]| {
        Some(Verdict {
            ok: false,
            findings: lines.map(String::from).into(),
            deliverables: vec![],
        })
    };
    run.steps[1].verdict = reject(["src/lib.rs:42 missing check", "src/a.rs:1 unused import"]);
    run.steps[2].verdict = reject(["src/lib.rs:44 bounds issue", "src/b.rs:5 leaks the fd"]);
    run.steps[4].state = StepState::Failed {
        assignment: None,
        reason: "exit 101".into(),
    };
    let id = run.id.clone();
    if let Some(st) = app.states.get_mut(&p) {
        st.runs = vec![run];
    }
    app.screen = Screen::Run(p, id);
    app.runs.sel = Some(3);
    check("run-findings", &app);
}

/// The two-step Projects dialog (Ctrl Shift N): list step, then Explorer step.
#[test]
fn projects_dialog() {
    use crate::app::{Dialog, FolderBrowser, NewProjectForm};
    use protoagent_core::client::nodes::{Node, NodeState};

    let mut app = live(Screen::Home);
    let _ = app.update(Msg::Fleet(crate::FleetMsg::ProjectsOpen));
    check("projects", &app);

    let alf = NodeId::new("alf");
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "alf".into(),
            host: "192.168.31.181".into(),
            socket: "/s".into(),
            label: "Alf".into(),
            icon: "server".into(),
        },
        state: NodeState::Connected,
        latency_ms: 4,
        machine: None,
        seen: 0,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    app.nodes.entry(alf.clone()).or_default();
    let _ = app.handle_daemon(app::DaemonMsg::HomeLoaded(
        alf.clone(),
        data::HomeData {
            cards: vec![data::HomeCard {
                node: alf.clone(),
                path: "/home/mike/projects/protoagent".into(),
                name: "protoagent".into(),
                total: 4,
                ..Default::default()
            }],
            daemon_ok: true,
            ..Default::default()
        },
    ));

    app.fl.dialog = Some(Dialog::Projects {
        filter: String::new(),
        sel: 0,
        create: Some(NewProjectForm {
            node: alf,
            path_input: "/home/mike/projects".into(),
            browser: FolderBrowser {
                loading: false,
                path: "/home/mike/projects".into(),
                parent: Some("/home/mike".into()),
                dirs: vec![
                    "cancore".into(),
                    "Cancore".into(),
                    "mike".into(),
                    "protoagent".into(),
                    "sandbox".into(),
                    "tools".into(),
                ],
                project_dirs: vec!["cancore".into(), "protoagent".into(), "tools".into()],
                error: None,
            },
            new_folder: None,
            gen: 0,
            error: None,
        }),
    });
    check("projects-create", &app);
}

/// Realistic aborted pipeline run matching the owner's report (3 retries, review rejection, pr exit 128).
fn aborted_feature_wave() -> protoagent_core::pipeline::Run {
    use protoagent_core::pipeline::verdict::Verdict;
    use protoagent_core::pipeline::{HistoryItem, Run, RunState, StepSpend, StepState};

    let toml = r#"
name = "feature-wave"
worktree = true
max_minutes = 240
max_usd = 25.0

[[step]]
id = "implement"
agent = "claude"
prompt = "Implement feature wave"

[[step]]
id = "gate"
run = ".protoagent/steps/gate.sh"
on_fail = "implement"
max_attempts = 3

[[step]]
id = "review"
agent = "claude"
prompt = "Review diff"
on_fail = "implement"
max_attempts = 3
verdict = true

[[step]]
id = "approve"
gate = "Approve CI gate and review?"

[[step]]
id = "pr"
run = ".protoagent/steps/pr.sh"
"#;
    let spec = protoagent_core::pipeline::parse(toml, &[]).expect("feature-wave parses");
    let mut run: Run = serde_json::from_str(include_str!(
        "../../../../core/tests/fixtures/pipeline/run-running.json"
    ))
    .expect("run-running.json parses");
    run.id = "16cdfcd5".into();
    run.pipeline = spec;
    run.state = RunState::Aborted;
    run.cursor = 4;
    run.branch = "pa/feature-wave-16cdfcd5".into();
    run.base = "2950c3c".into();
    run.tree = "c1ae91d".into();
    run.created_at = "2026-11-05T10:00:00Z".into();
    run.steps.truncate(5);

    run.steps[0].attempt = 3;
    run.steps[0].state = StepState::Done {
        assignment: Some("fw-impl".into()),
        ended_at: "2026-11-05T10:12:00Z".into(),
    };
    run.steps[0].spend = StepSpend {
        cost_usd: 12.8517,
        input: 420_000,
        output: 28_000,
        seen_usd: 12.8517,
    };
    run.steps[1].state = StepState::Done {
        assignment: Some("fw-gate".into()),
        ended_at: "2026-11-05T10:14:00Z".into(),
    };
    run.steps[2].state = StepState::Done {
        assignment: Some("fw-rev".into()),
        ended_at: "2026-11-05T10:22:00Z".into(),
    };
    run.steps[2].verdict = Some(Verdict {
        ok: true,
        findings: vec![],
        deliverables: vec![],
    });
    run.steps[2].spend = StepSpend {
        cost_usd: 4.5303,
        input: 160_000,
        output: 11_000,
        seen_usd: 4.5303,
    };
    run.steps[3].state = StepState::Done {
        assignment: None,
        ended_at: "2026-11-05T10:26:00Z".into(),
    };
    run.steps[4].state = StepState::Failed {
        assignment: Some("fw-pr".into()),
        reason: "exit code 128".into(),
    };

    let h = |at: &str, step: &str, event: &str, detail: &str| HistoryItem {
        at: at.into(),
        step: step.into(),
        attempt: 0,
        event: event.into(),
        detail: detail.into(),
        spent: Default::default(),
    };
    run.history = vec![
        h("2026-11-04T21:44:00Z", "implement", "started", ""),
        h("2026-11-04T22:08:00Z", "implement", "handoff", ""),
        h("2026-11-04T22:08:00Z", "gate", "started", ""),
        h("2026-11-04T22:09:00Z", "gate", "failed", "exit code 101"),
        h("2026-11-04T22:09:00Z", "implement", "returned", "gate"),
        h("2026-11-04T22:09:00Z", "implement", "started", ""),
        h("2026-11-04T22:11:00Z", "implement", "handoff", ""),
        h("2026-11-04T22:11:00Z", "gate", "started", ""),
        h("2026-11-04T22:12:00Z", "gate", "exited", ""),
        h("2026-11-04T22:12:00Z", "review", "started", ""),
        h(
            "2026-11-05T07:45:00Z",
            "review",
            "verdict_reject",
            "verdict: rejected",
        ),
        h(
            "2026-11-05T07:45:00Z",
            "review",
            "failed",
            "verdict: rejected",
        ),
        h("2026-11-05T07:45:00Z", "implement", "returned", "review"),
        h("2026-11-05T07:45:00Z", "implement", "started", ""),
        h("2026-11-05T07:49:00Z", "implement", "handoff", ""),
        h("2026-11-05T07:49:00Z", "gate", "started", ""),
        h("2026-11-05T07:50:00Z", "gate", "exited", ""),
        h("2026-11-05T07:50:00Z", "review", "started", ""),
        h("2026-11-05T07:58:00Z", "review", "verdict_ok", ""),
        h("2026-11-05T07:58:00Z", "review", "handoff", ""),
        h("2026-11-05T07:58:00Z", "approve", "gate", ""),
        h("2026-11-05T08:02:00Z", "approve", "approved", ""),
        h("2026-11-05T08:02:00Z", "pr", "started", ""),
        h("2026-11-05T08:02:00Z", "pr", "failed", "exit code 128"),
        h("2026-11-05T08:02:00Z", "run", "paused", "exit code 128"),
        h("2026-11-05T10:38:00Z", "", "aborted", "exit code 128"),
    ];
    run
}

/// Completed/aborted pipeline run lingering in the rail alongside normal sessions.
#[test]
fn rail_pipeline_cleanup() {
    use protoagent_core::store::Assignment;

    let mut app = live(Screen::Home);
    let run = aborted_feature_wave();
    let p = app.nodes[&NodeId::local()].home.cards[0].key();
    let step_rows = [
        ("fw-pr", "shell", "pr", "feature-wave-16cd: pr"),
        (
            "fw-rev",
            "claude",
            "review",
            "Protoagent review handoff for run 16...",
        ),
        ("fw-gate", "shell", "gate", "feature-wave-16cd: gate"),
        (
            "fw-impl",
            "claude",
            "implement",
            "Protoagent run 16cdfcd5 implementa...",
        ),
    ];
    let mut added = Vec::new();
    for (id, agent, step, title) in step_rows {
        added.push(Assignment {
            id: id.into(),
            name: title.into(),
            title: title.into(),
            agent: agent.into(),
            workdir: p.path.clone(),
            run: run.id.clone(),
            step: step.into(),
            ..Default::default()
        });
    }
    if let Some(card) = app
        .nodes
        .get_mut(&NodeId::local())
        .and_then(|n| n.home.cards.iter_mut().find(|c| c.key() == p))
    {
        for (i, a) in added.iter().enumerate() {
            card.assignments.insert(i, a.clone());
        }
        card.total += added.len();
    }
    if let Some(st) = app.states.get_mut(&p) {
        st.runs.insert(0, run);
        for (i, a) in added.into_iter().enumerate() {
            st.assignments.insert(i, a);
        }
    }
    let _ = app.handle(Msg::Session(SessionMsg::ToggleRun(p, "16cdfcd5".into())));
    check("rail-pipeline-cleanup", &app);
}

/// Aborted run screen (`Panel::Over`): currently sparse beside History.
#[test]
fn run_over_summary() {
    use protoagent_core::pipeline::StepResult;

    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let run = aborted_feature_wave();
    let id = run.id.clone();
    if let Some(st) = app.states.get_mut(&p) {
        st.run_files.insert(
            id.clone(),
            data::RunFiles {
                task: "Implement feature wave".into(),
                handoff: String::new(),
                summary: String::new(),
                retro: String::new(),
                docs: vec![
                    (
                        "handoff-implement.md".into(),
                        "/tmp/run/handoff-implement.md".into(),
                    ),
                    (
                        "handoff-review.md".into(),
                        "/tmp/run/handoff-review.md".into(),
                    ),
                    ("task.md".into(), "/tmp/run/task.md".into()),
                ],
            },
        );
        st.step_results.insert(
            "fw-impl".into(),
            StepResult {
                subtype: "success".into(),
                is_error: false,
                cost_usd: 12.8517,
                turns: 12,
                secs: 210,
                denials: 0,
            },
        );
        st.step_results.insert(
            "fw-rev".into(),
            StepResult {
                subtype: "success".into(),
                is_error: false,
                cost_usd: 4.5303,
                turns: 8,
                secs: 480,
                denials: 0,
            },
        );
        st.runs = vec![run];
    }
    app.screen = Screen::Run(p, id);
    check("run-over-summary", &app);
}

/// The approve gate names what the green steps did not check.
#[test]
fn run_gate_unverified() {
    use protoagent_core::pipeline::StepResult;

    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let mut run = aborted_feature_wave();
    let id = run.id.clone();
    if let Some(st) = app.states.get_mut(&p) {
        st.run_files.insert(
            id.clone(),
            data::RunFiles {
                task: "Implement feature wave".into(),
                handoff: String::new(),
                summary: String::new(),
                retro: String::new(),
                docs: vec![
                    (
                        "handoff-implement.md".into(),
                        "/tmp/run/handoff-implement.md".into(),
                    ),
                    (
                        "handoff-review.md".into(),
                        "/tmp/run/handoff-review.md".into(),
                    ),
                    ("task.md".into(), "/tmp/run/task.md".into()),
                ],
            },
        );
        st.step_results.insert(
            "fw-impl".into(),
            StepResult {
                subtype: "success".into(),
                is_error: false,
                cost_usd: 12.8517,
                turns: 12,
                secs: 210,
                denials: 0,
            },
        );
        st.step_results.insert(
            "fw-rev".into(),
            StepResult {
                subtype: "success".into(),
                is_error: false,
                cost_usd: 4.5303,
                turns: 8,
                secs: 480,
                denials: 0,
            },
        );
        run.state = protoagent_core::pipeline::RunState::Running;
        run.cursor = 3;
        run.steps[1].unverified = vec![
            "sandbox::tests::holdout: skipped, no nested bwrap in a sandboxed step".into(),
            "termw::gpu::tests::draws: no wgpu adapter, skipped".into(),
        ];
        run.steps[3].state = protoagent_core::pipeline::StepState::Gate {
            since: "2026-11-05T10:22:00Z".into(),
        };
        run.steps[4].state = protoagent_core::pipeline::StepState::Pending;
        st.runs = vec![run];
    }
    app.screen = Screen::Run(p, id);
    check("run-gate-unverified", &app);
}

#[test]
fn run_detail_selected() {
    use protoagent_core::pipeline::StepResult;

    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let run = aborted_feature_wave();
    let id = run.id.clone();
    if let Some(st) = app.states.get_mut(&p) {
        st.run_files.insert(
            id.clone(),
            data::RunFiles {
                task: "Implement feature wave".into(),
                handoff: String::new(),
                summary: String::new(),
                retro: String::new(),
                docs: vec![
                    (
                        "handoff-implement.md".into(),
                        "/tmp/run/handoff-implement.md".into(),
                    ),
                    (
                        "handoff-review.md".into(),
                        "/tmp/run/handoff-review.md".into(),
                    ),
                    ("task.md".into(), "/tmp/run/task.md".into()),
                ],
            },
        );
        st.step_results.insert(
            "fw-impl".into(),
            StepResult {
                subtype: "success".into(),
                is_error: false,
                cost_usd: 12.8517,
                turns: 12,
                secs: 210,
                denials: 0,
            },
        );
        st.step_results.insert(
            "fw-rev".into(),
            StepResult {
                subtype: "success".into(),
                is_error: false,
                cost_usd: 4.5303,
                turns: 8,
                secs: 480,
                denials: 0,
            },
        );
        st.runs = vec![run];
    }
    app.runs.sel = Some(0);
    app.runs.tail = (
        "fw-impl".into(),
        vec![
            ("$ cargo test -p protoagent-core".into(), false),
            (
                "test pipeline::tests::replay_from_step ... ok".into(),
                false,
            ),
            ("test result: ok. 42 passed; 0 failed".into(), true),
        ],
    );
    app.screen = Screen::Run(p, id);
    check("run-detail-selected", &app);
}

#[test]
fn run_live_monitoring() {
    use protoagent_core::pipeline::Run;

    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures/pipeline/run-running.json");
    let text = std::fs::read_to_string(&path).expect("run-running.json fixture exists");
    let active: Run = serde_json::from_str(&text).expect("run-running.json parses");
    let active_id = active.id.clone();
    let mut prev = aborted_feature_wave();
    prev.pipeline.name = active.pipeline.name.clone();
    if let Some(st) = app.states.get_mut(&p) {
        st.run_files.insert(
            active_id.clone(),
            data::RunFiles {
                task: "Add --json flag to status".into(),
                handoff: String::new(),
                summary: String::new(),
                retro: String::new(),
                docs: vec![
                    ("task.md".into(), "/tmp/run/task.md".into()),
                    ("handoff-plan.md".into(), "/tmp/run/handoff-plan.md".into()),
                ],
            },
        );
        st.runs = vec![active, prev];
    }
    app.screen = Screen::Run(p, active_id);
    check("run-live-monitoring", &app);
}

#[test]
fn run_docs_inline() {
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let run = aborted_feature_wave();
    let id = run.id.clone();
    if let Some(st) = app.states.get_mut(&p) {
        st.run_files.insert(
            id.clone(),
            data::RunFiles {
                task: "Implement feature wave".into(),
                handoff: String::new(),
                summary: String::new(),
                retro: String::new(),
                docs: vec![
                    (
                        "handoff-implement.md".into(),
                        "/tmp/run/handoff-implement.md".into(),
                    ),
                    (
                        "handoff-review.md".into(),
                        "/tmp/run/handoff-review.md".into(),
                    ),
                    ("task.md".into(), "/tmp/run/task.md".into()),
                ],
            },
        );
        st.runs = vec![run];
    }
    app.runs.over_tab = crate::app::OverTab::Docs;
    app.runs.doc_open = Some((
        "handoff-implement.md".into(),
        "/tmp/run/handoff-implement.md".into(),
    ));
    app.runs.doc_body = Some(Ok(
        "# Handoff: implement\n\n## What changed\n- Enlarged PipelineGraph nodes to 168x82.\n- Added pill-backed on_fail return arcs with 28px lane spacing.\n- Unified live and finished run workspace tabs with inline document preview.\n\n## Tests\n- cargo test -p protoagent-ui --bin protoagent-ui snapshots\n"
            .into(),
    ));
    app.screen = Screen::Run(p, id);
    check("run-docs-inline", &app);
}

/// Pipelines tab with one active run and two finished/aborted runs piling up.
#[test]
fn project_pipelines_cleanup() {
    use protoagent_core::pipeline::{Run, RunState, StepState};

    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures/pipeline/run-running.json");
    let text = std::fs::read_to_string(&path).expect("run-running.json fixture exists");
    let active: Run = serde_json::from_str(&text).expect("run-running.json parses");
    let name = active.pipeline.name.clone();
    let mut aborted = aborted_feature_wave();
    aborted.pipeline.name = name.clone();
    let mut done = aborted_feature_wave();
    done.id = "b574cb5a".into();
    done.branch = "pa/fix-pty-delay".into();
    done.pipeline.name = name.clone();
    done.state = RunState::Done;
    done.created_at = "2026-11-04T08:00:00Z".into();
    done.steps[4].state = StepState::Done {
        assignment: Some("d-pr".into()),
        ended_at: "2026-11-04T08:40:00Z".into(),
    };
    if let Some(st) = app.states.get_mut(&p) {
        st.pipelines = vec![
            (name, Ok(active.pipeline.clone())),
            ("parallel-audit".into(), Ok(audit())),
        ];
        st.runs = vec![active, aborted, done];
    }
    app.set_project_tab(p.clone(), ProjectTab::Pipelines);
    app.screen = Screen::Project(p);
    check("project-pipelines-cleanup", &app);
}

#[test]
fn run_step_feed() {
    use protoagent_core::pipeline::{RunState, StepSpend, StepState};

    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let mut run = aborted_feature_wave();
    run.id = "9d23c8d8".into();
    run.state = RunState::Running;
    run.cursor = 0;
    run.branch = "pa/feature-wave-9d23c8d8".into();
    run.base = "5ac3fca".into();
    run.tree = "5bffd00".into();
    run.steps[0].state = StepState::Running {
        assignment: "fw-impl".into(),
        since: "2026-11-05T10:00:00Z".into(),
    };
    run.steps[0].spend = StepSpend {
        input: 1_800_000,
        output: 35_000,
        ..Default::default()
    };
    for s in &mut run.steps[1..] {
        s.state = StepState::Pending;
    }
    let id = run.id.clone();
    if let Some(st) = app.states.get_mut(&p) {
        st.assignments.push(protoagent_core::store::Assignment {
            id: "fw-impl".into(),
            agent: "claude".into(),
            headless: true,
            ..Default::default()
        });
        st.run_files.insert(
            id.clone(),
            data::RunFiles {
                task: "# Wave 4.1: Opt-in `StepCache` and `B6` no-progress pause".into(),
                handoff: String::new(),
                summary: String::new(),
                retro: String::new(),
                docs: vec![("task.md".into(), "/tmp/run/task.md".into())],
            },
        );
        st.runs = vec![run];
    }
    app.runs.tail = (
        "fw-impl".into(),
        vec![
            (r#"{"type":"stream_event","event":{"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"pipeline/next."}},"session_id":"db8f6f62-710c-4934-9a78-8e9db8aeba4d"}"#.into(), false),
            (r#"{"type":"stream_event","event":{"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"rs"}},"session_id":"db8f6f62-710c-4934-9a78-8e9db8aeba4d"}"#.into(), false),
            (r#"{"type":"stream_event","event":{"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"\"}}"},"session_id":"db8f6f62-710c-4934-9a78-8e9db8aeba4d"}"#.into(), false),
            (r#"{"type":"assistant","message":{"model":"claude-opus-5-6","id":"msg_011CiUdC7nAhDGdx1iKYVPX3","type":"message","role":"assistant","content":[{"type":"tool_use","id":"toolu_01UrFsciuKX9oNDWT7JuT6xB","name":"Read"}]}}"#.into(), false),
            (r#"{"type":"stream_event","event":{"type":"content_block_stop","index":3},"session_id":"db8f6f62-710c-4934-9a78-8e9db8aeba4d","parent_tool_use_id":null}"#.into(), false),
            (r#"{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null,"stop_details":null,"container":null}}}"#.into(), false),
            (r#"{"type":"stream_event","event":{"type":"message_stop"},"session_id":"db8f6f62-710c-4934-9a78-8e9db8aeba4d","parent_tool_use_id":null,"uuid":"7f5f180a"}"#.into(), false),
            (r#"{"type":"tool_progress","tool_use_id":"toolu_01UrFsciuKX9oNDWT7JuT6xB-heartbeat-0","tool_name":"Bash","parent_tool_use_id":"toolu_01UrFsciuKX9oNDWT7JuT6xB"}"#.into(), false),
        ],
    );
    let sk = p.session("fw-impl");
    let feed_pane = workspace::TermScreen::new(p.clone(), sk);
    {
        let mut s = feed_pane.shared.lock().unwrap();
        s.set_feed_view(true);
        s.feed
            .lock()
            .unwrap()
            .set_kind(protoagent_core::agent::AgentKind::Claude);
    }
    let stream = concat!(
        r#"{"type":"system","subtype":"init","model":"claude-opus-5-6","permissionMode":"acceptEdits"}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"r1","name":"Read","input":{"file_path":"crates/core/src/pipeline/next.rs"}}]}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"r1","type":"tool_result","content":"pub fn next_step(...)","is_error":false}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"g1","name":"Grep","input":{"pattern":"StepCache","path":"crates/core/src"}}]}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"g1","type":"tool_result","content":"crates/core/src/pipeline/cache.rs:14:pub struct StepCache","is_error":false}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Found the step transition loop in `crates/core/src/pipeline/next.rs`. Wiring opt-in `StepCache` lookup before spawning the step runner, and pausing with `B6` after two identical failures with no file diff."}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"e1","name":"Edit","input":{"file_path":"crates/core/src/pipeline/next.rs","old_string":"let outcome = run_step(step)?;","new_string":"let outcome = match cache.get(step) {\n    Some(hit) => hit,\n    None => run_step(step)?,\n};"}}]}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"e1","type":"tool_result","content":"Updated crates/core/src/pipeline/next.rs","is_error":false}]},"tool_use_result":{"structuredPatch":[{"oldStart":118,"newStart":118,"lines":[" fn execute(step: &Step) -> Result<Outcome> {","-    let outcome = run_step(step)?;","+    let outcome = match cache.get(step) {","+        Some(hit) => hit,","+        None => run_step(step)?,","+    };","     if no_progress.stalled(&outcome) {"]}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"cargo test -p protoagent-core pipeline::next"}}]}} "#,
        "\n",
    );
    protoagent_ui_lib::termw::feed_chunks(&feed_pane.shared, stream.as_bytes());
    app.runs.feed = Some(feed_pane);
    app.screen = Screen::Run(p, id);
    check("run-step-feed", &app);
}

fn setup_offline_gpu(
    app: &mut App,
    state: protoagent_core::client::nodes::NodeState,
) -> (ProjectKey, Vec<SessionKey>) {
    use protoagent_core::client::nodes::Node;
    let gpu = NodeId::new("gpu");
    let (lp, _) = busiest(app);
    let text = std::fs::read_to_string(fixture()).expect("fixture");
    let rec: Live = serde_json::from_str(&text).expect("fixture parses");
    let snap = (rec.snapshots.into_iter())
        .find(|s| s.path == lp.path)
        .expect("the busiest project has a snapshot");
    let st = data::state_from(&gpu, snap, false);
    let gp = st.key();
    let remote_sessions: Vec<SessionKey> = st
        .assignments
        .iter()
        .take(3)
        .map(|a| gp.session(&a.id))
        .collect();
    let card = data::HomeCard {
        node: gpu.clone(),
        path: st.path.clone(),
        name: st.info.name.clone(),
        total: st.assignments.len(),
        assignments: st.assignments.iter().take(4).cloned().collect(),
        ..Default::default()
    };
    app.states.insert(gp.clone(), st);
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "gpu".into(),
            host: "192.168.31.181".into(),
            socket: "/s".into(),
            label: "GPU box".into(),
            icon: "cpu".into(),
        },
        state,
        latency_ms: 0,
        machine: None,
        seen: (data::now_secs() - 840),
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    app.nodes.entry(gpu.clone()).or_default();
    let _ = app.handle_daemon(app::DaemonMsg::HomeLoaded(
        gpu,
        data::HomeData {
            cards: vec![card],
            daemon_ok: true,
            ..Default::default()
        },
    ));
    (gp, remote_sessions)
}

fn fill_feed_sample(t: &mut workspace::TermScreen) {
    {
        let mut s = t.shared.lock().unwrap();
        s.set_feed_view(true);
        s.feed
            .lock()
            .unwrap()
            .set_kind(protoagent_core::agent::AgentKind::Claude);
    }
    let stream = concat!(
        r#"{"type":"system","subtype":"init","model":"claude-opus-5-6","permissionMode":"acceptEdits"}"#,
        "\n",
        r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"Check failing test in crates/core/src/client/tunnel.rs"}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Ran the tunnel supervisor test suite against a stopped local socket. The supervisor looped through five exponential backoff attempts and then kept polling `ssh` every 60 seconds indefinitely.\n\nMoving `NodeState::Offline` onto `ctrl.wait_blocking()` stops all background SSH probes until you explicitly press **Connect**."}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"cargo test -p protoagent-core --test tunnel_shutdown"}}]}} "#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"b1","type":"tool_result","content":"test result: ok. 4 passed; 0 failed; finished in 0.42s","is_error":false}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"All shutdown tests are green. Waiting for your go-ahead before updating `docs/ui/FLEET-DESIGN.md`."}]}}"#,
        "\n",
    );
    protoagent_ui_lib::termw::feed_chunks(&t.shared, stream.as_bytes());
}

/// Crowded tab strip and rail with an offline local node (`192.168.31.181`).
#[test]
fn offline_tabs() {
    use protoagent_core::client::nodes::NodeState;
    let mut app = live(Screen::Home);
    let (lp, _) = busiest(&app);
    let local_sessions: Vec<SessionKey> = app.states[&lp]
        .assignments
        .iter()
        .take(3)
        .map(|a| lp.session(&a.id))
        .collect();
    let offline = NodeState::Offline {
        error: "ssh: connect to host 192.168.31.181 port 22: No route to host".into(),
        last_seen: (data::now_secs() - 840) as u64,
    };
    let (gp, remote_sessions) = setup_offline_gpu(&mut app, offline);
    // Keep both the local node header and the offline GPU node + dimmed project visible in the rail.
    app.rail.folded_nodes.insert(NodeId::local());
    if let Some(st) = app.states.get_mut(&lp) {
        if let Some(a) = st
            .assignments
            .iter_mut()
            .find(|a| lp.session(&a.id) == local_sessions[2])
        {
            a.headless = true;
        }
    }
    let open = |app: &mut App, p: &ProjectKey, s: &SessionKey| {
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: s.clone(),
        }));
    };
    open(&mut app, &gp, &remote_sessions[0]);
    open(&mut app, &lp, &local_sessions[0]);
    open(&mut app, &lp, &local_sessions[1]);
    open(&mut app, &gp, &remote_sessions[1]);
    open(&mut app, &gp, &remote_sessions[2]);
    open(&mut app, &lp, &local_sessions[2]);
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    if let Some(t) = app.ws.terms.get_mut(&local_sessions[2]) {
        fill_feed_sample(t);
    }
    app.layout.inspector_open = true;
    app.selected = Some((lp.clone(), local_sessions[2].clone()));
    app.screen = Screen::Terminal;
    check("offline-tabs", &app);
}

/// Active remote session whose node is offline (calm PaneHold card).
#[test]
fn offline_hold() {
    use protoagent_core::client::nodes::NodeState;
    let mut app = live(Screen::Home);
    let state = NodeState::Offline {
        error: "ssh: connect to host 192.168.31.181 port 22: No route to host".into(),
        last_seen: (data::now_secs() - 840) as u64,
    };
    let (gp, remote_sessions) = setup_offline_gpu(&mut app, state);
    let active = remote_sessions[0].clone();
    if let Some(st) = app.states.get_mut(&gp) {
        if let Some(a) = st
            .assignments
            .iter_mut()
            .find(|a| gp.session(&a.id) == active)
        {
            a.headless = true;
        }
    }
    let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
        project: gp.clone(),
        session: active.clone(),
    }));
    if let Some(t) = app.ws.terms.get_mut(&active) {
        t.conn = termworker::Conn::Connected;
        fill_feed_sample(t);
    }
    app.layout.inspector_open = true;
    app.selected = Some((gp, active));
    app.screen = Screen::Terminal;
    check("offline-hold", &app);
}

/// Offline remote node selected in the rail alongside its Node screen.
#[test]
fn node_offline() {
    use protoagent_core::client::nodes::NodeState;
    let mut app = live(Screen::Home);
    let state = NodeState::Offline {
        error: "ssh: connect to host 192.168.31.181 port 22: No route to host".into(),
        last_seen: (data::now_secs() - 840) as u64,
    };
    let _ = setup_offline_gpu(&mut app, state);
    app.rail.folded_nodes.insert(NodeId::local());
    app.screen = Screen::Node(NodeId::new("gpu"));
    check("node-offline", &app);
}
