use super::adapt;
use super::*;
use crate::data::SessionState;
use crate::persist;
use crate::ProjectTab;
use components::{
    boxed, btn, icon_btn_s, id, label, semi, session_row, state_block, t, tab, Block, Kind, RowCtx,
    Var,
};
use iced::widget::{column, text_input};
use iced::Color;
use protoagent_core::github::Status;
use protoagent_core::pipeline::{Run, RunState, StepState};
use protoagent_ui_lib::pipeline_view as pv;
use theme::{
    CANVAS, DECOR, FG, FG_2, FG_3, H_CTL, LINE, LINE_2, RAISED, R_L, R_M, R_PILL, SP1, SP2, SP3,
    SP4, SP5, T_BODY, T_META, T_PAGE,
};

pub(super) mod config;
mod runs;
use runs::*;
pub(super) use runs::{run_line, run_row, run_row_opt, run_state, run_title};

// ═══ project ═══

pub(super) fn project<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    // the node's own flag: this machine's HOME says nothing about a node or a fixture
    let key = p.key();
    let general = (app.node(&key.node).home.cards.iter()).any(|c| c.general && c.key() == key);
    let path_shown = if general {
        "~".to_string()
    } else {
        tilde(&p.path)
    };
    let title = row![
        semi(p.info.name.clone(), T_PAGE, FG),
        iced::widget::mouse_area(id(path_shown, FG_3))
            .on_press(Msg::Window(WindowMsg::CopyText(
                p.path.clone(),
                "path copied"
            )))
            .interaction(iced::mouse::Interaction::Pointer),
        space::horizontal(),
        btn(
            "Files",
            Kind::Quiet,
            false,
            None,
            Msg::Files(crate::FilesMsg::OpenAt(p.node.clone(), p.path.clone()))
        ),
        btn(
            "Open folder",
            Kind::Quiet,
            false,
            None,
            Msg::Window(WindowMsg::OpenUrl(p.path.clone()))
        ),
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);

    let cur = app.project_tab;
    let tabs = column![
        row![
            tab(
                "Sessions",
                Some(p.assignments.len()),
                cur == ProjectTab::Sessions,
                Msg::View(ViewMsg::ProjectTab(ProjectTab::Sessions))
            ),
            tab(
                "Roles",
                Some(p.roles.len()),
                cur == ProjectTab::Roles,
                Msg::View(ViewMsg::ProjectTab(ProjectTab::Roles))
            ),
            tab(
                "Pipelines",
                Some(p.pipelines.len()),
                cur == ProjectTab::Pipelines,
                Msg::View(ViewMsg::ProjectTab(ProjectTab::Pipelines))
            ),
            tab(
                "Config",
                Some(config::tab_count(p)),
                cur == ProjectTab::Config,
                Msg::View(ViewMsg::ProjectTab(ProjectTab::Config))
            ),
            tab(
                "History",
                Some(p.history.len() + p.closed.len()),
                cur == ProjectTab::History,
                Msg::View(ViewMsg::ProjectTab(ProjectTab::History))
            ),
        ]
        .spacing(SP1),
        components::hline(),
    ];

    let inline_run = (cur == ProjectTab::Pipelines)
        .then_some(app.runs.open_run.as_ref())
        .flatten()
        .filter(|(rk, _)| rk == &key)
        .map(|(_, rid)| rid.as_str());
    let body: El = if let Some(rid) = inline_run {
        super::run::run_inline(app, p, rid)
    } else {
        match cur {
            ProjectTab::Sessions => sessions(app, p),
            ProjectTab::Roles => roles(app, p),
            ProjectTab::Pipelines => super::run::pipelines(app, p),
            ProjectTab::Config => config::view(app, p),
            ProjectTab::History if p.history.is_empty() && p.closed.is_empty() => {
                state_block(Block::Empty {
                    title: "No agent sessions here".into(),
                    why:
                        "Conversations from the claude / opencode stores for this folder show up here."
                            .into(),
                    action: None,
                })
            }
            ProjectTab::History => {
                let mut inner = column![].spacing(0);
                for (i, r) in history(p, &app.rail.expanded_runs, usize::MAX)
                    .into_iter()
                    .enumerate()
                {
                    if i > 0 {
                        inner = inner.push(components::hline());
                    }
                    inner = inner.push(r);
                }
                boxed(inner, RAISED, Color::TRANSPARENT, R_L)
                    .padding(SP1)
                    .width(Length::Fill)
                    .into()
            }
        }
    };

    // the Pipelines tab scrolls its list and its detail apart
    if cur == ProjectTab::Pipelines && inline_run.is_none() {
        return column![title, tabs, body]
            .spacing(SP4)
            .padding(SP5)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
    }
    components::scroll(
        column![title, tabs, body]
            .spacing(SP4)
            .padding(SP5)
            .width(Length::Fill),
    )
}

