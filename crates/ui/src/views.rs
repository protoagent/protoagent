//! Экраны и каркас по прототипу docs/ui/prototype.html:
//! header / [rail | center | inspector].

use crate::data::{self, HomeCard, ProjectState};
use crate::w::{self, Kind as B};
use crate::{App, Conn, InspectorTab, Msg, Screen, TermScreen};

use iced::widget::{column, container, pick_list, responsive, row, space, Column, Row};
use iced::{Alignment, Element, Length, Padding};
use protoagent_core::store::Assignment;
use protoagent_ui_lib::termw::{gpu, TermWidgetMsg, TerminalWidget};
use protoagent_ui_lib::theme;
use std::sync::Arc;

pub const RAIL_W: f32 = 224.0;
pub const INSPECTOR_W: f32 = 280.0;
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
    if app.rail_open {
        main = main.push(rail(app));
        // граница-ручка: курсор «↔», тянется мышью
        main = main.push(drag_handle(true));
    }
    main = main.push(container(center).width(Length::Fill).height(Length::Fill));
    if app.inspector_open {
        main = main.push(drag_handle(false));
        main = main.push(inspector(app));
    }
    // обёртка постоянна (дерево виджетов не меняется); движение слушаем только во время перетаскивания
    let mut main = iced::widget::mouse_area(main).on_release(Msg::PanelDrag(None));
    if app.panel_drag.is_some() {
        main = main
            .interaction(iced::mouse::Interaction::ResizingHorizontally)
            .on_move(Msg::RailResize);
    }
    container(column![header(app), w::hline(theme::BORDER), main,])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(theme::BG.into()),
            text_color: Some(theme::FG),
            ..Default::default()
        })
        .into()
}

/// Граница боковой панели (`left` — левой): курсор «↔», тянется мышью.
fn drag_handle<'a>(left: bool) -> El<'a> {
    iced::widget::mouse_area(
        container(w::vline(theme::BORDER))
            .center_x(5)
            .height(Length::Fill),
    )
    .interaction(iced::mouse::Interaction::ResizingHorizontally)
    .on_press(Msg::PanelDrag(Some(left)))
    .into()
}

/// Иконка-кнопка с подсказкой при наведении.
fn icon_btn<'a>(glyph: &'a str, hint: &'a str, m: Msg) -> El<'a> {
    hinted(
        w::btn_text(glyph, 14.0, B::Ghost)
            .on_press(m)
            .padding([1, 6])
            .into(),
        hint,
    )
}

/// Значок ресурса в шапке панели: глиф + значение, подсказка при наведении.
fn res_stat<'a>(glyph: &'a str, value: String, hint: &'a str) -> El<'a> {
    hinted(
        row![
            w::t(glyph, 12.0, theme::FG_FAINT),
            w::t(value, 11.0, theme::FG_DIM)
        ]
        .spacing(3)
        .align_y(Alignment::Center)
        .into(),
        hint,
    )
}

