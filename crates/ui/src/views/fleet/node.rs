//! The node screen: gauges, the session table and the node menu.

use super::*;
use iced::widget::column;

pub(super) fn bytes(b: u64) -> String {
    let gb = b as f64 / 1024.0 / 1024.0 / 1024.0;
    if gb >= 1000.0 {
        format!("{:.2} TB", gb / 1024.0)
    } else if gb >= 100.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

pub(super) fn pct(a: u64, b: u64) -> f32 {
    if b == 0 {
        0.0
    } else {
        a as f32 * 100.0 / b as f32
    }
}

pub(super) fn uptime(s: u64) -> String {
    match s {
        s if s >= 86400 => format!("{}d", s / 86400),
        s if s >= 3600 => format!("{}h", s / 3600),
        s => format!("{}m", s / 60),
    }
}

/// Four gauges, shown only when the node reports them (decision 5).
pub(super) fn gauges<'a>(m: &Machine) -> El<'a> {
    let cores = m.cores.max(1);
    row![
        gauge(
            "CPU",
            format!("{:.0}%", m.cpu_pct),
            m.cpu_pct,
            format!("{cores} cores")
        ),
        gauge(
            "Memory",
            format!("{:.0}%", pct(m.mem_used, m.mem_total)),
            pct(m.mem_used, m.mem_total),
            format!("{} of {}", bytes(m.mem_used), bytes(m.mem_total))
        ),
        gauge(
            "Disk",
            format!("{:.0}%", pct(m.disk_used, m.disk_total)),
            pct(m.disk_used, m.disk_total),
            format!(
                "{} of {} · {}",
                bytes(m.disk_used),
                bytes(m.disk_total),
                m.disk_path
            )
        ),
        gauge(
            "Load",
            format!("{:.1}", m.load1),
            m.load1 * 100.0 / cores as f32,
            format!("1 min · {cores} cores")
        ),
    ]
    .spacing(SP5)
    .padding(SP4)
    .into()
}

/// Whether the node's daemon lets sessions start at all: "Sessions allowed" or "blocked".
pub(in super::super) fn sessions_chip<'a>(halted: bool) -> El<'a> {
    boxed(
        row![
            match halted {
                true => components::state_mark(data::SessionState::Stopped),
                false => components::mark(components::MarkKind::Ok),
            },
            t(
                if halted {
                    "Sessions blocked"
                } else {
                    "Sessions allowed"
                },
                T_META,
                FG_2
            ),
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center),
        RAISED,
        LINE,
        R_M,
    )
    .padding([SP_S, SP2])
    .into()
}

/// The node's sessions: (project key, assignment, its live info).
pub(super) fn node_sessions<'a>(app: &'a App, id: &NodeId) -> Vec<(&'a HomeCard, &'a Assignment)> {
    app.rail_cards()
        .into_iter()
        .filter(|c| c.node == *id)
        .flat_map(|c| c.assignments.iter().map(move |a| (c, a)))
        .collect()
}

