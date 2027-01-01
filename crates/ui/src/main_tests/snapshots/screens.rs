use super::*;

#[test]
fn home_screen() {
    check("home", &live(Screen::Home));
}

/// The new-session dialog (Ctrl N): the project step, then the setup step of agy, whose
/// profile the fixture's machine lacks; codex is added the same way.
#[test]
fn new_session_dialog() {
    let mut app = live(Screen::Home);
    for st in app.states.values_mut() {
        for name in ["agy", "codex"] {
            st.profiles.push(data::ProfileInfo {
                name: name.into(),
                mem_max: None,
                detects: true,
                forks: false,
                pickable: true,
            });
        }
    }
    let _ = app.update(Msg::Fleet(crate::FleetMsg::NewOpen));
    check("new-session", &app);
    app.launch.agent = "agy".into();
    let _ = app.update(Msg::Fleet(crate::FleetMsg::NewSetup(true)));
    let _ = app.update(Msg::Fleet(crate::FleetMsg::Move(2)));
    check("new-session-setup", &app);
}

/// The new-session dialog with multiple fleet nodes, machine CPU/RAM telemetry, long project
/// paths, and the multi-row agy model picker.
#[test]
fn new_session_fleet() {
    use protoagent_core::agent::AgentKind;
    use protoagent_core::client::nodes::{Node, NodeState};
    use protoagent_protocol::{AgentCatalog, CatalogModel, Machine};
    let mut app = live(Screen::Home);
    let place = NodeId::new("place");
    let alf = NodeId::new("alf");
    let machine = |cpu: f32, used_pct: f64| Machine {
        cpu_pct: cpu,
        cores: 16,
        mem_used: (used_pct * 1_000_000_000.0) as u64,
        mem_total: 100_000_000_000,
        disk_used: 414_464_344_064,
        disk_total: 1_922_000_000_000,
        disk_path: "/home/mike/.protoagent".into(),
        load1: 0.4,
        uptime_s: 86_400,
        agents: 6,
    };
    app.fl.fleet.local_machine = Some(machine(7.0, 42.0));
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "place".into(),
            host: "Place".into(),
            socket: "/s".into(),
            ..Default::default()
        },
        state: NodeState::Connected,
        latency_ms: 12,
        machine: Some(machine(3.0, 57.0)),
        seen: 0,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "alf".into(),
            host: "Alf".into(),
            socket: "/s".into(),
            ..Default::default()
        },
        state: NodeState::Connected,
        latency_ms: 28,
        machine: Some(machine(11.0, 39.0)),
        seen: 0,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    let card = |node: &NodeId, name: &str, path: &str, general: bool| data::HomeCard {
        node: node.clone(),
        name: name.into(),
        path: path.into(),
        general,
        ..Default::default()
    };
    let place_node = app.nodes.entry(place.clone()).or_default();
    place_node.ok = true;
    place_node.home.cards = vec![
        card(&place, "General", "/home/mike", true),
        card(
            &place,
            "obs",
            "/home/mike/projects/mike/virtual-face",
            false,
        ),
        card(&place, "Cancore", "/home/mike/projects/cancore/meta", false),
        card(
            &place,
            "protoagent",
            "/home/mike/projects/mike/protoagent",
            false,
        ),
        card(&place, "xyro", "/home/mike/projects/xyro", false),
        card(
            &place,
            "streamdeck",
            "/home/mike/projects/mike/streamdeck",
            false,
        ),
    ];
    let alf_node = app.nodes.entry(alf.clone()).or_default();
    alf_node.ok = true;
    alf_node.home.cards = vec![
        card(&alf, "General", "/home/mike", true),
        card(&alf, "protoagent", "/home/mike/projects/protoagent", false),
        card(&alf, "Cancore", "/home/mike/projects/cancore/meta", false),
    ];
    let avail_profiles = ["claude", "agy", "opencode", "shell"];
    for st in app.states.values_mut() {
        for name in ["agy", "opencode"] {
            if !st.profiles.iter().any(|p| p.name == name) {
                st.profiles.push(data::ProfileInfo {
                    name: name.into(),
                    mem_max: None,
                    detects: true,
                    forks: false,
                    pickable: true,
                });
            }
        }
    }
    for n in [NodeId::local(), place.clone(), alf.clone()] {
        if !n.is_local() {
            let pk = ProjectKey {
                node: n.clone(),
                path: "/home/mike".into(),
            };
            app.states.entry(pk).or_default().profiles = avail_profiles
                .iter()
                .map(|name| data::ProfileInfo {
                    name: (*name).into(),
                    mem_max: None,
                    detects: true,
                    forks: false,
                    pickable: true,
                })
                .collect();
        }
        app.launch.catalogs.entry(n).or_default().insert(
            AgentKind::Agy,
            AgentCatalog {
                kind: AgentKind::Agy,
                models: [
                    ("neon", "Gemini Neon"),
                    ("carbon", "Gemini Carbon"),
                    ("helium", "Gemini Helium"),
                    ("hydrogen", "Gemini Hydrogen"),
                    ("orch-neon", "Orchestrator (Neon)"),
                    ("orch-carbon", "Orchestrator (Carbon)"),
                    ("opus-5.5", "Opus 5.5"),
                    ("sonnet-5.5", "Sonnet 5.5"),
                ]
                .into_iter()
                .map(|(id, label)| CatalogModel {
                    id: id.into(),
                    label: label.into(),
                    efforts: vec![],
                })
                .collect(),
                custom_agents: vec![],
            },
        );
    }
    app.launch.agent = "agy".into();
    let _ = app.update(Msg::Fleet(crate::FleetMsg::NewOpen));
    let _ = app.update(Msg::Fleet(crate::FleetMsg::NewPickNode(place)));
    check("new-session-fleet", &app);
}

