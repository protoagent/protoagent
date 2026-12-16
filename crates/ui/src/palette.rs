//! Command palette Ctrl+P (SPEC 4.5, mockup `#palette`).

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
    /// Matches past `MAX_SHOWN`, not shown: the query narrows them down.
    pub more: usize,
}

/// Rows the palette builds at most; the list scrolls in 320 px, typing filters the rest.
const MAX_SHOWN: usize = 100;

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
        let all = filtered(items, &self.query);
        self.more = all.len().saturating_sub(MAX_SHOWN);
        self.shown = all.into_iter().take(MAX_SHOWN).cloned().collect();
        self.sel = 0;
    }
    /// Rebuilds the open list from fresh items (sessions come and go), keeping the selected
    /// row on the same command when it is still there.
    pub fn update_items(&mut self, items: &[Item]) {
        let cur = (self.shown.get(self.sel)).map(|i| (i.section, i.label.clone()));
        self.refresh(items);
        if let Some((section, label)) = cur {
            let at = (self.shown.iter()).position(|i| i.section == section && i.label == label);
            self.sel = at.unwrap_or(0);
        }
    }
    pub fn close(&mut self) {
        self.open = false;
        self.shown.clear();
    }
}

/// Substring filter on label or section (as in the mockup).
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

    let kbd = |key: &'static str| {
        container(t(key, T_META, FG_2))
            .padding([1.0, 5.0])
            .style(|_| surface(theme::RAISED, LINE_2, theme::R_S))
    };

    let section_icon = |sec: &str, selected: bool| -> Element<'a, Msg> {
        let color = if sec == "Attention" || selected {
            FG
        } else {
            FG_3
        };
        let svg = match sec {
            "Attention" => components::ICON_WARN,
            "Screens" => components::ICON_FOLDER,
            "Actions" => components::ICON_TERM,
            _ => components::ICON_SEARCH,
        };
        components::icon(svg, 13.0, color)
    };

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
    let mut last_sec: Option<&'static str> = None;
    for (i, item) in visible.iter().enumerate() {
        let selected = i == sel;
        if last_sec != Some(item.section) {
            let top = if last_sec.is_some() { SP2 } else { theme::SP1 };
            list = list.push(container(label(item.section)).padding(iced::Padding {
                top,
                right: SP4,
                bottom: theme::SP1,
                left: SP4,
            }));
            last_sec = Some(item.section);
        }
        let mut r = row![
            section_icon(item.section, selected),
            t(item.label.clone(), T_BODY, FG)
        ]
        .spacing(SP2)
        .align_y(iced::Alignment::Center);
        if selected {
            r = r.push(space::horizontal()).push(t("↵", T_META, FG_2));
        }

        let entry = area(
            container(r).width(Length::Fill),
            selected,
            Msg::Palette(PaletteMsg::Run(i)),
        )
        .padding([SP2, SP4])
        .width(Length::Fill);

        let bar_color = if selected {
            FG
        } else {
            iced::Color::TRANSPARENT
        };
        let bar = container(space::horizontal())
            .width(theme::SP_XS)
            .height(Length::Fill)
            .style(move |_| surface(bar_color, iced::Color::TRANSPARENT, 0.0));
        list = list.push(stack![entry, bar]);
    }
    if p.more > 0 {
        let note = format!("{} more — type to narrow", p.more);
        list = list.push(container(t(note, T_META, FG_3)).padding([SP2, SP4]));
    }

    let input = text_input("Type a command or a session name…", &p.query)
        .id(INPUT_ID)
        .on_input(|m| Msg::Palette(PaletteMsg::Query(m)))
        .on_submit(Msg::Palette(PaletteMsg::Exec))
        .size(T_BODY)
        .padding([SP3, SP2])
        .style(|_, _| text_input::Style {
            background: iced::Background::Color(iced::Color::TRANSPARENT),
            border: iced::Border::default(),
            icon: FG_2,
            placeholder: FG_3,
            value: FG,
            selection: LINE_2,
        });

    let search_bar = container(
        row![
            components::icon(components::ICON_SEARCH, 14.0, FG_2),
            input,
            kbd("Esc"),
        ]
        .spacing(SP2)
        .align_y(iced::Alignment::Center),
    )
    .padding([0.0, SP4]);

    let footer = container(
        row![
            kbd("↑↓"),
            t("select", T_META, FG_3),
            space::horizontal().width(SP2),
            kbd("Enter"),
            t("run", T_META, FG_3),
            space::horizontal().width(SP2),
            kbd("Esc"),
            t("close", T_META, FG_3),
        ]
        .spacing(theme::SP1)
        .align_y(iced::Alignment::Center),
    )
    .padding([SP2, SP4]);

    let body = boxed(
        column![
            search_bar,
            hline(),
            container(components::scroll(list)).height(320),
            hline(),
            footer,
        ],
        OVERLAY,
        LINE,
        R_L,
    )
    .width(560);

    // click outside the palette closes it; inside the palette does not (opaque)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn items(labels: &[&str]) -> Vec<Item> {
        (labels.iter())
            .map(|l| Item {
                section: "Sessions",
                label: l.to_string(),
                msg: Msg::Noop,
            })
            .collect()
    }

    /// An open palette follows the items and keeps the selected command.
    #[test]
    fn update_items_keeps_the_selection_and_drops_gone_rows() {
        let mut p = Palette::default();
        p.open(&items(&["a", "b", "c"]));
        p.sel = 2;
        p.update_items(&items(&["b", "c"]));
        assert_eq!(p.shown.len(), 2, "a gone session leaves the list");
        assert_eq!(p.shown[p.sel].label, "c");
        p.update_items(&items(&["b"]));
        assert_eq!(p.sel, 0, "the selected row went: back to the top");
    }

    #[test]
    fn the_list_is_capped() {
        let labels: Vec<String> = (0..MAX_SHOWN + 5).map(|i| i.to_string()).collect();
        let mut p = Palette::default();
        p.open(&items(
            &labels.iter().map(String::as_str).collect::<Vec<_>>(),
        ));
        assert_eq!((p.shown.len(), p.more), (MAX_SHOWN, 5));
    }
}
