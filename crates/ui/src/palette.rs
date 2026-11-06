//! Командная палитра Ctrl+P (SPEC 4.5, прототип `#palette`).

use iced::widget::{column, container, mouse_area, opaque, row, space, stack, text_input, Column};
use iced::{Element, Length};
use protoagent_ui_lib::components::{self, area, boxed, hline, label, surface, t};
use protoagent_ui_lib::theme::{
    self, FG, FG_2, FG_3, LINE, LINE_2, OVERLAY, R_L, SP2, SP3, SP4, T_BODY, T_META,
};

use crate::{Msg, PaletteMsg};

pub const INPUT_ID: &str = "palette-input";

#[derive(Debug, Clone)]
pub struct Item {
    pub section: &'static str,
    pub label: String,
    pub msg: Msg,
}

#[derive(Debug, Clone, Default)]
pub struct Palette {
    pub open: bool,
    pub query: String,
    pub sel: usize,
    /// The filtered items as shown, taken on open and on each query: `sel` and `Run(i)` index
    /// this list, so a tick that changes the items cannot shift a click onto another command.
    pub shown: Vec<Item>,
}

impl Palette {
    pub fn open(&mut self, items: &[Item]) {
        self.open = true;
        self.query.clear();
        self.refresh(items);
    }
    pub fn query(&mut self, q: String, items: &[Item]) {
        self.query = q;
        self.refresh(items);
    }
    fn refresh(&mut self, items: &[Item]) {
        self.shown = filtered(items, &self.query).into_iter().cloned().collect();
        self.sel = 0;
    }
    pub fn close(&mut self) {
        self.open = false;
        self.shown.clear();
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

pub fn view<'a>(p: &Palette) -> Element<'a, Msg> {
    let visible = &p.shown;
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
            container(label(item.section)).width(96),
            t(item.label.clone(), T_BODY, FG),
        ]
        .spacing(SP2)
        .align_y(iced::Alignment::Center);
        let selected = i == sel;
        let entry = area(
            container(r).width(Length::Fill),
            selected,
            Msg::Palette(PaletteMsg::Run(i)),
        )
        .padding([SP2, SP4])
        .width(Length::Fill);
        // the selected row: RAISED plus a 2 px FG bar (SYSTEM.md §1)
        let bar = container(space::horizontal())
            .width(theme::SP_XS)
            .height(Length::Fill)
            .style(move |_| {
                surface(
                    if selected {
                        FG
                    } else {
                        iced::Color::TRANSPARENT
                    },
                    iced::Color::TRANSPARENT,
                    0.0,
                )
            });
        list = list.push(stack![entry, bar]);
    }

    let input = text_input("Type a command or a session name…", &p.query)
        .id(INPUT_ID)
        .on_input(|m| Msg::Palette(PaletteMsg::Query(m)))
        .on_submit(Msg::Palette(PaletteMsg::Exec))
        .size(T_BODY)
        .padding([SP3, SP4])
        .style(|_, _| text_input::Style {
            background: iced::Background::Color(iced::Color::TRANSPARENT),
            border: iced::Border::default(),
            icon: FG_2,
            placeholder: FG_3,
            value: FG,
            selection: LINE_2,
        });

    let body = boxed(
        column![
            input,
            hline(),
            container(components::scroll(list)).height(320),
            hline(),
            container(t("↑↓ select · Enter run · Esc close", T_META, FG_3)).padding([SP2, SP4]),
        ],
        OVERLAY,
        LINE,
        R_L,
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
                background: Some(theme::SCRIM.into()),
                ..Default::default()
            }),
    )
    .on_press(Msg::Palette(PaletteMsg::Close))
    .into()
}