pub(in super::super) fn node_screen<'a>(app: &'a App, id: &'a NodeId) -> El<'a> {
    let lk = look(app, id);
    let remote = app.fl.fleet.get(id);
    let node = app.node(id);
    let host = app.node_host(id);
    let version = if id.is_local() {
        // snapshots pin the screen: the version changes on every commit and release
        let v = if cfg!(test) {
            "0.0.0"
        } else {
            protoagent_protocol::VERSION
        };
        Some(v.to_string())
    } else {
        crate::daemon::tunnel(id)
            .and_then(|t| t.info())
            .map(|i| i.version)
    };
    let mut sub = app.node_target(id);
    if let Some(v) = &version {
        sub += &format!(" · protoagent {v}");
    }
    let retry = Msg::Fleet(FleetMsg::Retry(id.clone()));
    let menu = app.fl.menu.then(|| node_menu(app, id));
    let more = crate::w::popover(
        components::icon_btn_s(
            components::ICON_MORE,
            Kind::Quiet,
            Msg::Fleet(FleetMsg::Menu(!app.fl.menu)),
        ),
        menu,
        Msg::Fleet(FleetMsg::Menu(false)),
    );
    let open_shell = Msg::Fleet(FleetMsg::ShellSession(id.clone()));
    let shell = btn("Open shell", Kind::Normal, false, None, open_shell.clone())
        .on_press_maybe((lk.live && !id.is_local()).then_some(open_shell));
    let add_proj_msg = Msg::Fleet(FleetMsg::ProjectsOpenForNode(id.clone()));
    let add_proj = btn(
        "Add project",
        Kind::Normal,
        false,
        None,
        add_proj_msg.clone(),
    )
    .on_press_maybe((lk.live || id.is_local()).then_some(add_proj_msg));
    // the node's work mode: its daemon runs sessions, or all are stopped until resumed
    let halted = app.node_halted(id);
    let mode = btn(
        if halted {
            "Resume work"
        } else {
            "Stop sessions"
        },
        if halted { Kind::Primary } else { Kind::Danger },
        false,
        None,
        Msg::Daemon(crate::DaemonMsg::Halt(Some(id.clone()), !halted)),
    );
    let mode = mode.on_press_maybe(
        (lk.live || id.is_local())
            .then(|| Msg::Daemon(crate::DaemonMsg::Halt(Some(id.clone()), !halted))),
    );
    let title = row![
        row![]
            .push(node_glyph(app, id, T_PAGE, FG))
            .push(semi(host.clone(), T_PAGE, FG).font(MONO_SEMI))
            .spacing(SP2)
            .align_y(Alignment::Center),
        row![node_mark(lk.tone), t(lk.word.clone(), T_BODY, FG_2)]
            .spacing(SP_S)
            .align_y(Alignment::Center),
        sessions_chip(halted),
        id_text(sub),
        space::horizontal(),
        add_proj,
        mode,
        shell,
        more,
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);

    let mut page = column![title].spacing(SP4);
    // the problem first: it says why the numbers below are old
    let gh = node.gh.problem.as_ref();
    let st = remote.map(|v| v.state.clone());
    if let Some(p) = st.as_ref().and_then(|s| problem(&host, s, retry.clone())) {
        page = page.push(p);
    } else if lk.live && matches!(gh, Some(protoagent_core::github::Problem::NoToken)) {
        page = page.push(notice(
            false,
            None,
            format!("No GitHub token on {host}"),
            vec![
                Part::Text(
                    "Branches show, PRs do not. The node uses only its own token; yours never \
                     leaves this machine."
                        .into(),
                ),
                Part::Cmd(format!("ssh {} gh auth login", app.node_target(id))),
            ],
            vec![],
        ));
    }

    // the card: gauges when the node reports them, then the facts
    let machine = if id.is_local() {
        app.fl.fleet.local_machine.as_ref()
    } else {
        remote.and_then(|v| v.machine.as_ref())
    };
    let sessions = node_sessions(app, id);
    // as the rows show it: an agent between turns is not running
    let running = sessions
        .iter()
        .filter(|(_, a)| node.live.dot_status(a) == data::SessionState::Running)
        .count();
    let mut facts: Vec<String> = vec![format!("{running} running")];
    facts.extend((app.node_load(id).agents.iter()).map(|(a, n)| format!("{n} {a}")));
    if let Some(v) = remote.filter(|v| v.live()) {
        facts.push(format!("latency {} ms", v.latency_ms));
    }
    if let Some(m) = machine {
        facts.push(format!("up {}", uptime(m.uptime_s)));
    }
    if let Some(h) = &node.home.health {
        facts.push(format!("daemon {}", mb(h.daemon_rss_kb)));
    }
    facts.push(match (node.gh.viewer.as_ref(), gh) {
        (Some(v), _) => format!("GitHub: {} on the node", v.source),
        (None, Some(protoagent_core::github::Problem::NoToken)) => {
            "GitHub: no token on the node".into()
        }
        (None, Some(p)) => format!("GitHub: {p}"),
        (None, None) => "GitHub: connecting…".into(),
    });
    if let Some(v) = remote.filter(|v| !v.live() && v.seen > 0) {
        facts.push(format!("as of {} ago", data::rel_secs(v.seen)));
    }
    let facts_row = Row::with_children(facts.into_iter().map(|f| t(f, T_META, FG_2).into()))
        .spacing(SP4)
        .padding([SP3, SP4]);
    let mut card = column![];
    if let Some(m) = machine {
        card = card.push(gauges(m)).push(hline());
    }
    card = card.push(facts_row);
    page = page.push(dim(
        boxed(card, RAISED, LINE, R_L).width(Length::Fill).into(),
        !lk.live,
    ));

    // sessions on the node
    let paths: Vec<String> = app
        .rail_cards()
        .iter()
        .filter(|c| c.node == *id)
        .map(|c| tilde_remote(&c.path, id))
        .collect();
    page = page.push(components::lhead(
        format!("Sessions on {host}"),
        Some(id_text(paths.join(" · ")).into()),
    ));
    if sessions.is_empty() {
        page = page.push(components::state_block(components::Block::Empty {
            title: format!("No sessions on {host}"),
            why: "Start one with + New session: pick a project on this node.".into(),
            action: None,
        }));
    } else {
        page = page.push(dim(session_table(app, &sessions, lk.live), !lk.live));
    }
    container(components::scroll(page.padding(SP5)))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

pub(super) fn id_text<'a>(s: String) -> iced::widget::Text<'a> {
    t(s, T_META, FG_3).font(MONO)
}

/// `~` only for this machine's home: a node's paths are shown as they are there.
pub(super) fn tilde_remote(path: &str, node: &NodeId) -> String {
    if node.is_local() {
        tilde(path)
    } else {
        path.to_string()
    }
}

pub(super) fn session_table<'a>(
    app: &'a App,
    rows: &[(&'a HomeCard, &'a Assignment)],
    live: bool,
) -> El<'a> {
    // no `⋯` after the rows: the state column alone
    let mut tbl = column![super::project::table_header(116.0)].spacing(theme::SP_XS);
    for (c, a) in rows {
        let n = app.node(&c.node);
        let (info, state) = (n.live.info_of(&a.id), n.live.dot_status(a));
        let (project, session) = (c.key(), c.key().session(&a.id));
        let mut v = adapt::session_view(a, info, state, app.states.get(&project), None);
        if !live {
            v.age = "last known".into();
        }
        let open = Msg::Session(SessionMsg::OpenTerminal {
            project: project.clone(),
            session: session.clone(),
        });
        let select = Msg::Session(SessionMsg::Select {
            project: project.clone(),
            session: session.clone(),
        });
        let pr = app.own_pr(&c.node, a);
        let action = super::project::action(state, project, session, pr);
        let cx = RowCtx {
            on: false,
            num: None,
            show_num: false,
            end: None,
            right: None,
            project: "",
            press: if live { select } else { Msg::Noop },
            action: if live { action } else { Msg::Noop },
            terminal: if live { open } else { Msg::Noop },
        };
        tbl = tbl.push(session_row(&v, Var::Standard, cx));
    }
    boxed(tbl, CANVAS, LINE, R_L)
        .padding(SP1)
        .width(Length::Fill)
        .into()
}

