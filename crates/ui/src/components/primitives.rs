//! Surfaces, lines and controls every B4 component is built from.

use super::text::{label, semi, t};
use crate::theme::{
    CANVAS, DECOR, ERR_B, ERR_T, FG, FG_2, FG_3, HOVER, H_CTL, H_CTL_S, ICON_BTN, ICON_BTN_S, LINE,
    LINE_2, MONO, MONO_SEMI, OVERLAY, RAISED, R_M, R_PILL, R_S, SP1, SP2, SP3, T_BODY, T_META,
};
use iced::widget::{
    button, container, pick_list, row, space, svg, text_input, Button, Container, Text,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};

// ── surfaces ──

/// `.lhead`: a section label over a list, with an optional action on the right.
pub fn lhead<'a, M: 'a>(l: impl Into<String>, right: Option<Element<'a, M>>) -> Element<'a, M> {
    let mut r = row![label(l), space::horizontal()].align_y(Alignment::Center);
    if let Some(x) = right {
        r = r.push(x);
    }
    container(r)
        .padding(Padding {
            top: SP3,
            right: SP1,
            bottom: SP1,
            left: SP1,
        })
        .into()
}

/// A text field on the canvas whose line darkens on focus.
pub fn input_style(s: text_input::Status) -> text_input::Style {
    let focused = matches!(s, text_input::Status::Focused { .. });
    text_input::Style {
        background: CANVAS.into(),
        border: edge(if focused { FG_3 } else { LINE_2 }, R_M),
        icon: FG_3,
        placeholder: FG_3,
        value: FG,
        selection: LINE_2,
    }
}

/// The agent picker of a new-session bar; its line lights up while open.
pub fn picker_style(s: pick_list::Status) -> pick_list::Style {
    let open = matches!(s, pick_list::Status::Opened { .. });
    pick_list::Style {
        text_color: FG,
        placeholder_color: FG_3,
        handle_color: FG_3,
        background: CANVAS.into(),
        border: edge(if open { DECOR } else { LINE_2 }, R_M),
    }
}

pub fn edge(color: Color, radius: f32) -> Border {
    Border {
        color,
        width: 1.0,
        radius: radius.into(),
    }
}

pub fn surface(bg: Color, line: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(bg)),
        border: edge(line, radius),
        ..Default::default()
    }
}

pub fn boxed<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    bg: Color,
    line: Color,
    radius: f32,
) -> Container<'a, M> {
    container(content).style(move |_| surface(bg, line, radius))
}

pub fn hline<'a, M: 'a>() -> Element<'a, M> {
    container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(line_style)
        .into()
}

pub fn vline<'a, M: 'a>() -> Element<'a, M> {
    container(space::vertical())
        .width(1)
        .height(Length::Fill)
        .style(line_style)
        .into()
}

fn line_style(_: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(LINE)),
        ..Default::default()
    }
}

/// a fraction of the width: `pct` % filled, the rest empty (iced has no percentage widths)
pub fn frac<'a, M: 'a>(content: impl Into<Element<'a, M>>, pct: u16) -> Element<'a, M> {
    row![
        container(content).width(Length::FillPortion(pct.max(1))),
        space::horizontal().width(Length::FillPortion((100 - pct.min(99)).max(1)))
    ]
    .into()
}

// ── controls ──

pub fn kbd<'a, M: 'a>(k: &str) -> Element<'a, M> {
    container(t(k.to_string(), T_META, FG_2).font(MONO))
        .padding([0.0, SP1])
        .style(|_| surface(CANVAS, LINE_2, R_S))
        .into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Normal,
    Primary,
    Quiet,
    /// irreversible action in a confirmation
    Danger,
}

fn btn_style(kind: Kind, status: button::Status) -> button::Style {
    let hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let (bg, line, fg) = match kind {
        Kind::Normal => (
            if hot { OVERLAY } else { RAISED },
            if hot { DECOR } else { LINE_2 },
            FG,
        ),
        Kind::Primary => (
            if hot { Color::WHITE } else { FG },
            if hot { Color::WHITE } else { FG },
            CANVAS,
        ),
        Kind::Quiet => (
            if hot { HOVER } else { Color::TRANSPARENT },
            Color::TRANSPARENT,
            if hot { FG } else { FG_2 },
        ),
        Kind::Danger => (
            if hot { ERR_B } else { RAISED },
            if hot { DECOR } else { LINE_2 },
            ERR_T,
        ),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: edge(line, R_M),
        ..Default::default()
    }
}

