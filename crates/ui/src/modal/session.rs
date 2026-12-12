//! Session modal bodies: pin, rename, merge, delete and move.

use super::*;
use iced::widget::column;

pub(super) fn pin_body<'a>(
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

pub(super) fn rename_body<'a>(
    project: &ProjectKey,
    session: &SessionKey,
    f: &Fields,
) -> Element<'a, Msg> {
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

pub(super) fn merge_body<'a>(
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

pub(super) fn delete_body<'a>(
    project: &ProjectKey,
    session: &SessionKey,
    name: &str,
) -> Element<'a, Msg> {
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

pub(super) fn delete_conversation_body<'a>(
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

pub(super) fn move_body<'a>(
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
