//! Surfaces, lines and controls every B4 component is built from.

use super::text::{label, semi, t};
use crate::theme::{
    AGENT_AGY, AGENT_CLAUDE, AGENT_OPENCODE, BTN_BG, CANVAS, DECOR, ERR_B, ERR_T, FG, FG_2, FG_3,
    HOVER, H_CTL, H_CTL_S, ICON_BTN, ICON_BTN_S, LINE, LINE_2, MONO, OVERLAY, PICKED, RAISED, R_M,
    R_PILL, R_S, SP1, SP2, SP3, SP_S, SP_XS, T_BODY, T_META,
};
use iced::widget::{button, container, pick_list, row, space, svg, text_input, Button, Container};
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
        width: if color.a == 0.0 { 0.0 } else { 1.0 },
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
            if hot { OVERLAY } else { BTN_BG },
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

/// A mono `path:line` that opens the place; quiet until hovered.
pub fn link<'a, M: Clone + 'a>(label: &str, msg: M) -> Element<'a, M> {
    area(
        container(super::text::id(label.to_string(), FG_2)).padding([0.0, SP1]),
        false,
        msg,
    )
    .into()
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

/// Bespoke 24x24 SVG agent marks.
const ICON_AGENT_CLAUDE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><path d="M12 2.8v5M12 16.2v5M2.8 12h5M16.2 12h5M5.8 5.8l3.5 3.5M14.7 14.7l3.5 3.5M18.2 5.8l-3.5 3.5M9.3 14.7l-3.5 3.5" stroke="#fff" stroke-width="2.1" stroke-linecap="round"/><circle cx="12" cy="12" r="2.2" fill="#fff"/></svg>"##;
const ICON_AGENT_AGY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><path d="M12 3.2 4.8 19.2c-.3.7.4 1.3 1.1 1l6.1-2.8 6.1 2.8c.7.3 1.4-.3 1.1-1L12 3.2Z" stroke="#fff" stroke-width="2.0" stroke-linejoin="round" fill="#fff" fill-opacity="0.16"/><circle cx="12" cy="11.6" r="1.9" fill="#fff"/></svg>"##;
const ICON_AGENT_OPENCODE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><rect x="4" y="4" width="16" height="16" rx="3.2" stroke="#fff" stroke-width="2.1"/><rect x="8.8" y="8.8" width="6.4" height="6.4" rx="1.2" fill="#fff"/></svg>"##;
const ICON_AGENT_SHELL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m4.5 7 5.5 5-5.5 5"/><path d="M12.5 17h7"/></svg>"##;
const ICON_AGENT_GENERIC: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><path d="M12 3 19.8 7.5v9L12 21l-7.8-4.5v-9L12 3Z" stroke="#fff" stroke-width="2.0" stroke-linejoin="round"/><circle cx="12" cy="12" r="2.2" fill="#fff"/></svg>"##;

