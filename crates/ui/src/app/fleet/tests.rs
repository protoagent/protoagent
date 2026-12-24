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

#[test]
fn node_agents_tabs_client_selection_and_status_transitions() {
    use protoagent_core::project_config::{InstalledClient, NodeAgentConfig};

    let mut app = App::default();
    let local = NodeId::local();

    let _ = app.handle_fleet(FleetMsg::OpenTab(local.clone(), crate::NodeTab::Agents));
    assert_eq!(app.screen, Screen::Node(local.clone()));
    assert_eq!(app.fl.node_tab, crate::NodeTab::Agents);
    assert!(matches!(
        app.fl.node_configs.get(&local),
        Some(NodeConfigStatus::Loading)
    ));

    let cfg = NodeAgentConfig {
        home: "/home/mike".into(),
        clients: vec![
            InstalledClient {
                id: "claude".into(),
                label: "Claude Code".into(),
                short_label: "Claude Code".into(),
                installed: true,
                binary_path: Some("/usr/local/bin/claude".into()),
                version: Some("2.1.311".into()),
                config_path: Some("/home/mike/.claude/settings.json".into()),
                config_rel_path: "~/.claude/settings.json".into(),
                config_exists: true,
                instruction_count: 1,
                skill_count: 2,
                hook_count: 1,
                settings_count: 1,
            },
            InstalledClient {
                id: "codex".into(),
                label: "OpenAI Codex CLI".into(),
                short_label: "Codex".into(),
                installed: true,
                binary_path: Some("/usr/local/bin/codex".into()),
                version: Some("0.1.25".into()),
                config_path: None,
                config_rel_path: "~/.codex/config.toml".into(),
                config_exists: false,
                instruction_count: 0,
                skill_count: 0,
                hook_count: 0,
                settings_count: 0,
            },
        ],
        ..Default::default()
    };

    let _ = app.handle_fleet(FleetMsg::NodeConfigLoaded(local.clone(), Ok(Some(cfg))));
    assert_eq!(app.fl.node_client, "claude");
    assert!(!app.fl.node_config_busy.contains(&local));
    assert!(matches!(
        app.fl.node_configs.get(&local),
        Some(NodeConfigStatus::Loaded(_))
    ));

    let _ = app.handle_fleet(FleetMsg::SelectAgentFilter(NodeClientFilter::Hooks));
    assert_eq!(app.fl.node_filter, NodeClientFilter::Hooks);

    // Switching client resets the section filter to All so the new client shows all its configs.
    let _ = app.handle_fleet(FleetMsg::SelectAgentClient("codex".into()));
    assert_eq!(app.fl.node_client, "codex");
    assert_eq!(app.fl.node_filter, NodeClientFilter::All);

    let remote = NodeId::new("gpu");
    let _ = app.handle_fleet(FleetMsg::NodeConfigLoaded(remote.clone(), Ok(None)));
    assert!(matches!(
        app.fl.node_configs.get(&remote),
        Some(NodeConfigStatus::OldDaemon)
    ));

    let err_node = NodeId::new("broken");
    let _ = app.handle_fleet(FleetMsg::NodeConfigLoaded(
        err_node.clone(),
        Err("connection refused".into()),
    ));
    assert!(matches!(
        app.fl.node_configs.get(&err_node),
        Some(NodeConfigStatus::Error(msg)) if msg == "connection refused"
    ));
}

#[test]
fn new_session_node_agents_partitions_availability() {
    let profile = |name: &str| data::ProfileInfo {
        name: name.into(),
        mem_max: None,
        detects: true,
        forks: false,
        pickable: true,
    };
    let mut app = App::default();
    let p = ProjectKey::local("/a");
    app.states.entry(p).or_default().profiles = vec![profile("claude"), profile("codex")];
    app.launch.agent = "claude".into();

    let (avail, unavail) = app.new_session_node_agents(&NodeId::local());
    assert_eq!(avail, vec!["claude", "codex"]);
    assert_eq!(unavail, vec!["agy", "opencode", "shell"]);
}

