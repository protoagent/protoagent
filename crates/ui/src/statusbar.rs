//! Статус-бар: последнее событие + подсказки хоткеев (SPEC §3).

use crate::theme;
use iced::widget::{container, row, text};
use iced::Length;

pub fn view(
    last_event: &str,
    daemon_ok: bool,
    density: crate::theme::Density,
) -> iced::Element<'static, Msg> {
    let daemon = if daemon_ok {
        text("● daemon").size(11).color(theme::GREEN)
    } else {
        text("● daemon down").size(11).color(theme::RED)
    };
    container(
        row![
            text(last_event.to_string()).size(11).color(theme::FG_DIM),
            iced::widget::horizontal_space(),
            text(format!("density: {:?}", density))
                .size(11)
                .color(theme::FG_FAINT),
            text(" · Ctrl+P palette · Ctrl+T new terminal · Ctrl+B rail · Ctrl+I inspector")
                .size(11)
                .color(theme::FG_FAINT),
            daemon,
        ]
        .spacing(10),
    )
    .width(Length::Fill)
    .padding([6, 14])
    .style(|_| container::Style {
        background: Some(theme::BG_DEEP.into()),
        border: iced::Border {
            color: theme::BORDER,
            width: 1.0,
            ..Default::default()
        },
        ..Default::default()
    })
    .into()
}

use crate::Msg;
