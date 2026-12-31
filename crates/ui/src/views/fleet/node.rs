//! The node screen: telemetry strip, projects, recent sessions and the node menu.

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

fn mini_bar<'a>(p: f32, width: f32) -> El<'a> {
    let p = p.clamp(0.0, 100.0);
    let fill = (p * 10.0) as u16;
    let track = row![
        container(space::horizontal())
            .width(Length::FillPortion(fill.max(1)))
            .height(3)
            .style(move |_| components::surface(
                if p > 50.0 { FG } else { FG_3 },
                iced::Color::TRANSPARENT,
                2.0,
            )),
        space::horizontal().width(Length::FillPortion((1000 - fill).max(1))),
    ];
    container(track)
        .width(width)
        .style(|_| components::surface(LINE, LINE, 2.0))
        .into()
}

fn dot_sep<'a>() -> El<'a> {
    t("·", T_META, FG_3).into()
}

fn telemetry_strip<'a>(machine: Option<&Machine>, facts: Vec<El<'a>>) -> El<'a> {
    let mut col = column![].spacing(SP2);
    if let Some(m) = machine {
        let cores = m.cores.max(1);
        let mem_pct = pct(m.mem_used, m.mem_total);
        let disk_pct = pct(m.disk_used, m.disk_total);
        let line1 = row![
            row![
                t("CPU", T_META, FG_3),
                semi(format!("{:.0}%", m.cpu_pct), T_META, FG),
                mini_bar(m.cpu_pct, 40.0),
                t(format!("({cores}c)"), T_META, FG_3),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center),
            dot_sep(),
            row![
                t("RAM", T_META, FG_3),
                semi(bytes(m.mem_used), T_META, FG),
                t(
                    format!("/ {} ({mem_pct:.0}%)", bytes(m.mem_total)),
                    T_META,
                    FG_3
                ),
                mini_bar(mem_pct, 40.0),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center),
            dot_sep(),
            row![
                t("Disk", T_META, FG_3),
                semi(format!("{disk_pct:.0}%"), T_META, FG),
                mini_bar(disk_pct, 40.0),
                t(
                    format!("({} / {})", bytes(m.disk_used), bytes(m.disk_total)),
                    T_META,
                    FG_3
                ),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center),
            dot_sep(),
            row![
                t("Load", T_META, FG_3),
                semi(format!("{:.1}", m.load1), T_META, FG),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center),
        ]
        .spacing(SP3)
        .align_y(Alignment::Center);
        col = col.push(line1);
    }
    let mut line2 = Row::new().spacing(SP2).align_y(Alignment::Center);
    for (i, item) in facts.into_iter().enumerate() {
        if i > 0 {
            line2 = line2.push(dot_sep());
        }
        line2 = line2.push(item);
    }
    col = col.push(line2).push(hline());
    col.into()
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
    let add_proj_msg = Msg::Fleet(FleetMsg::ProjectsOpenForNode(id.clone()));
    let add_proj = btn(
        "Add project",
        Kind::Normal,
        false,
        None,
        add_proj_msg.clone(),
    )
    .on_press_maybe((lk.live || id.is_local()).then_some(add_proj_msg));
    let offline_remote = !id.is_local() && !lk.live;
    let can_connect = remote.is_some_and(|v| v.state.can_connect());
    let mut title = row![
        row![]
            .push(node_glyph(app, id, T_PAGE, FG))
            .push(semi(host.clone(), T_PAGE, FG).font(MONO_SEMI))
            .spacing(SP2)
            .align_y(Alignment::Center),
        row![node_mark(lk.tone), t(lk.word.clone(), T_BODY, FG_2)]
            .spacing(SP_S)
            .align_y(Alignment::Center),
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);
    let live_actions = (!offline_remote).then(|| {
        let open_shell = Msg::Fleet(FleetMsg::ShellSession(id.clone()));
        let shell = btn("Open shell", Kind::Normal, false, None, open_shell.clone())
            .on_press_maybe((lk.live && !id.is_local()).then_some(open_shell));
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
        )
        .on_press_maybe(
            (lk.live || id.is_local())
                .then(|| Msg::Daemon(crate::DaemonMsg::Halt(Some(id.clone()), !halted))),
        );
        (halted, mode, shell)
    });
    if let Some((halted, _, _)) = &live_actions {
        title = title.push(sessions_chip(*halted));
    }
    title = title.push(id_text(sub)).push(space::horizontal());
    if let Some((_, mode, shell)) = live_actions {
        title = title.push(mode).push(shell);
    } else if can_connect {
        title = title.push(btn("Connect", Kind::Primary, false, None, retry.clone()));
    }
    title = title.push(more);

    let agents_count = match app.fl.node_configs.get(id) {
        Some(crate::app::NodeConfigStatus::Loaded(cfg)) => {
            let n = cfg.total_config_items();
            (n > 0).then_some(n)
        }
        _ => None,
    };
    let tabs = column![
        row![
            components::tab(
                "Overview",
                None,
                app.fl.node_tab == crate::NodeTab::Overview,
                Msg::Fleet(FleetMsg::NodeTab(crate::NodeTab::Overview)),
            ),
            components::tab(
                "Agents",
                agents_count,
                app.fl.node_tab == crate::NodeTab::Agents,
                Msg::Fleet(FleetMsg::NodeTab(crate::NodeTab::Agents)),
            ),
        ]
        .spacing(SP1),
        hline(),
    ];

    let mut page = column![title, tabs].spacing(SP4);
    if app.fl.node_tab == crate::NodeTab::Agents {
        page = page.push(agents::agents_view(app, id, lk.live));
        return container(components::scroll(page.padding(SP5)))
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
    }
    // the problem first: it says why the numbers below are old
    let gh = node.gh.problem.as_ref();
    let st = remote.map(|v| v.state.clone());
    if let Some(p) = st
        .as_ref()
        .and_then(|s| offline_strip(s).or_else(|| problem(&host, s, retry.clone())))
    {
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
    let projects = collect_projects(app, id);
    let total_disk: u64 = projects.iter().map(|p| p.disk).sum();
    let mut sessions = node_sessions(app, id);
    sort_sessions(node, &mut sessions);

    let mut facts: Vec<El> = Vec::new();
    if let Some(v) = remote.filter(|v| v.live()) {
        facts.push(t(format!("latency {} ms", v.latency_ms), T_META, FG_3).into());
    }
    if let Some(m) = machine {
        facts.push(t(format!("up {}", uptime(m.uptime_s)), T_META, FG_3).into());
    }
    if let Some(h) = &node.home.health {
        facts.push(t(format!("daemon {}", mb(h.daemon_rss_kb)), T_META, FG_3).into());
    }
    match (node.gh.viewer.as_ref(), gh) {
        (Some(_), _) => facts.push(
            row![components::ok_check(), t("gh", T_META, FG_2)]
                .spacing(SP1)
                .align_y(Alignment::Center)
                .into(),
        ),
        (None, Some(protoagent_core::github::Problem::NoToken)) => {
            facts.push(t("gh: no token", T_META, FG_3).into());
        }
        (None, Some(p)) => facts.push(t(format!("gh: {p}"), T_META, FG_3).into()),
        (None, None) if lk.live => facts.push(t("gh: connecting…", T_META, FG_3).into()),
        (None, None) => {}
    }
    if machine.is_some() || !facts.is_empty() {
        if let Some(v) = remote.filter(|v| !v.live() && v.seen > 0) {
            facts.push(t(format!("as of {}", data::rel_secs(v.seen)), T_META, FG_3).into());
        }
        page = page.push(dim(telemetry_strip(machine, facts), !lk.live));
    }

    // projects on the node
    let proj_heading = match total_disk {
        0 => format!("Projects · {}", projects.len()),
        d => format!("Projects · {} · {}", projects.len(), fmt_bytes(d)),
    };
    page = page.push(components::lhead(proj_heading, Some(add_proj.into())));
    if projects.is_empty() {
        page = page.push(components::state_block(components::Block::Empty {
            title: format!("No projects on {host}"),
            why: "Add a project folder on this node to start sessions there.".into(),
            action: None,
        }));
    } else {
        let side = if app.layout.rail_open {
            app.layout.rail_w
        } else {
            0.0
        };
        let avail = (app.layout.window_w - side - SP5 * 2.0).max(PROJECT_CARD_MIN_W);
        let cols = (((avail + SP3) / (PROJECT_CARD_MIN_W + SP3)).floor() as usize)
            .max(1)
            .min(projects.len().max(1));
        page = page.push(dim(projects_grid(&projects, cols, lk.live), !lk.live));
    }

    // recent sessions on the node
    page = page.push(components::lhead(
        format!("Recent sessions · {}", sessions.len()),
        None,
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

const PROJECT_CARD_MIN_W: f32 = 260.0;

struct ProjectStat<'a> {
    card: &'a HomeCard,
    path: String,
    active: usize,
    history: usize,
    disk: u64,
    has_config: bool,
    has_tokens: bool,
    marks: Vec<(SessionState, usize)>,
    open: Msg,
}

fn collect_projects<'a>(app: &'a App, id: &NodeId) -> Vec<ProjectStat<'a>> {
    let live = &app.node(id).live;
    app.rail_cards()
        .into_iter()
        .filter(|c| c.node == *id)
        .map(|c| {
            let st = app.states.get(&c.key());
            let history = c.history_count + st.map_or(0, |s| s.history.len());
            let disk = if c.disk_bytes > 0 {
                c.disk_bytes
            } else if let Some(s) = st {
                s.data_bytes.values().sum::<u64>()
                    + s.storage.values().flatten().map(|e| e.bytes).sum::<u64>()
            } else {
                0
            };
            let has_config =
                c.has_config || st.is_some_and(|s| !s.roles.is_empty() || !s.pipelines.is_empty());
            let marks = [
                SessionState::Waiting,
                SessionState::Error,
                SessionState::Ready,
                SessionState::Running,
            ]
            .into_iter()
            .filter_map(|k| {
                let n = c
                    .assignments
                    .iter()
                    .filter(|a| live.dot_status(a) == k)
                    .count();
                (n > 0).then_some((k, n))
            })
            .collect();
            let open = if c.general {
                Msg::Nav(NavMsg::General)
            } else {
                Msg::Nav(NavMsg::OpenProject(c.key()))
            };
            ProjectStat {
                card: c,
                path: tilde_remote(&c.path, id),
                active: c.assignments.len(),
                history,
                disk,
                has_config,
                has_tokens: c.has_tokens,
                marks,
                open,
            }
        })
        .collect()
}