/// CPU / RAM / диск дерева процессов сессии — шапка панели и строка таблицы.
fn res_stats<'a>(i: &protoagent_protocol::SessionInfo) -> Row<'a, Msg> {
    row![
        res_stat("◔", format!("{}%", i.cpu_pct), "CPU load, % of one core"),
        res_stat("▤", mb(i.rss_kb), "RAM (RSS of process tree)"),
        res_stat(
            "⇅",
            format!("{} / {}", bytes(i.disk_read), bytes(i.disk_write)),
            "Disk read / written this run",
        ),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
}

fn hinted<'a>(el: El<'a>, hint: impl Into<String>) -> El<'a> {
    iced::widget::tooltip(
        el,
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
        row![w::t("⌕ command…", 12.0, theme::FG_FAINT),].align_y(Alignment::Center),
        B::Normal,
    )
    .width(180)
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
    // §4.5.6 health: daemon memory always, zombies only when there are any
    if let Some(h) = app.home.health.as_ref().filter(|_| app.daemon_ok) {
        daemon = daemon.push(w::t(
            format!("· {} MB", h.daemon_rss_kb / 1024),
            12.0,
            theme::FG_FAINT,
        ));
        if h.zombies > 0 {
            daemon = daemon.push(w::t(format!("· {} zombies", h.zombies), 12.0, theme::RED));
        }
    }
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
            w::btn(
                w::t(
                    "◧",
                    14.0,
                    if app.rail_open {
                        theme::BLUE
                    } else {
                        theme::FG_DIM
                    }
                ),
                B::Item {
                    active: app.rail_open
                }
            )
            .padding([2, 6])
            .on_press(Msg::ToggleRail),
            logo,
            palette_btn,
            w::btn_text("+ Terminal", 12.5, B::Primary).on_press(app.new_terminal_msg()),
            w::btn_text("Add project", 12.5, B::Normal).on_press(Msg::PickFolder),
            space::horizontal(),
            daemon,
            icon_btn("↻", "Перезапустить интерфейс", Msg::RestartUi),
            w::btn_text("⚙", 15.0, B::Ghost)
                .padding([0, 6])
                .on_press(Msg::OpenSettings),
            w::btn(
                w::t(
                    "◨",
                    14.0,
                    if app.inspector_open {
                        theme::BLUE
                    } else {
                        theme::FG_DIM
                    }
                ),
                B::Item {
                    active: app.inspector_open
                }
            )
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
    // сколько символов шрифта `size` влезает в панель за вычетом `px` отступов
    let fit = |px: f32, size: f32| ((app.rail_w - px) / (0.6 * size)).max(4.0) as usize;
    let section = |s: &str| container(w::h4(s)).padding(Padding::from([12, 14]).bottom(6));
    let mut col = Column::new()
        .push(section("Nodes"))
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
                        row![w::dot(&status), name]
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
        Length::Fixed(40.0),
        Length::Fixed(72.0),
        Length::Fixed(190.0),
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
fn session_label(p: &ProjectState, a: &Assignment) -> (String, Option<String>) {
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
        w::btn_text(
            a.agent_session_id.chars().take(8).collect::<String>(),
            11.0,
            B::Link,
        )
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
        container(w::dot(&p.dot_status(a))).width(c[0]),
        container(name).width(c[1]),
        container(hinted(
            w::t(agent_glyph(&a.agent), 14.0, theme::FG_DIM).into(),
            a.agent.clone()
        ))
        .width(c[2]),
        container(sid).width(c[3]),
        container(resources).width(c[4]),
        container(arts).width(c[5]),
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

// ═══ terminal ═══

fn terminals(app: &App) -> El<'_> {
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
    let working = found.is_some_and(|(p, a)| p.working.contains(&a.id));
    let dot = if cs == "running" && working {
        "working"
    } else {
        cs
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

// ═══ inspector ═══

fn inspector(app: &App) -> El<'_> {
    let fit = |px: f32, size: f32| ((app.insp_w - px) / (0.6 * size)).max(4.0) as usize;
    let sel = app.inspected();
    let ctx: El = match &sel {
        Some((p, a)) => column![
            // полный заголовок с переносом, без обрезки
            w::bold(session_label(p, a).0, 12.5, theme::FG),
            row![
                w::t(short(&p.info.name, fit(140.0, 11.0)), 11.0, theme::FG_DIM),
                w::tag(&a.agent, false),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        ]
        .spacing(4)
        .into(),
        None => w::t("—", 11.0, theme::FG_DIM).into(),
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
        InspectorTab::Artifacts => inspector_artifacts(app, &sel),
        InspectorTab::Resources => inspector_resources(app, &sel),
        InspectorTab::Events => inspector_events(app, &sel),
    };

    container(column![
        container(ctx).padding([8, 14]).width(Length::Fill),
        w::hline(theme::BORDER_SOFT),
        tabs,
        w::hline(theme::BORDER),
        w::scroll(container(pane).padding(14).width(Length::Fill)).height(Length::Fill),
    ])
    .width(app.insp_w)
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
        space::horizontal(),
        w::t(v, 12.0, color)
    ]
    .padding([3, 0])
    .into()
}

/// Artifact kinds in filter order: (kind, icon, filter label). Unknown kinds go last.
const ART_KINDS: [(&str, &str, &str); 5] = [
    ("pr", "⌥", "PRs"),
    ("issue", "◎", "Issues"),
    ("link", "↗", "Links"),
    ("file", "▤", "Files"),
    ("todo", "□", "TODO"),
];

fn art_icon(kind: &str) -> &'static str {
    ART_KINDS
        .iter()
        .find(|(k, ..)| *k == kind)
        .map_or("◇", |(_, i, _)| *i)
}