/// Fallback `(cli_value, label)` model chips used when no daemon catalog is loaded.
const MODELS_CLAUDE: &[(&str, &str)] = &[
    ("", "Default"),
    ("opus", "Opus"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
    ("fable", "Fable"),
];
const MODELS_AGY: &[(&str, &str)] = &[
    ("", "Default"),
    ("gemini-4-neon", "Neon"),
    ("gemini-4-carbon", "Carbon"),
    ("gemini-4-argon", "Argon"),
    ("gemini-3.8-flash", "Flash"),
    ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
    ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
];
const MODELS_CODEX: &[(&str, &str)] = &[
    ("", "Default"),
    ("gpt-5-codex", "GPT-5 Codex"),
    ("gpt-5", "GPT-5"),
];

/// Supported `(cli_value, label)` reasoning effort chips.
const EFFORT_STANDARD: &[(&str, &str)] = &[
    ("", "Auto"),
    ("low", "Low"),
    ("medium", "Med"),
    ("high", "High"),
    ("xhigh", "XHigh"),
    ("max", "Max"),
];
const EFFORT_CODEX: &[(&str, &str)] = &[
    ("", "Auto"),
    ("low", "Low"),
    ("medium", "Med"),
    ("high", "High"),
];

/// Centralized client-side UI metadata for an agent family.
#[derive(Debug, Clone, Copy)]
pub struct AgentUiSpec {
    /// Human-facing agent name (e.g. `"Claude"`, `"OpenCode"`, `"Agent"`).
    pub display_name: &'static str,
    /// Inline agent name used in feed composer/permission copy (e.g. `"Claude"`, `"agent"`).
    pub feed_name: &'static str,
    /// Bespoke 24x24 SVG agent mark.
    pub icon_svg: &'static str,
    /// Brand accent color (falls back to neutral `FG_2` for unbranded agents).
    pub accent: Color,
    /// Whether the emblem draws a tinted background pill behind the SVG mark.
    pub branded: bool,
    /// Fallback `(cli_value, label)` model chips used when no daemon catalog is loaded.
    pub default_models: &'static [(&'static str, &'static str)],
    /// Supported `(cli_value, label)` reasoning effort chips.
    pub effort_options: &'static [(&'static str, &'static str)],
}

const SPEC_CLAUDE: AgentUiSpec = AgentUiSpec {
    display_name: "Claude",
    feed_name: "Claude",
    icon_svg: ICON_AGENT_CLAUDE,
    accent: AGENT_CLAUDE,
    branded: true,
    default_models: MODELS_CLAUDE,
    effort_options: EFFORT_STANDARD,
};

const SPEC_AGY: AgentUiSpec = AgentUiSpec {
    display_name: "Agy",
    feed_name: "Agy",
    icon_svg: ICON_AGENT_AGY,
    accent: AGENT_AGY,
    branded: true,
    default_models: MODELS_AGY,
    effort_options: EFFORT_STANDARD,
};

const SPEC_CODEX: AgentUiSpec = AgentUiSpec {
    display_name: "Codex",
    feed_name: "Codex",
    icon_svg: ICON_AGENT_GENERIC,
    accent: FG_2,
    branded: false,
    default_models: MODELS_CODEX,
    effort_options: EFFORT_CODEX,
};

const SPEC_OPENCODE: AgentUiSpec = AgentUiSpec {
    display_name: "OpenCode",
    feed_name: "OpenCode",
    icon_svg: ICON_AGENT_OPENCODE,
    accent: AGENT_OPENCODE,
    branded: true,
    default_models: &[],
    effort_options: EFFORT_STANDARD,
};

const SPEC_GENERIC: AgentUiSpec = AgentUiSpec {
    display_name: "Agent",
    feed_name: "agent",
    icon_svg: ICON_AGENT_GENERIC,
    accent: FG_2,
    branded: false,
    default_models: &[],
    effort_options: EFFORT_STANDARD,
};

/// Returns the static client UI descriptor for `kind`.
pub const fn agent_ui_spec(kind: protoagent_core::agent::AgentKind) -> &'static AgentUiSpec {
    use protoagent_core::agent::AgentKind;
    match kind {
        AgentKind::Claude => &SPEC_CLAUDE,
        AgentKind::Agy => &SPEC_AGY,
        AgentKind::Codex => &SPEC_CODEX,
        AgentKind::Opencode => &SPEC_OPENCODE,
        AgentKind::Acp | AgentKind::Generic => &SPEC_GENERIC,
    }
}

/// Brand accent color for an agent family.
pub const fn agent_accent(kind: protoagent_core::agent::AgentKind) -> Color {
    agent_ui_spec(kind).accent
}

fn agent_visual(agent: &str) -> (&'static str, Color, bool) {
    use protoagent_core::agent::AgentKind;
    if agent == "shell" || agent == "sh" {
        return (ICON_AGENT_SHELL, FG_2, false);
    }
    let spec = agent_ui_spec(AgentKind::from_name(agent));
    (spec.icon_svg, spec.accent, spec.branded)
}

/// Segmented control: joined options on a sunken track, the picked one lit.
pub fn seg<'a, M: Clone + 'a>(items: Vec<(String, bool, M)>) -> Element<'a, M> {
    let mut r = row![].spacing(2);
    for (label, on, msg) in items {
        r = r.push(
            button(
                container(t(label, T_META, if on { FG } else { FG_2 }))
                    .height(Length::Fill)
                    .align_y(Alignment::Center),
            )
            .height(H_CTL_S - 4.0)
            .padding([0.0, SP2])
            .style(move |_, s| {
                let hot = matches!(s, button::Status::Hovered);
                button::Style {
                    background: Some(Background::Color(if on {
                        PICKED
                    } else if hot {
                        HOVER
                    } else {
                        Color::TRANSPARENT
                    })),
                    text_color: FG,
                    border: edge(if on { DECOR } else { Color::TRANSPARENT }, R_S),
                    ..Default::default()
                }
            })
            .on_press(msg),
        );
    }
    container(r.wrap().vertical_spacing(2.0))
        .padding(2)
        .style(|_| surface(CANVAS, LINE, R_S + 2.0))
        .into()
}

/// Agent card of the new-session dialog: emblem over the name, the picked one raised.
pub fn agent_card<'a, M: Clone + 'a>(agent: &str, on: bool, msg: M) -> Element<'a, M> {
    button(
        iced::widget::column![
            ag(agent),
            t(agent.to_string(), T_META, if on { FG } else { FG_2 })
        ]
        .spacing(SP1)
        .align_x(Alignment::Center)
        .width(Length::Fill),
    )
    .padding([SP2, SP1])
    .width(Length::Fill)
    .style(move |_, s| {
        let hot = matches!(s, button::Status::Hovered);
        button::Style {
            background: Some(Background::Color(if on {
                OVERLAY
            } else if hot {
                HOVER
            } else {
                CANVAS
            })),
            text_color: FG,
            border: edge(if on { FG_3 } else { LINE }, R_M),
            ..Default::default()
        }
    })
    .on_press(msg)
    .into()
}