fn fmt_bytes(b: u64) -> String {
    if b == 0 {
        "—".into()
    } else if b < 1024 {
        format!("{b} B")
    } else if b < 1024 * 1024 {
        format!("{} KB", b / 1024)
    } else if b < 10 * 1024 * 1024 {
        format!("{:.1} MB", b as f64 / 1024.0 / 1024.0)
    } else if b < 1024 * 1024 * 1024 {
        format!("{:.0} MB", b as f64 / 1024.0 / 1024.0)
    } else {
        format!("{:.1} GB", b as f64 / 1024.0 / 1024.0 / 1024.0)
    }
}

fn state_marks_row<'a>(p: &ProjectStat<'a>) -> El<'a> {
    if p.marks.is_empty() {
        let label = match p.active {
            0 => "no active".to_string(),
            n => format!("{n} {}", SessionState::Done.label()),
        };
        return t(label, T_META, FG_3).into();
    }
    let mut r = row![].spacing(SP2).align_y(Alignment::Center);
    for (k, n) in &p.marks {
        r = r.push(
            row![components::state_mark(*k), t(n.to_string(), T_META, FG_2)]
                .spacing(SP1)
                .align_y(Alignment::Center),
        );
    }
    let rest = p
        .active
        .saturating_sub(p.marks.iter().map(|(_, n)| *n).sum::<usize>());
    if rest > 0 {
        r = r.push(t(format!("+{rest} done"), T_META, FG_3));
    }
    r.into()
}

