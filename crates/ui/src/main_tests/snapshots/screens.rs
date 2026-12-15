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
    app.project_tab = ProjectTab::History;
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
        app.rail.tab_colors.insert(id.clone(), tag);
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
fn settings_screens() {
    check(
        "settings-general",
        &live(Screen::Settings(SettingsPage::General)),
    );
    check(
        "settings-shortcuts",
        &live(Screen::Settings(SettingsPage::Shortcuts)),
    );
    check(
        "settings-about",
        &live(Screen::Settings(SettingsPage::About)),
    );
}

#[test]
fn node_screen() {
    check("node", &live(Screen::Node(NodeId::local())));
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