/// Roles tab: search, order hint, one `list_row_w` per role.
fn roles<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let new = || {
        Msg::Role(RoleMsg::Edit {
            project: p.key(),
            role: None,
        })
    };
    let query = app.role_query_of(&p.key());
    let search = text_input("Search roles by name or prompt", query)
        .on_input(|x| Msg::Role(RoleMsg::Query(x)))
        .size(T_BODY)
        .padding([SP1, SP3])
        .width(260)
        .style(|_, s| components::input_style(s));
    let bar = boxed(
        row![
            search,
            t("running first, then starred", T_META, FG_3),
            space::horizontal(),
            btn("+ New role", Kind::Normal, false, None, new()),
        ]
        .spacing(SP3)
        .align_y(Alignment::Center),
        RAISED,
        Color::TRANSPARENT,
        R_L,
    )
    .padding(Padding {
        top: SP2,
        right: SP2,
        bottom: SP2,
        left: SP3,
    })
    .width(Length::Fill);
    let list = protoagent_core::roles::visible(&p.roles, query, |r| p.live_of(&r.id).is_some());
    let body: El = if p.roles.is_empty() {
        state_block(Block::Empty {
            title: "No roles yet".into(),
            why: "A role is a saved agent with a prompt: start it again any time.".into(),
            action: Some(("+ New role", new())),
        })
    } else if list.is_empty() {
        state_block(Block::Empty {
            title: format!("No roles match “{}”", query.trim()),
            why: "Search looks at names and prompts.".into(),
            action: Some(("+ New role", new())),
        })
    } else {
        let mut inner = column![].spacing(0);
        for (i, r) in list.into_iter().enumerate() {
            if i > 0 {
                inner = inner.push(components::hline());
            }
            inner = inner.push(role_row(app, p, r));
        }
        boxed(inner, RAISED, Color::TRANSPARENT, R_L)
            .padding(SP1)
            .width(Length::Fill)
            .into()
    };
    column![bar, body].spacing(SP3).into()
}

