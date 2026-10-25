//! Экраны и каркас по прототипу docs/ui/prototype.html:
//! header / [rail | center | inspector] / statusbar.

use crate::data::{self, HomeCard, ProjectState};
use crate::w::{self, Kind as B};
use crate::{App, Conn, InspectorTab, Msg, Screen, TermScreen};

use iced::widget::{column, container, horizontal_space, pick_list, responsive, row, Column, Row};
use iced::{Alignment, Element, Length, Padding};
use protoagent_core::store::Assignment;
use protoagent_ui_lib::termw::{TermWidgetMsg, TerminalWidget};
use protoagent_ui_lib::theme;
use std::sync::Arc;

const RAIL_W: f32 = 224.0;
const INSPECTOR_W: f32 = 280.0;
const CARD_MIN_W: f32 = 260.0;
/// колонка действий: Terminal Restart (resume) Pin ✕ — самый длинный набор
const ACTIONS_W: f32 = 260.0;

type El<'a> = Element<'a, Msg>;

// ═══ каркас ═══

pub fn shell(app: &App) -> El<'_> {
    let center: El = match &app.screen {
        Screen::Home => home(app),
        Screen::Project(path) => match app.states.get(path) {
            Some(p) => project(app, p),
            None => loading(),
        },
        Screen::Terminal => terminals(app),
    };
    let mut main = Row::new().height(Length::Fill);
    main = main.push(if app.rail_open {
        rail(app)
    } else {
        collapsed_strip("›", "show sessions", Msg::ToggleRail)
    });
    main = main.push(w::vline(theme::BORDER));
    main = main.push(container(center).width(Length::Fill).height(Length::Fill));
    main = main.push(w::vline(theme::BORDER));
    main = main.push(if app.inspector_open {
        inspector(app)
    } else {
        collapsed_strip("‹", "show inspector", Msg::ToggleInspector)
    });
    container(column![
        header(app),
        w::hline(theme::BORDER),
        main,
        w::hline(theme::BORDER),
        statusbar(app),
    ])
    .width(Length::Fill)
    .height(Length::Fill)
    .style(|_| container::Style {
        background: Some(theme::BG.into()),
        text_color: Some(theme::FG),
        ..Default::default()
    })
    .into()
}

/// Свёрнутая боковая панель: узкая полоска, клик по ней — развернуть.
fn collapsed_strip<'a>(arrow: &'a str, hint: &'a str, msg: Msg) -> El<'a> {
    iced::widget::tooltip(
        w::btn(
            container(w::t(arrow, 14.0, theme::FG_DIM))
                .center_x(Length::Fill)
                .padding(Padding::ZERO.top(12)),
            B::Item { active: false },
        )
        .padding(0)
        .width(22)
        .height(Length::Fill)
        .on_press(msg),
        container(w::t(hint, 11.0, theme::FG))
            .padding([4, 8])
            .style(|_| container::Style {
                background: Some(theme::BG_RAISE.into()),
                border: iced::Border {
                    color: theme::BORDER,
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            }),
        iced::widget::tooltip::Position::Right,
    )
    .into()
}

/// Кнопка сворачивания внутри панели (‹ у рейла, › у инспектора).
fn collapse_btn<'a>(arrow: &'a str, msg: Msg) -> El<'a> {
    w::btn_text(arrow, 13.0, B::Ghost)
        .padding([0, 6])
        .on_press(msg)
        .into()
}

fn loading<'a>() -> El<'a> {
    container(w::t("loading…", 13.0, theme::FG_DIM))
        .padding(18)
        .into()
}

// ═══ header ═══

