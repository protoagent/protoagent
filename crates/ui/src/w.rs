//! Стилизованные примитивы по прототипу (кнопки, чипы, теги, точки, панели).
//! Все цвета — из `theme`; виды собираются только из этих кирпичей.

use iced::widget::{button, container, row, text, Button, Container, Text};
use iced::{border, Background, Border, Element, Length, Padding, Shadow};
use protoagent_ui_lib::theme;

pub type Btn<'a, M> = Button<'a, M>;

fn edge(color: iced::Color, radius: f32) -> Border {
    Border {
        color,
        width: 1.0,
        radius: radius.into(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Normal,
    Primary,
    Ghost,
    Danger,
    /// пункт рельса/вкладка: без рамки, подсветка фоном `--bg-raise`
    Item {
        active: bool,
    },
    /// пункт палитры: фон палитры уже `--bg-raise`, выбор — `--bg-hover`
    Pick {
        active: bool,
    },
    /// карточка/строка-кнопка: рамка, подсветка рамкой при hover
    Card {
        default: bool,
    },
    /// пунктирная «+ Add project…» (iced не умеет пунктир — приглушённая рамка)
    Dashed,
    /// текст-ссылка (session id, путь)
    Link,
}

/// Кнопка со стилем прототипа.
pub fn btn<'a, M: Clone + 'a>(content: impl Into<Element<'a, M>>, kind: Kind) -> Btn<'a, M> {
    let padding = match kind {
        Kind::Item { .. } | Kind::Pick { .. } => Padding::from([5, 14]),
        Kind::Card { .. } | Kind::Dashed => Padding::from(14),
        Kind::Link => Padding::ZERO,
        _ => Padding::from([4, 10]),
    };
    button(content)
        .padding(padding)
        .style(move |_, status| button_style(kind, status))
}

/// Кнопка с текстовой подписью нужного размера.
pub fn btn_text<'a, M: Clone + 'a>(label: impl Into<String>, size: f32, kind: Kind) -> Btn<'a, M> {
    let color = match kind {
        Kind::Primary => theme::FG_ON_PRIMARY,
        Kind::Danger => theme::RED,
        Kind::Ghost | Kind::Link => theme::FG_DIM,
        Kind::Item { active: false } => theme::FG_FAINT,
        _ => theme::FG,
    };
    let mut t = t(label, size, color);
    if kind == Kind::Primary {
        t = t.font(theme::BOLD);
    }
    btn(t, kind)
}

fn button_style(kind: Kind, status: button::Status) -> button::Style {
    let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let base = button::Style {
        background: Some(Background::Color(theme::BG_RAISE)),
        text_color: theme::FG,
        border: edge(theme::BORDER, 6.0),
        shadow: Shadow::default(),
    };
    match kind {
        Kind::Normal => button::Style {
            background: Some(Background::Color(if hover {
                theme::BG_HOVER
            } else {
                theme::BG_RAISE
            })),
            border: edge(
                if hover {
                    theme::FG_FAINT
                } else {
                    theme::BORDER
                },
                6.0,
            ),
            ..base
        },
        Kind::Primary => button::Style {
            background: Some(Background::Color(if hover {
                lighten(theme::BLUE, 0.08)
            } else {
                theme::BLUE
            })),
            text_color: theme::FG_ON_PRIMARY,
            border: edge(theme::BLUE, 6.0),
            ..base
        },
        Kind::Danger => button::Style {
            background: Some(Background::Color(if hover {
                theme::BG_HOVER
            } else {
                theme::BG_RAISE
            })),
            text_color: theme::RED,
            border: edge(theme::EDGE_RED, 6.0),
            ..base
        },
        Kind::Ghost => button::Style {
            background: hover.then_some(Background::Color(theme::BG_RAISE)),
            text_color: if hover { theme::FG } else { theme::FG_DIM },
            border: edge(iced::Color::TRANSPARENT, 6.0),
            ..base
        },
        Kind::Pick { active } => button::Style {
            background: (hover || active).then_some(Background::Color(theme::BG_HOVER)),
            text_color: theme::FG,
            border: Border::default(),
            ..base
        },
        Kind::Item { active } => button::Style {
            background: (hover || active).then_some(Background::Color(theme::BG_RAISE)),
            text_color: if hover || active {
                theme::FG
            } else {
                theme::FG_DIM
            },
            border: Border::default(),
            ..base
        },
        Kind::Card { default } => button::Style {
            background: Some(Background::Color(if default {
                theme::BG_CARD_DEFAULT
            } else {
                theme::BG_RAISE
            })),
            border: edge(
                if hover {
                    theme::BLUE
                } else if default {
                    theme::EDGE_BLUE
                } else {
                    theme::BORDER
                },
                8.0,
            ),
            ..base
        },
        Kind::Dashed => button::Style {
            background: Some(Background::Color(theme::BG_RAISE)),
            text_color: if hover { theme::FG } else { theme::FG_DIM },
            border: edge(
                if hover {
                    theme::BLUE
                } else {
                    theme::BORDER_SOFT
                },
                8.0,
            ),
            ..base
        },
        Kind::Link => button::Style {
            background: None,
            text_color: if hover { theme::BLUE } else { theme::FG_FAINT },
            border: Border::default(),
            ..base
        },
    }
}

fn lighten(c: iced::Color, by: f32) -> iced::Color {
    iced::Color {
        r: (c.r + by).min(1.0),
        g: (c.g + by).min(1.0),
        b: (c.b + by).min(1.0),
        a: c.a,
    }
}

/// Вертикальный скролл со скроллбаром в теме (тонкий, `--bg-hover`).
pub fn scroll<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> iced::widget::Scrollable<'a, M> {
    use iced::widget::scrollable;
    scrollable(content)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(6)
                .scroller_width(6)
                .margin(2),
        ))
        .style(|_, status| {
            let hover = !matches!(status, scrollable::Status::Active);
            let rail = scrollable::Rail {
                background: None,
                border: Border::default(),
                scroller: scrollable::Scroller {
                    color: if hover {
                        theme::FG_FAINT
                    } else {
                        theme::BG_HOVER
                    },
                    border: border::rounded(3),
                },
            };
            scrollable::Style {
                container: container::Style::default(),
                vertical_rail: rail,
                horizontal_rail: rail,
                gap: None,
            }
        })
}