#[test]
fn new_session_omni_filter_parses_tokens() {
    let profile = |name: &str| data::ProfileInfo {
        name: name.into(),
        mem_max: None,
        detects: true,
        forks: false,
        pickable: true,
    };
    let mut app = App::default();
    let p = ProjectKey::local("/alpha");
    app.nodes.entry(NodeId::local()).or_default().home.cards =
        vec![card(&NodeId::local(), "/alpha", "alpha")];
    app.states.entry(p).or_default().profiles = vec![profile("claude"), profile("agy")];
    app.launch.agent = "claude".into();
    app.launch.opts.worktree = false;
    app.fl.dialog = Some(Dialog::NewSession {
        filter: String::new(),
        sel: 0,
        setup: None,
    });

    // Omni-query strips launch tokens so project matching still finds `alpha`.
    let parsed = app.parse_new_query("claude opus high wt alpha");
    assert_eq!(parsed.agent.as_deref(), Some("claude"));
    assert_eq!(parsed.model.as_deref(), Some("opus"));
    assert_eq!(parsed.effort.as_deref(), Some("high"));
    assert!(parsed.worktree);
    assert_eq!(parsed.terms, vec!["alpha"]);
    assert_eq!(app.new_session_rows("claude opus high wt alpha").len(), 1);
    assert_eq!(app.new_session_rows("claude opus zz").len(), 0);

    // `NewFilter` applies agent immediately and emits `SetLaunch` for model/effort/worktree.
    let task = app.handle_fleet(FleetMsg::NewFilter("agy wt".into()));
    assert_eq!(app.launch.agent, "agy");
    assert_eq!(task.units(), 1);

    let task = app.handle_fleet(FleetMsg::NewFilter("claude opus high".into()));
    assert_eq!(app.launch.agent, "claude");
    assert_eq!(task.units(), 1);
}

#[test]
fn new_session_node_agents_excludes_uninstalled_current_agent() {
    let profile = |name: &str| data::ProfileInfo {
        name: name.into(),
        mem_max: None,
        detects: true,
        forks: false,
        pickable: true,
    };
    let mut app = App::default();
    let p = ProjectKey::local("/a");
    app.states.entry(p).or_default().profiles = vec![profile("claude")];
    app.launch.agent = "agy".into();

    let (avail, unavail) = app.new_session_node_agents(&NodeId::local());
    assert_eq!(avail, vec!["claude"]);
    assert!(unavail.contains(&"agy".to_string()));
}

#[test]
fn new_session_node_agents_respects_installed_clients() {
    use protoagent_core::project_config::{InstalledClient, NodeAgentConfig};
    let profile = |name: &str| data::ProfileInfo {
        name: name.into(),
        mem_max: None,
        detects: true,
        forks: false,
        pickable: true,
    };
    let client = |id: &str, installed: bool| InstalledClient {
        id: id.into(),
        label: id.into(),
        short_label: id.into(),
        installed,
        binary_path: None,
        version: None,
        config_path: None,
        config_rel_path: String::new(),
        config_exists: false,
        instruction_count: 0,
        skill_count: 0,
        hook_count: 0,
        settings_count: 0,
    };
    let mut app = App::default();
    let local = NodeId::local();
    let p = ProjectKey::local("/a");
    app.states.entry(p).or_default().profiles = vec![
        profile("claude"),
        profile("codex"),
        profile("opencode"),
        profile("shell"),
    ];
    app.launch.agent = "claude".into();
    app.fl.node_configs.insert(
        local.clone(),
        NodeConfigStatus::Loaded(Box::new(NodeAgentConfig {
            clients: vec![
                client("claude", true),
                client("codex", false),
                client("opencode", false),
            ],
            ..Default::default()
        })),
    );

    let (avail, unavail) = app.new_session_node_agents(&local);
    assert_eq!(avail, vec!["claude", "shell"]);
    assert_eq!(unavail, vec!["agy", "codex", "opencode"]);
}

#[test]
fn new_session_filter_picks_first_live_row() {
    use protoagent_core::client::nodes::{Node, NodeState};
    let mut app = App::default();
    let local = NodeId::local();
    let remote = NodeId::new("live");
    app.local_node().ok = false;
    app.fl.fleet.nodes.push(Remote {
        node: Node {
            id: "live".into(),
            host: "live".into(),
            socket: "/s".into(),
            ..Default::default()
        },
        state: NodeState::Connected,
        latency_ms: 0,
        machine: None,
        seen: 0,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    app.nodes.entry(local.clone()).or_default().home.cards = vec![card(&local, "/d", "alpha-dead")];
    app.nodes.entry(remote.clone()).or_default().home.cards =
        vec![card(&remote, "/l", "alpha-live")];
    app.fl.dialog = Some(Dialog::NewSession {
        filter: String::new(),
        sel: 0,
        setup: None,
    });

    let _ = app.handle_fleet(FleetMsg::NewFilter("alpha".into()));
    let rows = app.new_session_rows("alpha");
    assert!(!rows[0].live);
    assert!(rows[1].live);
    assert!(matches!(
        app.fl.dialog,
        Some(Dialog::NewSession { sel: 1, .. })
    ));
}

#[test]
fn new_session_toggle_worktree_and_cycle_model() {
    let mut app = App::default();
    app.launch.agent = "claude".into();
    app.launch.opts.worktree = false;
    app.launch.opts.model.clear();

    let wt_task = app.handle_fleet(FleetMsg::NewToggleWorktree);
    assert_eq!(wt_task.units(), 1);
    let model_task = app.handle_fleet(FleetMsg::NewCycleModel);
    assert_eq!(model_task.units(), 1);
}