/// Agent emblem (18x18 borderless badge with bespoke SVG glyph and subtle brand tint).
pub fn ag<'a, M: 'a>(agent: &str) -> Element<'a, M> {
    let (src, tint, branded) = agent_visual(agent);
    let bg = if branded {
        Color { a: 0.11, ..tint }
    } else {
        Color::TRANSPARENT
    };
    container(icon(src, 14.0, tint))
        .center(18)
        .style(move |_| surface(bg, Color::TRANSPARENT, R_S))
        .into()
}

/// Pill-shaped toggle or quick-action chip. When `risk` is true, renders a warning icon and
/// elevated `OVERLAY` surface.
pub fn toggle_chip<'a, M: Clone + 'a>(
    label: impl Into<String>,
    on: bool,
    risk: bool,
    msg: M,
) -> Element<'a, M> {
    let label = label.into();
    let content: Element<'a, M> = if risk {
        let txt = label.trim_start_matches("⚠ ").to_string();
        row![icon(ICON_WARN, 12.0, FG), t(txt, T_META, FG)]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .into()
    } else {
        t(label, T_META, if on { FG } else { FG_2 }).into()
    };
    button(content)
        .padding([SP_XS, SP2])
        .style(move |_, s| {
            let hot = matches!(s, button::Status::Hovered);
            let bg = if risk {
                OVERLAY
            } else if on {
                PICKED
            } else if hot {
                HOVER
            } else {
                Color::TRANSPARENT
            };
            let border = if risk || on { DECOR } else { LINE_2 };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: if on || risk { FG } else { FG_2 },
                border: edge(border, R_PILL),
                ..Default::default()
            }
        })
        .on_press(msg)
        .into()
}

/// Compact agent selector chip. When `msg` is `None`, the agent is rendered greyed out and
/// non-interactive (e.g. not installed on the selected node).
pub fn agent_chip<'a, M: Clone + 'a>(agent: &str, on: bool, msg: Option<M>) -> Element<'a, M> {
    let content: Element<'a, M> = if msg.is_some() {
        row![
            ag(agent),
            t(agent.to_string(), T_META, if on { FG } else { FG_2 })
        ]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into()
    } else {
        t(agent.to_string(), T_META, FG_3).into()
    };
    let interactive = msg.is_some();
    button(content)
        .padding([SP_XS, SP2])
        .style(move |_, s| {
            let hot = interactive && matches!(s, button::Status::Hovered);
            button::Style {
                background: Some(Background::Color(if on && interactive {
                    PICKED
                } else if hot {
                    HOVER
                } else {
                    Color::TRANSPARENT
                })),
                border: edge(if on && interactive { DECOR } else { LINE }, R_S),
                ..Default::default()
            }
        })
        .on_press_maybe(msg)
        .into()
}

/// Square `H_CTL` 1-click agent launch button showing the agent emblem with a tooltip name.
pub fn agent_icon_btn<'a, M: Clone + 'a>(agent: &str, msg: M) -> Element<'a, M> {
    let btn = button(ag(agent))
        .width(H_CTL)
        .height(H_CTL)
        .padding(0)
        .style(|_, s| {
            let hot = matches!(s, button::Status::Hovered);
            button::Style {
                background: Some(Background::Color(if hot { HOVER } else { CANVAS })),
                border: edge(if hot { DECOR } else { LINE }, R_S),
                ..Default::default()
            }
        })
        .on_press(msg);
    let tip = boxed(
        container(t(agent.to_string(), T_META, FG)).padding([SP1, SP2]),
        OVERLAY,
        LINE_2,
        R_M,
    );
    iced::widget::tooltip(btn, tip, iced::widget::tooltip::Position::Bottom)
        .gap(SP1)
        .snap_within_viewport(true)
        .into()
}

/// Text opacity applied to non-interactive offline node labels in the `Where` bar.
const OFFLINE_CHIP_ALPHA: f32 = 0.55;

/// Interactive node selector chip with status mark and monospace host label.
pub fn node_chip<'a, M: Clone + 'a>(
    tone: super::NodeTone,
    label: impl Into<String>,
    on: bool,
    msg: M,
) -> Element<'a, M> {
    let fg = if on { FG } else { FG_2 };
    let content = row![
        super::node_mark(tone),
        t(label.into(), T_META, fg).font(MONO)
    ]
    .spacing(SP_S)
    .align_y(Alignment::Center);
    button(content)
        .padding([SP_XS, SP2])
        .style(move |_, s| {
            let hot = matches!(s, button::Status::Hovered);
            button::Style {
                background: Some(Background::Color(if on {
                    PICKED
                } else if hot {
                    HOVER
                } else {
                    Color::TRANSPARENT
                })),
                border: edge(if on { DECOR } else { LINE }, R_S),
                ..Default::default()
            }
        })
        .on_press(msg)
        .into()
}

