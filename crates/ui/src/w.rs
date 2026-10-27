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
        Kind::Ghost => Padding::from([5, 8]),
        // `.btn`: height 28, padding 0 11
        _ => Padding::from([5, 11]),
    };
    button(content)
        .padding(padding)
        .style(move |_, status| button_style(kind, status))
}

/// A link-styled button for ids and paths: monospace.
pub fn link_mono<'a, M: Clone + 'a>(label: impl Into<String>, size: f32) -> Btn<'a, M> {
    btn(t(label, size, theme::FG_DIM).font(theme::MONO), Kind::Link)
}

/// Кнопка с текстовой подписью нужного размера; size <= 12 is `.btn.sm` (height 24).
pub fn btn_text<'a, M: Clone + 'a>(label: impl Into<String>, size: f32, kind: Kind) -> Btn<'a, M> {
    let color = match kind {
        Kind::Primary => theme::FG_ON_PRIMARY,
        Kind::Danger => theme::RED,
        Kind::Ghost | Kind::Link => theme::FG_DIM,
        Kind::Item { active: false } => theme::FG_FAINT,
        _ => theme::FG,
    };
    let t = t(label, size, color);
    match kind {
        Kind::Link => btn(t, kind),
        Kind::Normal | Kind::Primary | Kind::Ghost | Kind::Danger => {
            let b = btn(t.font(theme::SANS_MEDIUM), kind);
            if size <= 12.0 {
                b.padding([4, 8])
            } else {
                b
            }
        }
        _ => btn(t, kind),
    }
}

pub fn button_style(kind: Kind, status: button::Status) -> button::Style {
    let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let base = button::Style {
        background: Some(Background::Color(theme::S3)),
        text_color: theme::FG,
        border: edge(theme::S6, 6.0),
        shadow: Shadow::default(),
        snap: false,
    };
    match kind {
        Kind::Normal => button::Style {
            background: Some(Background::Color(if hover { theme::S4 } else { theme::S3 })),
            border: edge(if hover { theme::S7 } else { theme::S6 }, 6.0),
            ..base
        },
        Kind::Primary => {
            let bg = if hover { theme::S11 } else { theme::S12 };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: theme::FG_ON_PRIMARY,
                border: edge(bg, 6.0),
                ..base
            }
        }
        Kind::Danger => button::Style {
            background: Some(Background::Color(if hover {
                theme::RED_B
            } else {
                theme::S3
            })),
            text_color: theme::RED,
            border: edge(theme::RED_E, 6.0),
            ..base
        },
        // `.btn.quiet`
        Kind::Ghost => button::Style {
            background: hover.then_some(Background::Color(theme::S4)),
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
        .style(|th, status| {
            let hover = !matches!(status, scrollable::Status::Active { .. });
            let rail = scrollable::Rail {
                background: None,
                border: Border::default(),
                scroller: scrollable::Scroller {
                    background: Background::Color(if hover {
                        theme::FG_FAINT
                    } else {
                        theme::BG_HOVER
                    }),
                    border: border::rounded(3),
                },
            };
            scrollable::Style {
                container: container::Style::default(),
                vertical_rail: rail,
                horizontal_rail: rail,
                gap: None,
                auto_scroll: scrollable::default(th, status).auto_scroll,
            }
        })
}

/// Text of the given size and color (default font: Geist; `theme::MONO` for ids/paths/numbers).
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
    t(s, size, color).font(theme::SANS_SEMI)
}

/// Заголовок секции рельса/инспектора: «NODES», «PROJECTS»…
pub fn h4<'a>(s: &str) -> Text<'a> {
    t(s.to_uppercase(), 10.0, theme::FG_FAINT)
}

/// Статусная точка 8×8 (прототип `.dot`). A waiting dot gets a static amber halo; the halo is a
/// shadow, so it takes no layout space.
// shortcut: the mockup pulses the waiting ring, that needs an animation timer; add it with one
pub fn dot<'a, M: 'a>(status: &str) -> Element<'a, M> {
    let c = theme::status_color(status);
    let shadow = if status == "waiting" {
        Shadow {
            color: iced::Color { a: 0.55, ..c },
            offset: iced::Vector::ZERO,
            blur_radius: 6.0,
        }
    } else {
        Shadow::default()
    };
    container(text(""))
        .width(8)
        .height(8)
        .style(move |_| container::Style {
            background: Some(Background::Color(c)),
            border: border::rounded(4),
            shadow,
            ..Default::default()
        })
        .into()
}

/// Тег: `ROLE` / `AD-HOC` / `DEFAULT` (`.tag`: mono, filled, no edge).
pub fn tag<'a, M: 'a>(label: &str, role: bool) -> Element<'a, M> {
    let (fg, bg) = if role {
        (theme::BLUE_T, theme::BLUE_B)
    } else {
        (theme::S11, theme::S3)
    };
    container(t(label.to_uppercase(), 10.0, fg).font(theme::MONO))
        .padding([2, 6])
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            border: border::rounded(4),
            ..Default::default()
        })
        .into()
}

/// Клавиша-подсказка (`.kbd`; iced has no per-side border, so no thicker bottom edge).
pub fn kbd<'a, M: 'a>(label: &str) -> Element<'a, M> {
    container(t(label, 10.5, theme::S11).font(theme::MONO))
        .padding([0, 5])
        .style(|_| container::Style {
            background: Some(Background::Color(theme::S2)),
            border: edge(theme::S6, 4.0),
            ..Default::default()
        })
        .into()
}

/// Чип артефакта (`.pill`: filled scale background, scale text), клик → действие.
pub fn chip<'a, M: Clone + 'a>(kind: &str, label: String, count: u32, on: M) -> Element<'a, M> {
    let (fg, bg, edge_c) = match kind {
        "pr" => (theme::VIOLET_T, theme::VIOLET_B, theme::VIOLET_E),
        "issue" => (theme::AMBER_T, theme::AMBER_B, theme::AMBER_E),
        "todo" => (theme::ORANGE_T, theme::ORANGE_B, theme::ORANGE_E),
        _ => (theme::BLUE_T, theme::BLUE_B, theme::BLUE_E),
    };
    // чип не переносится внутри себя — подпись уже укорочена
    let label = t(label, 11.5, fg)
        .font(theme::SANS_MEDIUM)
        .wrapping(text::Wrapping::None);
    let mut r = row![label].spacing(4);
    if count > 1 {
        r = r.push(t(format!("×{count}"), 10.0, theme::S11).font(theme::MONO));
    }
    button(r)
        .padding([2, 8])
        .on_press(on)
        .style(move |_, status| {
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: fg,
                border: edge(if hover { edge_c } else { bg }, 999.0),
                shadow: Shadow::default(),
                snap: false,
            }
        })
        .into()
}

/// Плашка сводки на Home (`.sum-chip`).
pub fn sum_chip<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    container(content)
        .padding([5, 12])
        .style(|_| container::Style {
            background: Some(Background::Color(theme::S2)),
            border: edge(theme::S4, 8.0),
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
