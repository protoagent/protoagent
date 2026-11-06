use super::adapt;
use super::*;
use crate::data::SessionState;
use crate::persist;
use crate::ProjectTab;
use components::{
    boxed, btn, icon_btn, id, label, semi, session_row, state_block, t, tab, Block, Kind, RowCtx,
    Var,
};
use iced::widget::{column, text_input};
use iced::Color;
use protoagent_core::github::Status;
use theme::{
    CANVAS, DECOR, FG, FG_2, FG_3, H_CTL, LINE, LINE_2, RAISED, R_L, R_M, R_PILL, SP1, SP2, SP3,
    SP4, SP5, T_BODY, T_META, T_PAGE,
};

// ═══ project ═══

/// launch settings glyph (mockup `#ls-btn`)
const GEAR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="2.2"/><path d="M8 1.5v1.8M8 12.7v1.8M14.5 8h-1.8M3.3 8H1.5M12.6 3.4l-1.3 1.3M4.7 11.3l-1.3 1.3M12.6 12.6l-1.3-1.3M4.7 4.7L3.4 3.4"/></svg>"##;

pub(super) fn project<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let path_shown = if p.path == data::general_path() {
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
                "History",
                Some(p.history.len()),
                cur == ProjectTab::History,
                Msg::View(ViewMsg::ProjectTab(ProjectTab::History))
            ),
        ]
        .spacing(SP1),
        components::hline(),
    ];

    let body: El = match cur {
        ProjectTab::Sessions => sessions(app, p),
        ProjectTab::Roles => roles(app, p),
        ProjectTab::History if p.history.is_empty() => state_block(Block::Empty {
            title: "No agent sessions here".into(),
            why: "Conversations from the claude / opencode stores for this folder show up here."
                .into(),
            action: None,
        }),
        ProjectTab::History => column(history(p, usize::MAX)).spacing(theme::SP_XS).into(),
    };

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
        .style(|_, s| text_input::Style {
            background: CANVAS.into(),
            border: iced::Border {
                color: if matches!(s, text_input::Status::Focused { .. }) {
                    FG_3
                } else {
                    LINE_2
                },
                width: 1.0,
                radius: R_M.into(),
            },
            icon: FG_3,
            placeholder: FG_3,
            value: FG,
            selection: LINE_2,
        });
    let bar = row![
        search,
        t("running first, then ★", T_META, FG_3),
        space::horizontal(),
        btn("+ New role", Kind::Primary, false, None, new())
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);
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
        column(list.into_iter().map(|r| role_row(app, p, r)))
            .spacing(theme::SP_XS)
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
                btn(
                    "→",
                    Kind::Quiet,
                    true,
                    None,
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
            btn(
                "▶",
                Kind::Quiet,
                !app.roles.starting.contains(&r.id),
                None,
                Msg::Role(RoleMsg::Start {
                    project: project.clone(),
                    role: role.clone(),
                }),
            )
            .into(),
        ),
    };
    let star = components::area(
        t(if r.star { "★" } else { "☆" }, T_BODY, FG_2),
        false,
        Msg::Role(RoleMsg::Star { project, role }),
    );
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
        row![
            container(state).width(120),
            go,
            btn("✎", Kind::Quiet, true, None, edit.clone())
        ]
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
    if !p.history.is_empty() {
        c = c.push(column![
            lhead(
                "Recent",
                btn(
                    "All history",
                    Kind::Quiet,
                    true,
                    None,
                    Msg::View(ViewMsg::ProjectTab(ProjectTab::History))
                )
                .into()
            ),
            column(history(p, 4)).spacing(theme::SP_XS),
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
    let selected = Some(app.new_agent.clone()).filter(|a| names.contains(a));
    let agent = pick_list(names, selected, |m| Msg::View(ViewMsg::SetAgent(m)))
        .placeholder("agent")
        .text_size(T_BODY)
        .padding([theme::SP_S, SP3])
        .width(132)
        .style(|_, status| pick_list::Style {
            text_color: FG,
            placeholder_color: FG_3,
            handle_color: FG_3,
            background: CANVAS.into(),
            border: components::edge(
                if matches!(status, pick_list::Status::Opened { .. }) {
                    DECOR
                } else {
                    LINE_2
                },
                R_M,
            ),
        });
    let mut lsum = Row::new().spacing(SP1);
    for (l, risk) in launch_tags(&app.launch, &app.new_agent) {
        lsum = lsum.push(pill(l, risk));
    }
    boxed(
        row![
            t("New session", T_BODY, FG_2),
            agent,
            icon_btn(GEAR, Msg::View(ViewMsg::OpenLaunch)),
            lsum,
            space::horizontal(),
            btn(
                "Start",
                Kind::Primary,
                false,
                None,
                Msg::Session(SessionMsg::NewAdhoc {
                    project: p.key(),
                    agent: app.new_agent.clone(),
                })
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
        RAISED,
        LINE,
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
    let claude = persist::claude_only(agent);
    let mut v = Vec::new();
    if claude && !o.model.is_empty() {
        v.push((o.model.clone(), false));
    }
    if claude {
        match o.perm {
            persist::Perm::Ask => {}
            persist::Perm::AcceptEdits => v.push(("accept edits".into(), false)),
            persist::Perm::Bypass => v.push(("⚠ bypass".into(), true)),
        }
    }
    if o.worktree {
        v.push(("worktree".into(), false));
    }
    if !o.mem_max.trim().is_empty() {
        v.push((format!("RAM {}", o.mem_max.trim()), false));
    }
    if claude && !o.prompt.trim().is_empty() {
        v.push(("first message".into(), false));
    }
    if !o.extra_args.trim().is_empty() {
        v.push(("+args".into(), false));
    }
    v
}

pub(super) fn pill<'a>(l: String, risk: bool) -> El<'a> {
    boxed(
        t(l, T_META, if risk { FG } else { FG_2 }),
        Color::TRANSPARENT,
        if risk { DECOR } else { LINE_2 },
        R_PILL,
    )
    .padding([theme::SP_XS, SP2])
    .into()
}

/// `.lhead`: a section label with an action on the right
pub(super) fn lhead<'a>(l: &str, right: El<'a>) -> El<'a> {
    container(row![label(l.to_string()), space::horizontal(), right].align_y(Alignment::Center))
        .padding(Padding {
            top: SP3,
            right: SP1,
            bottom: SP1,
            left: SP1,
        })
        .into()
}

fn table<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    // column widths follow `session_row` Var::Standard; the last one adds the `⋯` button
    let th = row![
        space::horizontal().width(SP2),
        label("Session").width(Length::Fill),
        label("Agent · branch").width(150),
        label("CPU · RAM").width(96),
        space::horizontal().width(116.0 + H_CTL),
    ]
    .spacing(SP3)
    .padding([SP1, SP3]);
    let sel = app.inspected().map(|(_, a)| a.id.as_str());
    let mut tbl = column![th].spacing(theme::SP_XS);
    for a in &p.assignments {
        tbl = tbl.push(table_row(app, p, a, sel == Some(a.id.as_str())));
    }
    boxed(tbl, CANVAS, LINE, R_L)
        .padding(SP1)
        .width(Length::Fill)
        .into()
}

/// What the state button does: Answer opens the peek, Restart resumes, Review opens the session's PR (its terminal when it has none).
fn action(state: SessionState, p: &ProjectState, a: &Assignment, pr: Option<&Status>) -> Msg {
    let (project, session) = (p.key(), p.key().session(&a.id));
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
            right: None,
            project: "",
            press: Msg::Session(SessionMsg::Select {
                project: p.key(),
                session: p.key().session(&a.id),
            }),
            action: action(state, p, a, gh),
            terminal: Msg::Session(SessionMsg::OpenTerminal {
                project: p.key(),
                session: p.key().session(&a.id),
            }),
        },
    );
    let session = p.key().session(&a.id);
    let menu_open = app.row_menu.as_ref() == Some(&session);
    let more = crate::w::popover(
        btn(
            "⋯",
            Kind::Quiet,
            false,
            None,
            Msg::View(ViewMsg::RowMenu((!menu_open).then_some(session))),
        )
        .width(H_CTL)
        .padding(0),
        menu_open.then(|| row_menu(p, a, &a.effective_status(&p.daemon_status))),
        Msg::View(ViewMsg::RowMenu(None)),
    );
    let line = row![container(row_el).width(Length::Fill), more].align_y(Alignment::Center);
    // the selection spans the whole row, `⋯` included
    container(line)
        .style(move |_| {
            if on {
                components::surface(theme::RAISED, theme::RAISED, theme::R_M)
            } else {
                container::Style::default()
            }
        })
        .into()
}