/// Non-interactive dimmed node label for offline/unreachable nodes in the `Where` bar:
/// borderless, muted hollow ring for quiet states (preserving `Err` diamond), and a
/// hover tooltip carrying the exact state word.
pub fn node_chip_offline<'a, M: 'a>(
    tone: super::NodeTone,
    label: impl Into<String>,
    tip_text: impl Into<String>,
) -> Element<'a, M> {
    let mark = if tone == super::NodeTone::Quiet {
        super::node_mark_offline()
    } else {
        super::node_mark(tone)
    };
    let chip = container(
        row![
            mark,
            t(label.into(), T_META, FG_3.scale_alpha(OFFLINE_CHIP_ALPHA)).font(MONO),
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center),
    )
    .padding([SP_XS, SP1]);
    let tip = boxed(
        container(t(tip_text.into(), T_META, FG)).padding([SP1, SP2]),
        OVERLAY,
        LINE_2,
        R_M,
    );
    iced::widget::tooltip(chip, tip, iced::widget::tooltip::Position::Bottom)
        .gap(SP1)
        .snap_within_viewport(true)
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

/// Round avatar displaying a pre-masked image handle when available, else falling back to [`avatar`].
pub fn avatar_img<'a, M: 'a>(
    who: &str,
    handle: Option<&iced::widget::image::Handle>,
) -> Element<'a, M> {
    match handle {
        Some(h) => iced::widget::image(h.clone()).width(20).height(20).into(),
        None => avatar(who),
    }
}

/// search (magnifying glass) glyph
pub const ICON_SEARCH: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="7.5"/><path d="m21 21-4.3-4.3"/></svg>"##;

/// play (start role / run) glyph
pub const ICON_PLAY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><polygon points="6.5 4.5 19.5 12 6.5 19.5 6.5 4.5"/></svg>"##;

/// pipeline / workflow (connected nodes) glyph
pub const ICON_PIPELINE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="8" height="8" x="3" y="3" rx="2"/><path d="M7 11v4a2 2 0 0 0 2 2h4"/><rect width="8" height="8" x="13" y="13" rx="2"/></svg>"##;

/// arrow left (back) glyph
pub const ICON_BACK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5"/><path d="m11 6-6 6 6 6"/></svg>"##;

/// arrow right (jump to live role session) glyph
pub const ICON_ARROW_RIGHT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12h14"/><path d="m13 6 6 6-6 6"/></svg>"##;

/// edit pencil glyph
pub const ICON_EDIT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M16.5 4.5a2.1 2.1 0 0 1 3 3L8 19l-4 1 1-4Z"/></svg>"##;

/// limits / gauge glyph
pub const ICON_GAUGE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M12 14l4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/></svg>"##;

/// warning triangle glyph (for bypass pill)
pub const ICON_WARN: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m10.29 3.86-8.48 14.7A2 2 0 0 0 3.53 21.5h16.94a2 2 0 0 0 1.72-2.94l-8.48-14.7a2 2 0 0 0-3.42 0Z"/><path d="M12 9v4.5"/><circle cx="12" cy="17" r="0.9" fill="#fff" stroke="none"/></svg>"##;

/// empty state inbox/tray glyph
pub const ICON_EMPTY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><polyline points="22 12 16 12 14 15 10 15 8 12 2 12"/><path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"/></svg>"##;

/// gate / human approval glyph for pipeline nodes
pub const ICON_GATE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.5"/><path d="M9.6 9.4a2.5 2.5 0 0 1 4.8.8c0 1.4-2.4 1.8-2.4 3.1"/><circle cx="12" cy="16.6" r="1.0" fill="#fff" stroke="none"/></svg>"##;

/// brand glyph (split vertical pillar + angular terminal chevron forming P)
pub const ICON_BRAND: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="#fff"><rect x="4.08" y="2.50" width="4.38" height="19.00" rx="1.02"/><path d="M9.93 3.29Q9.93 2.50 10.60 2.91L19.48 8.42Q19.92 8.69 19.92 9.20L19.92 10.41Q19.92 10.93 19.48 11.20L10.60 16.70Q9.93 17.12 9.93 16.33L9.93 13.31Q9.93 13.12 10.09 13.02L14.78 10.12Q15.28 9.81 14.78 9.50L10.09 6.59Q9.93 6.49 9.93 6.30Z"/></svg>"##;

/// plus (add) glyph for `icon_btn`
pub const ICON_PLUS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round"><path d="M5 12h14M12 5v14"/></svg>"##;