/// `.menu`: the node's actions; Open shell is also a button, the rest live here.
pub(super) fn node_menu<'a>(app: &'a App, id: &NodeId) -> El<'a> {
    let f = Msg::Fleet;
    let ssh = app.node_target(id);
    let item = |icon: &str, title: &str, sub: El<'a>, msg: Msg| -> El<'a> {
        components::list_row(
            t(icon.to_string(), T_BODY, FG_2).into(),
            t(title.to_string(), T_BODY, FG).into(),
            Some(sub),
            space::horizontal().width(0).into(),
            msg,
        )
    };
    let mut c = column![].spacing(theme::SP_XS);
    if !id.is_local() {
        c = c.push(item(
            "›_",
            "Open shell",
            id_text(format!("ssh {ssh}")).into(),
            f(FleetMsg::ShellSession(id.clone())),
        ));
    }
    c = c.push(components::list_row(
        t("✎", T_BODY, FG_2).into(),
        t("Name and icon…", T_BODY, FG).into(),
        None,
        space::horizontal().width(0).into(),
        f(FleetMsg::LookOpen(id.clone())),
    ));
    c = c.push(item(
        "↻",
        "Restart daemon",
        t("sessions pause a few seconds, then resume", T_META, FG_3).into(),
        f(FleetMsg::RestartDaemon(id.clone())),
    ));
    if !id.is_local() {
        c = c
            .push(item(
                "⇄",
                "Reconnect tunnel",
                t(
                    "new ssh process; nothing restarts on the node",
                    T_META,
                    FG_3,
                )
                .into(),
                f(FleetMsg::Retry(id.clone())),
            ))
            .push(item(
                "⧉",
                "Copy ssh target",
                id_text(ssh.clone()).into(),
                Msg::Window(WindowMsg::CopyText(ssh, "ssh target copied")),
            ))
            .push(container(hline()).padding([SP1, 0.0]))
            .push(components::list_row(
                t("−", T_BODY, FG_2).into(),
                t("Remove node…", T_BODY, FG).into(),
                None,
                space::horizontal().width(0).into(),
                f(FleetMsg::Remove(id.clone())),
            ));
    }
    boxed(c, OVERLAY, LINE_2, R_L)
        .padding(SP1)
        .width(320)
        .into()
}