/// `.btn`: 28 high (24 when small), 600, optional key hint inside
pub fn btn<'a, M: Clone + 'a>(
    label: &str,
    kind: Kind,
    small: bool,
    key: Option<&str>,
    msg: M,
) -> Button<'a, M> {
    let size = if small { T_META } else { T_BODY };
    let fg = match kind {
        Kind::Primary => CANVAS,
        Kind::Quiet => FG_2,
        Kind::Normal => FG,
        Kind::Danger => ERR_T,
    };
    let mut r = row![semi(label.to_string(), size, fg)]
        .spacing(SP2)
        .align_y(Alignment::Center);
    if let Some(k) = key {
        r = r.push(kbd(k));
    }
    // iced's button does not centre its content vertically: a full-height container does
    button(container(r).height(Length::Fill).align_y(Alignment::Center))
        .height(if small { H_CTL_S } else { H_CTL })
        .padding(Padding::from([0.0, if small { SP2 } else { SP3 }]))
        .style(move |_, s| btn_style(kind, s))
        .on_press(msg)
}

/// plain clickable area with the hover tint; `on` = selected
pub fn area<'a, M: Clone + 'a>(
    content: impl Into<Element<'a, M>>,
    on: bool,
    msg: M,
) -> Button<'a, M> {
    button(content)
        .padding(0)
        .style(move |_, s| button::Style {
            background: Some(Background::Color(if on {
                RAISED
            } else if matches!(s, button::Status::Hovered | button::Status::Pressed) {
                HOVER
            } else {
                Color::TRANSPARENT
            })),
            text_color: FG,
            border: Border {
                radius: R_M.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .on_press(msg)
}

/// filter pill with an optional count
pub fn chip<'a, M: Clone + 'a>(label: &str, n: Option<usize>, on: bool, msg: M) -> Element<'a, M> {
    let fg = if on { CANVAS } else { FG_2 };
    let mut r = row![t(label.to_string(), T_META, fg)]
        .spacing(6)
        .align_y(Alignment::Center);
    if let Some(n) = n {
        r = r.push(t(n.to_string(), T_META, Color { a: 0.75, ..fg }));
    }
    button(container(r).height(Length::Fill).align_y(Alignment::Center))
        .height(H_CTL_S)
        .padding([0.0, SP2])
        .style(move |_, s| {
            let hot = matches!(s, button::Status::Hovered);
            button::Style {
                background: on.then_some(Background::Color(FG)),
                text_color: fg,
                border: edge(
                    if on {
                        FG
                    } else if hot {
                        DECOR
                    } else {
                        LINE
                    },
                    R_PILL,
                ),
                ..Default::default()
            }
        })
        .on_press(msg)
        .into()
}

/// A tab: label with a 2 px underline as wide as the label. `stack` sizes to its first layer,
/// so the underline layer can fill without stretching the tab.
pub fn tab<'a, M: Clone + 'a>(label: &str, n: Option<usize>, on: bool, msg: M) -> Element<'a, M> {
    let mut r = row![semi(label.to_string(), T_BODY, if on { FG } else { FG_3 })].spacing(6);
    if let Some(n) = n {
        r = r.push(t(n.to_string(), T_BODY, FG_3));
    }
    let line = container(
        container(space::horizontal())
            .width(Length::Fill)
            .height(2)
            .style(move |_| {
                surface(
                    if on { FG } else { Color::TRANSPARENT },
                    Color::TRANSPARENT,
                    0.0,
                )
            }),
    )
    .height(Length::Fill)
    .align_y(Alignment::End);
    area(
        iced::widget::stack![container(r).padding([SP2, SP3]), line],
        false,
        msg,
    )
    .into()
}

/// agent glyph: claude ✻, opencode "oc", shell "$" (9 px mono — the one size outside the scale, as in the mockup)
pub fn ag<'a, M: 'a>(agent: &str) -> Element<'a, M> {
    let inner: Text<'a> = if agent == "opencode" {
        t("oc", 9.0, FG).font(MONO_SEMI)
    } else if agent == "shell" {
        semi("$", T_META, FG).font(MONO_SEMI)
    } else {
        semi("✻", T_META, FG)
    };
    container(inner)
        .center(18)
        .style(|_| surface(LINE_2, LINE_2, R_S))
        .into()
}

