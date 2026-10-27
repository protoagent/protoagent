use super::*;
use iced::widget::column;

// ═══ home ═══

pub(super) fn home(app: &App) -> El<'_> {
    let pad = app.density.pad();
    let h = &app.home;
    let mut col = column![
        w::bold("Projects", 20.0, theme::FG),
        w::t(
            "the folder is the source of truth · General is always there for one-off questions",
            13.0,
            theme::FG_DIM
        ),
    ]
    .spacing(4);

    let only_general = h.cards.iter().all(|c| c.general);
    if !(only_general && h.total() == 0) {
        col = col.push(
            row![
                w::sum_chip(dot_label("waiting", format!("{} waiting", h.waiting()))),
                w::sum_chip(dot_label(
                    "running",
                    format!("{} running", h.running() - h.waiting())
                )),
                w::sum_chip(dot_label("error", format!("{} failed", h.failed()))),
                w::sum_chip(w::t(
                    format!("{} sessions · from project folders", h.total()),
                    12.0,
                    theme::FG_FAINT
                )),
            ]
            .spacing(8)
            .padding([14, 0]),
        );
    } else {
        col = col.push(iced::widget::space::vertical().height(14));
    }

    // сетка карточек: колонок столько, сколько влезает по 260px (auto-fill)
    let center_w = app.window_w
        - if app.rail_open { app.rail_w + 5.0 } else { 0.0 }
        - if app.inspector_open {
            app.insp_w + 5.0
        } else {
            0.0
        }
        - 2.0 * pad;
    let cols = ((center_w + 12.0) / (CARD_MIN_W + 12.0)).floor().max(1.0) as usize;
    // same order as the rail: pinned, manual, new
    let mut cards: Vec<El> = app.rail_cards().into_iter().map(|c| card(app, c)).collect();
    cards.push(
        w::btn(
            container(w::t("+ Add project…", 13.0, theme::FG_DIM))
                .center_x(Length::Fill)
                .center_y(110),
            B::Dashed,
        )
        .width(Length::Fill)
        .on_press(Msg::PickFolder)
        .into(),
    );
    let mut grid = Column::new().spacing(12);
    let mut it = cards.into_iter().peekable();
    while it.peek().is_some() {
        let mut r = Row::new().spacing(12);
        for _ in 0..cols {
            r = r.push(match it.next() {
                Some(c) => container(c).width(Length::FillPortion(1)),
                None => container(iced::widget::text("")).width(Length::FillPortion(1)),
            });
        }
        grid = grid.push(r);
    }
    col = col.push(grid);

    if only_general && h.total() == 0 {
        col = col.push(
            container(
                column![
                    w::t("Nothing here yet", 15.0, theme::FG),
                    w::t(
                        "Open a project folder to see its sessions — or just ask anything in General, no folder required.",
                        13.0,
                        theme::FG_DIM
                    ),
                    row![
                        w::btn_text("+ Add project…", 13.0, B::Normal).on_press(Msg::PickFolder),
                        w::btn_text("Open General", 13.0, B::Primary).on_press(Msg::OpenGeneral),
                    ]
                    .spacing(10),
                ]
                .spacing(10)
                .align_x(Alignment::Center),
            )
            .center_x(Length::Fill)
            .padding(Padding::ZERO.top(40)),
        );
    }

    w::scroll(container(col).padding(pad).width(Length::Fill))
        .height(Length::Fill)
        .into()
}

fn dot_label<'a>(status: &str, label: String) -> El<'a> {
    row![w::dot(status), w::t(label, 12.0, theme::FG)]
        .spacing(7)
        .align_y(Alignment::Center)
        .into()
}

fn card<'a>(app: &App, c: &'a HomeCard) -> El<'a> {
    let mut title = row![w::bold(
        format!("{}{}", if c.general { "★ " } else { "" }, c.name),
        14.0,
        theme::FG
    )]
    .align_y(Alignment::Center);
    title = title.push(space::horizontal());
    title = if c.general {
        title.push(w::tag("default", true))
    } else {
        title.push(w::t(c.opened.clone(), 11.0, theme::FG_DIM))
    };
    let desc: El = if c.desc.is_empty() {
        w::t("—", 11.5, theme::FG_FAINT).into()
    } else {
        w::t(c.desc.clone(), 11.5, theme::FG_DIM).into()
    };
    let path = if c.general {
        "~".to_string()
    } else {
        tilde(&c.path)
    };
    let mut stats = Row::new().spacing(10).align_y(Alignment::Center);
    if c.waiting > 0 {
        stats = stats.push(dot_small("waiting", format!("{} waiting", c.waiting)));
    }
    stats = stats.push(dot_small(
        "running",
        format!("{} running", c.running - c.waiting),
    ));
    if c.failed > 0 {
        stats = stats.push(dot_small("error", format!("{} failed", c.failed)));
    }
    let stats = stats
        .push(dot_small(
            "done",
            format!("{} stopped", c.total - c.running - c.failed),
        ))
        .wrap();

    w::btn(
        column![
            title,
            container(desc).height(32),
            w::t(path, 10.5, theme::BLUE).font(theme::MONO),
            stats,
            w::btn_text("+ New terminal", 12.5, B::Primary).on_press(Msg::NewAdhoc {
                path: c.path.clone(),
                agent: app.new_agent.clone(),
            }),
        ]
        .spacing(8),
        B::Card { default: c.general },
    )
    .width(Length::Fill)
    .on_press(if c.general {
        Msg::OpenGeneral
    } else {
        Msg::OpenProject(c.path.clone())
    })
    .into()
}

fn dot_small<'a>(status: &str, label: String) -> El<'a> {
    row![w::dot(status), w::t(label, 11.0, theme::FG_DIM)]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
}
