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
use project::{project, session_label};
use rail::rail;
use terminal::terminals;

pub const RAIL_W: f32 = 272.0;
pub const INSPECTOR_W: f32 = 280.0;
const CARD_MIN_W: f32 = 260.0;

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
    } else if agent.starts_with("opencode") {
        "oc".into()
    } else {
        agent.chars().next().unwrap_or('?').to_uppercase().collect()
    }
}

/// Agent icon: a small rounded square with `agent_glyph` (mockup `.ag.sm`);
/// claude terracotta, opencode light, others grey. Name in the tooltip.
fn agent_badge<'a>(agent: &str) -> El<'a> {
    let (bg, fg) = if agent.starts_with("claude") {
        (iced::Color::from_rgb8(0xd9, 0x77, 0x57), iced::Color::WHITE)
    } else if agent.starts_with("opencode") {
        (theme::S12, theme::S1)
    } else {
        (theme::S5, theme::S12)
    };
    let g = agent_glyph(agent);
    let size = if g.chars().count() > 1 { 7.5 } else { 10.0 };
    hinted(
        container(w::bold(g, size, fg))
            .center(15)
            .style(move |_| container::Style {
                background: Some(bg.into()),
                border: iced::border::rounded(4),
                ..Default::default()
            })
            .into(),
        agent.to_string(),
    )
}

/// Строка во всю доступную ширину, обрезанная с «…» по реальной ширине текста.
fn fit_text<'a>(s: String, size: f32, color: iced::Color) -> El<'a> {
    fit_text_font(s, size, color, theme::SANS)
}

/// `fit_text` in the given font (the cut is measured with that font).
fn fit_text_font<'a>(s: String, size: f32, color: iced::Color, font: iced::Font) -> El<'a> {
    container(responsive(move |sz| {
        w::t(fit(&s, sz.width, size, font), size, color)
            .font(font)
            .wrapping(iced::widget::text::Wrapping::None)
            .into()
    }))
    .width(Length::Fill)
    .height((size * 1.3).ceil())
    .into()
}

/// `s` as is when it fits `max` px, else its longest prefix + "…" that does.
fn fit(s: &str, max: f32, size: f32, font: iced::Font) -> String {
    use iced::advanced::text::{self, Paragraph as _};
    let width = |t: &str| {
        <iced::Renderer as text::Renderer>::Paragraph::with_text(text::Text {
            content: t,
            bounds: iced::Size::INFINITE,
            size: size.into(),
            line_height: Default::default(),
            font,
            align_x: Default::default(),
            align_y: iced::alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::None,
        })
        .min_width()
    };
    if width(s) <= max {
        return s.to_string();
    }
    // binary search over the char count: widths grow with the prefix
    let (mut lo, mut hi) = (0, s.chars().count());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width(&short(s, mid)) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    short(s, lo.max(1))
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
