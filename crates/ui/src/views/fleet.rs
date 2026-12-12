//! Fleet views (docs/ui/FLEET-DESIGN.md, mockup docs/ui/mockup/fleet.html): the node screen,
//! the add-node / remove / new-session dialogs, the pane hold card and the toast.

use super::project::{launch_tags, pill};
use super::*;
use crate::app::{
    AddNode, Dialog, FleetMsg, NewProjectForm, ADD_INPUT, LOOK_INPUT, NEW_INPUT, PROJECTS_INPUT,
    PROJECT_NAME_INPUT,
};
use crate::NodeId;
use components::{
    area, boxed, btn, gauge, hline, kbd, label, node_mark, node_word, notice, semi, session_row,
    step, t, Kind, NodeTone, Part, RowCtx, Var,
};
use iced::widget::{column, mouse_area, opaque, text_input};
use protoagent_core::client::nodes::{NodeState, Step};
use protoagent_protocol::Machine;
use protoagent_ui_lib::model::SessionState;
use theme::{
    CANVAS, FG, FG_2, FG_3, H_CTL, LINE, LINE_2, MONO, MONO_SEMI, OVERLAY, RAISED, R_L, R_M, SP1,
    SP2, SP3, SP4, SP5, SP_S, T_BODY, T_META, T_PAGE, T_TITLE,
};

/// How a node's state reads everywhere: tone, the word, the rail's "why".
pub(super) struct Look {
    pub tone: NodeTone,
    pub word: String,
    /// rail: right of the host; empty when nothing is to say
    pub why: String,
    pub live: bool,
}

pub(super) fn look(app: &App, id: &NodeId) -> Look {
    if id.is_local() {
        return if app.local().ok {
            Look {
                tone: NodeTone::Ok,
                word: "connected".into(),
                why: "this machine".into(),
                live: true,
            }
        } else {
            Look {
                tone: NodeTone::Err,
                word: "daemon stopped".into(),
                why: "daemon stopped".into(),
                live: false,
            }
        };
    }
    let Some(v) = app.fl.fleet.get(id) else {
        return Look {
            tone: NodeTone::Quiet,
            word: "removed".into(),
            why: "removed".into(),
            live: false,
        };
    };
    let tone = match &v.state {
        NodeState::Connected => NodeTone::Ok,
        s if s.needs_user() => NodeTone::Err,
        _ => NodeTone::Quiet,
    };
    let word = v.state.word().to_string();
    let why = match &v.state {
        NodeState::Connected => String::new(),
        NodeState::Reconnecting { attempt, .. } => format!("{word} · {attempt}"),
        NodeState::Offline { last_seen, .. } if *last_seen > 0 => {
            format!("{word} · {}", data::rel_secs(*last_seen as i64))
        }
        _ => word.clone(),
    };
    Look {
        tone,
        word,
        why,
        live: v.live(),
    }
}

/// The install command the notices show: the CLI and the daemon, from the repository.
/// `cargo install` puts both in `~/.cargo/bin`, next to each other, as the CLI expects.
pub(super) fn install_cmd(host: &str) -> String {
    format!(
        "ssh {host} cargo install --locked --git https://github.com/mikeshukshin/protoagent protoagent-cli protoagent-daemon"
    )
}

/// The StateBlock of a node that is not fine, None when it is. `retry` is "Test again".
pub(super) fn problem<'a>(host: &str, st: &NodeState, retry: Msg) -> Option<El<'a>> {
    let shell = |label: String| {
        (
            label,
            Kind::Primary,
            Msg::Fleet(FleetMsg::Shell(host.into())),
        )
    };
    let again = ("Test again".to_string(), Kind::Normal, retry.clone());
    let now = data::now_secs();
    Some(match st {
        NodeState::Connected | NodeState::Connecting => return None,
        NodeState::Reconnecting {
            attempt,
            retry_at,
            error,
        } => notice(
            false,
            Some(NodeTone::Quiet),
            format!("Reconnecting to {host} · attempt {attempt}"),
            vec![
                Part::Text(format!(
                    "The tunnel dropped; next try in {}s. Agents keep running on the node.",
                    (*retry_at as i64 - now).max(0)
                )),
                Part::Cmd(error.clone()),
            ],
            vec![("Retry now".into(), Kind::Normal, retry)],
        ),
        NodeState::Offline { error, last_seen } => notice(
            false,
            Some(NodeTone::Quiet),
            if *last_seen > 0 {
                format!(
                    "{host} is offline · last seen {} ago",
                    data::rel_secs(*last_seen as i64)
                )
            } else {
                format!("{host} is offline")
            },
            vec![
                Part::Text(
                    "Sessions below show their last known state. Retrying every minute.".into(),
                ),
                Part::Cmd(error.clone()),
            ],
            vec![("Retry now".into(), Kind::Normal, retry)],
        ),
        NodeState::AuthFailed { error } => {
            notice(
                true,
                Some(NodeTone::Err),
                format!("{host} refused the key"),
                vec![
                Part::Cmd(error.clone()),
                Part::Text(
                    "protoagent runs ssh in batch mode: no password prompts. Load the key into \
                     your agent or install it on the node:"
                        .into(),
                ),
                Part::Cmd(format!("ssh-add ~/.ssh/id_ed25519      # or: ssh-copy-id {host}")),
            ],
                vec![again],
            )
        }
        NodeState::HostKeyUnknown { error } => notice(
            false,
            Some(NodeTone::Quiet),
            format!("{host} is not in known_hosts"),
            vec![
                Part::Text(
                    "protoagent never accepts a host key itself. Check the fingerprint ssh shows \
                     with whoever runs the server, then connect once in a shell and answer “yes”."
                        .into(),
                ),
                Part::Cmd(error.clone()),
            ],
            vec![shell(format!("Open shell: ssh {host}")), again],
        ),
        NodeState::NoProtoagent { error } => notice(
            true,
            Some(NodeTone::Err),
            "protoagent is not on the node's PATH".into(),
            vec![
                Part::Cmd(error.clone()),
                Part::Text(format!(
                    "Install it on {host}. Non-interactive ssh must find it, so ~/.cargo/bin has \
                     to be on PATH from ~/.bashrc before its interactive check."
                )),
                Part::Cmd(install_cmd(host)),
            ],
            vec![
                (
                    "Copy command".into(),
                    Kind::Primary,
                    Msg::Window(WindowMsg::CopyText(install_cmd(host), "command copied")),
                ),
                (
                    format!("Open shell on {host}"),
                    Kind::Normal,
                    Msg::Fleet(FleetMsg::Shell(host.into())),
                ),
                again,
            ],
        ),
        NodeState::Outdated {
            node_version,
            node_proto,
        } => {
            let ours = protoagent_protocol::PROTO_VERSION;
            let newer = node_proto.is_some_and(|p| p > ours);
            let v = if node_version.is_empty() {
                "protoagent".to_string()
            } else {
                format!("protoagent {node_version}")
            };
            let theirs = node_proto.map_or("an older one".into(), |p| p.to_string());
            notice(
                true,
                Some(NodeTone::Err),
                if newer {
                    format!("{v} on {host} is newer than this app")
                } else {
                    format!("{v} on {host} is too old")
                },
                vec![
                    Part::Text(if newer {
                        format!("This app speaks protocol {ours}, the node speaks {theirs}. Update this machine, or install the same version on the node:")
                    } else {
                        format!("This app speaks protocol {ours}, the node speaks {theirs}. Update it on the node:")
                    }),
                    Part::Cmd(install_cmd(host)),
                ],
                vec![
                    (
                        "Copy command".into(),
                        Kind::Primary,
                        Msg::Window(WindowMsg::CopyText(install_cmd(host), "command copied")),
                    ),
                    again,
                ],
            )
        }
    })
}

