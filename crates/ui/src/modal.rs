//! Модалки (SPEC 4.6, прототип `.modal`): Pin / Delete / Budget / Init.
//! Esc или клик мимо — закрыть.

use iced::widget::{column, container, mouse_area, opaque, row, scrollable, space, text_input};
use iced::{Alignment, Element, Length, Padding};
use protoagent_ui_lib::components::{self, boxed, btn, hline, kbd, semi, t, Kind as B};
use protoagent_ui_lib::theme::{
    self, CANVAS, FG, FG_2, FG_3, LINE, LINE_2, OVERLAY, R_L, R_M, SP1, SP2, SP3, SP5, SP_S, SP_XS,
    T_BODY, T_META, T_TITLE,
};

use crate::{
    ModalMsg, Msg, NavMsg, PrMsg, ProjectKey, RoleMsg, RunMsg, SessionKey, SessionMsg, ViewMsg,
};
use protoagent_protocol::RunVerb;

pub const INPUT_ID: &str = "modal-input";

#[derive(Debug, Clone)]
pub enum Kind {
    Pin {
        project: ProjectKey,
        session: SessionKey,
        /// куда сохранится роль (показывается пользователю)
        dest: String,
    },
    Delete {
        project: ProjectKey,
        session: SessionKey,
        name: String,
    },
    DeleteConversation {
        project: ProjectKey,
        agent: String,
        conversation: String,
        title: String,
    },
    Rename {
        project: ProjectKey,
        session: SessionKey,
    },
    Budget {
        project: ProjectKey,
        session: SessionKey,
        agent: String,
        peak_mb: u64,
        limit: Option<String>,
        high: String,
        max: String,
    },
    Init {
        project: ProjectKey,
    },
    /// настройки запуска новых сессий claude
    Launch {
        agent: String,
    },
    /// the `?` key sheet
    Keys,
    /// role editor (mockup `.drawer`); role None: a new role
    Role {
        project: ProjectKey,
        role: Option<String>,
        agents: Vec<String>,
    },
    /// confirm an irreversible merge
    Merge {
        /// the node that merges
        node: crate::NodeId,
        url: String,
        number: u32,
        title: String,
        detail: protoagent_core::github::PrDetail,
    },
    /// `RunStart` answered `ERR_UNTRUSTED`: the commands to confirm before running
    Trust {
        project: ProjectKey,
        pipeline: String,
        /// the daemon's text: a line, then one command per line
        commands: String,
    },
    /// Reject… at a gate: the reason goes to the step it returns to
    Reject {
        project: ProjectKey,
        run: String,
    },
    /// Remove… on a project row
    Forget {
        project: ProjectKey,
        name: String,
    },
    /// Delete run…
    RunDelete {
        project: ProjectKey,
        run: String,
    },
    /// Move to this machine… on a remote session; the local path is `Fields::name`
    Move {
        project: ProjectKey,
        session: SessionKey,
        name: String,
        /// what the move carries; None while the source answers
        plan: Option<protoagent_protocol::MovePlan>,
        /// None: not started; Some((i, detail)): `MOVE_STEPS[i]` is running
        step: Option<(usize, String)>,
        /// the plan or the move failed: why
        error: Option<String>,
    },
}

/// What a move does, in order; the dialog shows the running one.
pub const MOVE_STEPS: [&str; 3] = [
    "Stop and pack on {node}",
    "Copy to this machine",
    "Start here",
];

/// Поля ввода модалки: имя (Pin/Init) и описание (Init).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fields {
    pub name: String,
    pub desc: String,
    /// role editor
    pub agent: String,
    pub worktree: bool,
    pub mem: String,
    /// role editor: permissions, model, effort and extra arguments
    pub launch: crate::persist::LaunchOpts,
    /// Delete was pressed once
    pub confirm: bool,
}

fn input<'a>(
    placeholder: &str,
    value: &str,
    on: fn(String) -> Msg,
) -> text_input::TextInput<'a, Msg> {
    text_input(placeholder, value)
        .on_input(on)
        .size(T_BODY)
        .padding([SP_S, SP3])
        .style(|_, s| components::input_style(s))
}

fn label<'a>(s: &str) -> Element<'a, Msg> {
    t(s.to_string(), T_META, FG_2).into()
}

/// Абзац из цветных кусков с переносом по словам.
fn para<'a>(parts: Vec<(String, iced::Color)>) -> Element<'a, Msg> {
    let spans: Vec<iced::widget::text::Span<'a, Msg, iced::Font>> = parts
        .into_iter()
        .map(|(s, c)| iced::widget::span(s).color(c))
        .collect();
    iced::widget::rich_text(spans)
        .size(T_BODY)
        .line_height(1.6)
        .into()
}

fn method_name(method: Option<&str>) -> &'static str {
    match method {
        Some("SQUASH") => "squash",
        Some("REBASE") => "rebase",
        _ => "merge commit",
    }
}