fn inspector_artifacts<'a>(app: &'a App, sel: &Sel<'a>) -> El<'a> {
    let mut col = column![].spacing(6);
    let Some((p, a)) = sel else {
        return col
            .push(w::t("select a session", 12.0, theme::FG_FAINT))
            .into();
    };
    let arts: Vec<_> = p.artifacts.iter().filter(|x| x.assign == a.id).collect();
    if arts.is_empty() {
        return col
            .push(w::t(
                "no artifacts yet — the agent has not produced any",
                11.5,
                theme::FG_FAINT,
            ))
            .into();
    }

    // kinds present, in ART_KINDS order, then the rest by name
    let mut kinds: Vec<&str> = arts.iter().map(|x| x.kind.as_str()).collect();
    kinds.sort_by_key(|k| {
        (
            ART_KINDS
                .iter()
                .position(|(n, ..)| n == k)
                .unwrap_or(usize::MAX),
            *k,
        )
    });
    kinds.dedup();
    // a filter for a kind this session doesn't have shows everything
    let filter = app.art_filter.as_deref().filter(|f| kinds.contains(f));
    if kinds.len() > 1 {
        let chip = |label: String, k: Option<&str>| -> El<'a> {
            let active = filter == k;
            w::btn_text(label, 11.0, B::Item { active })
                .padding([2, 8])
                .on_press(Msg::ArtFilter(k.map(str::to_string)))
                .into()
        };
        let mut chips = row![chip(format!("All {}", arts.len()), None)].spacing(2);
        for k in &kinds {
            let n = arts.iter().filter(|x| x.kind == *k).count();
            let name = ART_KINDS
                .iter()
                .find(|(n, ..)| n == k)
                .map_or(*k, |(.., l)| *l);
            chips = chips.push(chip(format!("{} {name} {n}", art_icon(k)), Some(k)));
        }
        col = col
            .push(row![chips].wrap())
            .push(container(w::hline(theme::BORDER_SOFT)).padding([4, 0]));
    }

    for x in arts
        .into_iter()
        .filter(|x| filter.is_none_or(|f| x.kind == f))
    {
        let st = match app.gh.get(&x.url) {
            Some((_, Some(st))) => Some(st),
            _ => None,
        };
        col = col.push(art_card(x, st));
    }
    col.into()
}