/// A dimmed copy of `el`: CANVAS at half alpha over it (`opacity: .5` on the canvas).
pub(super) fn dim<'a>(el: El<'a>, on: bool) -> El<'a> {
    if !on {
        return el;
    }
    iced::widget::Stack::with_children([
        el,
        container(space::horizontal())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(CANVAS.scale_alpha(0.5).into()),
                ..Default::default()
            })
            .into(),
    ])
    .into()
}

// ═══ node screen ═══

fn bytes(b: u64) -> String {
    let gb = b as f64 / 1024.0 / 1024.0 / 1024.0;
    if gb >= 1000.0 {
        format!("{:.2} TB", gb / 1024.0)
    } else if gb >= 100.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

fn pct(a: u64, b: u64) -> f32 {
    if b == 0 {
        0.0
    } else {
        a as f32 * 100.0 / b as f32
    }
}

fn uptime(s: u64) -> String {
    match s {
        s if s >= 86400 => format!("{}d", s / 86400),
        s if s >= 3600 => format!("{}h", s / 3600),
        s => format!("{}m", s / 60),
    }
}

/// Four gauges, shown only when the node reports them (decision 5).
fn gauges<'a>(m: &Machine) -> El<'a> {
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
pub(super) fn sessions_chip<'a>(halted: bool) -> El<'a> {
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
fn node_sessions<'a>(app: &'a App, id: &NodeId) -> Vec<(&'a HomeCard, &'a Assignment)> {
    app.rail_cards()
        .into_iter()
        .filter(|c| c.node == *id)
        .flat_map(|c| c.assignments.iter().map(move |a| (c, a)))
        .collect()
}

pub(super) fn node_screen<'a>(app: &'a App, id: &'a NodeId) -> El<'a> {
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

fn id_text<'a>(s: String) -> iced::widget::Text<'a> {
    t(s, T_META, FG_3).font(MONO)
}

/// `~` only for this machine's home: a node's paths are shown as they are there.
fn tilde_remote(path: &str, node: &NodeId) -> String {
    if node.is_local() {
        tilde(path)
    } else {
        path.to_string()
    }
}

fn session_table<'a>(app: &'a App, rows: &[(&'a HomeCard, &'a Assignment)], live: bool) -> El<'a> {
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
fn node_menu<'a>(app: &'a App, id: &NodeId) -> El<'a> {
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

// ═══ dialogs ═══

/// `.dlg`: the overlay frame at dialog width, header · body · footer, over the scrim.
fn frame<'a>(title: String, esc: bool, body: El<'a>, foot: El<'a>, w: f32) -> El<'a> {
    let mut head = row![semi(title, T_TITLE, FG), space::horizontal()].align_y(Alignment::Center);
    if esc {
        head = head.push(btn(
            "Esc",
            Kind::Quiet,
            true,
            None,
            Msg::Fleet(FleetMsg::DialogClose),
        ));
    }
    let card = boxed(
        column![
            container(head).padding([SP3, SP4]),
            hline_2(),
            container(body).padding(SP4),
            hline_2(),
            container(foot).padding([SP3, SP4]),
        ],
        OVERLAY,
        LINE_2,
        R_L,
    )
    .width(w);
    mouse_area(
        container(opaque(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .padding(Padding::ZERO.top(88))
            .style(|_| container::Style {
                background: Some(theme::SCRIM.into()),
                ..Default::default()
            }),
    )
    .on_press(Msg::Fleet(FleetMsg::DialogClose))
    .into()
}

fn hline_2<'a>() -> El<'a> {
    container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| components::surface(LINE_2, LINE_2, 0.0))
        .into()
}

fn hints<'a>(keys: &[(&str, &str)]) -> El<'a> {
    Row::with_children(keys.iter().map(|(k, what)| {
        row![kbd(k), t(what.to_string(), T_META, FG_3)]
            .spacing(SP_S)
            .align_y(Alignment::Center)
            .into()
    }))
    .spacing(SP4)
    .into()
}

fn input<'a>(ph: &str, v: &str, mono: bool) -> text_input::TextInput<'a, Msg> {
    let mut i = text_input(ph, v)
        .size(T_BODY)
        .padding([SP_S, SP3])
        .style(|_, s| components::input_style(s));
    if mono {
        i = i.font(MONO);
    }
    i
}

/// A selectable row of a dialog list: `.row`, `.row.on`, `.row:disabled`.
fn pick_row<'a>(
    icon: El<'a>,
    title: El<'a>,
    sub: El<'a>,
    right: El<'a>,
    on: bool,
    msg: Option<Msg>,
) -> El<'a> {
    let r = row![
        container(icon).center_x(20),
        column![title, sub].spacing(2).width(Length::Fill),
        right
    ]
    .spacing(SP3)
    .align_y(Alignment::Center)
    .padding([SP2, SP3]);
    let body: El = if on {
        row![
            container(space::vertical())
                .width(2)
                .height(Length::Fill)
                .style(|_| components::surface(FG, FG, 0.0)),
            r
        ]
        .height(Length::Shrink)
        .into()
    } else {
        r.into()
    };
    match msg {
        Some(m) => area(body, on, m).width(Length::Fill).into(),
        None => container(body).width(Length::Fill).into(),
    }
}

