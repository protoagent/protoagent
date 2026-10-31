//! Командная палитра Ctrl+P (SPEC 4.5, прототип `#palette`).

use crate::w::{self, Kind};
use iced::widget::{column, container, mouse_area, opaque, row, text_input, Column};
use iced::{Element, Length};
use protoagent_ui_lib::{components, theme};

use crate::Msg;

pub const INPUT_ID: &str = "palette-input";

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

/// Фильтр по подстроке в названии или секции (как в прототипе).
pub fn filtered<'a>(items: &'a [Item], query: &str) -> Vec<&'a Item> {
    let q = query.to_lowercase();
    items
        .iter()
        .filter(|i| {
            q.is_empty()
                || i.label.to_lowercase().contains(&q)
                || i.section.to_lowercase().contains(&q)
        })
        .collect()
}

pub fn view<'a>(p: &Palette, items: &[Item]) -> Element<'a, Msg> {
    let visible = filtered(items, &p.query);
    let sel = p.sel.min(visible.len().saturating_sub(1));

    let mut list = Column::new();
    if visible.is_empty() {
        list = list.push(
            container(components::state_block(components::Block::Empty {
                title: "Nothing found".into(),
                why: format!("No command or session matches “{}”.", p.query),
                action: None,
            }))
            .padding(theme::SP3),
        );
    }
    for (i, item) in visible.iter().enumerate() {
        let r = row![
            container(w::t(item.section.to_uppercase(), 10.0, theme::FG_FAINT)).width(96),
            w::t(item.label.clone(), 13.0, theme::FG),
        ]
        .spacing(10)
        .align_y(iced::Alignment::Center);
        let entry = w::btn(
            container(r).width(Length::Fill),
            Kind::Pick { active: i == sel },
        )
        .padding([9, 16])
        .width(Length::Fill)
        .on_press(Msg::PaletteRun(i));
        list = list.push(w::accent_left(entry, i == sel));
    }

    let input = text_input("Type a command or a session name…", &p.query)
        .id(INPUT_ID)
        .on_input(Msg::PaletteQuery)
        .on_submit(Msg::PaletteExec)
        .size(13)
        .padding([14, 16])
        .style(|_, _| text_input::Style {
            background: iced::Background::Color(iced::Color::TRANSPARENT),
            border: iced::Border::default(),
            icon: theme::FG_DIM,
            placeholder: theme::FG_FAINT,
            value: theme::FG,
            selection: theme::EDGE_BLUE,
        });

    let body = w::panel(
        column![
            input,
            w::hline(theme::BORDER),
            w::scroll(list).height(Length::Shrink).height(320),
            w::hline(theme::BORDER),
            container(w::t(
                "↑↓ select · Enter run · Esc close",
                10.5,
                theme::FG_FAINT
            ))
            .padding([8, 16]),
        ],
        theme::BG_RAISE,
        theme::BORDER,
        12.0,
    )
    .width(560);

    // клик мимо палитры — закрыть; по самой палитре — нет (opaque)
    mouse_area(
        container(opaque(body))
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .padding(iced::Padding {
                top: 100.0,
                ..Default::default()
            })
            .style(|_| container::Style {
                background: Some(theme::BACKDROP.into()),
                ..Default::default()
            }),
    )
    .on_press(Msg::PaletteClose)
    .into()
}
