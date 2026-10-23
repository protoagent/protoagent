fn main() -> iced::Result {
    iced::run("protoagent M0", update, view)
}

fn update(_state: &mut (), _msg: ()) {}

fn view(_state: &()) -> iced::Element<'_, ()> {
    iced::widget::container(
        iced::widget::column![
            iced::widget::text("protoagent · M0 ✓").size(28),
            iced::widget::text("iced собран без dev-пакетов").size(14),
        ]
        .spacing(12)
        .align_x(iced::alignment::Horizontal::Center),
    )
    .center(iced::Fill)
    .into()
}