fn role_row<'a>(app: &'a App, p: &'a ProjectState, r: &'a protoagent_core::roles::Role) -> El<'a> {
    let failed = app.roles.failed.get(&r.id);
    let (project, role) = (p.key(), r.id.clone());
    let edit = Msg::Role(RoleMsg::Edit {
        project: project.clone(),
        role: Some(role.clone()),
    });
    let live = p.live_of(&r.id);
    let (state, go): (El, El) = match live {
        Some(a) => {
            let s = p.dot_status(a);
            (
                row![components::state_mark(s), components::state_word(s)]
                    .spacing(theme::SP_S)
                    .align_y(Alignment::Center)
                    .into(),
                icon_btn_s(
                    components::ICON_ARROW_RIGHT,
                    Kind::Quiet,
                    Msg::Session(SessionMsg::OpenTerminal {
                        project: p.key(),
                        session: p.key().session(&a.id),
                    }),
                )
                .into(),
            )
        }
        None => (
            match failed {
                Some(_) => row![
                    components::state_mark(SessionState::Error),
                    t("start failed", T_META, FG_2)
                ]
                .spacing(theme::SP_S)
                .align_y(Alignment::Center)
                .into(),
                None if app.roles.starting.contains(&r.id) => t("starting…", T_META, FG_3).into(),
                None => t(role_last_run(&r.last_run_at), T_META, FG_3).into(),
            },
            icon_btn_s(
                components::ICON_PLAY,
                Kind::Quiet,
                Msg::Role(RoleMsg::Start {
                    project: project.clone(),
                    role: role.clone(),
                }),
            )
            .into(),
        ),
    };
    let star = icon_btn_s(
        if r.star {
            components::ICON_STAR_ON
        } else {
            components::ICON_STAR
        },
        Kind::Quiet,
        Msg::Role(RoleMsg::Star { project, role }),
    );
    let edit_el = icon_btn_s(components::ICON_EDIT, Kind::Quiet, edit.clone());
    let refs = p
        .config
        .role_refs
        .get(&r.id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if failed.is_none() {
        if let Some(pills) = config::entity_ref_pills(&p.key(), refs) {
            let left = row![star, components::ag(&r.agent)]
                .spacing(SP2)
                .align_y(Alignment::Center);
            let mid = column![
                components::fit(r.name.clone(), T_BODY, FG, theme::SANS),
                components::fit(r.prompt.clone(), T_META, FG_3, theme::SANS),
                pills,
            ]
            .spacing(theme::SP_XS)
            .width(Length::Fill);
            let right = row![container(state).width(120), go, edit_el]
                .spacing(SP1)
                .align_y(Alignment::Center);
            return components::area(
                container(
                    row![left, mid, right]
                        .spacing(SP3)
                        .align_y(Alignment::Center),
                )
                .padding([SP2, SP3])
                .width(Length::Fill),
                false,
                edit,
            )
            .into();
        }
    }
    components::list_row_w(
        48.0,
        row![star, components::ag(&r.agent)]
            .spacing(SP2)
            .align_y(Alignment::Center)
            .into(),
        components::fit(r.name.clone(), T_BODY, FG, theme::SANS),
        // the start error replaces the prompt line until the next start
        Some(components::fit(
            failed.unwrap_or(&r.prompt).clone(),
            T_META,
            FG_3,
            theme::SANS,
        )),
        row![container(state).width(120), go, edit_el]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .into(),
        edit,
    )
}

fn role_last_run(rfc: &str) -> String {
    if rfc.is_empty() {
        "never run".into()
    } else {
        format!("ran {}", data::rel_time(rfc))
    }
}

fn sessions<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let mut c = column![newbar(app, p)].spacing(SP4);
    c = c.push(if p.assignments.is_empty() {
        state_block(Block::Empty {
            title: "No sessions yet".into(),
            why: "Pick an agent above and press Start — your first message goes straight into the agent TUI.".into(),
            action: None,
        })
    } else {
        table(app, p)
    });
    if !p.history.is_empty() || !p.closed.is_empty() {
        c = c.push(column![
            components::lhead(
                "Recent",
                Some(
                    btn(
                        "All history",
                        Kind::Quiet,
                        true,
                        None,
                        Msg::View(ViewMsg::ProjectTab(ProjectTab::History))
                    )
                    .into()
                )
            ),
            column(history(p, &app.rail.expanded_runs, 4)).spacing(theme::SP_XS),
        ]);
    }
    c.into()
}