/// One artifact as a clickable card: icon, short title, details underneath.
fn art_card<'a>(
    x: &'a crate::data::UiArtifact,
    st: Option<&'a protoagent_core::github::Status>,
) -> El<'a> {
    use iced::widget::text::Wrapping;
    let (head, sub): (El<'a>, Option<El<'a>>) = match protoagent_core::github::short_ref(&x.url) {
        Some(r) if x.kind == "pr" || x.kind == "issue" => {
            let mut c = column![w::t(
                st.map_or(String::new(), |s| s.title.clone()),
                11.5,
                theme::FG_DIM
            )
            .wrapping(Wrapping::WordOrGlyph)]
            .spacing(4);
            c = c.push(match st {
                Some(st) => gh_status_row(st),
                None => w::t("loading…", 10.5, theme::FG_FAINT).into(),
            });
            (w::bold(r, 12.5, theme::FG).into(), Some(c.into()))
        }
        _ if x.url.starts_with("http") => {
            let rest = x.url.split_once("://").map_or(x.url.as_str(), |(_, r)| r);
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let path = (!path.is_empty()).then(|| {
                El::from(
                    w::t(format!("/{path}"), 11.0, theme::FG_DIM).wrapping(Wrapping::WordOrGlyph),
                )
            });
            (w::bold(host.to_string(), 12.0, theme::FG).into(), path)
        }
        _ => (
            w::t(x.text.clone(), 12.0, theme::FG)
                .wrapping(Wrapping::WordOrGlyph)
                .into(),
            None,
        ),
    };
    let icon_color = match st.map(|s| s.state) {
        Some(protoagent_core::github::State::Open) => theme::GREEN,
        Some(protoagent_core::github::State::Merged) => theme::MAGENTA,
        Some(protoagent_core::github::State::Closed) => theme::RED,
        _ => theme::FG_FAINT,
    };
    let mut body = column![head].spacing(3).width(Length::Fill);
    if let Some(sub) = sub {
        body = body.push(sub);
    }
    let card = row![
        container(w::t(art_icon(&x.kind), 14.0, icon_color)).padding([1, 0]),
        body
    ]
    .spacing(10);
    let b = w::btn(card, B::Card { default: false }).padding([8, 10]);
    if x.url.is_empty() {
        b.into()
    } else {
        hinted(b.on_press(Msg::OpenUrl(x.url.clone())).into(), &x.url)
    }
}

/// PR/issue state pill, CI result, approvals and change requests with counts.
fn gh_status_row<'a>(st: &protoagent_core::github::Status) -> El<'a> {
    use protoagent_core::github::{Checks, State};
    let (label, fg, edge) = match st.state {
        State::Open => ("open", theme::GREEN, theme::EDGE_GREEN),
        State::Draft => ("draft", theme::FG_DIM, theme::BORDER),
        State::Merged => ("merged", theme::MAGENTA, theme::EDGE_MAGENTA),
        State::Closed => ("closed", theme::RED, theme::EDGE_RED),
    };
    let pill = container(w::t(label, 10.0, fg))
        .padding([1, 6])
        .style(move |_| container::Style {
            border: iced::border::rounded(999).color(edge).width(1),
            ..Default::default()
        });
    let mut r = row![pill].spacing(10).align_y(Alignment::Center);
    if let Some(c) = st.checks {
        let (c, l) = match c {
            Checks::Pass => (theme::GREEN, "CI passed"),
            Checks::Fail => (theme::RED, "CI failed"),
            Checks::Pending => (theme::YELLOW, "CI running"),
        };
        r = r.push(row![w::t("●", 10.0, c), w::t(l, 10.5, theme::FG_DIM)].spacing(3));
    }
    if st.approvals > 0 {
        r = r.push(w::t(format!("✓ {}", st.approvals), 11.0, theme::GREEN));
    }
    if st.changes > 0 {
        r = r.push(w::t(format!("✗ {}", st.changes), 11.0, theme::RED));
    }
    r.into()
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
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    } else {
        format!("{:.1} GB", n as f64 / 1024.0 / 1024.0 / 1024.0)
    }
}

