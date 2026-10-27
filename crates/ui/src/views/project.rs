use super::*;
use iced::widget::column;

// ═══ project ═══

/// Ширины колонок таблицы сессий (FillPortion для гибких).
/// Узкие фиксированные колонки + гибкие Session/Artifacts: таблица влезает
/// в ~900px центра (рельс и инспектор открыты), длинное переносится как в прототипе.
fn cols() -> [Length; 8] {
    [
        Length::Fixed(14.0),
        Length::FillPortion(3),
        Length::Fixed(40.0),
        Length::Fixed(72.0),
        Length::Fixed(190.0),
        Length::FillPortion(3),
        Length::Fixed(76.0),
        Length::Shrink,
    ]
}

pub(super) fn project<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let pad = app.density.pad();
    let general = p.path == data::general_path();
    let path_shown = if general {
        "~".to_string()
    } else {
        tilde(&p.path)
    };

    let crumbs = row![
        w::btn_text("Projects", 11.0, B::Link).on_press(Msg::GoHome),
        w::t(" / ", 11.0, theme::FG_FAINT),
        w::t(p.info.name.clone(), 11.0, theme::FG_DIM),
    ];
    let head = row![
        w::bold(p.info.name.clone(), 20.0, theme::FG),
        w::t(
            if p.info.description.is_empty() {
                "—".to_string()
            } else {
                p.info.description.clone()
            },
            13.0,
            theme::FG_DIM
        ),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    let path =
        w::link_mono(path_shown, 12.0).on_press(Msg::CopyText(p.path.clone(), "path copied"));

    let names: Vec<String> = p.profiles.iter().map(|x| x.name.clone()).collect();
    let selected = Some(app.new_agent.clone()).filter(|a| names.contains(a));
    let newterm = w::panel(
        row![
            w::t("New session", 12.0, theme::FG_DIM),
            w::t("─", 12.0, theme::FG_FAINT),
            pick_list(names, selected, Msg::SetAgent)
                .placeholder("agent")
                .text_size(12)
                .padding([4, 6])
                .style(|_, status| pick_list::Style {
                    text_color: theme::FG,
                    placeholder_color: theme::FG_FAINT,
                    handle_color: theme::FG_DIM,
                    background: theme::BG_RAISE.into(),
                    border: iced::Border {
                        color: if matches!(status, pick_list::Status::Opened { .. }) {
                            theme::BLUE
                        } else {
                            theme::BORDER
                        },
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                }),
            icon_btn("⚙", "Настройки запуска", Msg::OpenLaunch),
            w::t("→", 12.0, theme::FG_FAINT),
            w::btn_text("Open terminal", 12.5, B::Primary).on_press(Msg::NewAdhoc {
                path: p.path.clone(),
                agent: app.new_agent.clone(),
            }),
            iced::widget::space::horizontal(),
            icon_btn("⟳", "Синхронизация", Msg::Sync),
            icon_btn("⇱", "Открыть папку", Msg::OpenUrl(p.path.clone())),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        theme::BG_RAISE,
        theme::BORDER,
        8.0,
    )
    .padding([10, 12])
    .width(Length::Fill);

    let mut col = column![crumbs, head, path, newterm].spacing(4);

    if p.assignments.is_empty() {
        col = col.push(
            container(
                column![
                    w::t("No sessions yet", 15.0, theme::FG),
                    w::t(
                        "Pick an agent above and open a terminal — your first message goes straight into the agent TUI.",
                        13.0,
                        theme::FG_DIM
                    ),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .center_x(Length::Fill)
            .padding(Padding::ZERO.top(40)),
        );
    } else {
        col = col
            .push(iced::widget::space::vertical().height(10))
            .push(table(app, p));
    }
    if !p.history.is_empty() {
        col = col.push(history(p));
    }

    w::scroll(container(col).padding(pad).width(Length::Fill))
        .height(Length::Fill)
        .into()
}

fn table<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let c = cols();
    let th =
        |s: &str, i: usize| container(w::t(s.to_uppercase(), 10.0, theme::FG_FAINT)).width(c[i]);
    let head = w::bar(
        row![
            th("", 0),
            th("Session", 1),
            th("Agent", 2),
            th("Session id", 3),
            th("Resources", 4),
            th("Artifacts", 5),
            th("Opened", 6),
            container(w::t("ACTIONS", 10.0, theme::FG_FAINT))
                .width(ACTIONS_W)
                .align_x(Alignment::End),
        ]
        .spacing(10)
        .padding([8, 12]),
        theme::BG_DEEP,
    );
    let mut rows = Column::new().push(head).push(w::hline(theme::BORDER));
    let sel = app.inspected().map(|(_, a)| a.id.as_str());
    for (i, a) in p.assignments.iter().enumerate() {
        if i > 0 {
            rows = rows.push(w::hline(theme::BORDER_SOFT));
        }
        rows = rows.push(table_row(p, a, sel == Some(a.id.as_str())));
    }
    w::panel(rows, theme::BG, theme::BORDER, 8.0)
        .width(Length::Fill)
        .into()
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

fn table_row<'a>(p: &'a ProjectState, a: &'a Assignment, selected: bool) -> El<'a> {
    let c = cols();
    let status = a.effective_status(&p.daemon_status);
    let open = Msg::OpenTerminal {
        path: p.path.clone(),
        id: a.id.clone(),
    };

    let name: El = {
        let (title, role) = session_label(p, a);
        // перенос по буквам в узкой колонке нечитаем — обрезка с «…»
        let txt = w::bold(short(&title, 20), 12.5, theme::FG)
            .wrapping(iced::widget::text::Wrapping::None);
        let mut c = column![w::btn(txt, B::Link).on_press(open.clone())].spacing(1);
        if let Some(role) = role {
            c = c.push(w::t(short(&role, 24), 11.0, theme::FG_FAINT));
        }
        let st = p.dot_status(a);
        c = c.push(w::t(
            data::state_word(st, p.info_of(&a.id), data::now_secs()),
            11.0,
            theme::status_color(st),
        ));
        if !a.branch.is_empty() {
            c = c.push(w::t(
                format!("⎇ {}", short(&a.branch, 24)),
                11.0,
                theme::FG_FAINT,
            ));
        }
        c.into()
    };

    let sid: El = if a.agent_session_id.is_empty() {
        // «detecting…» — только если профиль умеет находить id (иначе его не будет)
        let detects = p.profiles.iter().any(|x| x.name == a.agent && x.detects);
        w::t(
            if detects { "detecting…" } else { "—" },
            11.0,
            theme::FG_FAINT,
        )
        .into()
    } else {
        w::link_mono(a.agent_session_id.chars().take(8).collect::<String>(), 11.0)
            .on_press(Msg::CopyText(
                a.agent_session_id.clone(),
                "session id copied",
            ))
            .into()
    };

    let peak_mb = p.peaks.get(&a.id).copied().unwrap_or(0) / 1024;
    let limit = p
        .info_of(&a.id)
        .map(|i| i.mem_limit.clone())
        .filter(|l| !l.is_empty())
        .or_else(|| p.mem_max(&a.agent).map(String::from));
    let peak = if peak_mb > 0 {
        format!("peak {peak_mb} MB")
    } else {
        "no runs yet".into()
    };
    // барьер: горит, если лимит задан; клик — настройка лимитов в инспекторе
    let barrier = hinted(
        w::btn(
            w::t(
                "⊘",
                15.0,
                if limit.is_some() {
                    theme::GREEN
                } else {
                    theme::FG_FAINT
                },
            ),
            B::Ghost,
        )
        .padding([1, 4])
        .on_press(Msg::ShowLimits {
            path: p.path.clone(),
            id: a.id.clone(),
        })
        .into(),
        match &limit {
            Some(l) => format!("limit ≤{l} · {peak} — set limits"),
            None => format!("no limit · {peak} — set limits"),
        },
    );
    let usage: El = match p
        .info_of(&a.id)
        .filter(|i| i.status == protoagent_protocol::Status::Running)
    {
        Some(i) => res_stats(i).wrap().into(),
        None => w::t("—", 12.0, theme::FG_FAINT).into(),
    };
    let resources = row![barrier, usage].spacing(4).align_y(Alignment::Center);

    let arts: Vec<El> = p
        .artifacts
        .iter()
        .filter(|x| x.assign == a.id)
        .take(3)
        .map(|x| {
            w::chip(
                &x.kind,
                chip_label(&x.kind, &x.text, 16),
                x.count,
                Msg::OpenUrl(x.url.clone()),
            )
        })
        .collect();
    let arts: El = if arts.is_empty() {
        w::t("—", 12.0, theme::FG_FAINT).into()
    } else {
        Row::with_children(arts).spacing(4).wrap().into()
    };

    let opened = [&a.last_opened_at, &a.updated_at, &a.created_at]
        .into_iter()
        .find(|s| !s.is_empty())
        .map(|s| data::rel_time(s))
        .unwrap_or_default();

    let target = (p.path.clone(), a.id.clone());
    let lifecycle: El = if status == "running" {
        w::btn_text("Stop", 11.5, B::Normal)
            .on_press(Msg::StopAssignment {
                path: target.0.clone(),
                id: target.1.clone(),
            })
            .into()
    } else if theme::is_failed(&status) {
        w::btn_text("⟳ Restart (resume)", 11.5, B::Primary)
            .on_press(Msg::RestartAssignment {
                path: target.0.clone(),
                id: target.1.clone(),
            })
            .into()
    } else {
        w::btn_text("Start", 11.5, B::Normal)
            .on_press(Msg::RestartAssignment {
                path: target.0.clone(),
                id: target.1.clone(),
            })
            .into()
    };
    let mut actions = row![
        w::btn_text("Terminal", 11.5, B::Primary).on_press(open),
        lifecycle,
    ]
    .spacing(6)
    .align_y(Alignment::Center);
    if a.adhoc {
        actions = actions.push(w::btn_text("Pin", 11.5, B::Normal).on_press(Msg::ModalPin {
            path: target.0.clone(),
            id: target.1.clone(),
        }));
    }
    actions = actions.push(
        w::btn_text("✕", 11.5, B::Normal).on_press(Msg::ModalDelete {
            path: target.0,
            id: target.1,
            name: a.name.clone(),
        }),
    );

    let select = Msg::SelectSession {
        path: p.path.clone(),
        id: a.id.clone(),
    };
    let cells = row![
        container(w::dot(p.dot_status(a))).width(c[0]),
        // proportional text overflows its cell otherwise; clip until real text measuring
        container(name).width(c[1]).clip(true),
        container(hinted(
            w::t(agent_glyph(&a.agent), 14.0, theme::FG_DIM).into(),
            a.agent.clone()
        ))
        .width(c[2]),
        container(sid).width(c[3]),
        container(resources).width(c[4]),
        container(arts).width(c[5]).clip(true),
        container(w::t(opened, 12.0, theme::FG_DIM)).width(c[6]),
        container(actions).width(ACTIONS_W).align_x(Alignment::End),
    ]
    .spacing(10)
    .padding([9, 12])
    .align_y(Alignment::Center);
    // кнопки внутри перехватывают клик сами; клик по остальной строке — выбор для инспектора
    iced::widget::mouse_area(container(cells).style(move |_| container::Style {
        background: selected.then_some(theme::BG_ROW_HOVER.into()),
        ..Default::default()
    }))
    .on_press(select)
    .interaction(iced::mouse::Interaction::Pointer)
    .into()
}

/// Подпись чипа: `PR #123`, `issue #45`, короткий хост+путь для ссылок.
pub fn chip_label(kind: &str, text: &str, max: usize) -> String {
    let num = text.rsplit('/').next().unwrap_or("");
    match kind {
        "pr" => format!("PR #{num}"),
        "issue" => format!("issue #{num}"),
        "file" => short(num, max),
        _ => {
            let t = text
                .trim_start_matches("https://")
                .trim_start_matches("http://");
            short(t, max)
        }
    }
}
