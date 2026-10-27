use super::*;
use iced::widget::column;

// ═══ rail ═══

pub(super) fn rail(app: &App) -> El<'_> {
    // сколько символов шрифта `size` влезает в панель за вычетом `px` отступов
    let fit = |px: f32, size: f32| ((app.rail_w - px) / (0.6 * size)).max(4.0) as usize;
    let section = |s: &str| container(w::h4(s)).padding(Padding::from([12, 14]).bottom(6));
    let mut col = Column::new()
        .push(section("Nodes"))
        .push(
            container(
                row![w::dot("ok"), w::t("local", 12.5, theme::FG_FAINT)]
                    .spacing(8)
                    .align_y(Alignment::Center),
            )
            .padding([5, 14]),
        )
        .push(container(w::t("fleet — M6", 10.0, theme::FG_FAINT)).padding([0, 14]))
        .push(section("Projects"));

    let current = app.current_project_path();
    for c in &app.home.cards {
        let st = if c.failed > 0 {
            "failed"
        } else if c.waiting > 0 {
            "waiting"
        } else if c.running > 0 {
            "running"
        } else {
            "stopped"
        };
        let active = current.as_deref() == Some(c.path.as_str());
        let mut r = row![
            w::dot(st),
            w::t(
                short(
                    &format!("{}{}", if c.general { "★ " } else { "" }, c.name),
                    fit(90.0, 12.5)
                ),
                12.5,
                if active { theme::FG } else { theme::FG_DIM }
            ),
            space::horizontal(),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if c.total > 0 {
            r = r.push(w::t(
                format!("{}/{}", c.running, c.total),
                10.0,
                theme::FG_FAINT,
            ));
        }
        col = col.push(w::accent_left(
            w::btn(r, B::Item { active })
                .width(Length::Fill)
                .on_press(Msg::OpenProject(c.path.clone())),
            active,
        ));
    }

    let proj = current.as_ref().and_then(|p| app.states.get(p));
    col = col.push(section(&format!(
        "Sessions · {}",
        proj.map(|p| p.info.name.as_str()).unwrap_or("—")
    )));
    match proj {
        Some(p) if !p.assignments.is_empty() => {
            let open_id = app.ws.focused_id();
            for (i, a) in p.assignments.iter().enumerate() {
                let status = p.dot_status(a);
                let active = (matches!(app.screen, Screen::Terminal)
                    && open_id == Some(a.id.as_str()))
                    || app.sess_drag.as_deref() == Some(a.id.as_str());
                let (title, role) = session_label(p, a);
                let mut name = column![fit_text(
                    title,
                    12.5,
                    if active { theme::FG } else { theme::FG_DIM }
                )]
                .width(Length::Fill)
                .spacing(1);
                if let Some(role) = role {
                    name = name.push(fit_text(role, 11.0, theme::FG_FAINT));
                }
                // без on_press у кнопки: нажатие/отпускание ловит mouse_area — клик или перенос
                let item = w::accent_left(
                    w::btn(
                        row![w::dot(status), name]
                            // the rail signals only what needs the user: "waiting 4m", "exit 1"
                            .push(matches!(status, "waiting" | "error").then(|| {
                                let word =
                                    data::state_word(status, p.info_of(&a.id), data::now_secs());
                                w::t(word, 10.5, theme::status_color(status))
                            }))
                            // Ctrl зажат — номер для Ctrl+1…0
                            .push(
                                (app.ctrl_held && i < 10)
                                    .then(|| w::kbd(&((i + 1) % 10).to_string())),
                            )
                            .spacing(8)
                            .align_y(Alignment::Center),
                        B::Item { active },
                    )
                    .width(Length::Fill)
                    // у кнопки без on_press нет своего hover — рисуем по sess_hover
                    .style({
                        let hover = app.sess_hover.as_deref() == Some(a.id.as_str());
                        move |_, st| {
                            w::button_style(
                                B::Item { active },
                                if hover {
                                    iced::widget::button::Status::Hovered
                                } else {
                                    st
                                },
                            )
                        }
                    }),
                    active,
                );
                col = col.push(
                    iced::widget::mouse_area(item)
                        .interaction(if app.sess_drag.is_some() {
                            iced::mouse::Interaction::Grabbing
                        } else {
                            iced::mouse::Interaction::Pointer
                        })
                        .on_press(Msg::SessPress(a.id.clone()))
                        .on_enter(Msg::SessEnter {
                            path: p.path.clone(),
                            id: a.id.clone(),
                        })
                        .on_exit(Msg::SessExit(a.id.clone()))
                        .on_release(Msg::SessRelease {
                            path: p.path.clone(),
                            id: a.id.clone(),
                        }),
                );
            }
        }
        Some(_) => {
            col =
                col.push(container(w::t("no sessions yet", 10.0, theme::FG_FAINT)).padding([4, 14]))
        }
        None => {
            col =
                col.push(container(w::t("open a project", 10.0, theme::FG_FAINT)).padding([4, 14]))
        }
    }
    // разговоры этой папки, живые в других приложениях (Warp, VS Code…)
    if let Some(p) = proj {
        for (_, h) in p
            .history
            .iter()
            .filter(|(_, h)| h.live_in.as_deref().is_some_and(|x| x != "protoagent"))
        {
            let host = h.live_in.clone().unwrap_or_default();
            col = col.push(
                w::btn(
                    row![
                        w::dot("running"),
                        fit_text(h.title.clone(), 12.5, theme::FG_DIM),
                        container(w::t(
                            format!("in {}", short(&host, 9)),
                            10.0,
                            theme::FG_FAINT
                        ))
                        .width(66)
                        .align_x(Alignment::End)
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    B::Item { active: false },
                )
                .width(Length::Fill)
                .on_press(Msg::OpenProject(p.path.clone())),
            );
        }
    }

    container(w::scroll(col.padding([10, 0])).height(Length::Fill))
        .width(app.rail_w)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(theme::BG_DEEP.into()),
            ..Default::default()
        })
        .into()
}