/// The new-session dialog with live and offline fleet nodes for offline chip design variants.
#[test]
fn new_session_fleet_offline() {
    use protoagent_core::agent::AgentKind;
    use protoagent_core::client::nodes::{Node, NodeState};
    use protoagent_protocol::{AgentCatalog, CatalogModel, Machine};
    let mut app = live(Screen::Home);
    let place = NodeId::new("place");
    let gpu = NodeId::new("gpu-box");
    let alf = NodeId::new("alf");
    let machine = |cpu: f32, used_pct: f64| Machine {
        cpu_pct: cpu,
        cores: 16,
        mem_used: (used_pct * 1_000_000_000.0) as u64,
        mem_total: 100_000_000_000,
        disk_used: 414_464_344_064,
        disk_total: 1_922_000_000_000,
        disk_path: "/home/mike/.protoagent".into(),
        load1: 0.4,
        uptime_s: 86_400,
        agents: 6,
    };
    app.fl.fleet.local_machine = Some(machine(12.0, 66.0));
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "gpu-box".into(),
            host: "gpu-box".into(),
            socket: "/s".into(),
            ..Default::default()
        },
        state: NodeState::Offline {
            error: "ssh: connect to host 192.168.31.63 port 22: No route to host".into(),
            last_seen: 123,
        },
        latency_ms: 0,
        machine: None,
        seen: 123,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "place".into(),
            host: "Place".into(),
            socket: "/s".into(),
            ..Default::default()
        },
        state: NodeState::Connected,
        latency_ms: 12,
        machine: Some(machine(3.0, 57.0)),
        seen: 0,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "alf".into(),
            host: "Alf".into(),
            socket: "/s".into(),
            ..Default::default()
        },
        state: NodeState::Offline {
            error: "ssh: connect to host 192.168.31.181 port 22: No route to host".into(),
            last_seen: 123,
        },
        latency_ms: 0,
        machine: None,
        seen: 123,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    let card = |node: &NodeId, name: &str, path: &str, general: bool| data::HomeCard {
        node: node.clone(),
        name: name.into(),
        path: path.into(),
        general,
        ..Default::default()
    };
    let place_node = app.nodes.entry(place.clone()).or_default();
    place_node.ok = true;
    place_node.home.cards = vec![
        card(&place, "General", "/home/mike", true),
        card(&place, "Cancore", "/home/mike/projects/cancore/meta", false),
    ];
    for id in [&gpu, &alf] {
        let n = app.nodes.entry(id.clone()).or_default();
        n.ok = false;
        n.home.cards = vec![card(id, "General", "/home/mike", true)];
    }
    for st in app.states.values_mut() {
        for name in ["agy", "opencode"] {
            if !st.profiles.iter().any(|p| p.name == name) {
                st.profiles.push(data::ProfileInfo {
                    name: name.into(),
                    mem_max: None,
                    detects: true,
                    forks: false,
                    pickable: true,
                });
            }
        }
    }
    app.launch
        .catalogs
        .entry(NodeId::local())
        .or_default()
        .insert(
            AgentKind::Agy,
            AgentCatalog {
                kind: AgentKind::Agy,
                models: [
                    ("neon", "Gemini Neon"),
                    ("carbon", "Gemini Carbon"),
                    ("helium", "Gemini Helium"),
                    ("hydrogen", "Gemini Hydrogen"),
                    ("orch-neon", "Orchestrator (Neon)"),
                    ("orch-carbon", "Orchestrator (Carbon)"),
                    ("opus-5.5", "Opus 5.5"),
                    ("sonnet-5.5", "Sonnet 5.5"),
                ]
                .into_iter()
                .map(|(id, label)| CatalogModel {
                    id: id.into(),
                    label: label.into(),
                    efforts: vec![],
                })
                .collect(),
                custom_agents: vec![],
            },
        );
    app.launch.agent = "agy".into();
    let _ = app.update(Msg::Fleet(crate::FleetMsg::NewOpen));
    let _ = app.update(Msg::Fleet(crate::FleetMsg::NewPickNode(NodeId::local())));
    check("new-session-fleet-offline", &app);
}

/// The halt popover while sessions run.
#[test]
fn halt_menu() {
    let mut app = live(Screen::Home);
    app.halt_menu = true;
    check("halt-menu", &app);
}

/// All work halted: the project screen of the busiest session, everything stopped.
#[test]
fn halted() {
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    app.selected = Some((p.clone(), s));
    app.screen = Screen::Project(p);
    if let Some(h) = &mut app.local_node().home.health {
        h.halted = true;
    }
    let mut list = app.local().sessions.to_vec();
    for i in &mut list {
        i.status = protoagent_protocol::Status::Stopped;
    }
    let _ = app.handle_daemon(app::DaemonMsg::Sessions(NodeId::local(), Some(list)));
    check("halted", &app);
    app.halt_menu = true;
    check("halted-menu", &app);
    app.halt_menu = false;
    app.screen = Screen::Node(NodeId::local());
    check("halted-node", &app);
}

/// Remove… confirmed over Today, with the rail hiding projects without sessions.
#[test]
fn home_forget() {
    let mut app = live(Screen::Home);
    app.prefs.hide_empty = true;
    let c = (app.rail_cards().into_iter())
        .find(|c| !c.general)
        .expect("the fixture has a project");
    app.modal = Some(modal::Kind::Forget {
        project: c.key(),
        name: c.name.clone(),
    });
    check("home-forget", &app);
}

#[test]
fn project_screen() {
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    app.selected = Some((p.clone(), s));
    app.screen = Screen::Project(p);
    check("project", &app);
}

/// History: a closed session and found conversations, idle ones with Delete…,
/// a live one without it. The real tab reads local files, so its rows are set here.
#[test]
fn project_history() {
    use protoagent_core::detect::AgentSession;
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let st = app.states.get_mut(&p).expect("busiest project has a state");
    let mut a = st.assignments[0].clone();
    a.closed = true;
    st.closed = vec![a];
    let conv = |id: &str, title: &str, ago: i64, live: bool| AgentSession {
        id: id.into(),
        title: title.into(),
        updated: data::NOW.with(|n| n.get()).unwrap_or(0) - ago,
        turns: 0,
        busy: live,
        live_in: live.then(|| "Warp".into()),
    };
    st.history = vec![
        (
            "claude".into(),
            conv("c1", "Fix the pipeline graph", 120, true),
        ),
        (
            "claude".into(),
            conv("c2", "Rail tags review", 86_400, false),
        ),
        ("claude".into(), conv("c3", "", 3 * 86_400, false)),
    ];
    app.set_project_tab(p.clone(), ProjectTab::Sessions);
    app.screen = Screen::Project(p);
    check("project-history", &app);
}