/// Горизонтальный скролл без полосы (строка вкладок).
pub fn scroll_h<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> iced::widget::Scrollable<'a, M> {
    use iced::widget::scrollable;
    scrollable(content).direction(scrollable::Direction::Horizontal(
        scrollable::Scrollbar::new().width(0).scroller_width(0),
    ))
}

/// Текст заданного размера и цвета (шрифт — по умолчанию JetBrains Mono).
/// Не-ASCII (★ ⧉ 💡 …) — Advanced-шейпинг: только он берёт запасной шрифт.
pub fn t<'a>(s: impl Into<String>, size: f32, color: iced::Color) -> Text<'a> {
    let s = s.into();
    let shaping = if s.is_ascii() {
        text::Shaping::Basic
    } else {
        text::Shaping::Advanced
    };
    text(s).size(size).color(color).shaping(shaping)
}

pub fn bold<'a>(s: impl Into<String>, size: f32, color: iced::Color) -> Text<'a> {
    t(s, size, color).font(theme::BOLD)
}

/// Заголовок секции рельса/инспектора: «NODES», «PROJECTS»…
pub fn h4<'a>(s: &str) -> Text<'a> {
    t(s.to_uppercase(), 10.0, theme::FG_FAINT)
}

/// Статусная точка 8×8 (прототип `.dot`).
pub fn dot<'a, M: 'a>(status: &str) -> Element<'a, M> {
    let c = theme::status_color(status);
    container(text(""))
        .width(8)
        .height(8)
        .style(move |_| container::Style {
            background: Some(Background::Color(c)),
            border: border::rounded(4),
            ..Default::default()
        })
        .into()
}

/// Тег: `ROLE` / `AD-HOC` / `DEFAULT`.
pub fn tag<'a, M: 'a>(label: &str, role: bool) -> Element<'a, M> {
    let (fg, edge_c) = if role {
        (theme::BLUE, theme::EDGE_BLUE)
    } else {
        (theme::FG_FAINT, theme::BORDER)
    };
    container(t(label.to_uppercase(), 9.5, fg))
        .padding([1, 6])
        .style(move |_| container::Style {
            border: edge(edge_c, 4.0),
            ..Default::default()
        })
        .into()
}

/// Клавиша-подсказка (`kbd`).
pub fn kbd<'a, M: 'a>(label: &str) -> Element<'a, M> {
    container(t(label, 10.0, theme::FG_DIM))
        .padding([0, 5])
        .style(|_| container::Style {
            background: Some(Background::Color(theme::BG_RAISE)),
            border: edge(theme::BORDER, 4.0),
            ..Default::default()
        })
        .into()
}