/// Up to two letters for an avatar: the first letters of the first two words of a login or
/// name (split on `-`, `_`, `.`, space), else its first two characters.
pub fn initials(who: &str) -> String {
    let words: Vec<&str> = who
        .split(['-', '_', '.', ' '])
        .filter(|w| !w.is_empty())
        .collect();
    let s: String = if words.len() >= 2 {
        words
            .iter()
            .take(2)
            .filter_map(|w| w.chars().next())
            .collect()
    } else {
        who.chars().take(2).collect()
    };
    s.to_uppercase()
}

/// round avatar with initials; drawn, never fetched (no network in the UI)
pub fn avatar<'a, M: 'a>(who: &str) -> Element<'a, M> {
    container(semi(initials(who), 9.0, FG))
        .center(20)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE_2)),
            border: Border {
                color: CANVAS,
                width: 2.0,
                radius: 10.0.into(),
            },
            ..Default::default()
        })
        .into()
}

/// plus (add) glyph for `icon_btn`
pub const ICON_PLUS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.5" stroke-linecap="round"><path d="M8 3v10M3 8h10"/></svg>"##;

/// star outline (pin) glyph for `icon_btn`
pub const ICON_STAR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.3" stroke-linejoin="round"><path d="M8 1.8l1.9 3.9 4.3.6-3.1 3 .7 4.3L8 11.6l-3.8 2 .7-4.3-3.1-3 4.3-.6z"/></svg>"##;

/// filled star (pinned) glyph for `icon_btn`
pub const ICON_STAR_ON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="#fff" stroke="#fff" stroke-width="1.3" stroke-linejoin="round"><path d="M8 1.8l1.9 3.9 4.3.6-3.1 3 .7 4.3L8 11.6l-3.8 2 .7-4.3-3.1-3 4.3-.6z"/></svg>"##;

/// terminal glyph for `icon_btn`
pub const ICON_TERM: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="1.5" y="2.5" width="13" height="11" rx="2"/><path d="M4.5 6.5l2 1.5-2 1.5M8.5 10h3"/></svg>"##;

/// "more" (horizontal kebab) glyph for `icon_btn`
pub const ICON_MORE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="#fff"><circle cx="3" cy="8" r="1.5"/><circle cx="8" cy="8" r="1.5"/><circle cx="13" cy="8" r="1.5"/></svg>"##;

/// close (cross) glyph for `icon_btn`
pub const ICON_CLOSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.5" stroke-linecap="round"><path d="M4 4l8 8M12 4l-8 8"/></svg>"##;

/// delete (trash can) glyph for `icon_btn`
pub const ICON_TRASH: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 4h11M6 4V2.5h4V4M4 4l.7 9.5h6.6L12 4M6.8 6.5v4.5M9.2 6.5v4.5"/></svg>"##;

/// CPU (chip) glyph next to a CPU share
pub const ICON_CPU: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.3" stroke-linecap="round"><rect x="4" y="4" width="8" height="8" rx="1.2"/><rect x="6.5" y="6.5" width="3" height="3"/><path d="M6 1.5V4M10 1.5V4M6 12v2.5M10 12v2.5M1.5 6H4M1.5 10H4M12 6h2.5M12 10h2.5"/></svg>"##;

/// RAM (memory module) glyph next to a memory size
pub const ICON_RAM: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"><rect x="1.5" y="4" width="13" height="6.5" rx="1"/><path d="M4.5 6.5v1.5M8 6.5v1.5M11.5 6.5v1.5M3.5 10.5V13M6 10.5V13M10 10.5V13M12.5 10.5V13"/></svg>"##;

/// folder glyph for `icon_btn`
pub const ICON_FOLDER: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.4" stroke-linejoin="round"><path d="M1.5 4a1 1 0 0 1 1-1h3.5l1.5 1.5h6a1 1 0 0 1 1 1V12a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z"/></svg>"##;

/// gear (settings) glyph for `icon_btn`
pub const ICON_GEAR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff"><circle cx="8" cy="8" r="4" stroke-width="1.6"/><circle cx="8" cy="8" r="1.6" stroke-width="1.4"/><path stroke-width="2.4" d="M8 1.3v2.4M8 12.3v2.4M14.7 8h-2.4M3.7 8H1.3M12.7 3.3L11 5M5 11l-1.7 1.7M12.7 12.7L11 11M5 5L3.3 3.3"/></svg>"##;