/// A 32 px PNG site icon: an opaque `rgb` disc on transparency.
fn icon_png(rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(32, 32, |x, y| {
        let (dx, dy) = (x as i32 - 16, y as i32 - 16);
        match dx * dx + dy * dy < 14 * 14 {
            true => image::Rgba([rgb[0], rgb[1], rgb[2], 255]),
            false => image::Rgba([0, 0, 0, 0]),
        }
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .expect("PNG encodes");
    out.into_inner()
}

/// Site icons without the network: a dark silhouette for `dark` hosts (a light tile), a
/// bright one for the rest of the hosts in `hosts`.
fn fake_favicons(app: &mut App, hosts: &[&str], dark: &[&str]) {
    for h in hosts {
        let rgb = if dark.contains(h) {
            [20, 20, 24]
        } else {
            [90, 160, 240]
        };
        let _ = app.handle_favicon(h.to_string(), app::favicon::decode(&icon_png(rgb)));
    }
}

/// Link and file artifacts: the session with the most of them, each kind's filter.
#[test]
fn inspector_links_files() {
    let mut app = live(Screen::Home);
    let n = |st: &ProjectState, id: &str| {
        (st.artifacts_of(id))
            .filter(|x| x.kind == "link" || x.kind == "file")
            .count()
    };
    let (p, id) = (app.states.values())
        .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
        .max_by_key(|(st, a)| (n(st, &a.id), a.id.clone()))
        .map(|(st, a)| (st.key(), a.id.clone()))
        .expect("the fixture has a session");
    app.selected = Some((p.clone(), SessionKey::local(id)));
    app.screen = Screen::Project(p);
    app.insp.art_filter = Some("file".into());
    check("inspector-files", &app);
    // links: the session with the most different sites
    let hosts = |st: &ProjectState, id: &str| {
        let mut h: Vec<&str> = (st.artifacts_of(id))
            .filter(|x| x.kind == "link")
            .filter_map(|x| app::favicon_host(&x.url))
            .collect();
        h.sort();
        h.dedup();
        h.len()
    };
    let (p, id) = (app.states.values())
        .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
        .max_by_key(|(st, a)| (hosts(st, &a.id), a.id.clone()))
        .map(|(st, a)| (st.key(), a.id.clone()))
        .expect("the fixture has a session");
    // a dark icon, a bright one, and a host without an icon (its initial)
    fake_favicons(&mut app, &["upd.dev", "aident.ai"], &["upd.dev"]);
    app.selected = Some((p.clone(), SessionKey::local(id)));
    app.screen = Screen::Project(p);
    app.insp.art_filter = Some("link".into());
    check("inspector-links", &app);
}

/// Linear issue links as rows with state and counters: the session with the most of them,
/// its Links filter.
#[test]
fn inspector_linear() {
    let mut app = live(Screen::Home);
    let linear = |st: &ProjectState, id: &str| {
        (st.artifacts_of(id))
            .filter(|x| protoagent_core::linear::issue_id(&x.url).is_some())
            .count()
    };
    let (p, id) = (app.states.values())
        .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
        .max_by_key(|(st, a)| (linear(st, &a.id), a.id.clone()))
        .map(|(st, a)| (st.key(), a.id.clone()))
        .expect("the fixture has a session");
    fake_favicons(&mut app, &["github.com"], &["github.com"]);
    app.selected = Some((p.clone(), SessionKey::local(id)));
    app.insp.art_filter = Some("link".into());
    app.screen = Screen::Project(p);
    check("inspector-linear", &app);
}

/// The inspector's Activity tab on a real transcript (`tests/fixtures/transcript.jsonl`).
#[test]
fn inspector_activity() {
    // turn times are local: render them in UTC on every machine
    std::env::set_var("TZ", "UTC");
    extern "C" {
        fn tzset();
    }
    // SAFETY: POSIX tzset takes no arguments and only re-reads TZ; no other snapshot test
    // formats a local time.
    unsafe { tzset() };
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    let text = std::fs::read_to_string(fixture().with_file_name("transcript.jsonl"))
        .expect("tests/fixtures/transcript.jsonl exists");
    let mut feed = protoagent_core::activity::read(&text);
    // the subagents' transcripts sit beside it, as Claude keeps them
    let path = fixture().with_file_name("transcript.jsonl");
    feed.subagents = protoagent_core::activity::subagents(&path);
    app.activity
        .insert(s.clone(), ActivityFeed::Turns(Box::new(feed)));
    app.selected = Some((p.clone(), s));
    app.insp.tab = InspectorTab::Activity;
    app.screen = Screen::Project(p);
    check("inspector-activity", &app);
}

/// A session summary takes the inspector header's place (text a small model wrote for one of
/// the owner's sessions).
#[test]
fn inspector_summary() {
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    let text = "Сессия про перенос сессии между нодами: бэкенд и UI-пробы готовы, открыты два \
                    PR. Не проверено на настоящей удалённой ноде, только в тестах с двумя \
                    локальными демонами.";
    let summary = protoagent_core::summary::Summary {
        text: text.into(),
        ..Default::default()
    };
    let st = app
        .states
        .get_mut(&p)
        .expect("the busiest project is loaded");
    st.summaries.insert(s.id.clone(), summary);
    app.selected = Some((p.clone(), s));
    app.screen = Screen::Project(p);
    check("inspector-summary", &app);
}

/// Colour tags on neighbouring rail rows, the selected one among them: rows must stay
/// apart and the selection must read on a tinted row.
/// The rail's second line: an idle-between-turns session with running subagents reads
/// running and shows them; a hot one shows its load.
#[test]
fn rail_details() {
    let mut app = live(Screen::Home);
    let live = &mut app
        .nodes
        .get_mut(&NodeId::local())
        .expect("local node")
        .live;
    let busy = (std::sync::Arc::make_mut(&mut live.daemon_status).iter_mut())
        .find(|i| i.idle && i.status == protoagent_protocol::Status::Running)
        .expect("an idle live session in the fixture");
    busy.subagents_active = 3;
    busy.subagents_total = 340;
    busy.rss_kb = 2_500_000;
    let id = busy
        .assignment_id
        .clone()
        .expect("the busy session has an assignment");
    check("rail-details", &app);
    // a selected two-line row: the frame spans the whole row, not just the name line
    let p = (app.rail_cards().into_iter())
        .find(|c| c.assignments.iter().any(|a| a.id == id))
        .map(|c| c.key())
        .expect("the busy session's rail card");
    app.selected = Some((p, SessionKey::local(id)));
    check("rail-details-select", &app);
}

#[test]
fn rail_agents() {
    let mut app = live(Screen::Home);
    // the fixture is all Claude: give every rail row a mix of agents
    let agents = ["claude", "agy", "codex", "opencode", "shell"];
    let cards = app.nodes.values_mut().flat_map(|n| &mut n.home.cards);
    let rows = cards.flat_map(|c| c.assignments.iter_mut());
    for (i, a) in rows.enumerate() {
        a.agent = agents[i % agents.len()].into();
    }
    check("rail-agents", &app);
}

#[test]
fn rail_tags() {
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let ids: Vec<String> = (app.states[&p].assignments.iter())
        .map(|a| a.id.clone())
        .collect();
    // rail order may differ from the snapshot's: tag the first four, select the second
    for (id, tag) in ids.iter().zip([0u8, 0, 1, 1]) {
        app.rail
            .tab_colors
            .insert(SessionKey::local(id.clone()), tag);
    }
    app.selected = Some((p.clone(), SessionKey::local(ids[1].clone())));
    app.screen = Screen::Project(p.clone());
    check("rail-tags", &app);
    // an untagged selected row sits on the project card
    app.selected = Some((p.clone(), SessionKey::local(ids[4].clone())));
    check("rail-select", &app);
    // a hovered project header shows its pin and add buttons
    app.rail.drag.proj_hover = Some(p);
    check("rail-hover", &app);
}

/// Two nodes with the recorded projects each: the rail overflows, so the scrollbar shows
/// beside the project cards, and node headers sit above them.
#[test]
fn rail_fleet() {
    use protoagent_core::client::nodes::{Node, NodeState};
    let mut app = live(Screen::Home);
    let gpu = NodeId::new("gpu");
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "gpu".into(),
            host: "192.168.31.63".into(),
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
    let mut cards = app.nodes[&NodeId::local()].home.cards.clone();
    for c in &mut cards {
        c.node = gpu.clone();
    }
    app.nodes.entry(gpu).or_default().home.cards = cards;
    check("rail-fleet", &app);
}

/// The halt popover with two nodes: a line per node, "gpu" halted, this one running.
#[test]
fn halt_menu_fleet() {
    use protoagent_core::client::nodes::{Node, NodeState};
    let mut app = live(Screen::Home);
    let gpu = NodeId::new("gpu");
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "gpu".into(),
            host: "192.168.31.63".into(),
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
    let l = &app.nodes[&NodeId::local()];
    let (mut health, mut cards) = (l.home.health.clone(), l.home.cards.clone());
    if let Some(h) = &mut health {
        h.halted = true;
    }
    for c in &mut cards {
        // a halted daemon runs nothing
        (c.node, c.running) = (gpu.clone(), 0);
    }
    let n = app.nodes.entry(gpu).or_default();
    (n.ok, n.home.health, n.home.cards) = (true, health, cards);
    app.halt_menu = true;
    check("halt-menu-fleet", &app);
}

#[test]
fn prs_screen() {
    let mut app = live(Screen::Home);
    let node = NodeId::local();
    let (st, a) = (app.states.values())
        .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
        .find(|(_, a)| app.own_pr(&node, a).is_some())
        .expect("the fixture has a session with its own PR");
    let (p, s) = (st.key(), SessionKey::local(a.id.clone()));
    app.selected = Some((p.clone(), s.clone()));
    app.screen = Screen::Prs(p, s);
    check("prs", &app);
}

#[test]
fn pr_menu() {
    let mut app = live(Screen::Home);
    let node = NodeId::local();
    let (st, a) = (app.states.values())
        .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
        .find(|(_, a)| app.own_pr(&node, a).is_some())
        .expect("the fixture has a session with its own PR");
    let (p, s) = (st.key(), SessionKey::local(a.id.clone()));
    app.selected = Some((p.clone(), s.clone()));
    app.screen = Screen::Prs(p, s.clone());
    let first_url = app
        .pr_rows(&s)
        .first()
        .expect("the session has at least one PR")
        .1
        .url
        .clone();
    app.prs.menu = Some((app::PrMenuAt::Prs, first_url));
    check("pr-menu", &app);
}

#[test]
fn pr_viewer_overview() {
    use crate::app::{PrTabState, PrViewerMsg};
    use crate::PrKey;
    use protoagent_core::github::{PrCheckRun, PrComment, PrOverview, PrReview, State};

    let mut app = live(Screen::Home);
    let url = "https://github.com/Cancore-io/frontend/pull/1405".to_string();
    let key = PrKey::from_url(NodeId::local(), &url).expect("valid PR url");
    let tab_key = SessionKey::pr(&key);
    app.ws.open(&ProjectKey::local(""), &tab_key, None);
    app.screen = Screen::Terminal;
    app.pr_viewer.open.insert(
        key.clone(),
        PrTabState::new(key.clone(), url.clone(), None, String::new()),
    );

    let body = "\
Linear: https://linear.app/cancore/issue/BUG-1972

## Summary

- Ticket: `BUG-1972`
- Why: mainnet swap fb2299ba (EVM-EVM, Base): taker locked 10.5525 USDT with the right hashlock but receiver `0x9c711c25...e19a` instead of maker `0x617b...884c` (= `swap.sender`). The counter receiver came from `order.initiator.ethAddress`, which goes stale once the maker re-links a wallet.

## What

- EVM-EVM: `assertEvmCounterLockable` takes the counter receiver from `swap.sender` — the address the backend pays the counter claim to (`counter-claim-runner.ts:235`).
- Safety net kept on the chosen receiver: not an EVM address -> refused before the wallet popup.

## Quality Gates Checklist (`CONTRIBUTING.md`)

- [x] Comments: why-only in English (CAN-2777) — no \"what the code does\" comments
- [x] File size (LOC): `npm run loc:check` passed
- [x] Type safety (no any): `npm run any:check` passed
- [ ] Local stand verification: ~ waived: n/a — logic proven by unit tests
";

    let ov = PrOverview {
        id: "PR_1405".into(),
        number: 1405,
        url,
        title: "fix(wallet): bound external-party setup steps so a stalled call ends cleanly".into(),
        body: body.into(),
        state: State::Open,
        is_draft: false,
        mergeable: "MERGEABLE".into(),
        review_decision: "CHANGES_REQUESTED".into(),
        author: "mikeshukshin".into(),
        head_ref: "agent/BUG-1970-setup-deadline".into(),
        base_ref: "dev".into(),
        head_oid: "abc1234".into(),
        base_oid: "def5678".into(),
        additions: 50,
        deletions: 8,
        changed_files: 3,
        created_at: "2026-12-18T12:00:00Z".into(),
        updated_at: "2026-12-18T14:00:00Z".into(),
        merged_at: String::new(),
        merge_method: Some("MERGE".into()),
        labels: Vec::new(),
        reviews: vec![
            PrReview {
                id: "rv1".into(),
                author: "mikeshukshin".into(),
                state: "COMMENTED".into(),
                body: String::new(),
                submitted_at: "2026-12-18T13:00:00Z".into(),
            },
            PrReview {
                id: "rv2".into(),
                author: "neketok".into(),
                state: "CHANGES_REQUESTED".into(),
                body: "Please also guard `forceTokenRefresh` timeout errors so they surface a clear retryable message.".into(),
                submitted_at: "2026-12-18T13:20:00Z".into(),
            },
            PrReview {
                id: "rv3".into(),
                author: "htempestwork".into(),
                state: "CHANGES_REQUESTED".into(),
                body: "Looks good overall, one small thing: `withDeadline` should clear its timer on resolve to avoid keeping Jest handles open.".into(),
                submitted_at: "2026-12-18T13:45:00Z".into(),
            },
        ],
        requested_reviewers: Vec::new(),
        comments: vec![PrComment {
            id: "c1".into(),
            author: "linear".into(),
            body: "Linked issue https://linear.app/cancore/issue/BUG-1970 — customer reported infinite spinner after signing.".into(),
            created_at: "2026-12-18T12:15:00Z".into(),
        }],
        threads: Vec::new(),
        files: Vec::new(),
        commits: Vec::new(),
        checks: (0..31)
            .map(|i| PrCheckRun {
                name: format!("check-{i}"),
                workflow: "ci".into(),
                status: "COMPLETED".into(),
                conclusion: "SUCCESS".into(),
                ..Default::default()
            })
            .collect(),
    };

    let _ = app.update(Msg::PrViewer(PrViewerMsg::OverviewLoaded(
        key.clone(),
        Box::new(Ok(ov)),
    )));
    check("pr-viewer-overview", &app);

    let _ = app.update(Msg::PrViewer(PrViewerMsg::SetTab(
        key,
        crate::app::PrViewerTab::Status,
    )));
    check("pr-viewer-status", &app);
}

#[test]
fn settings_screens() {
    for (name, page) in [
        ("settings-general", SettingsPage::General),
        ("settings-appearance", SettingsPage::Appearance),
        ("settings-terminal", SettingsPage::Terminal),
        ("settings-editor", SettingsPage::Editor),
        ("settings-shortcuts", SettingsPage::Shortcuts),
        ("settings-about", SettingsPage::About),
    ] {
        let mut app = live(Screen::Home);
        let _ = app.handle(Msg::Modal(ModalMsg::OpenSettings));
        let _ = app.handle(Msg::Modal(ModalMsg::SettingsGo(page)));
        check(name, &app);
    }
}

#[test]
fn node_screen() {
    let mut app = live(Screen::Node(NodeId::local()));
    app.fl.fleet.local_machine = Some(protoagent_protocol::Machine {
        cpu_pct: 4.0,
        cores: 32,
        mem_used: 4_939_212_390,
        mem_total: 96_314_642_432,
        disk_used: 414_464_344_064,
        disk_total: 1_922_000_000_000,
        disk_path: "/home/mike/.protoagent".into(),
        load1: 0.1,
        uptime_s: 86_400,
        agents: 14,
    });
    for card in &mut app.local_node().home.cards {
        match card.name.as_str() {
            "Cancore" => {
                card.has_config = true;
                card.has_tokens = true;
            }
            "protoagent" => {
                card.has_config = true;
            }
            _ => {}
        }
    }
    check("node", &app);
}

/// This machine with a name and an icon: its node screen, then its Name and icon dialog.
#[test]
fn local_look() {
    let mut app = live(Screen::Node(NodeId::local()));
    app.fl.fleet.local = protoagent_core::client::nodes::Look {
        label: "Workstation".into(),
        icon: "monitor".into(),
    };
    check("node-local-look", &app);
    let _ = app.handle(Msg::Fleet(crate::FleetMsg::LookOpen(NodeId::local())));
    check("node-local-look-dialog", &app);
}

#[test]
fn queue_overlay() {
    let mut app = live(Screen::Home);
    app.queue.overlay = Overlay::Queue;
    check("queue", &app);
}

#[test]
fn palette_overlay() {
    let mut app = live(Screen::Home);
    let items = app.palette_items();
    app.palette.open(&items);
    check("palette", &app);
}

/// Project Config tab (Variant B): expanded multi-file skill bundle, collapsed script skill,
/// hooks, and write-only Linear integration.
#[test]
fn project_config() {
    use protoagent_core::project_config::*;
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let skill_entry = format!("{}/.claude/skills/rust-engineer/SKILL.md", p.path);
    let cfg = ProjectConfig {
        instructions: vec![InstructionEntry {
            name: "CLAUDE.md".into(),
            path: format!("{}/CLAUDE.md", p.path),
            rel_path: "CLAUDE.md".into(),
            scope: ConfigScope::Project,
            client: "claude".into(),
            lines: 72,
            size: 5212,
            summary: "Project rules and engineering lessons".into(),
        }],
        skills: vec![
            SkillEntry {
                name: "rust-engineer".into(),
                kind: SkillKind::Skill,
                scope: ConfigScope::Project,
                client: "claude".into(),
                dir_path: format!("{}/.claude/skills/rust-engineer", p.path),
                entry_path: skill_entry.clone(),
                rel_path: ".claude/skills/rust-engineer/SKILL.md".into(),
                description: "Idiomatic Rust, ownership, error handling, clippy discipline".into(),
                allowed_tools: vec![],
                files: vec![
                    SkillFile {
                        rel_path: "SKILL.md".into(),
                        abs_path: skill_entry.clone(),
                        size: 6187,
                        kind: SkillFileKind::Entry,
                    },
                    SkillFile {
                        rel_path: "references/async.md".into(),
                        abs_path: format!(
                            "{}/.claude/skills/rust-engineer/references/async.md",
                            p.path
                        ),
                        size: 3120,
                        kind: SkillFileKind::Reference,
                    },
                    SkillFile {
                        rel_path: "references/ownership.md".into(),
                        abs_path: format!(
                            "{}/.claude/skills/rust-engineer/references/ownership.md",
                            p.path
                        ),
                        size: 3480,
                        kind: SkillFileKind::Reference,
                    },
                ],
                used_by: vec![],
            },
            SkillEntry {
                name: "design".into(),
                kind: SkillKind::Skill,
                scope: ConfigScope::Project,
                client: "claude".into(),
                dir_path: format!("{}/.claude/skills/design", p.path),
                entry_path: format!("{}/.claude/skills/design/SKILL.md", p.path),
                rel_path: ".claude/skills/design/SKILL.md".into(),
                description: "Snapshot fixture, variants side by side, owner pick, baselines"
                    .into(),
                allowed_tools: vec![],
                files: vec![
                    SkillFile {
                        rel_path: "SKILL.md".into(),
                        abs_path: format!("{}/.claude/skills/design/SKILL.md", p.path),
                        size: 5309,
                        kind: SkillFileKind::Entry,
                    },
                    SkillFile {
                        rel_path: "scripts/sheet.py".into(),
                        abs_path: format!("{}/.claude/skills/design/scripts/sheet.py", p.path),
                        size: 2450,
                        kind: SkillFileKind::Script,
                    },
                ],
                used_by: vec!["Designer".into()],
            },
        ],
        hooks: vec![HookEntry {
            id: ".protoagent/hooks/reflect.json#Stop:1".into(),
            event: "Stop".into(),
            matcher: String::new(),
            command: "python3 \"$CLAUDE_PROJECT_DIR/.protoagent/hooks/reflect.py\"".into(),
            source_path: format!("{}/.protoagent/hooks/reflect.json", p.path),
            rel_path: ".protoagent/hooks/reflect.json".into(),
            script_path: Some(format!("{}/.protoagent/hooks/reflect.py", p.path)),
            scope: ConfigScope::Project,
            client: "protoagent".into(),
            used_by: vec!["Issue Loop".into()],
        }],
        client_configs: vec![ClientConfigEntry {
            name: ".mcp.json".into(),
            kind: ClientConfigKind::Mcp,
            path: format!("{}/.mcp.json", p.path),
            rel_path: ".mcp.json".into(),
            scope: ConfigScope::Project,
            client: "claude".into(),
            summary: "2 MCP: github, linear".into(),
            servers: vec!["github".into(), "linear".into()],
        }],
        integrations: vec![IntegrationStatus {
            id: "linear".into(),
            name: "Linear".into(),
            description: "Issue status cards and links in the session inspector".into(),
            configured: true,
            keys: vec![SecretKeyStatus {
                key: "LINEAR_API_KEY".into(),
                label: "API key".into(),
                configured: true,
                required: true,
            }],
            builtin: true,
        }],
        ..Default::default()
    };
    if let Some(st) = app.states.get_mut(&p) {
        st.config = cfg;
    }
    app.launch.agent = "claude".into();
    app.config_of_mut(&p).expanded_skills.insert(skill_entry);
    let _ = app.handle(Msg::Config(app::ConfigMsg::Open(p)));
    check("project-config", &app);
}

/// Node `Agents` tab (Variant C2 — client-first sidebar + segmented filter + expanded bundle).
#[test]
fn node_agents() {
    use protoagent_core::project_config::*;
    let mut app = live(Screen::Node(NodeId::local()));
    let home = "/home/mike";
    let skill_entry = format!("{home}/.claude/skills/rust-engineer/SKILL.md");
    let cfg = NodeAgentConfig {
        home: home.into(),
        clients: vec![
            InstalledClient {
                id: "claude".into(),
                label: "Claude Code".into(),
                short_label: "Claude Code".into(),
                installed: true,
                binary_path: Some(format!("{home}/.local/bin/claude")),
                version: Some("2.1.311".into()),
                config_path: Some(format!("{home}/.claude/settings.json")),
                config_rel_path: "~/.claude/settings.json".into(),
                config_exists: true,
                instruction_count: 2,
                skill_count: 3,
                hook_count: 2,
                settings_count: 2,
            },
            InstalledClient {
                id: "agy".into(),
                label: "Antigravity CLI".into(),
                short_label: "Antigravity".into(),
                installed: true,
                binary_path: Some(format!("{home}/.local/bin/agy")),
                version: Some("0.14.2".into()),
                config_path: Some(format!("{home}/.gemini/antigravity-cli/settings.json")),
                config_rel_path: "~/.gemini/antigravity-cli/settings.json".into(),
                config_exists: true,
                instruction_count: 1,
                skill_count: 1,
                hook_count: 0,
                settings_count: 1,
            },
            InstalledClient {
                id: "codex".into(),
                label: "OpenAI Codex CLI".into(),
                short_label: "Codex".into(),
                installed: true,
                binary_path: Some("/usr/local/bin/codex".into()),
                version: Some("0.1.25".into()),
                config_path: Some(format!("{home}/.codex/config.toml")),
                config_rel_path: "~/.codex/config.toml".into(),
                config_exists: true,
                instruction_count: 1,
                skill_count: 0,
                hook_count: 1,
                settings_count: 1,
            },
            InstalledClient {
                id: "opencode".into(),
                label: "OpenCode TUI".into(),
                short_label: "OpenCode".into(),
                installed: false,
                binary_path: None,
                version: None,
                config_path: None,
                config_rel_path: "~/.config/opencode/opencode.json".into(),
                config_exists: false,
                instruction_count: 0,
                skill_count: 0,
                hook_count: 0,
                settings_count: 0,
            },
            InstalledClient {
                id: "shell".into(),
                label: "Login shell".into(),
                short_label: "Shell".into(),
                installed: true,
                binary_path: Some("/bin/bash".into()),
                version: Some("bash 5.2".into()),
                config_path: Some("/bin/bash".into()),
                config_rel_path: "$SHELL".into(),
                config_exists: true,
                instruction_count: 0,
                skill_count: 0,
                hook_count: 0,
                settings_count: 0,
            },
        ],
        instructions: vec![
            InstructionEntry {
                name: "CLAUDE.md".into(),
                path: format!("{home}/.claude/CLAUDE.md"),
                rel_path: "~/.claude/CLAUDE.md".into(),
                scope: ConfigScope::User,
                client: "claude".into(),
                lines: 72,
                size: 5212,
                summary: "Global coding conventions, safety rules, and communication preferences"
                    .into(),
            },
            InstructionEntry {
                name: "rust.md".into(),
                path: format!("{home}/.claude/rules/rust.md"),
                rel_path: "~/.claude/rules/rust.md".into(),
                scope: ConfigScope::User,
                client: "claude".into(),
                lines: 38,
                size: 2450,
                summary: "Always run clippy with -D warnings; avoid unnecessary clones".into(),
            },
        ],
        skills: vec![
            SkillEntry {
                name: "rust-engineer".into(),
                kind: SkillKind::Skill,
                scope: ConfigScope::User,
                client: "claude".into(),
                dir_path: format!("{home}/.claude/skills/rust-engineer"),
                entry_path: skill_entry.clone(),
                rel_path: "~/.claude/skills/rust-engineer/SKILL.md".into(),
                description: "Idiomatic Rust, ownership, error handling, and clippy discipline"
                    .into(),
                allowed_tools: vec![],
                files: vec![
                    SkillFile {
                        rel_path: "SKILL.md".into(),
                        abs_path: skill_entry.clone(),
                        size: 6187,
                        kind: SkillFileKind::Entry,
                    },
                    SkillFile {
                        rel_path: "scripts/check.py".into(),
                        abs_path: format!("{home}/.claude/skills/rust-engineer/scripts/check.py"),
                        size: 2450,
                        kind: SkillFileKind::Script,
                    },
                    SkillFile {
                        rel_path: "references/ownership.md".into(),
                        abs_path: format!(
                            "{home}/.claude/skills/rust-engineer/references/ownership.md"
                        ),
                        size: 3480,
                        kind: SkillFileKind::Reference,
                    },
                ],
                used_by: vec![],
            },
            SkillEntry {
                name: "review".into(),
                kind: SkillKind::Command,
                scope: ConfigScope::User,
                client: "claude".into(),
                dir_path: format!("{home}/.claude/commands"),
                entry_path: format!("{home}/.claude/commands/review.md"),
                rel_path: "~/.claude/commands/review.md".into(),
                description: "Structured code review against repo boundaries and tests".into(),
                allowed_tools: vec![],
                files: vec![SkillFile {
                    rel_path: "review.md".into(),
                    abs_path: format!("{home}/.claude/commands/review.md"),
                    size: 1840,
                    kind: SkillFileKind::Entry,
                }],
                used_by: vec![],
            },
            SkillEntry {
                name: "planner".into(),
                kind: SkillKind::Agent,
                scope: ConfigScope::User,
                client: "claude".into(),
                dir_path: format!("{home}/.claude/agents"),
                entry_path: format!("{home}/.claude/agents/planner.md"),
                rel_path: "~/.claude/agents/planner.md".into(),
                description: "Read-only architecture explorer and plan drafter".into(),
                allowed_tools: vec![],
                files: vec![SkillFile {
                    rel_path: "planner.md".into(),
                    abs_path: format!("{home}/.claude/agents/planner.md"),
                    size: 2110,
                    kind: SkillFileKind::Entry,
                }],
                used_by: vec![],
            },
        ],
        hooks: vec![
            HookEntry {
                id: "~/.claude/settings.json#Stop:1".into(),
                event: "Stop".into(),
                matcher: String::new(),
                command: "python3 ~/.claude/hooks/notify.py".into(),
                source_path: format!("{home}/.claude/settings.json"),
                rel_path: "~/.claude/settings.json".into(),
                script_path: None,
                scope: ConfigScope::User,
                client: "claude".into(),
                used_by: vec![],
            },
            HookEntry {
                id: "~/.claude/settings.json#Notification:1".into(),
                event: "Notification".into(),
                matcher: String::new(),
                command: "protoagent hook".into(),
                source_path: format!("{home}/.claude/settings.json"),
                rel_path: "~/.claude/settings.json".into(),
                script_path: None,
                scope: ConfigScope::User,
                client: "claude".into(),
                used_by: vec![],
            },
        ],
        client_configs: vec![
            ClientConfigEntry {
                name: "settings.json".into(),
                kind: ClientConfigKind::Settings,
                path: format!("{home}/.claude/settings.json"),
                rel_path: "~/.claude/settings.json".into(),
                scope: ConfigScope::User,
                client: "claude".into(),
                summary: "Permissions, model defaults, and user hooks".into(),
                servers: vec![],
            },
            ClientConfigEntry {
                name: ".claude.json".into(),
                kind: ClientConfigKind::Mcp,
                path: format!("{home}/.claude.json"),
                rel_path: "~/.claude.json".into(),
                scope: ConfigScope::User,
                client: "claude".into(),
                summary: "2 user MCP servers (env secrets hidden)".into(),
                servers: vec!["github".into(), "linear".into()],
            },
        ],
    };
    app.fl.node_tab = crate::NodeTab::Agents;
    app.fl.node_client = "claude".into();
    app.fl.node_configs.insert(
        NodeId::local(),
        crate::app::NodeConfigStatus::Loaded(Box::new(cfg)),
    );
    app.config_of_mut(&ProjectKey::local(""))
        .expanded_skills
        .insert(skill_entry);
    check("node-agents", &app);
}

/// Project Roles tab with R2 category-tinted entity pills and broken-ref warnings.
#[test]
fn project_roles_entity_refs() {
    use protoagent_core::project_config::*;
    use protoagent_core::roles::Role;
    use std::collections::BTreeMap;

    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let roles = vec![
        Role {
            id: "aee721b4".into(),
            name: "Issue Loop".into(),
            agent: "claude".into(),
            prompt: "/loop 15m /issue-loop".into(),
            args: vec![
                "--model".into(),
                "opus".into(),
                "--effort".into(),
                "medium".into(),
                "--settings".into(),
                ".protoagent/hooks/reflect.json".into(),
            ],
            worktree: true,
            star: true,
            ..Default::default()
        },
        Role {
            id: "d7f0b92a".into(),
            name: "Designer".into(),
            agent: "claude".into(),
            prompt: "/design".into(),
            args: vec![
                "--model".into(),
                "opus".into(),
                "--effort".into(),
                "high".into(),
            ],
            ..Default::default()
        },
        Role {
            id: "bad00001".into(),
            name: "Release Check".into(),
            agent: "agy".into(),
            prompt: "/release-check".into(),
            args: vec!["--settings".into(), ".protoagent/hooks/missing.json".into()],
            ..Default::default()
        },
    ];
    let mut role_refs = BTreeMap::new();
    role_refs.insert(
        "aee721b4".into(),
        vec![
            EntityRef {
                kind: EntityRefKind::Skill,
                label: "/issue-loop".into(),
                target_path: Some(format!("{}/.claude/skills/issue-loop/SKILL.md", p.path)),
                broken: false,
            },
            EntityRef {
                kind: EntityRefKind::Hook,
                label: "hook: reflect.json".into(),
                target_path: Some(format!("{}/.protoagent/hooks/reflect.json", p.path)),
                broken: false,
            },
            EntityRef {
                kind: EntityRefKind::Model,
                label: "opus".into(),
                target_path: None,
                broken: false,
            },
            EntityRef {
                kind: EntityRefKind::Effort,
                label: "medium".into(),
                target_path: None,
                broken: false,
            },
            EntityRef {
                kind: EntityRefKind::Worktree,
                label: "worktree".into(),
                target_path: None,
                broken: false,
            },
        ],
    );
    role_refs.insert(
        "d7f0b92a".into(),
        vec![
            EntityRef {
                kind: EntityRefKind::Skill,
                label: "/design".into(),
                target_path: Some(format!("{}/.claude/skills/design/SKILL.md", p.path)),
                broken: false,
            },
            EntityRef {
                kind: EntityRefKind::Model,
                label: "opus".into(),
                target_path: None,
                broken: false,
            },
            EntityRef {
                kind: EntityRefKind::Effort,
                label: "high".into(),
                target_path: None,
                broken: false,
            },
        ],
    );
    role_refs.insert(
        "bad00001".into(),
        vec![
            EntityRef {
                kind: EntityRefKind::Broken,
                label: "/release-check · missing".into(),
                target_path: None,
                broken: true,
            },
            EntityRef {
                kind: EntityRefKind::Broken,
                label: "hook: missing.json · missing".into(),
                target_path: None,
                broken: true,
            },
        ],
    );
    if let Some(st) = app.states.get_mut(&p) {
        st.roles = roles;
        st.config.role_refs = role_refs;
    }
    app.set_project_tab(p.clone(), ProjectTab::Roles);
    app.screen = Screen::Project(p);
    check("project-roles-entity-refs", &app);
}

/// Pipeline step sessions alongside normal sessions in the rail (reproduces flat-list clutter).
#[test]
fn rail_pipelines() {
    use protoagent_core::pipeline::Run;
    use protoagent_core::store::Assignment;

    let mut app = live(Screen::Home);
    let mut run: Run = serde_json::from_str(include_str!(
        "../../../../core/tests/fixtures/pipeline/run-step-gate.json"
    ))
    .expect("run-step-gate fixture parses");
    run.id = "ddce93d4".into();
    run.branch = "feature-wave-ddce".into();

    let p = app.nodes[&NodeId::local()].home.cards[0].key();
    let step_rows = [
        ("a-plan", "claude", "plan", "review-pipeline-studio-reject"),
        ("a-gate", "shell", "approve-plan", "feature-wave-ddce: gate"),
        ("a-code", "claude", "code", "Protoagent run ddce93d4"),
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
    check("rail-pipelines", &app);
    let _ = app.handle(Msg::Session(SessionMsg::ToggleRun(p, "ddce93d4".into())));
    check("rail-pipelines-expanded", &app);
}

#[test]
fn rail_loop_interval() {
    let mut app = live(Screen::Home);
    let p = app
        .rail_cards()
        .into_iter()
        .find(|c| c.assignments.len() >= 6)
        .or_else(|| {
            app.rail_cards()
                .into_iter()
                .max_by_key(|c| c.assignments.len())
        })
        .expect("a rail card with assignments")
        .key();
    let ordered_ids: Vec<String> = app
        .flat_sessions()
        .into_iter()
        .filter(|(pk, _)| *pk == p)
        .map(|(_, sk)| sk.id)
        .take(6)
        .collect();
    assert!(
        ordered_ids.len() >= 6,
        "need at least 6 sessions in the card"
    );

    let specs: [(&str, &str, bool, Option<u64>); 6] = [
        ("Schedule 10m PRF-all", "agy", true, Some(600)),
        ("PR review loop", "claude", true, Some(900)),
        (
            "Nightly regression & docs sync check",
            "claude",
            true,
            Some(10_800),
        ),
        ("Daily digest", "agy", true, Some(86_400)),
        ("Custom cron task", "claude", true, None),
        ("Regular session", "claude", false, None),
    ];

    let local = NodeId::local();
    let node = app.nodes.get_mut(&local).expect("local node");
    let card = node
        .home
        .cards
        .iter_mut()
        .find(|c| c.key() == p)
        .expect("rail card");
    let infos = std::sync::Arc::make_mut(&mut node.live.daemon_status);

    for (idx, (id, (title, agent, loop_active, loop_interval_secs))) in
        ordered_ids.iter().zip(specs).enumerate()
    {
        if let Some(a) = card.assignments.iter_mut().find(|a| a.id == *id) {
            a.name = title.into();
            a.title = title.into();
            a.agent = agent.into();
            a.role.clear();
        }
        if let Some(st) = app.states.get_mut(&p) {
            if let Some(a) = st.assignments.iter_mut().find(|a| a.id == *id) {
                a.name = title.into();
                a.title = title.into();
                a.agent = agent.into();
                a.role.clear();
            }
        }
        if let Some(info) = infos
            .iter_mut()
            .find(|i| i.assignment_id.as_deref() == Some(id.as_str()))
        {
            info.loop_active = loop_active;
            info.loop_interval_secs = loop_interval_secs;
            info.status = protoagent_protocol::Status::Running;
            info.idle = true;
            info.waiting_since.clear();
            info.waiting_msg.clear();
        } else {
            infos.push(protoagent_protocol::SessionInfo {
                id: format!("loop-{idx}"),
                name: id.clone(),
                assignment_id: Some(id.clone()),
                status: protoagent_protocol::Status::Running,
                idle: true,
                loop_active,
                loop_interval_secs,
                ..serde_json::from_str(r#"{"id":"","name":"","cmd":"","workdir":"","status":"running","exit_code":0,"pid":0,"started_at":""}"#).expect("minimal SessionInfo")
            });
        }
    }

    app.selected = Some((p.clone(), SessionKey::local(ordered_ids[0].clone())));
    app.rail
        .tab_colors
        .insert(SessionKey::local(ordered_ids[1].clone()), 3);

    check("rail-loop-interval", &app);
}
