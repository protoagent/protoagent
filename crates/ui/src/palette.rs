//! Командная палитра Ctrl+P (SPEC 4.5).

use crate::theme;
use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Element, Length};

use crate::Msg;

#[derive(Debug, Clone)]
pub struct Item {
    pub section: &'static str,
    pub label: String,
    pub msg: Msg,
}

#[derive(Default)]
pub struct Palette {
    pub open: bool,
    pub query: String,
    pub sel: usize,
}

impl Palette {
    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.sel = 0;
    }
    pub fn close(&mut self) {
        self.open = false;
    }
}

pub fn filtered<'a>(items: &'a [Item], query: &str) -> Vec<&'a Item> {
    let q = query.to_lowercase();
    items
        .iter()
        .filter(|i| q.is_empty() || i.label.to_lowercase().contains(&q))
        .collect()
}

pub fn view<'a>(p: &Palette, items: &'a [Item]) -> Element<'a, Msg> {
    let visible = filtered(items, &p.query);
    let sel = p.sel.min(visible.len().saturating_sub(1));

    let mut list = column![].spacing(2);
    if visible.is_empty() {
        list = list.push(text("no matches").size(13).color(theme::FG_DIM));
    }
    for (i, item) in visible.iter().enumerate() {
        let roww = row![
            text(format!("[{}]", item.section))
                .size(11)
                .color(theme::FG_FAINT),
            text(item.label.clone()).size(13),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        let roww: Element<'a, Msg> = if i == sel {
            container(roww)
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(theme::BG_HOVER.into()),
                    border: iced::Border {
                        radius: 4.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .into()
        } else {
            container(roww).width(Length::Fill).into()
        };
        list = list.push(roww);
    }

    container(
        column![
            text_input("type a command…", &p.query)
                .on_input(Msg::PaletteQuery)
                .width(Length::Fill),
            scrollable(list).height(Length::Fixed(320.0)),
            text("↑↓ navigate · Enter run · Esc close")
                .size(11)
                .color(theme::FG_FAINT),
        ]
        .spacing(10),
    )
    .padding(16)
    .style(|_| container::Style {
        background: Some(theme::BG_RAISE.into()),
        border: iced::Border {
            radius: 10.0.into(),
            color: theme::BORDER,
            width: 1.0,
        },
        ..Default::default()
    })
    .width(Length::Fixed(520.0))
    .into()
}

pub fn backdrop<'a>(p: &Palette, items: &'a [Item]) -> Element<'a, Msg> {
    container(view(p, items))
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .align_y(Alignment::Start)
        .padding(60)
        .into()
}
