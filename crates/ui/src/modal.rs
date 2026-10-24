//! Модалки (SPEC 4.6): Pin / Delete / Budget / Init. Единый overlay.

use crate::theme;
use iced::widget::{button, column, container, row, text, text_input};
use iced::{Alignment, Element, Length};

use crate::Msg;

#[derive(Debug, Clone)]
pub enum Kind {
    Pin {
        path: String,
        id: String,
    },
    Delete {
        path: String,
        id: String,
        name: String,
    },
    Budget {
        id: String,
        agent: String,
        peak_mb: u64,
        high: String,
        max: String,
    },
    Init {
        path: String,
    },
}

pub fn view<'a>(kind: &Kind, text_value: &str) -> Element<'a, Msg> {
    let frame = |inner: Element<'a, Msg>| -> Element<'a, Msg> {
        container(inner)
            .padding(18)
            .max_width(460)
            .style(|_| container::Style {
                background: Some(theme::BG_RAISE.into()),
                border: iced::Border {
                    radius: 10.0.into(),
                    color: theme::BORDER,
                    width: 1.0,
                },
                ..Default::default()
            })
            .into()
    };
    match kind {
        Kind::Pin { path, id } => frame(
            column![
                text("Pin as assignment").size(16),
                text("session keeps its id and history; only the name changes")
                    .size(12)
                    .color(theme::FG_DIM),
                text_input("assignment name", text_value)
                    .on_input(Msg::ModalText)
                    .on_submit(Msg::PinAssignment {
                        path: path.clone(),
                        id: id.clone(),
                        name: text_value.to_string(),
                    })
                    .width(Length::Fill),
                row![
                    button(text("Cancel").size(13)).on_press(Msg::CloseModal),
                    button(text("Pin").size(13)).on_press(Msg::PinAssignment {
                        path: path.clone(),
                        id: id.clone(),
                        name: text_value.to_string(),
                    }),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .into(),
        ),
        Kind::Delete { name, .. } => frame(
            column![
                text("Delete assignment").size(16),
                text(format!(
                    "delete \"{name}\"? history is kept until log rotation"
                ))
                .size(12)
                .color(theme::FG_DIM),
                row![
                    button(text("Cancel").size(13)).on_press(Msg::CloseModal),
                    button(text("Delete").size(13)).on_press(Msg::Noop),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .into(),
        ),
        Kind::Budget {
            agent,
            peak_mb,
            high,
            max,
            ..
        } => frame(
            column![
                text("Suggest budget").size(16),
                text(format!("agent: {agent} · observed peak: {peak_mb} MB"))
                    .size(12)
                    .color(theme::FG_DIM),
                row![
                    text("memory.high").size(13).color(theme::FG_DIM),
                    text(high.clone()).size(13),
                    text("memory.max").size(13).color(theme::FG_DIM),
                    text(max.clone()).size(13),
                ]
                .spacing(12),
                row![
                    button(text("Cancel").size(13)).on_press(Msg::CloseModal),
                    button(text("Apply to project profile").size(13)).on_press(Msg::BudgetApply {
                        id: String::new(),
                        high: high.clone(),
                        max: max.clone(),
                    }),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .into(),
        ),
        Kind::Init { path } => frame(
            column![
                text("Initialize project").size(16),
                text(format!("no .protoagent in {path} — create one?"))
                    .size(12)
                    .color(theme::FG_DIM),
                row![
                    button(text("Cancel").size(13)).on_press(Msg::CloseModal),
                    button(text("Create project").size(13))
                        .on_press(Msg::InitProject(path.clone())),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .into(),
        ),
    }
}

pub fn backdrop<'a>(kind: &Kind, text_value: &str) -> Element<'a, Msg> {
    container(view(kind, text_value))
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(|_| container::Style {
            background: Some(iced::Color::from_rgba(0.0, 0.0, 0.0, 0.55).into()),
            ..Default::default()
        })
        .into()
}