fn project_gear<'a>(has_config: bool, has_tokens: bool) -> Option<El<'a>> {
    let tip = match (has_config, has_tokens) {
        (true, true) => "Project config & plugin tokens (.env.proto)",
        (false, true) => "Plugin tokens configured (.env.proto)",
        (true, false) => "Project config (.protoagent/)",
        (false, false) => return None,
    };
    let glyph = components::icon(
        components::ICON_GEAR,
        13.0,
        if has_tokens { FG_2 } else { FG_3 },
    );
    Some(
        iced::widget::tooltip(
            glyph,
            container(t(tip, T_META, FG_2))
                .padding([SP1, SP2])
                .style(|_| components::surface(OVERLAY, LINE_2, theme::R_S)),
            iced::widget::tooltip::Position::Top,
        )
        .gap(4)
        .into(),
    )
}

fn projects_grid<'a>(projects: &[ProjectStat<'a>], cols: usize, live: bool) -> El<'a> {
    let cols = cols.max(1);
    let mut grid = column![].spacing(SP3);
    for chunk in projects.chunks(cols) {
        let mut r = row![].spacing(SP3);
        for p in chunk {
            let mut title_row = row![components::fit(
                p.card.name.clone(),
                T_BODY,
                FG,
                theme::SANS_SEMI
            )]
            .spacing(SP_S)
            .align_y(Alignment::Center);
            if let Some(gear) = project_gear(p.has_config, p.has_tokens) {
                title_row = title_row.push(gear);
            }
            let top = row![container(title_row).width(Length::Fill), state_marks_row(p)]
                .spacing(SP2)
                .align_y(Alignment::Center);
            let active_txt = match p.active {
                0 => "0 active".to_string(),
                n => format!("{n} active"),
            };
            let hist_txt = format!("{} history", p.history);
            let metrics = row![
                t(active_txt, T_META, if p.active == 0 { FG_3 } else { FG_2 }),
                t("·", T_META, FG_3),
                t(hist_txt, T_META, if p.history == 0 { FG_3 } else { FG_2 }),
                t("·", T_META, FG_3),
                t(
                    fmt_bytes(p.disk),
                    T_META,
                    if p.disk == 0 { FG_3 } else { FG_2 }
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);
            let body = column![
                top,
                components::fit(p.path.clone(), T_META, FG_3, MONO),
                metrics,
            ]
            .spacing(SP2)
            .padding(SP3);
            let card = boxed(
                area(body, false, if live { p.open.clone() } else { Msg::Noop }),
                RAISED,
                LINE,
                R_L,
            )
            .width(Length::Fill);
            r = r.push(card);
        }
        for _ in chunk.len()..cols {
            r = r.push(space::horizontal().width(Length::Fill));
        }
        grid = grid.push(r);
    }
    grid.width(Length::Fill).into()
}

