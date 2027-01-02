use super::*;

#[test]
fn new_session_goes_after_the_current_one() {
    let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let abc = ids(&["a", "b", "c"]);
    assert_eq!(
        place_after(abc.clone(), "n", Some("b")),
        ids(&["a", "b", "n", "c"])
    );
    assert_eq!(
        place_after(abc.clone(), "n", None),
        ids(&["a", "b", "c", "n"])
    );
    // the current one is in another project: the end
    assert_eq!(
        place_after(abc.clone(), "n", Some("x")),
        ids(&["a", "b", "c", "n"])
    );
    // a refreshed card already lists the new one: no duplicate
    assert_eq!(
        place_after(ids(&["a", "n", "b"]), "n", Some("b")),
        ids(&["a", "b", "n"])
    );
}

#[test]
fn only_a_failed_session_skips_ensure() {
    use protoagent_protocol::{SessionInfo, Status};
    let s = |name: &str, status| SessionInfo {
        name: name.into(),
        status,
        ..Default::default()
    };
    let list = [s("f", Status::Failed), s("d", Status::Stopped)];
    assert!(has_failed(&list, "f"));
    assert!(!has_failed(&list, "d"));
    assert!(!has_failed(&list, "new"));
    // opening a pane leaves a stopped session as it is, starts only an unknown one
    assert!(is_listed(&list, "d") && is_listed(&list, "f"));
    assert!(!is_listed(&list, "new"));
}

#[test]
fn step_wraps_and_starts_at_the_ends() {
    let p = ProjectKey::local("/p");
    let l: Vec<_> = ["a", "b", "c"].map(|x| (p.clone(), p.session(x))).into();
    let at = |id: &str| Some(p.session(id));
    let id = |x: Option<&(ProjectKey, SessionKey)>| x.map(|x| x.1.id.clone());
    assert_eq!(id(step(&l, at("c").as_ref(), 1)).as_deref(), Some("a"));
    assert_eq!(id(step(&l, at("a").as_ref(), -1)).as_deref(), Some("c"));
    assert_eq!(id(step(&l, None, -1)).as_deref(), Some("c"));
    assert_eq!(id(step(&l, at("gone").as_ref(), 1)).as_deref(), Some("a"));
    assert!(step::<SessionKey>(&[], None, 1).is_none());
}

#[test]
fn adopt_names() {
    assert_eq!(
        adopt_name("opencode", "ses_1", " Check work ", false),
        "Check work"
    );
    assert_eq!(adopt_name("claude", "s", "Plan", true), "Plan · fork");
    assert_eq!(
        adopt_name("opencode", "ses_123456789", "  ", false),
        "opencode-ses_1234"
    );
    assert_eq!(adopt_name("a", "s", &"x".repeat(40), false).len(), 32);
}

/// A failed move shows its reason in the open dialog and gives the form back; a plan
/// does not overwrite a path the user already typed.
#[test]
fn move_dialog_takes_the_plan_and_the_failure() {
    let mut app = App::default();
    let (project, session) = (
        ProjectKey {
            node: NodeId::new("gpu"),
            path: "/p".into(),
        },
        SessionKey {
            node: NodeId::new("gpu"),
            id: "a".into(),
        },
    );
    app.modal = Some(modal::Kind::Move {
        project,
        session: session.clone(),
        name: "a".into(),
        to: NodeId::local(),
        targets: vec![(NodeId::local(), "here".into())],
        projects: Vec::new(),
        plan: None,
        step: Some((1, String::new())),
        error: None,
    });
    app.fields.name = "/typed".into();
    let plan = protoagent_protocol::MovePlan {
        agent_session_id: "sid".into(),
        remote: String::new(),
        branch: String::new(),
        dirty: false,
        bytes: 0,
        ..Default::default()
    };
    let _ = app.handle_sessions(SessionMsg::MovePlanned(
        session.clone(),
        Ok((plan, Some("/found".into()))),
    ));
    assert_eq!(app.fields.name, "/typed");
    let _ = app.handle_sessions(SessionMsg::Moved(session, Err("busy".into())));
    let Some(modal::Kind::Move {
        plan, step, error, ..
    }) = &app.modal
    else {
        panic!("the dialog stays open");
    };
    assert!(plan.is_some());
    assert_eq!((step, error.as_deref()), (&None, Some("busy")));
}

#[test]
fn restart_result_maps_to_resume_err() {
    let sk = ProjectKey::local("/p").session("s1");

    match restart_result(Err(anyhow::anyhow!("No space left on device")), sk.clone()) {
        Msg::Term(TermMsg::ResumeErr(got_sk, got_err)) => {
            assert_eq!(got_sk, sk);
            assert_eq!(got_err.as_deref(), Some("No space left on device"));
        }
        other => panic!("expected ResumeErr(Some(..)), got {other:?}"),
    }

    match restart_result(Ok(()), sk.clone()) {
        Msg::Term(TermMsg::ResumeErr(got_sk, got_err)) => {
            assert_eq!(got_sk, sk);
            assert_eq!(got_err, None);
        }
        other => panic!("expected ResumeErr(None), got {other:?}"),
    }
}
