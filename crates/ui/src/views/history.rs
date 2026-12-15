use super::*;
use crate::data::SessionState;
use components::{ag, btn, fit, icon_btn_s, list_row, state_mark, t, Kind, ICON_TRASH};
use theme::{FG, FG_3, SANS, SP2, T_BODY, T_META};

fn turns_cell<'a>(n: u32) -> El<'a> {
    let label = match n {
        0 => String::new(),
        1 => "1 turn".into(),
        n => format!("{n} turns"),
    };
    container(t(label, T_META, FG_3))
        .width(68)
        .align_x(iced::alignment::Horizontal::Right)
        .into()
}

/// Closed sessions first (newest first; Open brings the same session back), then agent
/// conversations not bound to any session (Open = resume as a new one).
/// The first `n` as `list_row`s; a click on the row does what its button does.
pub(super) fn history(p: &ProjectState, n: usize) -> Vec<El<'_>> {
    let show_turns = p
        .closed
        .iter()
        .any(|a| p.turns.get(&a.agent_session_id).copied().unwrap_or(0) > 0)
        || p.history.iter().any(|(_, s)| s.turns > 0);
    let closed = p.closed.iter().map(move |a| {
        let open = Msg::Session(SessionMsg::Reopen {
            project: p.key(),
            session: p.key().session(&a.id),
        });
        let turns = p.turns.get(&a.agent_session_id).copied().unwrap_or(0);
        let mut right = row![].spacing(SP2).align_y(Alignment::Center);
        if show_turns {
            right = right.push(turns_cell(turns));
        }
        right = right
            .push(
                container(t(
                    if a.moved_to.is_empty() {
                        format!("closed {}", data::rel_time(&a.updated_at))
                    } else {
                        format!("moved to {}", a.moved_to)
                    },
                    T_META,
                    FG_3,
                ))
                .width(120),
            )
            .push(icon_btn_s(
                ICON_TRASH,
                Kind::Quiet,
                Msg::Modal(ModalMsg::Delete {
                    project: p.key(),
                    session: p.key().session(&a.id),
                    name: super::project::session_label(p, a).0,
                }),
            ))
            .push(btn("Open", Kind::Normal, true, None, open.clone()));
        list_row(
            ag(&a.agent),
            fit(super::project::session_label(p, a).0, T_BODY, FG, SANS),
            None,
            right.into(),
            open,
        )
    });
    let found = p.history.iter().map(move |(agent, s)| {
        let adopt = |fork| {
            Msg::Session(SessionMsg::Adopt {
                project: p.key(),
                agent: agent.clone(),
                conversation: s.id.clone(),
                title: s.title.clone(),
                fork,
            })
        };
        let forks = p.profiles.iter().any(|x| &x.name == agent && x.forks);
        // a live conversation is never opened as a second copy — Fork only
        let (act, press): (El, Msg) = match (s.busy, forks) {
            (false, _) => (
                btn("Open", Kind::Normal, true, None, adopt(false)).into(),
                adopt(false),
            ),
            (true, true) => (
                btn("Fork", Kind::Normal, true, None, adopt(true)).into(),
                adopt(true),
            ),
            (true, false) => (t("in use", T_META, FG_3).into(), Msg::Noop),
        };
        let when: El = match &s.live_in {
            Some(host) => row![
                state_mark(SessionState::Running),
                t(format!("running in {host}"), T_META, FG_3)
            ]
            .spacing(theme::SP_S)
            .align_y(Alignment::Center)
            .into(),
            None => t(data::rel_secs(s.updated), T_META, FG_3).into(),
        };
        let title = if s.title.is_empty() {
            "(untitled)".to_string()
        } else {
            s.title.clone()
        };
        // a live conversation is not deleted under its process
        let delete: El = if !s.busy {
            icon_btn_s(
                ICON_TRASH,
                Kind::Quiet,
                Msg::Modal(ModalMsg::DeleteConversation {
                    project: p.key(),
                    agent: agent.clone(),
                    conversation: s.id.clone(),
                    title: title.clone(),
                }),
            )
            .into()
        } else {
            space::horizontal().width(theme::H_CTL_S).into()
        };
        let mut right = row![].spacing(SP2).align_y(Alignment::Center);
        if show_turns {
            right = right.push(turns_cell(s.turns));
        }
        right = right
            .push(container(when).width(120))
            .push(delete)
            .push(act);
        list_row(
            ag(agent),
            fit(title, T_BODY, FG, SANS),
            None,
            right.into(),
            press,
        )
    });
    closed.chain(found).take(n).collect()
}