/// star outline (pin) glyph for `icon_btn`
pub const ICON_STAR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M11.525 2.295a.53.53 0 0 1 .95 0l2.31 4.679a2.123 2.123 0 0 0 1.595 1.16l5.166.756a.53.53 0 0 1 .294.904l-3.736 3.638a2.123 2.123 0 0 0-.611 1.878l.882 5.14a.53.53 0 0 1-.771.56l-4.618-2.428a2.122 2.122 0 0 0-1.973 0L6.396 21.01a.53.53 0 0 1-.77-.56l.881-5.139a2.122 2.122 0 0 0-.611-1.879L2.16 9.795a.53.53 0 0 1 .294-.906l5.165-.755a2.122 2.122 0 0 0 1.597-1.16z"/></svg>"##;

/// filled star (pinned) glyph for `icon_btn`
pub const ICON_STAR_ON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="#fff" stroke="#fff" stroke-width="1.5" stroke-linejoin="round"><path d="M11.525 2.295a.53.53 0 0 1 .95 0l2.31 4.679a2.123 2.123 0 0 0 1.595 1.16l5.166.756a.53.53 0 0 1 .294.904l-3.736 3.638a2.123 2.123 0 0 0-.611 1.878l.882 5.14a.53.53 0 0 1-.771.56l-4.618-2.428a2.122 2.122 0 0 0-1.973 0L6.396 21.01a.53.53 0 0 1-.77-.56l.881-5.139a2.122 2.122 0 0 0-.611-1.879L2.16 9.795a.53.53 0 0 1 .294-.906l5.165-.755a2.122 2.122 0 0 0 1.597-1.16z"/></svg>"##;

/// terminal glyph for `icon_btn`
pub const ICON_TERM: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="16" x="3" y="4" rx="2.5"/><path d="m7.5 10 2.5 2-2.5 2M12.5 14h4"/></svg>"##;

/// "more" (horizontal kebab) glyph for `icon_btn`
pub const ICON_MORE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="#fff"><circle cx="5" cy="12" r="1.45"/><circle cx="12" cy="12" r="1.45"/><circle cx="19" cy="12" r="1.45"/></svg>"##;

/// close (cross) glyph for `icon_btn`
pub const ICON_CLOSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round"><path d="M18 6 6 18M6 6l12 12"/></svg>"##;

/// delete (trash can) glyph for `icon_btn`
pub const ICON_TRASH: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2M10 11v6M14 11v6"/></svg>"##;

/// CPU (chip) glyph next to a CPU share
pub const ICON_CPU: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="5" y="5" rx="2"/><rect width="6" height="6" x="9" y="9" rx="1"/><path d="M15 2v3M15 19v3M9 2v3M9 19v3M2 9h3M2 15h3M19 9h3M19 15h3"/></svg>"##;

/// RAM (memory module) glyph next to a memory size
pub const ICON_RAM: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="20" height="10" x="2" y="6" rx="2"/><path d="M6 19v-3M10 19v-3M14 19v-3M18 19v-3M8 10v2M12 10v2M16 10v2"/></svg>"##;

/// folder glyph for `icon_btn`
pub const ICON_FOLDER: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/></svg>"##;

/// gear (settings) glyph for `icon_btn`
pub const ICON_GEAR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/><circle cx="12" cy="12" r="3"/></svg>"##;

/// info (circle with i) glyph for Settings → About
pub const ICON_INFO: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 16v-4M12 8h.01"/></svg>"##;

/// restart (clockwise arrow) glyph for `icon_btn`
pub const ICON_RESTART: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/></svg>"##;

/// left panel (rail) toggle glyph for `icon_btn`
pub const ICON_PANEL_L: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2.5"/><path d="M9 3v18"/><rect x="4" y="4" width="4" height="16" rx="1" fill="#fff" fill-opacity="0.24" stroke="none"/></svg>"##;

/// right panel (inspector) toggle glyph for `icon_btn`
pub const ICON_PANEL_R: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2.5"/><path d="M15 3v18"/><rect x="16" y="4" width="4" height="16" rx="1" fill="#fff" fill-opacity="0.24" stroke="none"/></svg>"##;

/// Corner-down-right substep indicator (replaces raw `↳` glyph for cross-OS font determinism).
pub const ICON_SUBSTEP: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><polyline points="15 10 20 15 15 20"/><path d="M4 4v7a4 4 0 0 0 4 4h12"/></svg>"##;

pub const ICON_FILE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/></svg>"##;

pub const ICON_FILE_CODE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m10 13-2 2 2 2"/><path d="m14 17 2-2-2-2"/></svg>"##;

pub const ICON_FILE_IMAGE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/></svg>"##;

pub const ICON_FILE_ARCHIVE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="20" height="5" x="2" y="3" rx="1"/><path d="M4 8v11a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8"/><path d="M10 12h4"/></svg>"##;