pub fn dialog(app: &App) -> Option<El<'_>> {
    Some(match app.fl.dialog.as_ref()? {
        Dialog::Add(a) => add_dialog(app, a),
        Dialog::Remove(id) => remove_dialog(app, id),
        Dialog::Look { id, label, icon } => look_dialog(id, label, icon),
        Dialog::NewSession { filter, sel, setup } => new_session(app, filter, *sel, *setup),
        Dialog::Projects {
            filter,
            sel,
            create,
        } => projects_dialog(app, filter, *sel, create.as_ref()),
    })
}

const STEPS: [Step; 4] = [Step::Ssh, Step::Protoagent, Step::Version, Step::Socket];

fn add_dialog<'a>(app: &'a App, a: &'a AddNode) -> El<'a> {
    let f = Msg::Fleet;
    let field = column![
        semi("SSH host", T_META, FG_2),
        input("alias from ~/.ssh/config or user@host", &a.host, true)
            .id(ADD_INPUT)
            .on_input(|s| Msg::Fleet(FleetMsg::AddHost(s)))
            .on_submit(f(FleetMsg::Enter)),
        t(
            "Your ssh config and agent do the login. protoagent stores the host name and the \
             remote socket path, no keys.",
            T_META,
            FG_3
        )
        .wrapping(iced::widget::text::Wrapping::Word),
    ]
    .spacing(SP1);
    let id_problem = app.add_id_problem(a);
    let mut name = column![
        semi("Name", T_META, FG_2),
        input(&crate::fleet::id_for(&a.host), &a.name, true)
            .on_input(|s| Msg::Fleet(FleetMsg::AddName(s)))
            .on_submit(f(FleetMsg::Enter)),
    ]
    .spacing(SP1);
    if let Some(p) = id_problem.filter(|_| !a.name.trim().is_empty()) {
        name = name.push(t(p, T_META, FG_3));
    }
    let mut body = column![field, name].spacing(SP3);
    let started = a.testing || a.result.is_some();
    if !started {
        if !a.suggestions.is_empty() {
            body = body.push(label("From ~/.ssh/config"));
            let rows: Vec<El> = a
                .suggestions
                .iter()
                .enumerate()
                .map(|(i, (h, tgt))| {
                    let added = app.is_node(h);
                    let fg = if added { FG_3 } else { FG };
                    pick_row(
                        t("⌂", T_BODY, FG_2).into(),
                        t(h.clone(), T_BODY, fg).font(MONO).into(),
                        id_text(tgt.clone()).into(),
                        t(if added { "already a node" } else { "" }, T_META, FG_3).into(),
                        a.sel == Some(i),
                        (!added).then(|| f(FleetMsg::AddPick(i))),
                    )
                })
                .collect();
            body = body.push(components::boxed_list(rows));
        }
    } else {
        let mut steps = column![].spacing(theme::SP_XS);
        let mut waiting = a.testing;
        for s in STEPS {
            let label = if s == Step::Ssh {
                format!("ssh {}", a.host)
            } else {
                s.label().to_string()
            };
            let done = a.steps.iter().find(|(x, _)| *x == s);
            let el = match done {
                Some((_, Ok(r))) => step(Some(NodeTone::Ok), label, r.clone()),
                Some((_, Err(_))) => {
                    let quiet = matches!(
                        a.result,
                        Some(Err(
                            NodeState::HostKeyUnknown { .. } | NodeState::Offline { .. }
                        ))
                    );
                    step(
                        Some(if quiet {
                            NodeTone::Quiet
                        } else {
                            NodeTone::Err
                        }),
                        label,
                        "failed".into(),
                    )
                }
                None if waiting => {
                    waiting = false;
                    step(None, label, "running…".into())
                }
                None => {
                    // the first check failed before reporting a step (ssh itself)
                    let first_failed = s == Step::Ssh && a.steps.is_empty() && a.result.is_some();
                    if first_failed {
                        step(Some(NodeTone::Err), label, "failed".into())
                    } else {
                        step(None, label, String::new())
                    }
                }
            };
            steps = steps.push(el);
        }
        body = body.push(steps);
        match &a.result {
            Some(Ok(n)) => {
                let ver = a
                    .steps
                    .iter()
                    .find(|(s, _)| *s == Step::Protoagent)
                    .and_then(|(_, r)| r.clone().ok())
                    .unwrap_or_default();
                body = body.push(
                    boxed(
                        column![
                            row![
                                node_mark(NodeTone::Ok),
                                semi(format!("{} is ready", a.host), T_BODY, FG)
                            ]
                            .spacing(SP2)
                            .align_y(Alignment::Center),
                            t(format!("{ver} · daemon socket {}", n.socket), T_META, FG_2)
                                .wrapping(iced::widget::text::Wrapping::Word),
                        ]
                        .spacing(SP1),
                        RAISED,
                        LINE,
                        R_L,
                    )
                    .padding(SP3)
                    .width(Length::Fill),
                );
            }
            Some(Err(st)) => {
                if let Some(p) = problem(&a.host, st, f(FleetMsg::AddTest)) {
                    body = body.push(p);
                }
            }
            None => {}
        }
    }
    // a disabled primary reads as one (mockup `:disabled`, opacity .45)
    let off = |l: &str| -> El {
        container(semi(l.to_string(), T_BODY, FG_3))
            .height(H_CTL)
            .padding([0.0, SP3])
            .align_y(Alignment::Center)
            .style(|_| components::surface(RAISED, LINE, R_M))
            .into()
    };
    let foot: El = if !started {
        row![
            hints(&[("↑↓", "choose"), ("Enter", "test connection")]),
            space::horizontal(),
            btn(
                "Test connection",
                Kind::Primary,
                false,
                Some("Enter"),
                f(FleetMsg::AddTest)
            )
            .on_press_maybe((!a.host.is_empty()).then(|| f(FleetMsg::AddTest))),
        ]
        .align_y(Alignment::Center)
        .into()
    } else {
        let ok = matches!(a.result, Some(Ok(_)));
        let main = if a.testing {
            off("Testing…")
        } else if ok && id_problem.is_none() {
            btn(
                "Add node",
                Kind::Primary,
                false,
                Some("Enter"),
                f(FleetMsg::AddSave),
            )
            .into()
        } else {
            off("Add node")
        };
        row![
            space::horizontal(),
            btn("Cancel", Kind::Quiet, false, None, f(FleetMsg::DialogClose)),
            main
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into()
    };
    frame("Add node".into(), true, body.into(), foot, 560.0)
}

/// A remote node's display name and icon; the id (`--node`, tunnels) stays.
fn look_dialog<'a>(id: &NodeId, label: &'a str, icon: &str) -> El<'a> {
    let f = Msg::Fleet;
    // an empty name shows as the id, this machine's as its host name
    let (title, default) = match id.is_local() {
        true => ("This machine".to_string(), crate::fleet::hostname()),
        false => (format!("Node {id}"), id.to_string()),
    };
    let body = column![
        semi("Name", T_META, FG_2),
        input(&default, label, true)
            .id(LOOK_INPUT)
            .on_input(|s| Msg::Fleet(FleetMsg::LookLabel(s)))
            .on_submit(f(FleetMsg::Enter)),
        semi("Icon", T_META, FG_2),
        // the chosen one is raised; a second press clears it
        Row::with_children(components::NODE_ICONS.iter().map(|&(key, _, svg)| {
            let on = icon == key;
            let next = if on { String::new() } else { key.to_string() };
            components::icon_btn_s(
                svg,
                if on { Kind::Normal } else { Kind::Quiet },
                f(FleetMsg::LookIcon(next)),
            )
            .into()
        }))
        .spacing(SP1),
        t(
            "The icon marks the node in the rail and in its sessions' tabs. Empty: the default \
             name; no icon (a remote node shows its name's first letter).",
            T_META,
            FG_3
        )
        .wrapping(iced::widget::text::Wrapping::Word),
    ]
    .spacing(SP1);
    let foot = row![
        space::horizontal(),
        btn(
            "Cancel",
            Kind::Quiet,
            false,
            Some("Esc"),
            f(FleetMsg::DialogClose)
        ),
        btn(
            "Save",
            Kind::Primary,
            false,
            Some("Enter"),
            f(FleetMsg::LookSave)
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    frame(title, false, body.into(), foot.into(), 460.0)
}

fn remove_dialog<'a>(app: &'a App, id: &NodeId) -> El<'a> {
    let n = node_sessions(app, id).len();
    let body = t(
        format!(
            "The tunnel closes and its {n} session{} leave the rail. They keep running on the \
             node, and nothing on {id} is deleted. Add the node back to see them again.",
            if n == 1 { "" } else { "s" }
        ),
        T_BODY,
        FG_2,
    )
    .wrapping(iced::widget::text::Wrapping::Word);
    let foot = row![
        space::horizontal(),
        btn(
            "Cancel",
            Kind::Quiet,
            false,
            Some("Esc"),
            Msg::Fleet(FleetMsg::DialogClose)
        ),
        // reversible (nothing on the node goes): a plain primary, not the danger exception
        btn(
            "Remove node",
            Kind::Primary,
            false,
            Some("Enter"),
            Msg::Fleet(FleetMsg::RemoveConfirm(id.clone()))
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    frame(
        format!("Remove {id}?"),
        false,
        body.into(),
        foot.into(),
        460.0,
    )
}

/// Projects shown at once in the Ctrl+N list.
const NEW_ROWS: usize = 3;

fn new_session<'a>(app: &'a App, filter: &'a str, sel: usize, setup: Option<usize>) -> El<'a> {
    if let Some(at) = setup {
        return new_session_setup(app, at);
    }
    let f = Msg::Fleet;
    let rows = app.new_session_rows(filter);
    let mut list: Vec<El> = Vec::new();
    // a window of NEW_ROWS around the selection keeps the dialog short; search finds the rest
    let first = sel
        .saturating_sub(1)
        .min(rows.len().saturating_sub(NEW_ROWS));
    for (i, w) in rows.iter().enumerate().skip(first).take(NEW_ROWS) {
        let lk = look(app, &w.project.node);
        let right = if !w.live {
            node_word(lk.why.clone(), lk.tone).into()
        } else {
            match app
                .fl
                .fleet
                .get(&w.project.node)
                .and_then(|v| v.machine.as_ref())
            {
                Some(m) => t(
                    format!(
                        "{:.0}% CPU · {:.0}% RAM",
                        m.cpu_pct,
                        pct(m.mem_used, m.mem_total)
                    ),
                    T_META,
                    FG_3,
                )
                .into(),
                None => space::horizontal().width(0).into(),
            }
        };
        let icon: El = if w.live {
            space::horizontal().width(0).into()
        } else {
            node_mark(lk.tone)
        };
        let fg = if w.live { FG } else { FG_3 };
        let title = row![
            semi(w.name.clone(), T_BODY, fg),
            t("on", T_BODY, FG_3),
            t(w.host.clone(), T_BODY, if w.live { FG_2 } else { FG_3 }).font(MONO),
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center);
        list.push(pick_row(
            icon,
            title.into(),
            id_text(tilde_remote(&w.project.path, &w.project.node)).into(),
            right,
            i == sel,
            w.live.then(|| f(FleetMsg::NewPick(i))),
        ));
    }
    if list.is_empty() {
        list.push(
            container(t(format!("No project matches “{filter}”"), T_BODY, FG_2))
                .padding(SP3)
                .into(),
        );
    }
    let mut lsum = Row::new().spacing(SP1);
    for (l, risk) in launch_tags(&app.launch, &app.new_agent) {
        lsum = lsum.push(pill(l, risk));
    }
    let agent = row![
        components::ag(&app.new_agent),
        t(app.new_agent.clone(), T_BODY, FG),
    ]
    .spacing(SP1)
    .align_y(Alignment::Center);
    let settings = iced::widget::button(
        row![agent, lsum, t("Settings ›", T_META, FG_3)]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .style(|_, s| iced::widget::button::Style {
        background: matches!(s, iced::widget::button::Status::Hovered)
            .then_some(iced::Background::Color(theme::HOVER)),
        border: iced::Border {
            radius: theme::R_S.into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .on_press_maybe(
        rows.get(sel)
            .filter(|w| w.live)
            .map(|_| f(FleetMsg::NewSetup(true))),
    );
    let body = column![
        input("Filter projects and nodes", filter, false)
            .id(NEW_INPUT)
            .on_input(|s| Msg::Fleet(FleetMsg::NewFilter(s)))
            .on_submit(f(FleetMsg::Enter)),
        // shortcut: no scroll, the list grows with the projects; a scrollable here fills the window
        components::boxed_list(list),
        settings,
    ]
    .spacing(SP3);
    let pick = rows.get(sel).filter(|w| w.live);
    let foot = row![
        hints(&[("↑↓", "where"), ("Tab", "settings")]),
        space::horizontal(),
        start_btn(pick.map(|w| w.host.as_str()))
    ]
    .align_y(Alignment::Center);
    frame("New session".into(), true, body.into(), foot.into(), 560.0)
}

/// The new-session dialog's Start button; `host` is the picked live row's.
fn start_btn<'a>(host: Option<&str>) -> El<'a> {
    let f = Msg::Fleet;
    btn(
        &host.map_or_else(|| "Start".to_string(), |h| format!("Start on {h}")),
        Kind::Primary,
        false,
        Some("Enter"),
        f(FleetMsg::NewStart),
    )
    .on_press_maybe(host.map(|_| f(FleetMsg::NewStart)))
    .into()
}

/// Width of the setup step's row titles.
const SETUP_LABEL_W: f32 = 96.0;

/// The second step of the new-session dialog: the agent as cards, then its settings as
/// segmented controls; `at` is the row the arrows change.
fn new_session_setup(app: &App, at: usize) -> El<'_> {
    let f = Msg::Fleet;
    let pick = app.new_session_pick();
    let back = iced::widget::button(
        row![
            t("‹", T_TITLE, FG_3),
            column![
                row![
                    semi(
                        pick.as_ref().map_or(String::new(), |w| w.name.clone()),
                        T_BODY,
                        FG
                    ),
                    t("on", T_BODY, FG_3),
                    t(
                        pick.as_ref().map_or(String::new(), |w| w.host.clone()),
                        T_BODY,
                        FG_2
                    )
                    .font(MONO),
                ]
                .spacing(SP_S),
                id_text(pick.as_ref().map_or(String::new(), |w| {
                    tilde_remote(&w.project.path, &w.project.node)
                })),
            ]
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    )
    .padding(0)
    .style(|_, _| iced::widget::button::Style::default())
    .on_press(f(FleetMsg::NewSetup(false)));
    let rows = app.setup_rows();
    let at = at.min(rows.len() - 1);
    let mut card = column![].spacing(SP3);
    for (i, r) in rows.into_iter().enumerate() {
        if i == 0 {
            let mut cards = Row::new().spacing(SP2);
            for (j, (name, msg)) in r.opts.into_iter().enumerate() {
                cards = cards.push(components::agent_card(&name, j == r.cur, msg));
            }
            let title = semi(r.title, T_META, if i == at { FG } else { FG_3 });
            card = card.push(column![title, cards].spacing(SP2));
            continue;
        }
        let title = semi(r.title, T_META, if i == at { FG } else { FG_3 });
        let seg = components::seg(
            r.opts
                .into_iter()
                .enumerate()
                .map(|(j, (l, m))| (l, j == r.cur, m))
                .collect(),
        );
        card = card.push(
            row![container(title).width(SETUP_LABEL_W), seg]
                .spacing(SP2)
                .align_y(Alignment::Center),
        );
    }
    let body = column![
        back,
        components::boxed_list(vec![container(card).padding(SP3).into()]),
    ]
    .spacing(SP3);
    let foot = row![
        hints(&[("↑↓", "setting"), ("←→", "change"), ("Esc", "back")]),
        space::horizontal(),
        start_btn(pick.as_ref().map(|w| w.host.as_str()))
    ]
    .align_y(Alignment::Center);
    frame("New session".into(), true, body.into(), foot.into(), 560.0)
}

// ═══ terminal: hold and where ═══

/// PaneHold: the tunnel of this pane's node is down; output stays frozen under a scrim,
/// typing is blocked until it is back (decision 2: not buffered).
pub(super) fn hold<'a>(app: &'a App, node: &NodeId) -> Option<El<'a>> {
    let v = app.fl.fleet.get(node)?;
    if v.live() {
        return None;
    }
    let next = match &v.state {
        NodeState::Reconnecting {
            attempt, retry_at, ..
        } => format!(
            "Reconnecting, attempt {attempt}, next try in {}s.",
            (*retry_at as i64 - data::now_secs()).max(0)
        ),
        s => format!("{}: {}", s.word(), s.detail()),
    };
    let card = boxed(
        column![
            row![
                node_mark(NodeTone::Quiet),
                semi(format!("Tunnel to {node} dropped"), T_TITLE, FG)
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
            // one line each: a wrapped Text inside the pane's stack measured to nothing
            t(next, T_BODY, FG_2),
            t("The agent keeps running on the node;", T_BODY, FG_2),
            t("the screen comes back where it stopped.", T_BODY, FG_2),
            t("Typing is paused until then.", T_META, FG_3),
            row![
                btn(
                    "Retry now",
                    Kind::Primary,
                    true,
                    None,
                    Msg::Fleet(FleetMsg::Retry(node.clone()))
                ),
                btn(
                    "Node details",
                    Kind::Quiet,
                    true,
                    None,
                    Msg::Fleet(FleetMsg::Open(node.clone()))
                ),
            ]
            .spacing(SP2),
        ]
        .spacing(SP2),
        OVERLAY,
        LINE_2,
        R_L,
    )
    .padding(SP4)
    .width(360);
    Some(
        container(opaque(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .center(Length::Fill)
            .style(|_| container::Style {
                background: Some(theme::SCRIM.into()),
                ..Default::default()
            })
            .into(),
    )
}

/// A remote node that is not live: its state word ("offline"), shown beside its glyph.
pub(super) fn where_text(app: &App, node: &NodeId) -> Option<&'static str> {
    let v = app.fl.fleet.get(node)?;
    (!v.live()).then(|| v.state.word())
}

/// A node's mark at `size`: its icon (`NODE_ICONS`), else a remote's first letter of its name.
/// None on this machine without an icon, and on an unknown node.
pub(crate) fn node_glyph<'a>(
    app: &App,
    node: &NodeId,
    size: f32,
    color: iced::Color,
) -> Option<El<'a>> {
    if !node.is_local() {
        app.fl.fleet.get(node)?;
    }
    let (_, icon) = app.node_look(node);
    let mark: El = match components::node_icon(icon) {
        Some(svg) => components::icon(svg, size, color),
        None if node.is_local() => return None,
        None => {
            let letter = (app.node_host(node).chars().next()).map(|c| c.to_uppercase().to_string());
            t(letter.unwrap_or_default(), T_META, color)
                .font(theme::MONO_SEMI)
                .into()
        }
    };
    Some(container(mark).center(size).into())
}

/// Header: "● 3 of 4 nodes"; a click sends `msg` (the halt popover, which leads to `worst_node`).
pub(super) fn nodes_button(app: &App, msg: Msg) -> El<'_> {
    let looks = looks(app);
    let up = looks.iter().filter(|(_, l)| l.live).count();
    let tone = if looks.iter().any(|(_, l)| l.tone == NodeTone::Err) {
        NodeTone::Err
    } else if up == looks.len() {
        NodeTone::Ok
    } else {
        NodeTone::Quiet
    };
    area(
        row![
            node_mark(tone),
            t(
                match app.halted_nodes().len() {
                    0 => format!("{up} of {} nodes", looks.len()),
                    _ if app.halted() => format!("{up} of {} nodes · all stopped", looks.len()),
                    k => format!("{up} of {} nodes · {k} stopped", looks.len()),
                },
                T_META,
                FG_2
            )
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .padding([SP1, SP2]),
        false,
        msg,
    )
    .into()
}

fn looks(app: &App) -> Vec<(NodeId, Look)> {
    (app.node_ids().into_iter())
        .map(|i| {
            let l = look(app, &i);
            (i, l)
        })
        .collect()
}

/// The node the fleet indicator leads to: the first in trouble, else the first away, else the
/// first.
pub(super) fn worst_node(app: &App) -> NodeId {
    let looks = looks(app);
    let worst = looks
        .iter()
        .find(|(_, l)| l.tone == NodeTone::Err)
        .or_else(|| looks.iter().find(|(_, l)| !l.live))
        .unwrap_or(&looks[0]);
    worst.0.clone()
}

/// The toast layer, if any.
pub fn toast(app: &App) -> Option<El<'_>> {
    let (text, _) = app.fl.toast.as_ref()?;
    Some(components::toast(
        NodeTone::Ok,
        text.clone(),
        Msg::Fleet(FleetMsg::ToastClose),
    ))
}

/// Width of the two-step Projects dialog (matches `new_session`).
const PROJECTS_DIALOG_W: f32 = 560.0;
/// Cap on the project list height so actions and footer stay on screen with multiple nodes.
const PROJECTS_LIST_MAX_H: f32 = 320.0;
/// Cap on the inline remote folder browser list.
const REMOTE_BROWSER_MAX_H: f32 = 180.0;

fn folder_btn<'a>(label_text: &str, msg: Msg) -> El<'a> {
    iced::widget::button(
        row![
            components::icon(components::ICON_FOLDER, theme::ICON_BTN_S, FG_2),
            t(label_text.to_string(), T_BODY, FG),
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center),
    )
    .padding([SP1, SP3])
    .height(H_CTL)
    .style(|_, s| iced::widget::button::Style {
        background: Some(iced::Background::Color(
            if matches!(s, iced::widget::button::Status::Hovered) {
                theme::HOVER
            } else {
                theme::BTN_BG
            },
        )),
        border: components::edge(LINE_2, R_M),
        ..Default::default()
    })
    .on_press(msg)
    .into()
}

/// The two-step Projects dialog (Ctrl Shift N / Cmd Shift N): list + browse + create.
fn projects_dialog<'a>(
    app: &'a App,
    filter: &'a str,
    sel: usize,
    create: Option<&'a NewProjectForm>,
) -> El<'a> {
    if let Some(form) = create {
        return projects_create(app, form);
    }
    let f = Msg::Fleet;
    let rows = app.project_dialog_rows(filter);
    let mut list: Vec<El> = Vec::new();
    for (i, c) in rows.iter().enumerate() {
        let pinned = app.rail.pinned.contains(&c.key());
        let live = &app.node(&c.key().node).live;
        let mut marks = row![].spacing(SP2).align_y(Alignment::Center);
        let mut any = false;
        for k in [
            SessionState::Waiting,
            SessionState::Error,
            SessionState::Ready,
            SessionState::Running,
        ] {
            let n = c
                .assignments
                .iter()
                .filter(|a| live.dot_status(a) == k)
                .count();
            if n > 0 {
                any = true;
                marks = marks.push(
                    row![components::state_mark(k), t(n.to_string(), T_META, FG_2)]
                        .spacing(SP1)
                        .align_y(Alignment::Center),
                );
            }
        }
        if !any {
            let l = match c.assignments.len() {
                0 => "no sessions".to_string(),
                n => format!("{n} {}", SessionState::Done.label()),
            };
            marks = marks.push(t(l, T_META, FG_3));
        }
        let removable = !c.general
            && !c.assignments.iter().any(|a| {
                live.info_of(&a.id).is_some_and(|info| {
                    matches!(
                        info.status,
                        protoagent_protocol::Status::Running
                            | protoagent_protocol::Status::Restarting
                    )
                })
            });
        let mut right = row![marks].spacing(SP2).align_y(Alignment::Center);
        if removable {
            let forget = Msg::Nav(NavMsg::ForgetOpen(c.key(), c.name.clone()));
            right = right.push(components::icon_btn_s(
                components::ICON_TRASH,
                Kind::Quiet,
                forget,
            ));
        }
        let star: El = area(
            components::icon(
                if pinned {
                    components::ICON_STAR_ON
                } else {
                    components::ICON_STAR
                },
                13.0,
                if pinned { FG_2 } else { FG_3 },
            ),
            false,
            Msg::Session(SessionMsg::PinProject(c.key())),
        )
        .into();
        let title: El = if app.has_fleet() {
            row![
                semi(c.name.clone(), T_BODY, FG),
                t("on", T_BODY, FG_3),
                t(app.node_host(&c.node), T_BODY, FG_2).font(MONO),
            ]
            .spacing(SP_S)
            .align_y(Alignment::Center)
            .into()
        } else {
            semi(c.name.clone(), T_BODY, FG).into()
        };
        list.push(pick_row(
            star,
            title,
            id_text(tilde_remote(&c.path, &c.node)).into(),
            right.into(),
            i == sel,
            Some(f(FleetMsg::ProjectsPick(i))),
        ));
    }
    if list.is_empty() {
        list.push(
            container(t(format!("No project matches “{filter}”"), T_BODY, FG_2))
                .padding(SP3)
                .into(),
        );
    }

    let create_btn = iced::widget::button(
        row![
            components::icon(components::ICON_PLUS, theme::ICON_BTN_S, FG_2),
            t("Add / create project", T_BODY, FG),
            t("›", T_META, FG_3),
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .style(|_, s| iced::widget::button::Style {
        background: matches!(s, iced::widget::button::Status::Hovered)
            .then_some(iced::Background::Color(theme::HOVER)),
        border: iced::Border {
            radius: theme::R_S.into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .on_press(f(FleetMsg::ProjectsCreateStep(true)));

    let actions = row![
        folder_btn("Open folder…", f(FleetMsg::ProjectsBrowse)),
        space::horizontal(),
        create_btn,
    ]
    .align_y(Alignment::Center);

    let list_el: El = if list.len() > 6 {
        container(components::scroll(components::boxed_list(list)))
            .height(PROJECTS_LIST_MAX_H)
            .into()
    } else {
        components::boxed_list(list)
    };
    let body = column![
        input("Filter projects…", filter, false)
            .id(PROJECTS_INPUT)
            .on_input(|s| Msg::Fleet(FleetMsg::ProjectsFilter(s)))
            .on_submit(f(FleetMsg::Enter)),
        list_el,
        actions,
    ]
    .spacing(SP3);

    let picked = rows.get(sel);
    let open_label = picked.map_or_else(|| "Open".to_string(), |c| format!("Open {}", c.name));
    let open_btn = btn(
        &open_label,
        Kind::Primary,
        false,
        Some("Enter"),
        f(FleetMsg::ProjectsOpenSelected),
    )
    .on_press_maybe(picked.map(|_| f(FleetMsg::ProjectsOpenSelected)));
    let foot = row![
        hints(&[("↑↓", "select"), ("Tab", "add / create")]),
        space::horizontal(),
        open_btn,
    ]
    .align_y(Alignment::Center);
    frame(
        "Projects".into(),
        true,
        body.into(),
        foot.into(),
        PROJECTS_DIALOG_W,
    )
}

/// Step 2 of the Projects dialog: create a new folder (local or remote), optional `git init`,
/// and open it; remote nodes also have an inline folder browser (`Request::ListDirs`).
fn projects_create<'a>(app: &'a App, form: &'a NewProjectForm) -> El<'a> {
    let f = Msg::Fleet;
    let back = iced::widget::button(
        row![t("‹", T_TITLE, FG_3), semi("All projects", T_BODY, FG_2)]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
    .padding(0)
    .style(|_, _| iced::widget::button::Style::default())
    .on_press(f(FleetMsg::ProjectsCreateStep(false)));

    let parent_shown = tilde_remote(&form.parent, &form.node);
    let mut name_col = column![input("my-service", &form.name, false)
        .id(PROJECT_NAME_INPUT)
        .on_input(|s| Msg::Fleet(FleetMsg::ProjectName(s)))
        .on_submit(f(FleetMsg::ProjectCreateSubmit)),]
    .spacing(SP1)
    .width(Length::Fill);
    if !form.name.trim().is_empty() && !parent_shown.trim().is_empty() {
        let base = parent_shown.trim_end_matches('/');
        name_col =
            name_col.push(t(format!("→ {base}/{}", form.name.trim()), T_META, FG_3).font(MONO));
    }

    let mut card = column![row![
        container(semi("Mode", T_META, FG)).width(SETUP_LABEL_W),
        components::seg(vec![
            (
                "Open existing".into(),
                !form.create_new,
                f(FleetMsg::ProjectMode(false)),
            ),
            (
                "Create new".into(),
                form.create_new,
                f(FleetMsg::ProjectMode(true)),
            ),
        ]),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center)]
    .spacing(SP3);
    if app.has_fleet() {
        let opts: Vec<(String, bool, Msg)> = app
            .node_ids()
            .into_iter()
            .filter(|id| id.is_local() || app.node_live(id))
            .map(|id| {
                let label = app.node_host(&id);
                let on = id == form.node;
                (label, on, f(FleetMsg::ProjectNode(id)))
            })
            .collect();
        if opts.len() > 1 {
            card = card.push(
                row![
                    container(semi("Node", T_META, FG)).width(SETUP_LABEL_W),
                    components::seg(opts),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            );
        }
    }

    let loc_label = if form.create_new {
        "Location"
    } else {
        "Folder"
    };
    let mut loc_input = input("~/projects", &parent_shown, true)
        .on_input(|s| Msg::Fleet(FleetMsg::ProjectParent(s)))
        .on_submit(f(FleetMsg::ProjectCreateSubmit))
        .width(Length::Fill);
    if !form.create_new {
        loc_input = loc_input.id(PROJECT_NAME_INPUT);
    }
    card = card.push(
        row![
            container(semi(loc_label, T_META, FG)).width(SETUP_LABEL_W),
            loc_input,
            folder_btn("Browse…", f(FleetMsg::ProjectBrowseParent)),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    );

    if let Some(b) = &form.browser {
        let mut brow_head = row![
            t(tilde_remote(&b.path, &form.node), T_META, FG_2).font(MONO),
            space::horizontal(),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center);
        if let Some(up) = &b.parent {
            brow_head = brow_head.push(btn(
                "Up",
                Kind::Quiet,
                true,
                None,
                f(FleetMsg::ProjectRemoteBrowse(up.clone())),
            ));
        }
        brow_head = brow_head.push(btn(
            "Close",
            Kind::Quiet,
            true,
            None,
            f(FleetMsg::ProjectRemoteClose),
        ));

        let mut brow_col = column![brow_head].spacing(SP2);
        if let Some(err) = &b.error {
            brow_col = brow_col.push(node_word(err.clone(), NodeTone::Err));
        } else if b.loading && b.dirs.is_empty() {
            brow_col = brow_col.push(t("Loading folders…", T_META, FG_3));
        } else {
            let mut dir_rows: Vec<El> = Vec::new();
            let base = b.path.trim_end_matches('/');
            for d in &b.dirs {
                let next = if base.is_empty() {
                    format!("/{d}")
                } else {
                    format!("{base}/{d}")
                };
                dir_rows.push(
                    area(
                        row![
                            components::icon(components::ICON_FOLDER, theme::ICON_BTN_S, FG_3),
                            t(d.clone(), T_BODY, FG),
                        ]
                        .spacing(SP2)
                        .align_y(Alignment::Center)
                        .padding([SP1, SP2]),
                        false,
                        f(FleetMsg::ProjectRemoteBrowse(next)),
                    )
                    .width(Length::Fill)
                    .into(),
                );
            }
            if dir_rows.is_empty() {
                dir_rows.push(
                    container(t("No subfolders here", T_META, FG_3))
                        .padding(SP2)
                        .into(),
                );
            }
            let dirs_el: El = if dir_rows.len() > 5 {
                container(components::scroll(components::boxed_list(dir_rows)))
                    .height(REMOTE_BROWSER_MAX_H)
                    .into()
            } else {
                components::boxed_list(dir_rows)
            };
            brow_col = brow_col.push(dirs_el);
            brow_col = brow_col.push(
                row![
                    btn(
                        if form.create_new {
                            "Use as parent"
                        } else {
                            "Select folder"
                        },
                        Kind::Normal,
                        true,
                        None,
                        f(FleetMsg::ProjectRemotePickParent(b.path.clone())),
                    ),
                    btn(
                        "Open as project",
                        Kind::Quiet,
                        true,
                        None,
                        f(FleetMsg::ProjectRemoteOpenFolder(b.path.clone())),
                    ),
                ]
                .spacing(SP2),
            );
        }
        card = card.push(boxed(brow_col, RAISED, LINE_2, R_M).padding(SP2));
    }

    if form.create_new {
        card = card
            .push(
                row![
                    container(semi("Name", T_META, FG_3)).width(SETUP_LABEL_W),
                    name_col,
                ]
                .spacing(SP2)
                .align_y(Alignment::Start),
            )
            .push(
                row![
                    container(semi("Description", T_META, FG_3)).width(SETUP_LABEL_W),
                    input("Optional short note", &form.desc, false)
                        .on_input(|s| Msg::Fleet(FleetMsg::ProjectDesc(s)))
                        .on_submit(f(FleetMsg::ProjectCreateSubmit))
                        .width(Length::Fill),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            )
            .push(
                row![
                    container(semi("Git repo", T_META, FG_3)).width(SETUP_LABEL_W),
                    components::seg(vec![
                        (
                            "Init git".into(),
                            form.init_git,
                            f(FleetMsg::ProjectInitGit(true))
                        ),
                        (
                            "None".into(),
                            !form.init_git,
                            f(FleetMsg::ProjectInitGit(false))
                        ),
                    ]),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            );
    }

    if let Some(err) = &form.error {
        card = card.push(node_word(err.clone(), NodeTone::Err));
    }

    let body = column![
        back,
        components::boxed_list(vec![container(card).padding(SP3).into()]),
    ]
    .spacing(SP3);

    let can_submit = if form.create_new {
        !form.parent.trim().is_empty() && !form.name.trim().is_empty()
    } else {
        !form.parent.trim().is_empty()
    };
    let submit_label = if form.create_new {
        "Create & open".to_string()
    } else if app.has_fleet() {
        format!("Open on {}", app.node_host(&form.node))
    } else {
        "Open project".to_string()
    };
    let create_btn = btn(
        &submit_label,
        Kind::Primary,
        false,
        Some("Enter"),
        f(FleetMsg::ProjectCreateSubmit),
    )
    .on_press_maybe(can_submit.then(|| f(FleetMsg::ProjectCreateSubmit)));

    let foot = row![hints(&[("Esc", "back")]), space::horizontal(), create_btn,]
        .align_y(Alignment::Center);
    frame(
        "Add project".into(),
        true,
        body.into(),
        foot.into(),
        PROJECTS_DIALOG_W,
    )
}