/// `.newbar`: agent, launch settings and their summary, Start.
fn newbar<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let names: Vec<String> = p
        .profiles
        .iter()
        .filter(|x| x.pickable)
        .map(|x| x.name.clone())
        .collect();
    let selected = Some(app.launch.agent.clone()).filter(|a| names.contains(a));
    let agent = pick_list(names, selected, |m| Msg::View(ViewMsg::SetAgent(m)))
        .placeholder("agent")
        .text_size(T_BODY)
        .padding([theme::SP_S, SP3])
        .width(132)
        .style(|_, s| components::picker_style(s));
    let mut lsum = Row::new().spacing(SP1);
    for (l, risk) in launch_tags(&app.launch.opts, &app.launch.agent) {
        lsum = lsum.push(pill(l, risk));
    }
    boxed(
        row![
            t("New session", T_BODY, FG_2),
            agent,
            icon_btn_s(
                components::ICON_GEAR,
                Kind::Quiet,
                Msg::View(ViewMsg::OpenLaunch)
            ),
            lsum,
            space::horizontal(),
            btn(
                "Start",
                Kind::Normal,
                false,
                None,
                Msg::Session(SessionMsg::NewAdhoc {
                    project: p.key(),
                    agent: app.launch.agent.clone(),
                })
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
        RAISED,
        Color::TRANSPARENT,
        R_L,
    )
    .padding(Padding {
        top: SP2,
        right: SP2,
        bottom: SP2,
        left: SP3,
    })
    .width(Length::Fill)
    .into()
}

/// The `.lsum` tags of the launch settings: (text, risky). Mockup `renderLaunch`.
pub(super) fn launch_tags(o: &persist::LaunchOpts, agent: &str) -> Vec<(String, bool)> {
    let caps = persist::agent_caps(agent);
    let mut v = Vec::new();
    if caps.supports_model && !o.model.is_empty() {
        v.push((o.model.clone(), false));
    }
    if let Some(perms) = caps.permissions {
        match o.perm {
            persist::Perm::Ask => {}
            persist::Perm::AcceptEdits => v.push(("accept edits".into(), false)),
            persist::Perm::Auto => v.push((
                if perms.auto_mode.is_some() {
                    "auto"
                } else {
                    "accept edits"
                }
                .into(),
                false,
            )),
            persist::Perm::DontAsk => v.push((
                if perms.dont_ask_mode.is_some() {
                    "dontAsk"
                } else {
                    "accept edits"
                }
                .into(),
                false,
            )),
            persist::Perm::Bypass => v.push(("⚠ bypass".into(), true)),
        }
    }
    if caps.supports_sandbox && o.sandbox {
        v.push(("sandbox".into(), false));
    }
    if caps.supports_custom_agent && !o.custom_agent.is_empty() {
        v.push((format!("@{}", o.custom_agent), false));
    }
    if o.worktree {
        v.push(("worktree".into(), false));
    }
    if caps.headless && o.headless {
        v.push(("feed".into(), false));
    }
    if !o.mem_max.trim().is_empty() {
        v.push((format!("RAM {}", o.mem_max.trim()), false));
    }
    if caps.user_prompt && !o.prompt.trim().is_empty() {
        v.push(("first message".into(), false));
    }
    if !o.extra_args.trim().is_empty() {
        v.push(("+args".into(), false));
    }
    v
}

pub(super) fn pill<'a>(l: String, risk: bool) -> El<'a> {
    if risk {
        let label = l.trim_start_matches("⚠ ").to_string();
        return boxed(
            row![
                components::icon(components::ICON_WARN, 12.0, FG),
                t(label, T_META, FG),
            ]
            .spacing(theme::SP1)
            .align_y(Alignment::Center),
            theme::OVERLAY,
            DECOR,
            R_PILL,
        )
        .padding([theme::SP_XS, SP2])
        .into();
    }
    boxed(t(l, T_META, FG_2), Color::TRANSPARENT, LINE_2, R_PILL)
        .padding([theme::SP_XS, SP2])
        .into()
}

fn table<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    // the last column adds the `⋯` button
    let th = table_header(116.0 + H_CTL);
    let sel = app.inspected().map(|(_, a)| a.id.as_str());
    let mut tbl = column![th].spacing(SP1);
    let row_of = |a: &'a Assignment| table_row(app, p, a, sel == Some(a.id.as_str()));
    for item in items(&p.runs, &p.assignments) {
        tbl = tbl.push(match item {
            Item::Session(a) => row_of(a),
            Item::Run(r, step) => {
                let mut c = column![run_row(p, r, false)].spacing(theme::SP_XS);
                if let Some(a) = step {
                    c = c.push(container(row_of(a)).padding(Padding {
                        left: SP5,
                        ..Padding::ZERO
                    }));
                }
                c.into()
            }
        });
    }
    boxed(tbl, CANVAS, LINE, R_L)
        .padding(SP1)
        .width(Length::Fill)
        .into()
}

/// The header of a session table; column widths follow `session_row` Var::Standard, `last` is
/// the width of the state column plus whatever the table adds after the row.
pub(super) fn table_header<'a>(last: f32) -> Row<'a, Msg> {
    row![
        space::horizontal().width(SP2),
        label("Session").width(Length::Fill),
        label("Agent · branch").width(150),
        label("CPU · RAM").width(96),
        space::horizontal().width(last),
    ]
    .spacing(SP3)
    .padding([SP1, SP3])
}