pub const ICON_SYMLINK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/></svg>"##;

pub const ICON_COPY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>"##;

pub const ICON_UP: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="m18 15-6-6-6 6"/></svg>"##;

pub const ICON_EYE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12s3-7 10-7 10 7 10 7-3 7-10 7-10-7-10-7Z"/><circle cx="12" cy="12" r="3"/></svg>"##;

pub const ICON_VIEW_TABLE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18M3 12h18M3 18h18"/></svg>"##;

pub const ICON_VIEW_TREE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M4 6h16M8 12h12M12 18h8"/></svg>"##;

pub const ICON_VIEW_GRID: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="7" height="7" x="3" y="3" rx="1"/><rect width="7" height="7" x="14" y="3" rx="1"/><rect width="7" height="7" x="14" y="14" rx="1"/><rect width="7" height="7" x="3" y="14" rx="1"/></svg>"##;

pub const ICON_VIEW_COLS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M9 3v18M15 3v18"/></svg>"##;

pub const ICON_EXPAND: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7"/></svg>"##;

pub const ICON_ARROW_UP: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 19V5"/><path d="m5 12 7-7 7 7"/></svg>"##;

pub const ICON_STOP: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="#fff"><rect width="12" height="12" x="6" y="6" rx="2"/></svg>"##;

pub const ICON_SLASH: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="3"/><path d="m14.5 7.5-5 9"/></svg>"##;

pub const ICON_AT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M16 8v5a3 3 0 0 0 6 0v-1a10 10 0 1 0-4 8"/></svg>"##;

pub const ICON_SHIELD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/></svg>"##;

pub const ICON_SPARK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v4M12 17v4M3 12h4M17 12h4M5.6 5.6l2.8 2.8M15.6 15.6l2.8 2.8M18.4 5.6l-2.8 2.8M8.4 15.6l-2.8 2.8"/></svg>"##;

pub const ICON_FILE_DIFF: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M14.5 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7.5L14.5 2z"/><path d="M12 10v4M10 12h4M10 17h4"/></svg>"##;

pub const ICON_IMAGE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/></svg>"##;

pub const ICON_WRAP: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M3 12h15a3 3 0 1 1 0 6h-4"/><path d="m16 16-2 2 2 2"/><path d="M3 18h7"/></svg>"##;

pub const ICON_EXTERNAL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/></svg>"##;

pub const ICON_OUTLINE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/></svg>"##;

pub const ICON_SLIDERS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><line x1="21" x2="14" y1="4" y2="4"/><line x1="10" x2="3" y1="4" y2="4"/><line x1="21" x2="12" y1="12" y2="12"/><line x1="8" x2="3" y1="12" y2="12"/><line x1="21" x2="16" y1="20" y2="20"/><line x1="12" x2="3" y1="20" y2="20"/><line x1="14" x2="14" y1="2" y2="6"/><line x1="8" x2="8" y1="10" y2="14"/><line x1="16" x2="16" y1="18" y2="22"/></svg>"##;

pub const ICON_KEYBOARD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="20" height="16" x="2" y="4" rx="2"/><path d="M6 8h.01M10 8h.01M14 8h.01M18 8h.01M8 12h.01M12 12h.01M16 12h.01M7 16h10"/></svg>"##;

/// Icons a remote node can wear (`Node::icon` holds the key): the tab, the pane header, the
/// rail and the inspector corner badge show it.
pub const NODE_ICONS: &[(&str, &str, &str)] = &[
    (
        "server",
        "Server",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="20" height="8" x="2" y="2" rx="2"/><rect width="20" height="8" x="2" y="14" rx="2"/><path d="M6 6h.01M6 18h.01"/></svg>"##,
    ),
    (
        "laptop",
        "Laptop",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M20 16V7a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v9m16 0H4m16 0 1.28 2.55a1 1 0 0 1-.9 1.45H3.62a1 1 0 0 1-.9-1.45L4 16"/></svg>"##,
    ),
    (
        "monitor",
        "Desktop",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect width="20" height="14" x="2" y="3" rx="2"/><path d="M8 21h8M12 17v4"/></svg>"##,
    ),
    (
        "cloud",
        "Cloud",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9Z"/></svg>"##,
    ),
    (
        "database",
        "Database",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M3 5v14a9 3 0 0 0 18 0V5"/><path d="M3 12a9 3 0 0 0 18 0"/></svg>"##,
    ),
    (
        "home",
        "Home",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M3 10 12 3l9 7v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/><path d="M9 22V12h6v10"/></svg>"##,
    ),
    (
        "box",
        "Box",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z"/><path d="m3.3 7 8.7 5 8.7-5M12 22V12"/></svg>"##,
    ),
    (
        "globe",
        "Globe",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20M2 12h20"/></svg>"##,
    ),
    (
        "zap",
        "Fast",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z"/></svg>"##,
    ),
    ("cpu", "GPU / compute", ICON_CPU),
    ("term", "Shell box", ICON_TERM),
];