fn buttons<'a>(cancel: &str, ok: Element<'a, Msg>) -> Element<'a, Msg> {
    row![
        iced::widget::space::horizontal(),
        btn(cancel, B::Normal, false, None, Msg::Modal(ModalMsg::Close)),
        ok,
    ]
    .spacing(SP2)
    .into()
}

pub fn view<'a>(
    kind: &Kind,
    f: &Fields,
    launch: &crate::persist::LaunchOpts,
    prompt: &'a iced::widget::text_editor::Content,
    keys: &crate::keys_table::Keymap,
    agy_models: &[(String, String)],
    custom_agents: &[String],
) -> Element<'a, Msg> {
    let body: Element<'a, Msg> = match kind {
        Kind::Role { role, agents, .. } => {
            return role_drawer(role.is_some(), agents, f, prompt, agy_models, custom_agents)
        }
        Kind::Launch { agent } => launch_body(launch, agent, agy_models, custom_agents),
        Kind::Pin {
            project,
            session,
            dest,
        } => pin_body(project, session, dest, f),
        Kind::Rename { project, session } => rename_body(project, session, f),
        Kind::Merge {
            node,
            url,
            number,
            title,
            detail,
        } => merge_body(node, url, *number, title, detail),
        Kind::Delete {
            project,
            session,
            name,
        } => delete_body(project, session, name),
        Kind::DeleteConversation {
            project,
            agent,
            conversation,
            title,
        } => delete_conversation_body(project, agent, conversation, title),
        Kind::Budget {
            project,
            agent,
            peak_mb,
            limit,
            high,
            max,
            ..
        } => budget_body(project, agent, *peak_mb, limit.as_deref(), high, max),
        Kind::Keys => keys_sheet(keys),
        Kind::Trust {
            project,
            pipeline,
            commands,
        } => trust_body(project, pipeline, commands),
        Kind::Reject { project, run } => reject_body(project, run, f),
        Kind::RunDelete { project, run } => run_delete_body(project, run),
        Kind::Forget { project, name } => forget_body(project, name),
        Kind::Init { project } => init_body(project, f),
        Kind::Move {
            project,
            session,
            name,
            plan,
            step,
            error,
        } => move_body(project, session, name, plan.as_ref(), step, error, f),
    };

    let card = boxed(body, OVERLAY, LINE, R_L)
        .padding(match kind {
            Kind::Keys => 0.0,
            _ => SP5,
        })
        .width(match kind {
            Kind::Launch { .. } => 380,
            Kind::Keys => 640,
            Kind::Trust { .. } => 560,
            _ => 440,
        });
    let keys = matches!(kind, Kind::Keys);
    mouse_area(
        container(opaque(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(if keys {
                Alignment::Start
            } else {
                Alignment::Center
            })
            .padding(match kind {
                Kind::Keys => Padding::ZERO.top(120),
                _ => Padding::ZERO,
            })
            .style(|_| container::Style {
                background: Some(theme::SCRIM.into()),
                ..Default::default()
            }),
    )
    .on_press(Msg::Modal(ModalMsg::Close))
    .into()
}

fn pin_body<'a>(
    project: &ProjectKey,
    session: &SessionKey,
    dest: &str,
    f: &Fields,
) -> Element<'a, Msg> {
    let submit = Msg::Session(SessionMsg::Pin {
        project: project.clone(),
        session: session.clone(),
        name: f.name.clone(),
    });
    column![
        semi("Pin as role", T_TITLE, FG),
        para(vec![
            ("Save this ad-hoc session as a role in ".into(), FG_2),
            (dest.to_string(), FG),
            (
                ". The session takes its name and keeps its agent session id.".into(),
                FG_2
            ),
        ]),
        column![
            label("Name (unique within the folder)"),
            input("refactor-auth", &f.name, |m| Msg::Modal(ModalMsg::Name(m)))
                .id(INPUT_ID)
                .on_submit(submit.clone()),
        ]
        .spacing(SP1),
        buttons("Cancel", btn("Pin", B::Primary, false, None, submit).into()),
    ]
    .spacing(SP3)
    .into()
}

fn rename_body<'a>(project: &ProjectKey, session: &SessionKey, f: &Fields) -> Element<'a, Msg> {
    let submit = Msg::Session(SessionMsg::Rename {
        project: project.clone(),
        session: session.clone(),
        title: f.name.clone(),
    });
    column![
        semi("Rename session", T_TITLE, FG),
        column![
            label("Title (empty: the conversation's own title)"),
            input("", &f.name, |m| Msg::Modal(ModalMsg::Name(m)))
                .id(INPUT_ID)
                .on_submit(submit.clone()),
        ]
        .spacing(SP1),
        buttons(
            "Cancel",
            btn("Rename", B::Primary, false, None, submit).into()
        ),
    ]
    .spacing(SP3)
    .into()
}