/// restart (clockwise arrow) glyph for `icon_btn`
pub const ICON_RESTART: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M13 8a5 5 0 1 1-1.6-3.7"/><path d="M11.8 1.8v2.8H9"/></svg>"##;

/// left panel (rail) toggle glyph for `icon_btn`
pub const ICON_PANEL_L: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.4" stroke-linejoin="round"><rect x="2" y="2.5" width="12" height="11" rx="1.5"/><path d="M6 2.5v11"/></svg>"##;

/// right panel (inspector) toggle glyph for `icon_btn`
pub const ICON_PANEL_R: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.4" stroke-linejoin="round"><rect x="2" y="2.5" width="12" height="11" rx="1.5"/><path d="M10 2.5v11"/></svg>"##;

/// Square `H_CTL` button with an `ICON_BTN` SVG glyph centred in it, themed by `kind` like `btn`.
/// Use it for every icon-only button in the header: a text glyph ("⋯") sits on the baseline, off centre.
pub fn icon_btn<'a, M: Clone + 'a>(svg_src: &'static str, kind: Kind, msg: M) -> Button<'a, M> {
    icon_btn_in(svg_src, kind, msg, ICON_BTN, H_CTL)
}

/// [`icon_btn`] below the header: an `ICON_BTN_S` glyph in an `H_CTL_S` box.
pub fn icon_btn_s<'a, M: Clone + 'a>(svg_src: &'static str, kind: Kind, msg: M) -> Button<'a, M> {
    icon_btn_in(svg_src, kind, msg, ICON_BTN_S, H_CTL_S)
}

fn icon_btn_in<'a, M: Clone + 'a>(
    svg_src: &'static str,
    kind: Kind,
    msg: M,
    glyph: f32,
    side: f32,
) -> Button<'a, M> {
    let fg = btn_style(kind, button::Status::Active).text_color;
    button(
        container(
            svg(svg::Handle::from_memory(svg_src.as_bytes()))
                .width(glyph)
                .height(glyph)
                .style(move |_, _| svg::Style { color: Some(fg) }),
        )
        .center(side),
    )
    .padding(0)
    .style(move |_, s| btn_style(kind, s))
    .on_press(msg)
}

/// thin neutral scrollbar (iced's default one takes the theme accent, a hue the system forbids)
pub fn scroll<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    scroll_in(content, false)
}

/// [`scroll`] sideways: content wider than the page (a long pipeline graph)
pub fn scroll_x<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    scroll_in(content, true)
}

fn scroll_in<'a, M: 'a>(content: impl Into<Element<'a, M>>, x: bool) -> Element<'a, M> {
    use iced::widget::scrollable::{self, Direction, Rail, Scrollbar, Scroller};
    let rail = |c: Color| Rail {
        background: None,
        border: Border::default(),
        scroller: Scroller {
            background: Background::Color(c),
            border: Border {
                radius: 3.0.into(),
                ..Default::default()
            },
        },
    };
    iced::widget::scrollable(content)
        .direction({
            let bar = Scrollbar::new().width(6).scroller_width(6).margin(2);
            // sideways the bar gets an SP2 gap under the content; upright, a band of its own
            // beside it, so it never covers a card's border
            let bar = bar.spacing(if x { SP2 } else { 0.0 });
            if x {
                Direction::Horizontal(bar)
            } else {
                Direction::Vertical(bar)
            }
        })
        .style(move |_, st| {
            let hot = !matches!(st, scrollable::Status::Active { .. });
            let r = rail(if hot { DECOR } else { LINE_2 });
            scrollable::Style {
                container: container::Style::default(),
                vertical_rail: r,
                horizontal_rail: r,
                gap: None,
                auto_scroll: scrollable::AutoScroll {
                    background: Background::Color(OVERLAY),
                    border: Border::default(),
                    shadow: iced::Shadow::default(),
                    icon: FG_2,
                },
            }
        })
        .height(if x { Length::Shrink } else { Length::Fill })
        .into()
}

#[cfg(test)]
mod tests {
    use super::initials;

    #[test]
    fn initials_from_login() {
        assert_eq!(initials("MS"), "MS");
        assert_eq!(initials("mikeshukshin"), "MI");
        assert_eq!(initials("mike-shukshin"), "MS");
        assert_eq!(initials("Anna Lee"), "AL");
        assert_eq!(initials("x"), "X");
        assert_eq!(initials(""), "");
    }
}