fn inspector_resources<'a>(_app: &'a App, sel: &Sel<'a>) -> El<'a> {
    let Some((p, a)) = sel else {
        return w::t("select a session", 12.0, theme::FG_FAINT).into();
    };
    let live = p.info_of(&a.id);
    let running = live.filter(|i| i.status == protoagent_protocol::Status::Running);
    let peak = p.peaks.get(&a.id).copied().unwrap_or(0);
    let limit = live
        .map(|i| i.mem_limit.clone())
        .filter(|l| !l.is_empty())
        .or_else(|| p.mem_max(&a.agent).map(String::from));
    let limit_kb = limit
        .as_deref()
        .and_then(protoagent_core::budgets::parse_size)
        .map(|b| b / 1024);
    let dash = || "—".to_string();

    // ── сейчас: процесс со всеми потомками
    let mut col = column![h5("Now · agent + all child processes", true)];
    match running {
        Some(i) => {
            let ram = match &limit {
                Some(l) => format!("{} of {l}", mb(i.rss_kb)),
                None => mb(i.rss_kb),
            };
            let denom = limit_kb.unwrap_or(peak.max(1)) as f32;
            col = col
                .push(kv("CPU", format!("{}%", i.cpu_pct), theme::FG))
                .push(kv("RAM", ram, theme::FG))
                .push(container(w::meter(i.rss_kb as f32 / denom, theme::BLUE)).padding([4, 0]));
            if i.shmem_kb > 0 {
                col = col.push(kv("  of it in /tmp files", mb(i.shmem_kb), theme::FG_DIM));
            }
            col = col
                .push(kv(
                    "Disk read / written",
                    format!("{} / {}", bytes(i.disk_read), bytes(i.disk_write)),
                    theme::FG,
                ))
                .push(kv("Processes", i.pids.to_string(), theme::FG));
        }
        None => col = col.push(w::t("not running", 12.0, theme::FG_FAINT)),
    }

    // ── итого по заданию
    let cpu_run = running.map(|i| i.cpu_ms).unwrap_or(0);
    let cpu_total = p.cpu_hist.get(&a.id).copied().unwrap_or(0) + cpu_run;
    col = col
        .push(h5("Totals", false))
        .push(kv("CPU time, all runs", duration(cpu_total), theme::FG))
        .push(kv(
            "RAM peak",
            if peak > 0 { mb(peak) } else { dash() },
            theme::FG,
        ))
        .push(kv(
            "Stored data (log, artifacts, stats)",
            bytes(p.data_bytes.get(&a.id).copied().unwrap_or(0)),
            theme::YELLOW,
        ));
    if let Some(i) = live.filter(|i| !i.tmp_dir.is_empty()) {
        col = col
            .push(kv("Temp folder", bytes(i.tmp_bytes), theme::YELLOW))
            .push(
                w::btn_text(short(&i.tmp_dir, 48), 11.0, B::Link)
                    .on_press(Msg::OpenUrl(i.tmp_dir.clone())),
            );
    }

    // ── лимиты
    col = col.push(h5("Limits", false)).push(match &limit {
        Some(l) => kv("RAM limit", l.clone(), theme::GREEN),
        None => kv("RAM limit", "none".into(), theme::FG_DIM),
    });
    col = col.push(
        container(
            w::btn_text("⊘ Set limits…", 12.0, B::Normal).on_press(Msg::ModalBudget {
                path: p.path.clone(),
                id: a.id.clone(),
            }),
        )
        .padding(Padding::ZERO.top(8)),
    );
    if limit.is_none() && peak > 0 {
        let (_, max) = protoagent_core::store::suggest_budget(peak / 1024);
        col = col.push(
            container(
                w::btn(
                    w::t(
                        format!("💡 peak was {} — set a {max} limit?", mb(peak)),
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
            .padding(Padding::ZERO.top(12)),
        );
    }
    col.into()
}

/// 5.5 s · 12m 03s · 2h 14m
fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{:.1} s", ms as f64 / 1000.0),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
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

// ═══ helpers ═══

/// Иконка агента в таблице; имя — в подсказке.
fn agent_glyph(agent: &str) -> String {
    if agent.starts_with("claude") {
        "✻".into()
    } else {
        agent.chars().next().unwrap_or('?').to_uppercase().collect()
    }
}

/// Строка во всю доступную ширину: многоточие по реальной ширине (моноширинный
/// шрифт — 0.6 em на символ), а не по оценке отступов.
fn fit_text<'a>(s: String, size: f32, color: iced::Color) -> El<'a> {
    container(responsive(move |sz| {
        // shortcut: ~0.55 em per Geist char, wide caps may clip; measure via cosmic-text if it shows
        w::t(short(&s, (sz.width / (0.55 * size)) as usize), size, color)
            .wrapping(iced::widget::text::Wrapping::None)
            .into()
    }))
    .width(Length::Fill)
    .height((size * 1.3).ceil())
    .into()
}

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