fn merge_body<'a>(
    node: &crate::NodeId,
    url: &str,
    number: u32,
    title: &str,
    detail: &protoagent_core::github::PrDetail,
) -> Element<'a, Msg> {
    column![
        semi(format!("Merge PR #{number}?"), T_TITLE, FG),
        para(vec![
            (title.to_string(), FG),
            (
                format!(
                    " will be merged by {}. This cannot be undone.",
                    method_name(detail.method.as_deref())
                ),
                FG_2
            ),
        ]),
        buttons(
            "Cancel",
            btn(
                "Merge",
                B::Danger,
                false,
                None,
                Msg::Pr(PrMsg::MergeConfirm(
                    node.clone(),
                    url.to_string(),
                    detail.clone()
                ))
            )
            .into(),
        ),
    ]
    .spacing(SP3)
    .into()
}

fn delete_body<'a>(project: &ProjectKey, session: &SessionKey, name: &str) -> Element<'a, Msg> {
    column![
        semi("Delete session?", T_TITLE, FG),
        para(vec![
            (name.to_string(), FG),
            (
                " will be removed: assignment JSON, output log, artifacts, stats and the daemon session. The conversation itself stays in the agent's own store."
                    .into(),
                FG_2
            ),
        ]),
        buttons(
            "Cancel",
            btn("Delete", B::Danger, false, None, Msg::Session(SessionMsg::Delete {
                    project: project.clone(),
                    session: session.clone(),
                }))
                .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

fn delete_conversation_body<'a>(
    project: &ProjectKey,
    agent: &str,
    conversation: &str,
    title: &str,
) -> Element<'a, Msg> {
    column![
        semi("Delete conversation?", T_TITLE, FG),
        para(vec![
            (title.to_string(), FG),
            (
                format!(
                    " will be removed from {agent}'s own store. It cannot be resumed after that."
                ),
                FG_2
            ),
        ]),
        buttons(
            "Cancel",
            btn(
                "Delete",
                B::Danger,
                false,
                None,
                Msg::Session(SessionMsg::DeleteConversation {
                    project: project.clone(),
                    agent: agent.to_string(),
                    conversation: conversation.to_string(),
                    title: title.to_string(),
                })
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

fn move_body<'a>(
    project: &ProjectKey,
    session: &SessionKey,
    name: &str,
    plan: Option<&protoagent_protocol::MovePlan>,
    step: &Option<(usize, String)>,
    error: &Option<String>,
    f: &Fields,
) -> Element<'a, Msg> {
    let node = project.node.to_string();
    // progress replaces the form: the steps in a RAISED card with a progress bar
    if let Some((cur, detail)) = step {
        let steps_col = column(MOVE_STEPS.iter().enumerate().map(|(i, s)| {
            let mut line = s.replace("{node}", &node);
            if i == *cur && !detail.is_empty() {
                line = format!("{line} · {detail}");
            }
            let (m, c) = match i.cmp(cur) {
                std::cmp::Ordering::Less => (
                    components::state_mark(crate::data::SessionState::Done),
                    FG_3,
                ),
                std::cmp::Ordering::Equal => (
                    components::state_mark(crate::data::SessionState::Running),
                    FG,
                ),
                std::cmp::Ordering::Greater => (
                    components::state_mark(crate::data::SessionState::Stopped),
                    FG_3,
                ),
            };
            row![
                container(m)
                    .width(crate::theme::SP4)
                    .center_x(crate::theme::SP4),
                t(line, T_BODY, c)
            ]
            .spacing(SP2)
            .align_y(Alignment::Center)
            .into()
        }))
        .spacing(SP2);
        let pct = ((*cur + 1) as f32 / MOVE_STEPS.len() as f32).clamp(0.1, 1.0);
        let fill_w = (pct * 100.0).round() as u16;
        let rest_w = 100u16.saturating_sub(fill_w).max(1);
        let bar = row![
            container(iced::widget::space::horizontal())
                .width(Length::FillPortion(fill_w))
                .height(4)
                .style(|_| components::surface(FG_2, iced::Color::TRANSPARENT, 2.0)),
            container(iced::widget::space::horizontal())
                .width(Length::FillPortion(rest_w))
                .height(4)
                .style(|_| components::surface(LINE_2, iced::Color::TRANSPARENT, 2.0)),
        ]
        .spacing(2);
        return column![
            semi(format!("Moving {name}"), T_TITLE, FG),
            container(column![steps_col, bar].spacing(SP3))
                .padding(SP3)
                .width(Length::Fill)
                .style(|_| components::surface(
                    crate::theme::RAISED,
                    iced::Color::TRANSPARENT,
                    R_L
                )),
            para(vec![(
                "You can close this; the move goes on and the session opens here when it starts."
                    .into(),
                FG_3,
            )]),
            buttons("Hide", iced::widget::space::horizontal().width(0).into()),
        ]
        .spacing(SP3)
        .into();
    }
    let mut what = vec![
        (name.to_string(), FG),
        (format!(" stops on {node} and continues here. "), FG_2),
    ];
    match plan {
        None => what.push(("Checking what it carries…".into(), FG_3)),
        Some(p) if p.branch.is_empty() => what.push((
            format!("Its conversation comes along; its code stays on {node}: the session has no worktree. "),
            FG_2,
        )),
        Some(p) => {
            what.push(("Its conversation and ".into(), FG_2));
            what.push((p.branch.clone(), FG));
            what.push((
                if p.dirty {
                    " come along; uncommitted changes as a WIP commit. "
                } else {
                    " come along. "
                }
                .into(),
                FG_2,
            ));
        }
    }
    if plan.is_some() {
        what.push((format!("The session on {node} goes to its History."), FG_2));
    }
    let remote = plan.map_or("", |p| p.remote.as_str());
    let repo = protoagent_core::github::parse_remote(remote)
        .map_or_else(|| remote.to_string(), |(o, r)| format!("{o}/{r}"));
    let submit = Msg::Session(SessionMsg::Move {
        project: project.clone(),
        session: session.clone(),
        dest: f.name.trim().to_string(),
    });
    let ok = plan.is_some() && !f.name.trim().is_empty();
    let mut c = column![
        semi("Move to this machine?", T_TITLE, FG),
        para(what),
        column![
            label(&if repo.is_empty() {
                "Local folder to continue in".to_string()
            } else {
                format!("Local clone of {repo}")
            }),
            input("/path/to/repo", &f.name, |m| Msg::Modal(ModalMsg::Name(m)))
                .id(INPUT_ID)
                .on_submit_maybe(ok.then(|| submit.clone())),
        ]
        .spacing(SP1),
    ]
    .spacing(SP3);
    if let Some(e) = error {
        c = c.push(para(vec![(format!("Move failed: {e}"), FG)]));
    }
    c.push(hline())
        .push(buttons(
            "Cancel",
            btn("Move", B::Primary, false, None, Msg::Noop)
                .on_press_maybe(ok.then_some(submit))
                .into(),
        ))
        .into()
}

fn trust_body<'a>(project: &ProjectKey, pipeline: &str, commands: &str) -> Element<'a, Msg> {
    // the daemon's first line says why; the rest are the commands, one per line
    let (why, list) = commands.split_once('\n').unwrap_or((commands, ""));
    let list = column(
        list.lines()
            .map(|l| t(l.trim().to_string(), T_META, FG).font(theme::MONO).into()),
    )
    .spacing(SP_XS);
    column![
        semi(format!("Trust the {pipeline} pipeline?"), T_TITLE, FG),
        para(vec![(why.to_string(), FG_2)]),
        boxed(scrollable(list).height(Length::Shrink), CANVAS, LINE, R_M)
            .padding([SP2, SP3])
            .width(Length::Fill)
            .max_height(240),
        para(vec![(
            "They run in this project's folder with your rights. You are asked again when the file or a step script changes."
                .into(),
            FG_2
        )]),
        buttons(
            "Cancel",
            btn(
                "Trust and run",
                B::Primary,
                false,
                None,
                Msg::Run(RunMsg::Start {
                    project: project.clone(),
                    pipeline: pipeline.to_string(),
                    trust: true,
                })
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

fn reject_body<'a>(project: &ProjectKey, run: &str, f: &Fields) -> Element<'a, Msg> {
    let submit = Msg::Run(RunMsg::Action {
        project: project.clone(),
        run: run.to_string(),
        verb: RunVerb::Reject,
        reason: f.name.clone(),
    });
    column![
        semi("Reject", T_TITLE, FG),
        para(vec![(
            "The run goes back to the step before the gate with this reason as feedback.".into(),
            FG_2
        )]),
        column![
            label("Reason"),
            input("what to change", &f.name, |m| Msg::Modal(ModalMsg::Name(m)))
                .id(INPUT_ID)
                .on_submit(submit.clone()),
        ]
        .spacing(SP1),
        buttons(
            "Cancel",
            btn("Reject", B::Primary, false, None, submit).into()
        ),
    ]
    .spacing(SP3)
    .into()
}

fn forget_body<'a>(project: &ProjectKey, name: &str) -> Element<'a, Msg> {
    column![
        row![
            components::icon(components::ICON_TRASH, 15.0, FG_2),
            semi("Remove project?", T_TITLE, FG),
        ]
        .spacing(SP2)
        .align_y(iced::Alignment::Center),
        para(vec![
            (name.to_string(), FG),
            (
                " leaves the project list. Its folder, sessions and history stay on disk; open the folder again to bring it back."
                    .into(),
                FG_2
            ),
        ]),
        hline(),
        buttons(
            "Cancel",
            btn(
                "Remove",
                B::Danger,
                false,
                None,
                Msg::Nav(NavMsg::Forget(project.clone()))
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

fn run_delete_body<'a>(project: &ProjectKey, run: &str) -> Element<'a, Msg> {
    column![
        semi("Delete run?", T_TITLE, FG),
        para(vec![
            (format!("Run {run}"), FG),
            (
                " will be removed with its step sessions, handoffs and history. Its worktree is removed too unless it holds unsaved work."
                    .into(),
                FG_2
            ),
        ]),
        buttons(
            "Cancel",
            btn(
                "Delete",
                B::Danger,
                false,
                None,
                Msg::Run(RunMsg::Delete {
                    project: project.clone(),
                    run: run.to_string(),
                })
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

fn budget_body<'a>(
    project: &ProjectKey,
    agent: &str,
    peak_mb: u64,
    limit: Option<&str>,
    high: &str,
    max: &str,
) -> Element<'a, Msg> {
    column![
        semi("Suggest a memory budget", T_TITLE, FG),
        para(vec![
            ("Observed peak over recorded runs: ".into(), FG_2),
            (format!("{peak_mb} MB"), FG),
            (format!(" (limit: {}).", limit.unwrap_or("none")), FG_2),
        ]),
        boxed(
            column![
                t(format!("memory.high = \"{high}\""), T_META, FG_2),
                row![
                    t(format!("memory.max  = \"{max}\""), T_META, FG_2),
                    t("  # peak + headroom", T_META, FG_3),
                ],
            ]
            .spacing(SP_XS),
            CANVAS,
            LINE,
            R_M,
        )
        .padding([SP2, SP3])
        .width(Length::Fill),
        para(vec![
            ("Will be written to the project profile ".into(), FG_2),
            (format!(".protoagent/agents.d/budget-{agent}.toml"), FG),
            (". Applies on next start.".into(), FG_2),
        ]),
        buttons(
            "Later",
            btn(
                "Apply in one click",
                B::Primary,
                false,
                None,
                Msg::Session(SessionMsg::BudgetApply {
                    project: project.clone(),
                    agent: agent.to_string(),
                    high: high.to_string(),
                    max: max.to_string(),
                })
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

fn init_body<'a>(project: &ProjectKey, f: &Fields) -> Element<'a, Msg> {
    let submit = Msg::Nav(NavMsg::InitProject {
        project: project.clone(),
        name: f.name.clone(),
        desc: f.desc.clone(),
    });
    column![
        semi("Initialize project", T_TITLE, FG),
        para(vec![
            ("No ".into(), FG_2),
            (".protoagent/".into(), FG),
            (" marker in ".into(), FG_2),
            (project.path.clone(), FG),
            (
                ". Create it — open a folder, see its sessions.".into(),
                FG_2
            ),
        ]),
        column![
            label("Name (prefilled from the folder name)"),
            input("name", &f.name, |m| Msg::Modal(ModalMsg::Name(m))).id(INPUT_ID),
        ]
        .spacing(SP1),
        column![
            label("Description (optional)"),
            input("…", &f.desc, |m| Msg::Modal(ModalMsg::Desc(m))).on_submit(submit.clone()),
        ]
        .spacing(SP1),
        buttons(
            "Cancel",
            btn("Initialize", B::Primary, false, None, submit).into()
        ),
    ]
    .spacing(SP3)
    .into()
}

/// `.drawer`: right edge, under the header. A click outside does nothing: it would lose the
/// prompt being written. Esc closes, as the mockup's button says.
fn role_drawer<'a>(
    edit: bool,
    agents: &[String],
    f: &Fields,
    prompt: &'a iced::widget::text_editor::Content,
    agy_models: &[(String, String)],
    custom_agents: &[String],
) -> Element<'a, Msg> {
    use components::{chip, Kind as K};
    use iced::widget::text_editor;
    use theme::SP4;
    let field = |name: &str, body: Element<'a, Msg>| -> Element<'a, Msg> {
        column![t(name, T_META, FG_2), body].spacing(SP1).into()
    };
    let border = |focused: bool| iced::Border {
        color: if focused { FG_3 } else { LINE_2 },
        width: 1.0,
        radius: R_M.into(),
    };
    let line = move |ph: &str, v: &str, on: fn(String) -> Msg| {
        text_input(ph, v)
            .on_input(on)
            .size(T_BODY)
            .padding([SP_S, SP3])
            .style(|_, s| components::input_style(s))
    };
    let mut pick = row![].spacing(SP1);
    for a in agents {
        pick = pick.push(chip(
            a,
            None,
            *a == f.agent,
            Msg::Role(RoleMsg::Agent(a.clone())),
        ));
    }
    let ok = !f.name.trim().is_empty() && protoagent_core::roles::mem_ok(&f.mem);
    let save = |label, kind, start| {
        btn(label, kind, false, None, Msg::Noop)
            .on_press_maybe(ok.then_some(Msg::Role(RoleMsg::Save { start })))
    };
    let mut foot = row![].spacing(SP2);
    if edit {
        let del = if f.confirm {
            "Delete for good"
        } else {
            "Delete role"
        };
        foot = foot.push(btn(del, K::Quiet, false, None, Msg::Role(RoleMsg::Delete)));
    }
    let card = boxed(
        column![
            row![
                semi(if edit { "Edit role" } else { "New role" }, T_TITLE, FG),
                space::horizontal(),
                btn("Esc", K::Quiet, true, None, Msg::Modal(ModalMsg::Close))
            ]
            .align_y(Alignment::Center)
            .padding([SP4, SP5]),
            hline(),
            scrollable(
                column![
                field(
                    "Name",
                    line("e.g. PR reviewer", &f.name, |m| Msg::Modal(ModalMsg::Name(m)))
                        .id(INPUT_ID)
                        .on_submit(Msg::Role(RoleMsg::Save { start: false }))
                        .into()
                ),
                field("Agent", pick.into()),
                field(
                    "Prompt",
                    column![
                        text_editor(prompt)
                            .placeholder("What this agent does every time it starts")
                            .on_action(|x| Msg::Role(RoleMsg::Prompt(x)))
                            .size(T_BODY)
                            .height(220)
                            .padding(SP2)
                            .style(move |_, s| text_editor::Style {
                                background: CANVAS.into(),
                                border: border(matches!(s, text_editor::Status::Focused { .. })),
                                placeholder: FG_3,
                                value: FG,
                                selection: LINE_2,
                            }),
                        t(
                            if crate::persist::agent_caps(&f.agent).user_prompt {
                                "Sent as the first message when a session starts from this role."
                            } else {
                                "This agent does not take a first message on the command line."
                            },
                            T_META,
                            FG_3
                        )
                    ]
                    .spacing(SP1)
                    .into()
                ),
                chip(
                    "Run in its own git worktree",
                    None,
                    f.worktree,
                    Msg::Role(RoleMsg::Worktree(!f.worktree))
                ),
                field(
                    "Memory limit",
                    line("no limit — 4G, 512M", &f.mem, |x| Msg::Role(RoleMsg::Mem(x))).into()
                ),
                agent_fields(
                    &f.agent,
                    &f.launch,
                    agy_models,
                    custom_agents,
                    |x| Msg::Role(RoleMsg::Launch(x)),
                    field,
                ),
                field(
                    "Extra arguments",
                    line("--add-dir ../shared", &f.launch.extra_args, |x| Msg::Role(RoleMsg::Extra(x)))
                        .font(theme::MONO)
                        .into()
                ),
            ]
                .spacing(SP4)
                .padding([SP4, SP5])
            )
            .height(Length::Fill),
            hline(),
            foot.push(space::horizontal())
                .push(save("Save", K::Normal, false))
                .push(save("Save & start", K::Primary, true))
                .padding([SP3, SP5]),
        ],
        OVERLAY,
        LINE_2,
        0.0,
    )
    .width(520)
    .height(Length::Fill);
    mouse_area(
        container(opaque(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::End)
            .padding(Padding::ZERO.top(theme::H_HEADER)),
    )
    .on_press(Msg::Noop)
    .into()
}

/// Chips that set one launch option; `on` says where the changed settings go.
fn launch_chips<'a>(
    launch: &crate::persist::LaunchOpts,
    opts: &[(&str, &str)],
    cur: &str,
    set: fn(&mut crate::persist::LaunchOpts, String),
    on: fn(crate::persist::LaunchOpts) -> Msg,
) -> Element<'a, Msg> {
    let mut r = row![].spacing(SP1);
    for (val, title) in opts {
        let mut n = launch.clone();
        set(&mut n, (*val).to_string());
        r = r.push(components::chip(title, None, cur == *val, on(n)));
    }
    r.wrap().vertical_spacing(SP1).into()
}

/// Model chips for an agent family (UI-owned labels; domain flags stay in `protoagent_core`).
fn model_chips(
    kind: crate::persist::AgentKind,
    agy_models: &[(String, String)],
) -> Vec<(String, String)> {
    use crate::persist::AgentKind;
    let pairs = |s: &[(&str, &str)]| -> Vec<(String, String)> {
        s.iter()
            .map(|(v, l)| ((*v).to_string(), (*l).to_string()))
            .collect()
    };
    match kind {
        AgentKind::Claude => pairs(&[
            ("", "Default"),
            ("opus", "Opus"),
            ("sonnet", "Sonnet"),
            ("haiku", "Haiku"),
            ("fable", "Fable"),
        ]),
        AgentKind::Agy => {
            let mut out = vec![(String::new(), "Default".into())];
            if agy_models.is_empty() {
                out.extend(pairs(&[
                    ("Gemini 4 Neon", "Neon"),
                    ("Gemini 4 Carbon", "Carbon"),
                    ("Gemini 4 Argon", "Argon"),
                    ("Gemini 3.8 Flash", "Flash"),
                ]));
            } else {
                out.extend(agy_models.iter().cloned());
            }
            out
        }
        AgentKind::Codex => pairs(&[
            ("", "Default"),
            ("gpt-5-codex", "GPT-5 Codex"),
            ("gpt-5", "GPT-5"),
        ]),
        AgentKind::Opencode | AgentKind::Generic => Vec::new(),
    }
}

/// One launch setting: its title, the options with the settings each one gives, and which one
/// is on now.
pub(crate) struct LaunchField {
    pub title: &'static str,
    pub opts: Vec<(String, crate::persist::LaunchOpts)>,
    pub cur: usize,
}

/// Model, effort, permissions, sandbox, and custom `--agent` that `agent` takes.
pub(crate) fn launch_fields(
    agent: &str,
    launch: &crate::persist::LaunchOpts,
    agy_models: &[(String, String)],
    custom_agents: &[String],
) -> Vec<LaunchField> {
    use crate::persist::{AgentKind, LaunchOpts, Perm};
    let kind = AgentKind::from_name(agent);
    let caps = kind.caps();
    let field =
        |title, opts: &[(&str, &str)], cur: &str, set: fn(&mut LaunchOpts, String)| LaunchField {
            title,
            opts: opts
                .iter()
                .map(|(val, label)| {
                    let mut n = launch.clone();
                    set(&mut n, (*val).to_string());
                    ((*label).to_string(), n)
                })
                .collect(),
            cur: opts.iter().position(|(v, _)| *v == cur).unwrap_or(0),
        };
    let perm = match launch.perm {
        Perm::Ask => "ask",
        Perm::AcceptEdits => "edits",
        Perm::Auto => {
            if caps.permissions.is_some_and(|p| p.auto_mode.is_some()) {
                "auto"
            } else {
                "edits"
            }
        }
        Perm::Bypass => "bypass",
    };
    let mut out = Vec::new();
    let models = model_chips(kind, agy_models);
    if caps.supports_model && !models.is_empty() {
        let refs: Vec<(&str, &str)> = models
            .iter()
            .map(|(v, l)| (v.as_str(), l.as_str()))
            .collect();
        out.push(field("Model", &refs, &launch.model, |o, v| o.model = v));
    }
    if caps.supports_effort {
        let opts: &[(&str, &str)] = if kind == AgentKind::Codex {
            &[
                ("", "Auto"),
                ("low", "Low"),
                ("medium", "Med"),
                ("high", "High"),
            ]
        } else {
            &[
                ("", "Auto"),
                ("low", "Low"),
                ("medium", "Med"),
                ("high", "High"),
                ("xhigh", "XHigh"),
                ("max", "Max"),
            ]
        };
        out.push(field("Effort", opts, &launch.effort, |o, v| o.effort = v));
    }
    if let Some(perms) = caps.permissions {
        let perm_opts: &[(&str, &str)] = if perms.auto_mode.is_some() {
            &[
                ("ask", "Ask"),
                ("edits", "Accept edits"),
                ("auto", "Auto"),
                ("bypass", "⚠ Bypass"),
            ]
        } else {
            &[
                ("ask", "Ask"),
                ("edits", "Accept edits"),
                ("bypass", "⚠ Bypass"),
            ]
        };
        out.push(field("Permissions", perm_opts, perm, |o, v| {
            o.perm = match v.as_str() {
                "ask" => Perm::Ask,
                "edits" => Perm::AcceptEdits,
                "auto" => Perm::Auto,
                _ => Perm::Bypass,
            }
        }));
    }
    if caps.supports_sandbox {
        out.push(field(
            "Sandbox",
            &[("off", "Off"), ("on", "Sandbox")],
            if launch.sandbox { "on" } else { "off" },
            |o, v| o.sandbox = v == "on",
        ));
    }
    if caps.supports_custom_agent && !custom_agents.is_empty() {
        let mut opts: Vec<(&str, &str)> = vec![("", "Default")];
        for name in custom_agents {
            opts.push((name.as_str(), name.as_str()));
        }
        out.push(field(
            "Agent profile",
            &opts,
            &launch.custom_agent,
            |o, v| o.custom_agent = v,
        ));
    }
    out
}

/// `launch_fields` as chips: the launch popover and role editor.
fn agent_fields<'a>(
    agent: &str,
    launch: &crate::persist::LaunchOpts,
    agy_models: &[(String, String)],
    custom_agents: &[String],
    on: fn(crate::persist::LaunchOpts) -> Msg,
    field: impl Fn(&'static str, Element<'a, Msg>) -> Element<'a, Msg>,
) -> Element<'a, Msg> {
    let mut c = column![].spacing(SP3);
    for f in launch_fields(agent, launch, agy_models, custom_agents) {
        let mut r = row![].spacing(SP1);
        for (i, (label, n)) in f.opts.into_iter().enumerate() {
            r = r.push(components::chip(&label, None, i == f.cur, on(n)));
        }
        c = c.push(field(f.title, r.wrap().vertical_spacing(SP1).into()));
    }
    c.into()
}

/// The `.lspop` of the mockup.
fn launch_body<'a>(
    launch: &crate::persist::LaunchOpts,
    agent: &str,
    agy_models: &[(String, String)],
    custom_agents: &[String],
) -> Element<'a, Msg> {
    use crate::persist::LaunchOpts as O;
    use components::{label, Kind as Btn};
    use iced::widget::Column;

    let field = |title: &'static str, body: Element<'a, Msg>| -> Element<'a, Msg> {
        column![label(title), body].spacing(SP1).into()
    };
    let chips = |opts: &[(&str, &str)], cur: &str, set: fn(&mut O, String)| {
        launch_chips(launch, opts, cur, set, |m| Msg::View(ViewMsg::SetLaunch(m)))
    };
    let entry = |hint: &'static str, value: &str, set: fn(&mut O, String)| {
        let o = launch.clone();
        text_input(hint, value)
            .on_input(move |v| {
                let mut n = o.clone();
                set(&mut n, v);
                Msg::View(ViewMsg::SetLaunch(n))
            })
            .on_submit(Msg::Modal(ModalMsg::Close))
            .size(T_BODY)
            .padding([SP1, SP3])
            .style(|_, s| text_input::Style {
                selection: theme::DECOR,
                ..components::input_style(s)
            })
    };

    let caps = crate::persist::agent_caps(agent);
    let mut c: Column<'a, Msg> = column![].spacing(SP3);
    if caps.supports_model || caps.supports_effort || caps.permissions.is_some() {
        c = c.push(agent_fields(
            agent,
            launch,
            agy_models,
            custom_agents,
            |m| Msg::View(ViewMsg::SetLaunch(m)),
            field,
        ));
    }
    c = c.push(field(
        "Working tree",
        chips(
            &[("shared", "Shared"), ("worktree", "New git worktree")],
            if launch.worktree {
                "worktree"
            } else {
                "shared"
            },
            |o, v| o.worktree = v == "worktree",
        ),
    ));
    if caps.headless {
        c = c.push(field(
            "View",
            chips(
                &[("pty", "Terminal"), ("headless", "Feed (experimental)")],
                if launch.headless { "headless" } else { "pty" },
                |o, v| o.headless = v == "headless",
            ),
        ));
    }
    if crate::persist::is_claude(agent) {
        c = c.push(field(
            "Settings",
            chips(
                &[
                    ("all", "User, project, local"),
                    ("none", "None: no hooks or plugins"),
                ],
                if launch.no_settings { "none" } else { "all" },
                |o, v| o.no_settings = v == "none",
            ),
        ));
    }
    let mem = launch.mem_max.trim();
    let mut limit = column![entry("no limit", &launch.mem_max, |o, v| o.mem_max = v)].spacing(SP1);
    if !mem.is_empty() && !protoagent_core::budgets::parse_size(mem).is_some_and(|b| b > 0) {
        limit = limit.push(t("Use a size such as 4G or 512M", T_META, FG_3));
    }
    c = c.push(field("Memory limit", limit.into()));
    if caps.user_prompt {
        c = c.push(field(
            "First message",
            entry(
                "Optional: sent to the agent right after start",
                &launch.prompt,
                |o, v| o.prompt = v,
            )
            .id(INPUT_ID)
            .into(),
        ));
    }
    c.push(field(
        "Extra arguments",
        entry("--add-dir ../shared", &launch.extra_args, |o, v| {
            o.extra_args = v
        })
        .font(theme::MONO)
        .into(),
    ))
    .push(
        row![
            btn(
                "Reset to project defaults",
                Btn::Quiet,
                true,
                None,
                Msg::View(ViewMsg::SetLaunch(O::default()))
            ),
            space::horizontal(),
            btn("Done", Btn::Normal, true, None, Msg::Modal(ModalMsg::Close))
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    )
    .into()
}

/// Two columns of key table groups, as the `.keys` overlay in the mockup.
fn keys_sheet<'a>(keys: &crate::keys_table::Keymap) -> Element<'a, Msg> {
    use components::label;
    use theme::SP4;
    let block = |(title, rows): (&'static str, Vec<(String, &'static str)>)| {
        let mut c = column![label(title)].spacing(SP1).width(Length::Fill);
        for (key, what) in rows {
            c = c.push(
                row![t(what, T_META, FG_2), space::horizontal(), kbd(&key)]
                    .align_y(Alignment::Center)
                    .padding([SP_XS, 0.0]),
            );
        }
        c
    };
    let mut grid = column![].spacing(SP4);
    let groups = keys.sheet();
    for pair in groups.chunks(2) {
        let mut r = row![].spacing(SP5);
        for g in pair {
            r = r.push(block(g.clone()));
        }
        if pair.len() == 1 {
            r = r.push(space::horizontal());
        }
        grid = grid.push(r);
    }
    column![
        row![
            semi("Keyboard", T_TITLE, FG),
            space::horizontal(),
            btn(
                "Esc",
                components::Kind::Quiet,
                true,
                None,
                Msg::Modal(ModalMsg::Close)
            )
        ]
        .align_y(Alignment::Center)
        .padding([SP3, SP4]),
        hline(),
        container(grid).padding(SP4)
    ]
    .into()
}
