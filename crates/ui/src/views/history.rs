//! Project History list: closed sessions (pipeline steps grouped by run) and unadopted conversations.

use super::*;
use crate::data::SessionState;
use components::{ag, btn, fit, icon_btn_s, list_row, state_mark, t, Kind, ICON_TRASH};
use std::collections::BTreeSet;
use theme::{FG, FG_3, SANS, SANS_SEMI, SP2, SP4, T_BODY, T_META};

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

fn closed_row<'a>(p: &'a ProjectState, a: &'a Assignment, show_turns: bool) -> El<'a> {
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
}

enum ClosedEntry<'a> {
    Session(&'a Assignment),
    Run {
        id: &'a str,
        steps: Vec<&'a Assignment>,
    },
}

fn group_closed<'a>(closed: &'a [Assignment]) -> Vec<ClosedEntry<'a>> {
    let mut out = Vec::with_capacity(closed.len());
    let mut seen: Vec<&str> = Vec::new();
    for a in closed {
        if a.run.is_empty() {
            out.push(ClosedEntry::Session(a));
            continue;
        }
        if seen.contains(&a.run.as_str()) {
            continue;
        }
        seen.push(&a.run);
        let steps: Vec<&'a Assignment> = closed.iter().filter(|x| x.run == a.run).collect();
        out.push(ClosedEntry::Run { id: &a.run, steps });
    }
    out
}

/// Closed sessions first (newest first; pipeline steps grouped by run with a collapsible
/// chevron; Open brings the same session or run back), then agent conversations not bound
/// to any session (Open = resume as a new one).
/// The first `n` entries as rows; a click on the row does what its button does.
pub(super) fn history<'a>(
    p: &'a ProjectState,
    expanded_runs: &BTreeSet<(ProjectKey, String)>,
    n: usize,
) -> Vec<El<'a>> {
    let show_turns = p
        .closed
        .iter()
        .any(|a| p.turns.get(&a.agent_session_id).copied().unwrap_or(0) > 0)
        || p.history.iter().any(|(_, s)| s.turns > 0);
    let closed = group_closed(&p.closed)
        .into_iter()
        .map(move |entry| match entry {
            ClosedEntry::Session(a) => closed_row(p, a, show_turns),
            ClosedEntry::Run { id, steps } => {
                let key = p.key();
                let expanded = expanded_runs.contains(&(key.clone(), id.to_string()));
                let run = p.runs.iter().find(|r| r.id == id);
                let title = run.map_or(id, |r| super::project::run_title(p, r));
                let count = if steps.len() == 1 {
                    "1 step".to_string()
                } else {
                    format!("{} steps", steps.len())
                };
                let latest = steps
                    .iter()
                    .map(|a| a.updated_at.as_str())
                    .max()
                    .unwrap_or("");
                let toggle = Msg::Session(SessionMsg::ToggleRun(key.clone(), id.to_string()));
                let open = match run {
                    Some(_) => Msg::View(ViewMsg::OpenRun(key, id.to_string())),
                    None => toggle.clone(),
                };
                let mut right = row![].spacing(SP2).align_y(Alignment::Center);
                if show_turns {
                    let total_turns: u32 = steps
                        .iter()
                        .map(|a| p.turns.get(&a.agent_session_id).copied().unwrap_or(0))
                        .sum();
                    right = right.push(turns_cell(total_turns));
                }
                right = right
                    .push(
                        container(t(
                            format!("closed {}", data::rel_time(latest)),
                            T_META,
                            FG_3,
                        ))
                        .width(120),
                    )
                    .push(space::horizontal().width(theme::H_CTL_S))
                    .push(btn("Open", Kind::Normal, true, None, open.clone()));
                let lead = components::area(
                    container(components::chevron(expanded)).center_x(12),
                    false,
                    toggle,
                );
                let main = components::area(
                    row![
                        fit(title, T_BODY, FG, SANS_SEMI),
                        t(count, T_META, FG_3),
                        space::horizontal(),
                        right,
                    ]
                    .spacing(SP2)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                    false,
                    open,
                )
                .width(Length::Fill);
                let head = container(
                    row![lead, main]
                        .spacing(SP2)
                        .align_y(Alignment::Center)
                        .width(Length::Fill),
                )
                .height(theme::H_ROW)
                .padding([0.0, theme::SP3])
                .align_y(Alignment::Center);
                if !expanded {
                    return head.into();
                }
                let mut col = iced::widget::Column::new().spacing(0).push(head);
                for a in steps {
                    col = col.push(
                        container(closed_row(p, a, show_turns)).padding(Padding::ZERO.left(SP4)),
                    );
                }
                col.into()
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn closed_assign(id: &str, run: &str) -> Assignment {
        Assignment {
            id: id.into(),
            run: run.into(),
            ..Default::default()
        }
    }

    #[test]
    fn group_closed_groups_pipeline_steps_at_first_appearance() {
        let closed = vec![
            closed_assign("s1", ""),
            closed_assign("r1-a", "run-1"),
            closed_assign("s2", ""),
            closed_assign("r1-b", "run-1"),
            closed_assign("r2-a", "run-2"),
        ];
        let entries = group_closed(&closed);
        assert_eq!(entries.len(), 4);
        assert!(matches!(entries[0], ClosedEntry::Session(a) if a.id == "s1"));
        assert!(matches!(
            &entries[1],
            ClosedEntry::Run { id, steps }
                if *id == "run-1" && steps.iter().map(|a| a.id.as_str()).collect::<Vec<_>>() == ["r1-a", "r1-b"]
        ));
        assert!(matches!(entries[2], ClosedEntry::Session(a) if a.id == "s2"));
        assert!(matches!(
            &entries[3],
            ClosedEntry::Run { id, steps }
                if *id == "run-2" && steps.iter().map(|a| a.id.as_str()).collect::<Vec<_>>() == ["r2-a"]
        ));
    }
}