/// The SVG of node icon `key`; None for an unknown or empty key.
pub fn node_icon(key: &str) -> Option<&'static str> {
    NODE_ICONS
        .iter()
        .find(|(k, ..)| *k == key)
        .map(|(.., svg)| *svg)
}

/// Small inline tinted SVG icon (not a button).
pub fn icon<'a, M: 'a>(svg_src: &'static str, size: f32, color: Color) -> Element<'a, M> {
    svg(svg::Handle::from_memory(svg_src.as_bytes()))
        .width(size)
        .height(size)
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}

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

/// book / instructions file glyph
pub const ICON_BOOK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M4 19.5v-15A2.5 2.5 0 0 1 6.5 2H20v20H6.5a2.5 2.5 0 0 1 0-5H20"/></svg>"##;

/// hook / trigger glyph
pub const ICON_HOOK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M13 2 3 14h8l-1 8 10-12h-8l1-8z"/></svg>"##;

/// key / secret glyph
pub const ICON_KEY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="7.5" cy="15.5" r="5.5"/><path d="m21 2-9.6 9.6"/><path d="m15.5 7.5 3 3L22 7l-3-3"/></svg>"##;

/// plug / integration glyph
pub const ICON_PLUG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M12 22v-5"/><path d="M9 8V2"/><path d="M15 8V2"/><path d="M18 8v5a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V8Z"/></svg>"##;

/// disclosure chevron down
pub const ICON_CHEV_DOWN: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>"##;

/// disclosure chevron right
pub const ICON_CHEV_RIGHT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>"##;

/// files browser glyph (two overlapping document sheets, distinct from project folder)
pub const ICON_FILES: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M15 2H6a2 2 0 0 0-2 2v13"/><path d="M10 6h7l4 4v10a2 2 0 0 1-2 2H10a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2Z"/><path d="M17 6v4h4"/></svg>"##;

/// git pull-request glyph
pub const ICON_PR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="18" cy="18" r="3"/><circle cx="6" cy="6" r="3"/><path d="M13 6h3a2 2 0 0 1 2 2v7"/><path d="M15 4l-2 2 2 2"/><line x1="6" x2="6" y1="9" y2="21"/></svg>"##;

/// agent roles glyph
pub const ICON_ROLES: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M22 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/></svg>"##;

/// session history glyph (clock with counter-clockwise arrow)
pub const ICON_HISTORY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l4 2"/></svg>"##;

/// Compact neutral or soft category-tinted entity pill with an optional leading SVG icon.
pub fn entity_pill<'a, M: 'a>(
    svg_icon: Option<&'static str>,
    text: impl Into<String>,
    accent: Option<Color>,
    mono: bool,
) -> Element<'a, M> {
    let (bg, border_c, fg, icon_c) = match accent {
        Some(c) => (Color { a: 0.13, ..c }, Color { a: 0.30, ..c }, c, c),
        None => (OVERLAY, LINE_2, FG_2, FG_3),
    };
    let mut r = row![].spacing(4).align_y(Alignment::Center);
    if let Some(s) = svg_icon {
        r = r.push(icon(s, 11.0, icon_c));
    }
    let label_el = t(text.into(), crate::theme::T_CAP, fg);
    r = r.push(if mono { label_el.font(MONO) } else { label_el });
    container(r)
        .padding([2.0, 6.0])
        .style(move |_| surface(bg, border_c, R_S))
        .into()
}

/// Clickable variant of [`entity_pill`] with subtle hover feedback.
pub fn entity_pill_btn<'a, M: Clone + 'a>(
    svg_icon: Option<&'static str>,
    text: impl Into<String>,
    accent: Option<Color>,
    mono: bool,
    msg: M,
) -> Element<'a, M> {
    let (fg, icon_c) = match accent {
        Some(c) => (c, c),
        None => (FG_2, FG_3),
    };
    let mut r = row![].spacing(4).align_y(Alignment::Center);
    if let Some(s) = svg_icon {
        r = r.push(icon(s, 11.0, icon_c));
    }
    let label_el = t(text.into(), crate::theme::T_CAP, fg);
    r = r.push(if mono { label_el.font(MONO) } else { label_el });
    button(r)
        .padding([2.0, 6.0])
        .style(move |_, status| {
            let hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let (bg, border_c) = match accent {
                Some(c) => (
                    Color {
                        a: if hot { 0.22 } else { 0.13 },
                        ..c
                    },
                    Color {
                        a: if hot { 0.50 } else { 0.30 },
                        ..c
                    },
                ),
                None => (
                    if hot { PICKED } else { OVERLAY },
                    if hot { DECOR } else { LINE_2 },
                ),
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: fg,
                border: edge(border_c, R_S),
                ..Default::default()
            }
        })
        .on_press(msg)
        .into()
}

