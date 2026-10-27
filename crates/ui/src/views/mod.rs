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

mod header;
mod history;
mod home;
mod inspector;
mod project;
mod rail;
mod terminal;

use header::header;
use history::history;
use home::home;
use inspector::inspector;
use inspector::{bytes, mb};
#[cfg(test)] // only main.rs tests reach it from outside
pub use project::chip_label;
use project::{project, session_label};
use rail::rail;
use terminal::terminals;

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
            w::t(value, 11.0, theme::FG_DIM).font(theme::MONO)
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
