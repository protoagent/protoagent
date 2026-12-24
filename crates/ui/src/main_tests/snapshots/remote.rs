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
    app.project_tab = ProjectTab::Roles;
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
    app.project_tab = ProjectTab::Pipelines;
    app.screen = Screen::Project(p.clone());
    check("project-pipelines", &app);

    // a pipeline that forks, with one of its parallel steps in the inspector
    let _ = app.handle(Msg::Run(RunMsg::Select("parallel-audit".into())));
    let _ = app.handle(Msg::Run(RunMsg::PickPreviewStep(p, Some(1))));
    // what is installed on this machine is not part of the picture
    app.runs.preview_issues.clear();
    check("project-pipelines-parallel", &app);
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
