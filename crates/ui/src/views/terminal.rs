use super::*;
use iced::widget::column;

// ═══ terminal ═══

pub(super) fn terminals(app: &App) -> El<'_> {
    let ws = &app.ws;
    let Some(tab) = ws.tab() else {
        return loading();
    };

    // ——— панели ———
    let grid = iced::widget::pane_grid(&tab.grid, |pane, id, _maximized| {
        let focused = pane == tab.focus;
        let body = match ws.terms.get(id) {
            Some(t) => pane_body(app, t, focused),
            None => loading(),
        };
        iced::widget::pane_grid::Content::new(body)
            .title_bar(
                iced::widget::pane_grid::TitleBar::new(pane_head(app, id, focused))
                    .padding([5, 10])
                    .style(move |_| container::Style {
                        background: Some(
                            if focused {
                                theme::BG_RAISE
                            } else {
                                theme::BG_DEEP
                            }
                            .into(),
                        ),
                        ..Default::default()
                    }),
            )
            .style(|_| container::Style {
                background: Some(theme::TERM_BG.into()),
                ..Default::default()
            })
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .spacing(1)
    .on_click(Msg::PaneClicked)
    .on_drag(Msg::PaneDragged)
    .on_resize(10, Msg::PaneResized);

    let mut col = column![];
    if !app.daemon_ok {
        col = col.push(
            container(
                w::panel(
                    row![
                        w::t("● daemon is not responding", 12.5, theme::RED),
                        space::horizontal(),
                        w::btn_text("Start daemon", 12.5, B::Primary).on_press(Msg::StartDaemon),
                    ]
                    .align_y(Alignment::Center),
                    theme::PANEL_RED_BG,
                    theme::PANEL_RED_EDGE,
                    8.0,
                )
                .padding([10, 14])
                .width(Length::Fill),
            )
            .padding(Padding::from([8, 8]).bottom(0)),
        );
    }
    col = col.push(container(grid).width(Length::Fill).height(Length::Fill));
    container(col)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(theme::BG.into()),
            ..Default::default()
        })
        .into()
}

/// Шапка панели: статус соединения, имя, тип; действия — справа.
fn pane_head<'a>(app: &'a App, id: &'a str, focused: bool) -> El<'a> {
    let t = app.ws.terms.get(id);
    let found = app
        .states
        .values()
        .find_map(|p| p.assignments.iter().find(|a| a.id == id).map(|a| (p, a)));
    let (name, role, adhoc, sid, project) = match found {
        Some((p, a)) => (
            session_label(p, a).0,
            session_label(p, a).1,
            a.adhoc,
            a.agent_session_id.clone(),
            p.info.name.clone(),
        ),
        None => (id.to_string(), None, false, String::new(), String::new()),
    };
    let (cs, ctext): (&str, String) = match t.map(|t| &t.conn) {
        Some(Conn::Connected) => ("running", "connected".into()),
        Some(Conn::Exited { status, code }) => (
            "stopped",
            format!("{status} ({code}) — press any key to resume"),
        ),
        Some(Conn::Lost) => ("stopped", "reconnecting…".into()),
        _ => ("restarting", "connecting…".into()),
    };
    // connected: the session's own state; otherwise the connection's
    let (dot, word) = match found {
        Some((p, a)) if cs == "running" => {
            let st = p.dot_status(a);
            (st, data::state_word(st, p.info_of(&a.id), data::now_secs()))
        }
        _ => (cs, String::new()),
    };
    let path = t.map(|t| t.path.clone()).unwrap_or_default();
    // живые затраты дерева процессов сессии (демон обновляет раз в секунду)
    let live = found
        .and_then(|(p, a)| p.info_of(&a.id))
        .filter(|i| i.status == protoagent_protocol::Status::Running);
    let stats: El = live.map_or_else(|| Row::new().into(), |i| res_stats(i).into());
    let icon = icon_btn;
    let mut actions = Row::new().spacing(0).align_y(Alignment::Center);
    if adhoc {
        actions = actions.push(icon(
            "⚑",
            "Pin as role",
            Msg::ModalPin {
                path: path.clone(),
                id: id.to_string(),
            },
        ));
    }
    actions = actions.push(icon(
        "↻",
        "Restart (resume)",
        Msg::RestartAssignment {
            path: path.clone(),
            id: id.to_string(),
        },
    ));
    if !sid.is_empty() {
        actions = actions.push(icon(
            "❐",
            "Copy session id",
            Msg::CopyText(sid, "session id copied"),
        ));
    }
    actions = actions
        .push(icon(
            "◫",
            "Split right",
            Msg::SplitPane(iced::widget::pane_grid::Axis::Vertical),
        ))
        .push(icon(
            "⊟",
            "Split down",
            Msg::SplitPane(iced::widget::pane_grid::Axis::Horizontal),
        ))
        .push(icon(
            "✕",
            "Close pane (agent keeps running)",
            Msg::ClosePane(Some(id.to_string())),
        ));
    row![
        w::dot(dot),
        // название занимает всё свободное место, обрезается только по краю
        container(
            if focused {
                w::bold(name, 12.0, theme::FG)
            } else {
                w::t(name, 12.0, theme::FG_DIM)
            }
            .wrapping(iced::widget::text::Wrapping::None)
        )
        .width(Length::Fill)
        .clip(true),
        w::btn_text(project, 11.5, B::Link).on_press(Msg::OpenProject(path.clone())),
        w::t(word, 11.0, theme::status_color(dot)),
        // роль и состояние — только когда есть что сказать («connected» — норма)
        w::t(
            [
                role.unwrap_or_default(),
                if cs == "running" {
                    String::new()
                } else {
                    ctext
                }
            ]
            .into_iter()
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
            11.0,
            theme::FG_FAINT
        ),
        stats,
        actions,
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

/// Терминал панели: ввод идёт прямо в TUI агента.
fn pane_body<'a>(app: &'a App, t: &'a TermScreen, focused: bool) -> El<'a> {
    let _ = app;
    // сетка подгоняется под реальную область виджета; размер уходит в PTY через воркер
    let shared = Arc::clone(&t.shared);
    let id = t.id.clone();
    let ctrl_scroll = app.ctrl_scroll;
    let body = responsive(move |size| {
        let resized = {
            let mut s = shared.lock().unwrap();
            s.fit(size.width, size.height);
            s.pending_pty.is_some()
        };
        if resized {
            crate::term_cmd(&id, crate::TermCmd::Wake);
        }
        let id = id.clone();
        // shader draws the grid; the canvas on top handles input, the hover link and the scrollbar
        let grid = iced::widget::shader(gpu::Grid {
            shared: Arc::clone(&shared),
        })
        .width(Length::Fill)
        .height(Length::Fill);
        // canvas по умолчанию 100×100 px — растягиваем на всю область
        let canvas: El = iced::Element::new(
            iced::widget::canvas(TerminalWidget::new(Arc::clone(&shared), ctrl_scroll))
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .map(move |m: TermWidgetMsg| Msg::Term(id.clone(), m));
        iced::widget::stack![grid, canvas].into()
    });
    let _ = focused;
    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}
