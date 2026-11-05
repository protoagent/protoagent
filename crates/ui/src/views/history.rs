use super::*;
use crate::data::SessionState;
use components::{ag, btn, fit, list_row, state_mark, t, Kind};
use theme::{FG, FG_3, SANS, SP2, T_BODY, T_META};

/// Разговоры из хранилищ агентов, ещё не привязанные к заданию — Open = resume.
/// The first `n` as `list_row`s; a click on the row does what its button does.
pub(super) fn history(p: &ProjectState, n: usize) -> Vec<El<'_>> {
    p.history
        .iter()
        .take(n)
        .map(|(agent, s)| {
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
            list_row(
                ag(agent),
                fit(title, T_BODY, FG, SANS),
                None,
                row![container(when).width(120), act]
                    .spacing(SP2)
                    .align_y(Alignment::Center)
                    .into(),
                press,
            )
        })
        .collect()
}