/// The `⋯` popover: lifecycle, pin, limits, delete.
fn row_menu<'a>(p: &ProjectState, a: &Assignment, status: &str) -> El<'a> {
    let (project, session) = (p.key(), p.key().session(&a.id));
    let item = |l: &str, m: Msg| -> El<'a> {
        btn(l, Kind::Quiet, true, None, m)
            .width(Length::Fill)
            .into()
    };
    let restart = Msg::Session(SessionMsg::Restart {
        project: project.clone(),
        session: session.clone(),
    });
    let lifecycle = if status == "running" {
        item(
            "Stop",
            Msg::Session(SessionMsg::Stop {
                project: project.clone(),
                session: session.clone(),
            }),
        )
    } else if theme::is_failed(status) {
        item("Restart (resume)", restart)
    } else {
        item("Start", restart)
    };
    let mut c = column![lifecycle].width(180).spacing(1);
    if a.adhoc {
        c = c.push(item(
            "Pin as role…",
            Msg::Modal(ModalMsg::Pin {
                project: project.clone(),
                session: session.clone(),
            }),
        ));
    }
    c = c
        .push(item(
            "Set limits",
            Msg::View(ViewMsg::ShowLimits {
                project: project.clone(),
                session: session.clone(),
            }),
        ))
        .push(container(components::hline()).padding([SP1, 0.0]))
        .push(item(
            "Delete…",
            Msg::Modal(ModalMsg::Delete {
                project,
                session,
                name: a.name.clone(),
            }),
        ));
    boxed(c, RAISED, LINE, R_L).padding(SP1).into()
}

/// Подпись сессии: заголовок разговора (или имя) и, у роли, её имя второй строкой.
pub(super) fn session_label(p: &ProjectState, a: &Assignment) -> (String, Option<String>) {
    let title = p
        .titles
        .get(&a.agent_session_id)
        .filter(|t| !t.is_empty())
        .cloned()
        .unwrap_or_else(|| a.name.clone());
    (title, (!a.adhoc).then(|| format!("role · {}", a.name)))
}

#[cfg(test)]
mod tests {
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
        }];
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
            action(SessionState::Error, &p, &a, None),
            Msg::Session(SessionMsg::Restart { .. })
        ));
        assert!(matches!(
            action(SessionState::Waiting, &p, &a, None),
            Msg::Queue(QueueMsg::Peek(s)) if s == SessionKey::local("s1")
        ));
        assert!(matches!(
            action(SessionState::Ready, &p, &a, None),
            Msg::Session(SessionMsg::OpenTerminal { .. })
        ));
    }
}
