use super::*;

fn card(node: &NodeId, path: &str, name: &str) -> data::HomeCard {
    data::HomeCard {
        node: node.clone(),
        path: path.into(),
        name: name.into(),
        ..Default::default()
    }
}

#[test]
fn add_host_drops_a_pasted_ssh_prefix() {
    let mut app = App::default();
    app.fl.dialog = Some(Dialog::Add(AddNode::default()));
    let _ = app.handle_fleet(FleetMsg::AddHost(" ssh  mike@10.0.0.1 ".into()));
    let Some(Dialog::Add(a)) = &app.fl.dialog else {
        panic!("dialog closed");
    };
    assert_eq!(a.host, "mike@10.0.0.1");
}

/// A node with no tunnel in this window reads as unreachable: its rows stay, inactive,
/// and ↑↓ skips them.
#[test]
fn new_session_rows_keep_down_nodes_but_skip_them() {
    let mut app = App::default();
    let gpu = NodeId::new("gpu");
    app.fl.fleet.nodes.push(Remote {
        node: Node {
            id: "gpu".into(),
            host: "mike@gpu".into(),
            socket: "/s".into(),
            ..Default::default()
        },
        state: NodeState::offline("gone"),
        latency_ms: 0,
        machine: None,
        seen: 0,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    app.local_node().ok = true;
    app.local_node().home.cards = vec![card(&NodeId::local(), "/a", "alpha")];
    app.nodes.entry(gpu.clone()).or_default().home.cards = vec![card(&gpu, "/r", "ranker")];
    let rows = app.new_session_rows("");
    let got: Vec<_> = rows.iter().map(|w| (w.name.as_str(), w.live)).collect();
    assert_eq!(got, [("alpha", true), ("ranker", false)]);
    assert_eq!(app.new_session_rows("gpu").len(), 1, "matches the node");
    app.fl.dialog = Some(Dialog::NewSession {
        filter: String::new(),
        sel: 0,
        setup: None,
    });
    let _ = app.handle_fleet(FleetMsg::Move(1));
    assert!(matches!(
        app.fl.dialog,
        Some(Dialog::NewSession { sel: 0, .. })
    ));
    // Enter on a dead row starts nothing and keeps the dialog
    app.fl.dialog = Some(Dialog::NewSession {
        filter: String::new(),
        sel: 1,
        setup: None,
    });
    let _ = app.handle_fleet(FleetMsg::NewStart);
    assert!(app.fl.dialog.is_some());
}

/// Tab opens the setup step, ↓ and → change the focused setting, Esc goes back, then closes.
#[test]
fn new_session_setup_keys() {
    let mut app = App::default();
    app.local_node().ok = true;
    app.local_node().home.cards = vec![card(&NodeId::local(), "/a", "alpha")];
    app.launch.agent = "claude".into();
    app.launch.opts.effort = String::new();
    app.fl.dialog = Some(Dialog::NewSession {
        filter: String::new(),
        sel: 0,
        setup: None,
    });
    let _ = app.handle_fleet(FleetMsg::NewSetup(true));
    let titles: Vec<_> = app.setup_rows().iter().map(|r| r.title).collect();
    assert_eq!(titles, ["Agent", "Model", "Effort", "Permissions", "View"]);
    let _ = app.handle_fleet(FleetMsg::Move(2));
    assert!(matches!(
        app.fl.dialog,
        Some(Dialog::NewSession { setup: Some(2), .. })
    ));
    let task = app.handle_fleet(FleetMsg::NewCycle(1));
    assert_eq!(task.units(), 1, "sends the next effort");
    let rows = app.setup_rows();
    let Msg::View(ViewMsg::SetLaunch(o)) = &rows[2].opts[1].1 else {
        panic!("effort options set the launch settings");
    };
    assert_eq!(o.effort, "low");
    // a narrower agent picked with the mouse: the arrows act on its last row, the agent
    let profile = |name: &str| data::ProfileInfo {
        name: name.into(),
        mem_max: None,
        detects: true,
        forks: false,
        pickable: true,
    };
    app.states
        .entry(ProjectKey::local("/a"))
        .or_default()
        .profiles = vec![profile("claude"), profile("opencode")];
    app.launch.agent = "opencode".into();
    assert_eq!(app.setup_rows().len(), 1);
    assert_eq!(app.handle_fleet(FleetMsg::NewCycle(-1)).units(), 1);
    app.launch.agent = "claude".into();
    // a leading agent name picks the agent; the rest searches projects
    let _ = app.handle_fleet(FleetMsg::NewFilter("opencode al".into()));
    assert_eq!(app.launch.agent, "opencode");
    assert_eq!(app.new_session_rows("opencode al").len(), 1);
    assert_eq!(app.new_session_rows("opencode zz").len(), 0);
    let _ = app.handle_fleet(FleetMsg::NewFilter("alp".into()));
    assert_eq!(
        app.launch.agent, "opencode",
        "a project query keeps the agent"
    );
    app.launch.agent = "claude".into();
    let _ = app.handle_fleet(FleetMsg::NewSetup(false));
    assert!(matches!(
        app.fl.dialog,
        Some(Dialog::NewSession { setup: None, .. })
    ));
    let _ = app.handle_fleet(FleetMsg::NewSetup(false));
    assert!(app.fl.dialog.is_none());
}

#[test]
fn restored_toast_only_for_a_node() {
    let mut app = App::default();
    let _ = app.handle_fleet(FleetMsg::Restored(SessionKey::local("a"), 0));
    assert!(app.fl.toast.is_none());
    let s = SessionKey {
        node: NodeId::new("gpu"),
        id: "a".into(),
    };
    let _ = app.handle_fleet(FleetMsg::Restored(s, 3 * 1024 * 1024 / 2));
    assert_eq!(
        app.fl.toast.as_ref().map(|t| t.0.as_str()),
        Some("Back on gpu · screen restored, 1.5 MB of output skipped")
    );
}
