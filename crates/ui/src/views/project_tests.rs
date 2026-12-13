use super::*;

#[test]
fn launch_tags_follow_the_settings() {
    let mut o = persist::LaunchOpts {
        perm: persist::Perm::Ask,
        ..Default::default()
    };
    assert!(launch_tags(&o, "claude").is_empty());
    o.perm = persist::Perm::Bypass;
    o.worktree = true;
    o.model = "opus".into();
    o.prompt = "  hi ".into();
    o.mem_max = "4G".into();
    o.extra_args = "--x".into();
    assert_eq!(
        launch_tags(&o, "claude"),
        vec![
            ("opus".into(), false),
            ("⚠ bypass".into(), true),
            ("worktree".into(), false),
            ("RAM 4G".into(), false),
            ("first message".into(), false),
            ("+args".into(), false)
        ]
    );
    assert_eq!(
        launch_tags(&o, "opencode"),
        vec![
            ("worktree".into(), false),
            ("RAM 4G".into(), false),
            ("+args".into(), false)
        ]
    );
    o.perm = persist::Perm::AcceptEdits;
    assert!(launch_tags(&o, "claude").contains(&("accept edits".into(), false)));
}

fn run_fixture(name: &str) -> Run {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../core/tests/fixtures/pipeline/"
    );
    let text = std::fs::read_to_string(format!("{dir}{name}")).expect("fixture");
    serde_json::from_str(&text).expect("run fixture")
}

fn step(id: &str, run: &str) -> Assignment {
    Assignment {
        id: id.into(),
        run: run.into(),
        ..Default::default()
    }
}

#[test]
fn runs_group_their_sessions() {
    let mut a = run_fixture("run-running.json");
    a.id = "ra".into();
    let mut b = run_fixture("run-paused.json");
    b.id = "rb".into();
    let mut gate = run_fixture("run-step-gate.json");
    gate.id = "rg".into();
    gate.state = RunState::Running;
    let runs = [gate, a, b];
    let list = [
        step("s1", ""),
        step("a-lint", "ra"),
        step("a-test", "ra"),
        step("s2", ""),
        step("x", "rb"),
        step("lost", "gone"),
    ];
    let got: Vec<String> = items(&runs, &list)
        .iter()
        .map(|i| match i {
            Item::Session(a) => a.id.clone(),
            Item::Run(r, s) => format!("{}>{}", r.id, s.map_or("", |a| a.id.as_str())),
        })
        .collect();
    // the gate run has no session: it leads; `ra` stands where its first step was, with
    // the live step nested; a session of an unknown run stays
    assert_eq!(got, ["rg>", "s1", "ra>a-test", "s2", "rb>", "lost"]);
    assert!(items(&[], &list[..1]).len() == 1);
}

#[test]
fn strip_from_fixture() {
    let mut r = run_fixture("run-running.json");
    let s = strip_steps(&r, 0);
    let labels: Vec<&str> = s.iter().map(|x| x.2.as_str()).collect();
    assert_eq!(
        labels,
        ["plan", "approve-plan", "code", "lint", "test", "pr", "ci"]
    );
    assert_eq!(s[0].0, Some(SessionState::Done));
    assert_eq!(s[4], (Some(SessionState::Running), true, "test".into()));
    assert_eq!(s[5], (None, false, "pr".into()));
    r.steps[4].attempt = 1;
    assert_eq!(strip_steps(&r, 0)[4].2, "test 2");
    r.steps[4].attempt = 0;
    r.cursor = 2;
    r.steps[2].state = r.steps[4].state.clone();
    r.steps[2].attempt = 1;
    assert_eq!(strip_steps(&r, 0)[2].2, "code 2/3");
    assert_eq!(run_state(pv::run_view(&r, 0).state), SessionState::Running);
    let mut p = ProjectState::default();
    assert_eq!(run_title(&p, &r), "pa/add-json-flag");
    p.run_files.insert(
        r.id.clone(),
        data::RunFiles {
            task: "Add --json".into(),
            handoff: String::new(),
        },
    );
    assert_eq!(run_title(&p, &r), "Add --json", "the task leads");
}

#[test]
fn last_run_wording() {
    assert_eq!(role_last_run(""), "never run");
    assert_eq!(
        role_last_run(&protoagent_protocol::now_rfc3339()),
        "ran now"
    );
}

#[test]
fn live_session_of_a_role() {
    let a = Assignment {
        id: "s1".into(),
        role: "r1".into(),
        ..Default::default()
    };
    let mut p = ProjectState {
        assignments: vec![a],
        ..Default::default()
    };
    assert!(p.live_of("r1").is_none(), "no daemon session");
    p.daemon_status = vec![protoagent_protocol::SessionInfo {
        name: "s1".into(),
        status: protoagent_protocol::Status::Running,
        ..Default::default()
    }]
    .into();
    assert_eq!(p.live_of("r1").map(|a| a.id.as_str()), Some("s1"));
    assert!(p.live_of("other").is_none());
}

#[test]
fn state_action_by_state() {
    let p = ProjectState {
        path: "/p".into(),
        ..Default::default()
    };
    let a = Assignment {
        id: "s1".into(),
        ..Default::default()
    };
    assert!(matches!(
        action(SessionState::Error, p.key(), p.key().session(&a.id), None),
        Msg::Session(SessionMsg::Restart { .. })
    ));
    assert!(matches!(
        action(SessionState::Waiting, p.key(), p.key().session(&a.id), None),
        Msg::Queue(QueueMsg::Peek(s)) if s == SessionKey::local("s1")
    ));
    assert!(matches!(
        action(SessionState::Ready, p.key(), p.key().session(&a.id), None),
        Msg::Session(SessionMsg::OpenTerminal { .. })
    ));
}