/// Чип артефакта (`.chip.pr/.issue/.link`), клик → действие.
pub fn chip<'a, M: Clone + 'a>(kind: &str, label: String, count: u32, on: M) -> Element<'a, M> {
    let (fg, edge_c) = match kind {
        "pr" => (theme::MAGENTA, theme::EDGE_MAGENTA),
        "issue" => (theme::YELLOW, theme::EDGE_YELLOW),
        "todo" => (theme::ORANGE, theme::EDGE_YELLOW),
        _ => (theme::CYAN, theme::EDGE_CYAN),
    };
    // чип не переносится внутри себя — подпись уже укорочена
    let mut r = row![t(label, 11.0, fg).wrapping(text::Wrapping::None)].spacing(4);
    if count > 1 {
        r = r.push(t(format!("×{count}"), 10.0, theme::FG_FAINT));
    }
    button(r)
        .padding([1, 8])
        .on_press(on)
        .style(move |_, status| {
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: None,
                text_color: fg,
                border: edge(if hover { theme::FG_FAINT } else { edge_c }, 999.0),
                shadow: Shadow::default(),
            }
        })
        .into()
}

/// Плашка-бейдж (`.badge`, `.badge.limited`).
pub fn badge<'a, M: 'a>(content: impl Into<Element<'a, M>>, limited: bool) -> Element<'a, M> {
    container(content)
        .padding([2, 7])
        .style(move |_| container::Style {
            background: Some(Background::Color(theme::BG_RAISE)),
            border: edge(
                if limited {
                    theme::EDGE_GREEN
                } else {
                    theme::BORDER
                },
                5.0,
            ),
            ..Default::default()
        })
        .into()
}

/// Плашка сводки на Home (`.sum-chip`).
pub fn sum_chip<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    container(content)
        .padding([5, 12])
        .style(|_| container::Style {
            background: Some(Background::Color(theme::BG_RAISE)),
            border: edge(theme::BORDER, 6.0),
            ..Default::default()
        })
        .into()
}

/// Панель с фоном и рамкой (newterm-полоса, таблица, модалка).
pub fn panel<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    bg: iced::Color,
    edge_c: iced::Color,
    radius: f32,
) -> Container<'a, M> {
    container(content).style(move |_| container::Style {
        background: Some(Background::Color(bg)),
        border: edge(edge_c, radius),
        ..Default::default()
    })
}

/// Полоса с фоном и линией-разделителем (header, statusbar, шапки).
pub fn bar<'a, M: 'a>(content: impl Into<Element<'a, M>>, bg: iced::Color) -> Container<'a, M> {
    container(content)
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            ..Default::default()
        })
}

/// Горизонтальная линия 1px.
pub fn hline<'a, M: 'a>(c: iced::Color) -> Element<'a, M> {
    container(text(""))
        .width(Length::Fill)
        .height(1)
        .style(move |_| container::Style {
            background: Some(Background::Color(c)),
            ..Default::default()
        })
        .into()
}

/// Вертикальная линия 1px.
pub fn vline<'a, M: 'a>(c: iced::Color) -> Element<'a, M> {
    container(text(""))
        .width(1)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(c)),
            ..Default::default()
        })
        .into()
}

/// Полоска-индикатор (`.meter`): доля 0..1.
pub fn meter<'a, M: 'a>(frac: f32, color: iced::Color) -> Element<'a, M> {
    let frac = frac.clamp(0.0, 1.0);
    let fill = container(text(""))
        .width(Length::FillPortion((frac * 1000.0) as u16 + 1))
        .height(5)
        .style(move |_| container::Style {
            background: Some(Background::Color(color)),
            border: border::rounded(3),
            ..Default::default()
        });
    let rest = container(text("")).width(Length::FillPortion(((1.0 - frac) * 1000.0) as u16 + 1));
    container(row![fill, rest])
        .width(Length::Fill)
        .height(5)
        .style(|_| container::Style {
            background: Some(Background::Color(theme::BG_RAISE)),
            border: border::rounded(3),
            ..Default::default()
        })
        .into()
}

/// Активная вкладка/пункт: синяя полоса 2px слева (`box-shadow: inset 2px 0 0 blue`).
pub fn accent_left<'a, M: 'a>(content: impl Into<Element<'a, M>>, on: bool) -> Element<'a, M> {
    if !on {
        return content.into();
    }
    // Stack: размер задаёт базовый слой (пункт), полоса Fill получает его высоту
    let bar = container(text(""))
        .width(2)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(theme::BLUE)),
            ..Default::default()
        });
    iced::widget::Stack::with_children([content.into(), bar.into()]).into()
}