/// Broken reference pill using the allowed error surface tokens.
pub fn broken_pill<'a, M: 'a>(
    svg_icon: Option<&'static str>,
    text: impl Into<String>,
) -> Element<'a, M> {
    let mut r = row![].spacing(4).align_y(Alignment::Center);
    if let Some(s) = svg_icon {
        r = r.push(icon(s, 11.0, ERR_T));
    }
    r = r.push(t(text.into(), crate::theme::T_CAP, ERR_T).font(MONO));
    container(r)
        .padding([2.0, 6.0])
        .style(|_| surface(ERR_B, Color { a: 0.45, ..ERR_T }, R_S))
        .into()
}

/// Small scope pill (`project` / `user ~`).
pub fn scope_pill<'a, M: 'a>(label: &'static str, is_user: bool) -> Element<'a, M> {
    let (bg, line, fg) = if is_user {
        (PICKED, DECOR, FG_2)
    } else {
        (CANVAS, LINE, FG_3)
    };
    container(t(label, crate::theme::T_CAP, fg))
        .padding([1.0, 5.0])
        .style(move |_| surface(bg, line, R_S))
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

    #[test]
    fn edge_uses_zero_width_for_transparent_color() {
        assert_eq!(
            super::edge(super::Color::TRANSPARENT, super::R_S).width,
            0.0
        );
        assert_eq!(super::edge(super::LINE, super::R_S).width, 1.0);
    }

    #[test]
    fn agent_ui_specs_are_complete_and_consistent_with_caps() {
        use protoagent_core::agent::AgentKind;
        use std::collections::HashSet;

        let all = [
            AgentKind::Claude,
            AgentKind::Agy,
            AgentKind::Codex,
            AgentKind::Opencode,
            AgentKind::Generic,
        ];
        let mut names = HashSet::new();
        let mut branded_icons = HashSet::new();
        let mut branded_accents = Vec::new();

        for kind in all {
            let spec = super::agent_ui_spec(kind);
            let caps = kind.caps();

            assert!(!spec.display_name.is_empty());
            assert!(!spec.feed_name.is_empty());
            assert!(
                names.insert(spec.display_name),
                "duplicate display_name {:?}",
                spec.display_name
            );
            assert!(spec.icon_svg.contains("<svg"));
            assert_eq!(super::agent_accent(kind), spec.accent);

            if spec.branded {
                assert!(
                    branded_icons.insert(spec.icon_svg),
                    "duplicate branded icon for {kind:?}"
                );
                assert!(
                    !branded_accents.contains(&spec.accent),
                    "duplicate branded accent for {kind:?}"
                );
                branded_accents.push(spec.accent);
                assert_ne!(spec.accent, super::FG_2);
            } else {
                assert_eq!(spec.accent, super::FG_2);
            }

            if caps.supports_model {
                assert!(
                    !spec.default_models.is_empty(),
                    "model-capable {kind:?} should define default_models"
                );
                assert_eq!(spec.default_models[0], ("", "Default"));
                let mut seen_models = HashSet::new();
                for (val, label) in spec.default_models {
                    assert!(!label.is_empty());
                    assert!(
                        seen_models.insert(*val),
                        "duplicate model value {val:?} for {kind:?}"
                    );
                }
            } else {
                assert!(
                    spec.default_models.is_empty(),
                    "non-model {kind:?} should not define default_models"
                );
            }

            assert!(!spec.effort_options.is_empty());
            assert_eq!(spec.effort_options[0], ("", "Auto"));
            let mut seen_efforts = HashSet::new();
            for (val, label) in spec.effort_options {
                assert!(!label.is_empty());
                assert!(
                    kind.accepts_effort(val),
                    "effort option {val:?} rejected by {kind:?}::accepts_effort"
                );
                assert!(
                    seen_efforts.insert(*val),
                    "duplicate effort value {val:?} for {kind:?}"
                );
            }
        }

        assert_eq!(
            super::agent_ui_spec(AgentKind::Generic).display_name,
            "Agent"
        );
        assert_eq!(super::agent_ui_spec(AgentKind::Generic).feed_name, "agent");
        assert_eq!(
            super::agent_ui_spec(AgentKind::Opencode).feed_name,
            "OpenCode"
        );

        // Shell keeps its dedicated glyph outside AgentKind.
        assert_eq!(
            super::agent_visual("shell"),
            (super::ICON_AGENT_SHELL, super::FG_2, false)
        );
        assert_eq!(
            super::agent_visual("sh"),
            (super::ICON_AGENT_SHELL, super::FG_2, false)
        );
        assert_eq!(
            super::agent_visual("claude"),
            (super::ICON_AGENT_CLAUDE, super::AGENT_CLAUDE, true)
        );
    }
}