fn sort_sessions(node: &crate::app::NodeView, sessions: &mut [(&HomeCard, &Assignment)]) {
    let rank = |s: data::SessionState| match s {
        data::SessionState::Waiting => 0u8,
        data::SessionState::Error => 1,
        data::SessionState::Ready => 2,
        data::SessionState::Running => 3,
        data::SessionState::Done | data::SessionState::Stopped => 4,
    };
    sessions.sort_by(|(_, a), (_, b)| {
        let ra = rank(node.live.dot_status(a));
        let rb = rank(node.live.dot_status(b));
        let ta = protoagent_core::time::secs(&a.updated_at).unwrap_or(0);
        let tb = protoagent_core::time::secs(&b.updated_at).unwrap_or(0);
        ra.cmp(&rb).then_with(|| tb.cmp(&ta))
    });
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
    let hdr = row![
        space::horizontal().width(SP2),
        label("Session").width(Length::Fill),
        label("Project").width(120),
        label("Agent · branch").width(150),
        label("CPU · RAM").width(96),
        space::horizontal().width(116.0),
    ]
    .spacing(SP3)
    .padding([SP1, SP3]);

    // no `⋯` after the rows: the state column alone
    let mut tbl = column![hdr].spacing(theme::SP_XS);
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
            project: &c.name,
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