/// What the state button does: Answer opens the peek, Restart resumes, Review opens the session's PR (its terminal when it has none).
pub(super) fn action(
    state: SessionState,
    project: ProjectKey,
    session: SessionKey,
    pr: Option<&Status>,
) -> Msg {
    match (state, pr) {
        (SessionState::Error, _) => Msg::Session(SessionMsg::Restart { project, session }),
        (SessionState::Waiting, _) => Msg::Queue(QueueMsg::Peek(session)),
        (SessionState::Ready, Some(s)) => Msg::Window(WindowMsg::OpenUrl(s.url.clone())),
        _ => Msg::Session(SessionMsg::OpenTerminal { project, session }),
    }
}

fn table_row<'a>(app: &'a App, p: &'a ProjectState, a: &'a Assignment, on: bool) -> El<'a> {
    let state = p.dot_status(a);
    let gh = app.own_pr(&p.key().node, a);
    let pr = gh.and_then(adapt::pr_view);
    let view = adapt::session_view(a, p.info_of(&a.id), state, Some(p), pr.as_ref());
    let row_el = session_row(
        &view,
        Var::Standard,
        RowCtx {
            on,
            num: None,
            show_num: false,
            end: None,
            right: None,
            project: "",
            press: Msg::Session(SessionMsg::Select {
                project: p.key(),
                session: p.key().session(&a.id),
            }),
            action: action(state, p.key(), p.key().session(&a.id), gh),
            terminal: app.open_click(p.key(), p.key().session(&a.id)),
        },
    );
    let session = p.key().session(&a.id);
    let at = Some((session.clone(), crate::app::MenuAt::Row));
    let menu_open = app.rail.row_menu == at;
    let more = crate::w::popover(
        icon_btn_s(
            components::ICON_MORE,
            Kind::Quiet,
            Msg::View(ViewMsg::RowMenu(if menu_open { None } else { at })),
        ),
        menu_open.then(|| row_menu(app, p, a, &a.effective_status(&p.daemon_status), true)),
        Msg::View(ViewMsg::RowMenu(None)),
    );
    let line = row![container(row_el).width(Length::Fill), more].align_y(Alignment::Center);
    let tint = app.tab_color(&session).and_then(theme::tag_tint);
    // the selection spans the whole row, `⋯` included
    container(line)
        .style(move |_| {
            if on {
                components::surface(theme::RAISED, theme::RAISED, theme::R_M)
            } else if let Some(c) = tint {
                components::surface(c, c, theme::R_M)
            } else {
                container::Style::default()
            }
        })
        .into()
}

