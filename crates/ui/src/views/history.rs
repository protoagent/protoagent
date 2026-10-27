use super::*;
use iced::widget::column;

/// Разговоры из хранилищ агентов, ещё не привязанные к заданию — Open = resume.
pub(super) fn history(p: &ProjectState) -> El<'_> {
    let mut rows = Column::new();
    for (i, (agent, s)) in p.history.iter().enumerate() {
        if i > 0 {
            rows = rows.push(w::hline(theme::BORDER_SOFT));
        }
        let adopt = |fork| Msg::AdoptSession {
            path: p.path.clone(),
            agent: agent.clone(),
            id: s.id.clone(),
            title: s.title.clone(),
            fork,
        };
        let forks = p.profiles.iter().any(|x| &x.name == agent && x.forks);
        // живой разговор не открываем второй копией — только Fork
        let action: El = match (s.busy, forks) {
            (false, _) => w::btn_text("Open", 11.5, B::Primary)
                .on_press(adopt(false))
                .into(),
            (true, true) => w::btn_text("Fork", 11.5, B::Normal)
                .on_press(adopt(true))
                .into(),
            (true, false) => w::t("in use", 11.0, theme::YELLOW).into(),
        };
        let when: El = match &s.live_in {
            Some(host) => row![
                w::dot("running"),
                w::t(format!("in {host}"), 12.0, theme::GREEN)
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
            None => w::t(data::rel_secs(s.updated), 12.0, theme::FG_DIM).into(),
        };
        rows = rows.push(
            row![
                container(w::tag(agent, false)).width(84),
                container(w::t(
                    if s.title.is_empty() {
                        "(untitled)".to_string()
                    } else {
                        short(&s.title, 90)
                    },
                    12.5,
                    theme::FG
                ))
                .width(Length::Fill),
                container(w::t(short(&s.id, 14), 11.0, theme::FG_FAINT)).width(120),
                container(when).width(150),
                container(action).width(90).align_x(Alignment::End),
            ]
            .spacing(10)
            .padding([8, 12])
            .align_y(Alignment::Center),
        );
    }
    column![
        container(
            row![
                w::h4("Agent sessions in this folder"),
                w::t(
                    "· from claude/opencode stores · Open resumes it here · Fork continues a live one as a copy",
                    10.5,
                    theme::FG_FAINT
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
        )
        .padding(Padding::ZERO.top(22).bottom(8)),
        w::panel(rows, theme::BG, theme::BORDER, 8.0).width(Length::Fill),
    ]
    .into()
}