fn header(app: &App) -> El<'_> {
    let logo = row![
        w::bold("▌", 14.0, theme::BLUE),
        w::bold("protoagent", 14.0, theme::FG)
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let palette_btn = w::btn(
        row![w::t("⌕ type a command…", 12.0, theme::FG_FAINT),].align_y(Alignment::Center),
        B::Normal,
    )
    .width(340)
    .on_press(Msg::PaletteOpen);

    let (status, color, label): (&str, iced::Color, &str) = if !app.daemon_ok {
        ("failed", theme::RED, "no connection")
    } else if app.daemon_stale {
        ("restarting", theme::YELLOW, "old build")
    } else {
        ("running", theme::GREEN, "running")
    };
    let mut daemon = row![
        w::dot(status),
        w::t("daemon ·", 12.0, theme::FG_DIM),
        w::t(label, 12.0, color)
    ]
    .spacing(6)
    .align_y(Alignment::Center);
    if app.daemon_stale && app.daemon_ok {
        daemon = daemon.push(
            w::btn_text("restart (sessions resume)", 11.0, B::Ghost).on_press(Msg::RestartDaemon),
        );
    } else if !app.daemon_ok {
        daemon = daemon.push(w::btn_text("start", 11.0, B::Ghost).on_press(Msg::StartDaemon));
    }

    w::bar(
        row![
            // как в Warp: переключатель боковой панели слева от логотипа
            w::btn_text(if app.rail_open { "◧" } else { "▯" }, 14.0, B::Ghost)
                .padding([2, 6])
                .on_press(Msg::ToggleRail),
            logo,
            palette_btn,
            w::btn_text("+ New terminal", 12.5, B::Primary).on_press(app.new_terminal_msg()),
            w::btn_text("Add project", 12.5, B::Normal).on_press(Msg::PickFolder),
            horizontal_space(),
            daemon,
            w::btn_text("⚙", 15.0, B::Ghost)
                .padding([0, 6])
                .on_press(Msg::OpenSettings),
            w::btn_text(if app.inspector_open { "◨" } else { "▯" }, 14.0, B::Ghost)
                .padding([2, 6])
                .on_press(Msg::ToggleInspector),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
        theme::BG_DEEP,
    )
    .padding([8.0, app.density.pad()])
    .into()
}

// ═══ rail ═══

fn rail(app: &App) -> El<'_> {
    let section = |s: &str| container(w::h4(s)).padding(Padding::from([12, 14]).bottom(6));
    let mut col = Column::new()
        .push(row![
            section("Nodes"),
            horizontal_space(),
            container(collapse_btn("‹", Msg::ToggleRail)).padding(Padding::ZERO.top(6).right(6)),
        ])
        .push(
            container(
                row![w::dot("running"), w::t("local", 12.5, theme::FG_FAINT)]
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
        } else if c.running > 0 {
            "running"
        } else {
            "stopped"
        };
        let active = current.as_deref() == Some(c.path.as_str());
        let mut r = row![
            w::dot(st),
            w::t(
                format!("{}{}", if c.general { "★ " } else { "" }, c.name),
                12.5,
                if active { theme::FG } else { theme::FG_DIM }
            ),
            horizontal_space(),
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
            for a in &p.assignments {
                let status = a.effective_status(&p.daemon_status);
                let active =
                    matches!(app.screen, Screen::Terminal) && open_id == Some(a.id.as_str());
                let mut name = row![w::t(
                    short(&a.name, 15),
                    12.5,
                    if active { theme::FG } else { theme::FG_DIM }
                )]
                .spacing(4);
                if a.adhoc {
                    name = name.push(w::t("·ad-hoc", 11.0, theme::FG_FAINT));
                }
                col = col.push(w::accent_left(
                    w::btn(
                        row![w::dot(&status), name,]
                            .spacing(8)
                            .align_y(Alignment::Center),
                        B::Item { active },
                    )
                    .width(Length::Fill)
                    .on_press(Msg::OpenTerminal {
                        path: p.path.clone(),
                        id: a.id.clone(),
                    }),
                    active,
                ));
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
        for (_, h) in p.history.iter().filter(|(_, h)| h.live_in.is_some()) {
            let host = h.live_in.clone().unwrap_or_default();
            col = col.push(
                w::btn(
                    row![
                        w::dot("running"),
                        w::t(short(&h.title, 14), 12.5, theme::FG_DIM),
                        horizontal_space(),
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
        .width(RAIL_W)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(theme::BG_DEEP.into()),
            ..Default::default()
        })
        .into()
}

// ═══ home ═══

fn home(app: &App) -> El<'_> {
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
                w::sum_chip(dot_label("running", format!("{} running", h.running()))),
                w::sum_chip(dot_label("failed", format!("{} failed", h.failed()))),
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
        col = col.push(iced::widget::vertical_space().height(14));
    }

    // сетка карточек: колонок столько, сколько влезает по 260px (auto-fill)
    let center_w = app.window_w
        - if app.rail_open { RAIL_W + 1.0 } else { 0.0 }
        - if app.inspector_open {
            INSPECTOR_W + 1.0
        } else {
            0.0
        }
        - 2.0 * pad;
    let cols = ((center_w + 12.0) / (CARD_MIN_W + 12.0)).floor().max(1.0) as usize;
    let mut cards: Vec<El> = h.cards.iter().map(|c| card(app, c)).collect();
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
    title = title.push(horizontal_space());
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
    let mut stats = row![dot_small("running", format!("{} running", c.running))]
        .spacing(10)
        .align_y(Alignment::Center);
    if c.failed > 0 {
        stats = stats.push(dot_small("failed", format!("{} failed", c.failed)));
    }
    let stats = stats
        .push(dot_small(
            "stopped",
            format!("{} stopped", c.total - c.running - c.failed),
        ))
        .wrap();

    w::btn(
        column![
            title,
            container(desc).height(32),
            w::t(path, 10.5, theme::BLUE),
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

// ═══ project ═══

/// Ширины колонок таблицы сессий (FillPortion для гибких).
/// Узкие фиксированные колонки + гибкие Session/Artifacts: таблица влезает
/// в ~900px центра (рельс и инспектор открыты), длинное переносится как в прототипе.
fn cols() -> [Length; 8] {
    [
        Length::Fixed(14.0),
        Length::FillPortion(3),
        Length::Fixed(64.0),
        Length::Fixed(104.0),
        Length::Fixed(104.0),
        Length::FillPortion(3),
        Length::Fixed(76.0),
        Length::Shrink,
    ]
}

fn project<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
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
    let path = w::btn_text(path_shown, 12.0, B::Link)
        .on_press(Msg::CopyText(p.path.clone(), "path copied"));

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
                        color: if matches!(status, pick_list::Status::Opened) {
                            theme::BLUE
                        } else {
                            theme::BORDER
                        },
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                }),
            w::t("→", 12.0, theme::FG_FAINT),
            w::btn_text("Open terminal", 12.5, B::Primary).on_press(Msg::NewAdhoc {
                path: p.path.clone(),
                agent: app.new_agent.clone(),
            }),
            // подсказка берёт остаток и переносится; кнопки справа не сжимаются
            container(w::t(
                "opens instantly · type your request in the agent TUI · name it later if it matters",
                11.0,
                theme::FG_FAINT
            ))
            .width(Length::Fill)
            .padding(Padding::ZERO.left(8)),
            w::btn_text("sync", 12.0, B::Ghost).on_press(Msg::Sync),
            w::btn_text("folder ⇱", 12.0, B::Ghost).on_press(Msg::OpenUrl(p.path.clone())),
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
            .push(iced::widget::vertical_space().height(10))
            .push(table(p));
    }
    if !p.history.is_empty() {
        col = col.push(history(p));
    }

    w::scroll(container(col).padding(pad).width(Length::Fill))
        .height(Length::Fill)
        .into()
}

/// Разговоры из хранилищ агентов, ещё не привязанные к заданию — Open = resume.
fn history(p: &ProjectState) -> El<'_> {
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

fn table(p: &ProjectState) -> El<'_> {
    let c = cols();
    let th =
        |s: &str, i: usize| container(w::t(s.to_uppercase(), 10.0, theme::FG_FAINT)).width(c[i]);
    let head = w::bar(
        row![
            th("", 0),
            th("Session", 1),
            th("Agent", 2),
            th("Session id", 3),
            th("Budget", 4),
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
    for (i, a) in p.assignments.iter().enumerate() {
        if i > 0 {
            rows = rows.push(w::hline(theme::BORDER_SOFT));
        }
        rows = rows.push(table_row(p, a));
    }
    w::panel(rows, theme::BG, theme::BORDER, 8.0)
        .width(Length::Fill)
        .into()
}

fn table_row<'a>(p: &'a ProjectState, a: &'a Assignment) -> El<'a> {
    let c = cols();
    let status = a.effective_status(&p.daemon_status);
    let open = Msg::OpenTerminal {
        path: p.path.clone(),
        id: a.id.clone(),
    };

    let name: El = {
        let txt = if a.adhoc {
            w::t(short(&a.name, 16), 12.5, theme::FG_DIM).font(theme::ITALIC)
        } else {
            w::bold(short(&a.name, 16), 12.5, theme::FG)
        };
        // перенос по буквам в узкой колонке нечитаем — обрезка с «…»
        let txt = txt.wrapping(iced::widget::text::Wrapping::None);
        row![
            w::btn(txt, B::Link).on_press(open.clone()),
            w::tag(if a.adhoc { "ad-hoc" } else { "role" }, !a.adhoc)
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .wrap()
        .into()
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
        w::btn_text(short(&a.agent_session_id, 14), 11.0, B::Link)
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
        format!("{peak_mb} MB")
    } else {
        "—".into()
    };
    let budget: El = match limit {
        // две строки, как перенос в прототипе
        Some(l) => w::badge(
            column![
                w::t(format!("≤{l}"), 10.5, theme::GREEN),
                w::t(format!("peak {peak}"), 10.5, theme::GREEN)
            ],
            true,
        ),
        None => {
            let mut r = row![column![
                w::t("no limit", 10.5, theme::FG_DIM),
                w::t(format!("peak {peak}"), 10.5, theme::FG_DIM)
            ]]
            .spacing(6)
            .align_y(Alignment::Center);
            if peak_mb > 0 {
                r = r.push(w::btn_text("💡", 11.0, B::Link).on_press(Msg::ModalBudget {
                    path: p.path.clone(),
                    id: a.id.clone(),
                }));
            }
            w::badge(r, false)
        }
    };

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

    row![
        container(w::dot(&status)).width(c[0]),
        container(name).width(c[1]),
        container(w::t(a.agent.clone(), 12.0, theme::FG_DIM)).width(c[2]),
        container(sid).width(c[3]),
        container(budget).width(c[4]),
        container(arts).width(c[5]),
        container(w::t(opened, 12.0, theme::FG_DIM)).width(c[6]),
        container(actions).width(ACTIONS_W).align_x(Alignment::End),
    ]
    .spacing(10)
    .padding([9, 12])
    .align_y(Alignment::Center)
    .into()
}

/// Подпись чипа: `PR #123`, `issue #45`, короткий хост+путь для ссылок.
pub fn chip_label(kind: &str, text: &str, max: usize) -> String {
    let num = text.rsplit('/').next().unwrap_or("");
    match kind {
        "pr" => format!("PR #{num}"),
        "issue" => format!("issue #{num}"),
        _ => {
            let t = text
                .trim_start_matches("https://")
                .trim_start_matches("http://");
            short(t, max)
        }
    }
}

// ═══ terminal ═══

fn terminals(app: &App) -> El<'_> {
    let ws = &app.ws;
    let Some(tab) = ws.tab() else {
        return loading();
    };

    // ——— строка вкладок ———
    let back_path = ws.focused().map(|t| t.path.clone());
    let back_name = back_path
        .as_ref()
        .and_then(|p| app.states.get(p))
        .map(|p| p.info.name.clone())
        .unwrap_or_default();
    let mut tabs = Row::new().spacing(4).align_y(Alignment::Center);
    if let Some(p) = back_path {
        tabs = tabs.push(
            w::btn_text(format!("← {back_name}"), 12.0, B::Ghost).on_press(Msg::OpenProject(p)),
        );
    }
    for (i, t) in ws.tabs.iter().enumerate() {
        let active = i == ws.active;
        let ids: Vec<&String> = t.grid.iter().map(|(_, id)| id).collect();
        let names: Vec<String> = ids.iter().map(|id| short(&app.name_of(id), 18)).collect();
        // точка вкладки — худший статус её сессий
        let worst = ids
            .iter()
            .map(|id| session_status(app, id))
            .max_by_key(|s| match s.as_str() {
                "failed" | "oom-killed" => 3,
                "running" => 1,
                _ => 2,
            })
            .unwrap_or_default();
        let label = row![
            w::dot(&worst),
            w::t(
                names.join(" │ "),
                12.0,
                if active { theme::FG } else { theme::FG_DIM }
            ),
            w::btn_text("×", 12.0, B::Link).on_press(Msg::CloseTab(i)),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        tabs = tabs.push(
            container(
                w::btn(label, B::Item { active })
                    .on_press(Msg::SelectTab(i))
                    .padding([4, 10]),
            )
            .style(move |_| container::Style {
                border: iced::Border {
                    color: if active {
                        theme::BORDER
                    } else {
                        iced::Color::TRANSPARENT
                    },
                    width: 1.0,
                    radius: 6.0.into(),
                },
                ..Default::default()
            }),
        );
    }
    tabs = tabs.push(w::btn_text("+", 13.0, B::Ghost).on_press(app.new_terminal_msg()));
    let bar = w::bar(
        row![w::scroll_h(tabs), horizontal_space()]
            .spacing(14)
            .align_y(Alignment::Center),
        theme::BG_DEEP,
    )
    .padding([6, 10]);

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
            .style(move |_| container::Style {
                background: Some(theme::BG_DEEP.into()),
                border: iced::Border {
                    color: if focused {
                        theme::EDGE_BLUE
                    } else {
                        theme::BORDER
                    },
                    width: 1.0,
                    radius: 8.0.into(),
                },
                ..Default::default()
            })
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .spacing(6)
    .on_click(Msg::PaneClicked)
    .on_drag(Msg::PaneDragged)
    .on_resize(10, Msg::PaneResized);

    let mut col = column![bar, w::hline(theme::BORDER)];
    if !app.daemon_ok {
        col = col.push(
            container(
                w::panel(
                    row![
                        w::t("● daemon is not responding", 12.5, theme::RED),
                        horizontal_space(),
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
    col = col.push(
        container(grid)
            .padding(6)
            .width(Length::Fill)
            .height(Length::Fill),
    );
    container(col)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(theme::BG.into()),
            ..Default::default()
        })
        .into()
}

fn session_status(app: &App, id: &str) -> String {
    app.states
        .values()
        .find_map(|p| {
            p.assignments
                .iter()
                .find(|a| a.id == id)
                .map(|a| a.effective_status(&p.daemon_status))
        })
        .unwrap_or_default()
}

/// Шапка панели: статус соединения, имя, тип; действия — справа.
fn pane_head<'a>(app: &'a App, id: &'a str, focused: bool) -> El<'a> {
    let t = app.ws.terms.get(id);
    let found = app
        .states
        .values()
        .find_map(|p| p.assignments.iter().find(|a| a.id == id).map(|a| (p, a)));
    let (name, adhoc, sid, project) = match found {
        Some((p, a)) => (
            a.name.clone(),
            a.adhoc,
            a.agent_session_id.clone(),
            p.info.name.clone(),
        ),
        None => (id.to_string(), false, String::new(), String::new()),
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
    let path = t.map(|t| t.path.clone()).unwrap_or_default();
    // иконка + подсказка при наведении
    let icon = |glyph: &'a str, hint: &'a str, m: Msg| -> El<'a> {
        iced::widget::tooltip(
            w::btn_text(glyph, 14.0, B::Ghost)
                .on_press(m)
                .padding([1, 6]),
            container(w::t(hint, 11.0, theme::FG))
                .padding([3, 8])
                .style(|_| container::Style {
                    background: Some(theme::BG_RAISE.into()),
                    border: iced::Border {
                        color: theme::BORDER,
                        width: 1.0,
                        radius: 4.0.into(),
                    },
                    ..Default::default()
                }),
            iced::widget::tooltip::Position::Bottom,
        )
        .into()
    };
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
        w::dot(cs),
        if focused {
            w::bold(short(&name, 28), 12.0, theme::FG)
        } else {
            w::t(short(&name, 28), 12.0, theme::FG_DIM)
        },
        w::tag(if adhoc { "ad-hoc" } else { "role" }, !adhoc),
        w::t(format!("{project} · {ctext}"), 11.0, theme::FG_FAINT),
        horizontal_space(),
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
    let body = responsive(move |size| {
        shared.lock().unwrap().fit(size.width, size.height);
        let id = id.clone();
        // canvas по умолчанию 100×100 px — растягиваем на всю область
        iced::Element::new(
            iced::widget::canvas(TerminalWidget::new(Arc::clone(&shared)))
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .map(move |m: TermWidgetMsg| Msg::Term(id.clone(), m))
    });
    let _ = focused;
    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

// ═══ inspector ═══

fn inspector(app: &App) -> El<'_> {
    let sel = app.inspected();
    let ctx: El = match &sel {
        Some((p, a)) => row![
            w::t("Session:", 11.0, theme::FG_DIM),
            w::bold(short(&a.name, 14), 11.0, theme::BLUE),
            w::t(
                format!("· {} · {}", a.agent, short(&p.info.name, 10)),
                11.0,
                theme::FG_FAINT
            ),
        ]
        .spacing(5)
        .into(),
        None => w::t("Session: —", 11.0, theme::FG_DIM).into(),
    };

    let tab = |label: &str, t: InspectorTab| -> El {
        let active = app.inspector_tab == t;
        column![
            container(w::btn_text(label, 12.0, B::Item { active }).on_press(Msg::InspectorTab(t)))
                .center_x(Length::Fill)
                .padding([4, 0]),
            container(iced::widget::text(""))
                .width(Length::Fill)
                .height(2)
                .style(move |_| container::Style {
                    background: active.then_some(theme::BLUE.into()),
                    ..Default::default()
                }),
        ]
        .width(Length::FillPortion(1))
        .into()
    };
    let tabs = row![
        tab("Artifacts", InspectorTab::Artifacts),
        tab("Resources", InspectorTab::Resources),
        tab("Events", InspectorTab::Events),
    ];

    let pane: El = match app.inspector_tab {
        InspectorTab::Artifacts => inspector_artifacts(&sel),
        InspectorTab::Resources => inspector_resources(app, &sel),
        InspectorTab::Events => inspector_events(app, &sel),
    };

    container(column![
        row![
            container(ctx).padding([8, 14]).width(Length::Fill),
            container(collapse_btn("›", Msg::ToggleInspector))
                .padding(Padding::ZERO.top(4).right(6)),
        ],
        w::hline(theme::BORDER_SOFT),
        tabs,
        w::hline(theme::BORDER),
        w::scroll(container(pane).padding(14).width(Length::Fill)).height(Length::Fill),
    ])
    .width(INSPECTOR_W)
    .height(Length::Fill)
    .style(|_| container::Style {
        background: Some(theme::BG_DEEP.into()),
        ..Default::default()
    })
    .into()
}

type Sel<'a> = Option<(&'a ProjectState, &'a Assignment)>;

fn h5<'a>(s: &str, first: bool) -> El<'a> {
    container(w::h4(s))
        .padding(
            Padding::ZERO
                .top(if first { 0.0 } else { 14.0 })
                .bottom(8.0),
        )
        .into()
}

fn kv<'a>(k: &str, v: String, color: iced::Color) -> El<'a> {
    row![
        w::t(k.to_string(), 12.0, theme::FG_DIM),
        horizontal_space(),
        w::t(v, 12.0, color)
    ]
    .padding([3, 0])
    .into()
}

fn inspector_artifacts<'a>(sel: &Sel<'a>) -> El<'a> {
    let mut col = column![container(w::t(
        "extracted from output · dedup · LRU ≤500",
        11.0,
        theme::FG_DIM
    ))
    .padding(Padding::ZERO.bottom(10))];
    let Some((p, a)) = sel else {
        return col
            .push(w::t("select a session", 12.0, theme::FG_FAINT))
            .into();
    };
    let arts: Vec<_> = p.artifacts.iter().filter(|x| x.assign == a.id).collect();
    if arts.is_empty() {
        col = col.push(w::t(
            "no artifacts yet — the agent has not produced any",
            11.5,
            theme::FG_FAINT,
        ));
    }
    for x in arts {
        col = col
            .push(
                container(w::chip(
                    &x.kind,
                    chip_label(&x.kind, &x.text, 32),
                    x.count,
                    Msg::OpenUrl(x.url.clone()),
                ))
                .padding([6, 0]),
            )
            .push(w::hline(theme::BORDER_SOFT));
    }
    col.into()
}

fn mb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1} GB", kb as f64 / 1024.0 / 1024.0)
    } else {
        format!("{} MB", kb / 1024)
    }
}

/// Объём вывода: KB до мегабайта, дальше MB.
fn bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{} KB", n / 1024)
    } else {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    }
}

fn inspector_resources<'a>(app: &'a App, sel: &Sel<'a>) -> El<'a> {
    let Some((p, a)) = sel else {
        return w::t("select a session", 12.0, theme::FG_FAINT).into();
    };
    let live = p.info_of(&a.id);
    let running = live.map(|i| i.status == "running").unwrap_or(false);
    let rss = live.map(|i| i.rss_kb).unwrap_or(0);
    let peak = p.peaks.get(&a.id).copied().unwrap_or(0);
    let limit = live
        .map(|i| i.mem_limit.clone())
        .filter(|l| !l.is_empty())
        .or_else(|| p.mem_max(&a.agent).map(String::from));
    let limit_kb = limit
        .as_deref()
        .and_then(protoagent_core::budgets::parse_size)
        .map(|b| b / 1024);

    let mut col = column![
        h5("Memory (process tree)", true),
        kv(
            "RSS now",
            if running { mb(rss) } else { "—".into() },
            theme::FG
        ),
        kv(
            "peak per run",
            if peak > 0 { mb(peak) } else { "—".into() },
            theme::YELLOW
        ),
    ];
    let denom = limit_kb.unwrap_or(peak.max(1)) as f32;
    col = col.push(container(w::meter(rss as f32 / denom, theme::BLUE)).padding([4, 0]));
    col = col.push(match &limit {
        Some(l) => kv("limit", format!("≤{l}"), theme::GREEN),
        None => kv("limit", "none · observation mode".into(), theme::YELLOW),
    });
    let mode = app
        .home
        .health
        .as_ref()
        .map(|h| h.budget_mode.clone())
        .unwrap_or_else(|| "—".into());
    col = col.push(kv("budget mode", mode, theme::FG_DIM));

    col = col
        .push(h5("Processes", false))
        .push(kv(
            "pids",
            if running {
                live.map(|i| i.pids).unwrap_or(0).to_string()
            } else {
                "—".into()
            },
            theme::FG,
        ))
        .push(kv(
            "zombies (daemon)",
            app.home
                .health
                .as_ref()
                .map(|h| h.zombies.to_string())
                .unwrap_or_else(|| "—".into()),
            theme::GREEN,
        ));

    let out = live.map(|i| i.out_bytes).unwrap_or(0);
    let rate = app.rates.get(&a.id).map(|r| r.2).unwrap_or(0.0);
    col = col
        .push(h5("Output", false))
        .push(kv("this run", bytes(out), theme::FG))
        .push(kv(
            "rate",
            if rate >= 1024.0 * 1024.0 {
                format!("{:.1} MB/s", rate / 1024.0 / 1024.0)
            } else {
                format!("{:.0} KB/s", rate / 1024.0)
            },
            theme::FG,
        ));

    if limit.is_none() && peak > 0 {
        let (high, max) = protoagent_core::store::suggest_budget(peak / 1024);
        col = col.push(
            container(
                w::btn(
                    w::t(
                        format!(
                            "💡 observed peak {} — suggest memory.high {high} / max {max}?",
                            mb(peak)
                        ),
                        12.0,
                        theme::FG,
                    ),
                    B::Card { default: false },
                )
                .width(Length::Fill)
                .padding(12)
                .on_press(Msg::ModalBudget {
                    path: p.path.clone(),
                    id: a.id.clone(),
                }),
            )
            .padding(Padding::ZERO.top(16)),
        );
    }
    col.into()
}

fn inspector_events<'a>(app: &'a App, sel: &Sel<'a>) -> El<'a> {
    let id = sel.map(|(_, a)| a.id.clone());
    let mut col = Column::new();
    let mut any = false;
    for e in app.events.iter().rev() {
        // события выбранной сессии + общие (без привязки)
        if e.id.is_some() && e.id != id {
            continue;
        }
        any = true;
        col = col
            .push(
                column![
                    w::t(e.time.clone(), 10.0, theme::FG_FAINT),
                    w::t(e.text.clone(), 11.5, theme::FG)
                ]
                .spacing(2)
                .padding([7, 0]),
            )
            .push(w::hline(theme::BORDER_SOFT));
    }
    if !any {
        col = col.push(w::t("no events in this window yet", 11.5, theme::FG_FAINT));
    }
    col.into()
}

// ═══ statusbar ═══

fn statusbar(app: &App) -> El<'_> {
    w::bar(
        row![w::t(
            if app.status_msg.is_empty() {
                "ready".to_string()
            } else {
                app.status_msg.clone()
            },
            11.0,
            theme::FG_DIM
        ),]
        .spacing(14)
        .align_y(Alignment::Center),
        theme::BG_DEEP,
    )
    .padding([5.0, app.density.pad()])
    .into()
}

// ═══ helpers ═══

pub fn short(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!(
            "{}…",
            s.chars().take(n.saturating_sub(1)).collect::<String>()
        )
    } else {
        s.to_string()
    }
}

fn tilde(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && path.starts_with(&h) => format!("~{}", &path[h.len()..]),
        _ => path.to_string(),
    }
}