/// The `⋯` popover: lifecycle, pin, limits, delete.
pub(super) fn row_menu<'a>(
    app: &App,
    p: &ProjectState,
    a: &Assignment,
    status: &str,
    // false on the pane header: Close and Delete are its own buttons there
    full: bool,
) -> El<'a> {
    let (project, session) = (p.key(), p.key().session(&a.id));
    let color = app.tab_color(&session);
    // another node is known: Move to… has somewhere to go
    let has_other_node = !app.fl.fleet.nodes.is_empty();
    let item = |l: &str, ic: Option<&'static str>, danger: bool, m: Msg| -> El<'a> {
        let tc = if danger { theme::ERR_T } else { FG };
        let ic_el: El<'a> = match ic {
            Some(svg) => components::icon(svg, 14.0, if danger { theme::ERR_T } else { FG_2 }),
            None => space::horizontal().width(14).into(),
        };
        components::area(
            row![ic_el, t(l.to_string(), T_BODY, tc)]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .padding([SP1, SP2]),
            false,
            m,
        )
        .width(Length::Fill)
        .into()
    };
    let restart = Msg::Session(SessionMsg::Restart {
        project: project.clone(),
        session: session.clone(),
    });
    // Close stops a live session and hides it; History reopens it
    let close = || {
        item(
            "Close",
            Some(components::ICON_CLOSE),
            false,
            Msg::Session(SessionMsg::Close {
                project: project.clone(),
                session: session.clone(),
            }),
        )
    };
    // `restarting` is alive too: the rail marks it running/waiting
    let mut lifecycle = if matches!(status, "running" | "restarting") {
        column![]
    } else if theme::is_failed(status) {
        column![item(
            "Restart (resume)",
            Some(components::ICON_RESTART),
            false,
            restart
        )]
    } else {
        column![item("Start", Some(components::ICON_PLAY), false, restart)]
    }
    .spacing(1);
    if full {
        lifecycle = lifecycle.push(close());
    }
    let mut c = column![].width(192).spacing(1);
    // the pane header's session is in a pane already: no Open needed there
    if full {
        c = c
            .push(item(
                "Open",
                Some(components::ICON_TERM),
                false,
                Msg::Session(SessionMsg::OpenTerminal {
                    project: project.clone(),
                    session: session.clone(),
                }),
            ))
            .push(container(components::hline()).padding([SP1, 0.0]));
    }
    c = c.push(
        column![
            lifecycle,
            item(
                "Rename…",
                Some(components::ICON_EDIT),
                false,
                Msg::Modal(ModalMsg::Rename {
                    project: project.clone(),
                    session: session.clone(),
                }),
            )
        ]
        .spacing(1),
    );
    if has_other_node {
        c = c.push(item(
            "Move to…",
            Some(components::ICON_ARROW_RIGHT),
            false,
            Msg::Modal(ModalMsg::Move {
                project: project.clone(),
                session: session.clone(),
            }),
        ));
    }
    if a.adhoc {
        c = c.push(item(
            "Pin as role…",
            Some(components::ICON_STAR),
            false,
            Msg::Modal(ModalMsg::Pin {
                project: project.clone(),
                session: session.clone(),
            }),
        ));
    }
    c = c
        .push(item(
            "Set limits",
            Some(components::ICON_GAUGE),
            false,
            Msg::View(ViewMsg::ShowLimits {
                project: project.clone(),
                session: session.clone(),
            }),
        ))
        .push(container(components::hline()).padding([SP1, 0.0]))
        .push(color_dots(&session, color));
    if full {
        c = c
            .push(container(components::hline()).padding([SP1, 0.0]))
            .push(item(
                if app.prefs.confirm_delete {
                    "Delete…"
                } else {
                    "Delete"
                },
                Some(components::ICON_TRASH),
                true,
                Msg::Modal(ModalMsg::Delete {
                    project,
                    session,
                    name: a.name.clone(),
                }),
            ));
    }
    boxed(c, theme::OVERLAY, LINE, R_L).padding(SP1).into()
}

/// The menu's colour tag row: ⊘ clears, a dot sets; the current one is ringed.
pub(super) fn color_dots<'a>(session: &SessionKey, current: Option<u8>) -> El<'a> {
    let dot = |c: Option<u8>| -> El<'a> {
        let fill = c.map_or(theme::RAISED, |i| theme::TAGS[i as usize]);
        let ring = if c == current { FG } else { LINE };
        let face = container(if c.is_none() {
            components::icon(components::ICON_CLOSE, 10.0, FG_2)
        } else {
            t("", theme::T_META, FG_2).into()
        })
        .center(16)
        .style(move |_| components::surface(fill, ring, 8.0));
        iced::widget::button(face)
            .padding(2)
            .style(|_, _| iced::widget::button::Style::default())
            .on_press(Msg::Session(SessionMsg::SetColor(session.clone(), c)))
            .into()
    };
    let mut r = row![dot(None)].spacing(SP1);
    for i in 0..theme::TAGS.len() as u8 {
        r = r.push(dot(Some(i)));
    }
    container(r).padding([SP1, SP2]).into()
}

/// Session label: conversation title (or name) and, for a role, its name on a second line.
pub(crate) fn session_label(p: &ProjectState, a: &Assignment) -> (String, Option<String>) {
    let title = Some(&a.title)
        .filter(|t| !t.is_empty())
        .or_else(|| p.titles.get(&a.agent_session_id))
        .filter(|t| !t.is_empty())
        .cloned()
        .unwrap_or_else(|| a.name.clone());
    (title, (!a.adhoc).then(|| format!("role · {}", a.name)))
}

#[cfg(test)]
#[path = "project_tests.rs"]
mod tests;
