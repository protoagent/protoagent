//! Row (everything that is not a session), StateBlock (empty | loading | error) and Banner.

use super::primitives::{area, boxed, btn, frac, surface, Kind};
use super::state::{node_mark, state_mark, NodeTone};
use super::text::{label, semi, t};
use crate::model::SessionState;
use crate::theme::{
    CANVAS, ERR_B, ERR_T, FG, FG_2, LINE, LINE_2, MONO, OVERLAY, RAISED, R_L, R_M, R_S, SP1, SP2,
    SP3, SP4, SP5, T_BODY, T_META,
};
use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Background, Color, Element, Length};

/// icon, title, optional subtitle, right slot
pub fn list_row<'a, M: Clone + 'a>(
    icon: Element<'a, M>,
    title: Element<'a, M>,
    sub: Option<Element<'a, M>>,
    right: Element<'a, M>,
    press: M,
) -> Element<'a, M> {
    list_row_w(20.0, icon, title, sub, right, press)
}

/// `list_row` with an icon slot `w` wide (roles: star + agent glyph).
pub fn list_row_w<'a, M: Clone + 'a>(
    w: f32,
    icon: Element<'a, M>,
    title: Element<'a, M>,
    sub: Option<Element<'a, M>>,
    right: Element<'a, M>,
    press: M,
) -> Element<'a, M> {
    let two = sub.is_some();
    let mut tx = column![title].spacing(2).width(Length::Fill);
    if let Some(s) = sub {
        tx = tx.push(s);
    }
    let r = row![container(icon).center_x(w), tx, right]
        .spacing(SP3)
        .align_y(Alignment::Center)
        .padding([SP2, SP3]);
    // `.row { min-height: 44px }`: iced has no min-height, so one-line rows get 44 and two-line ones grow
    let h = if two {
        Length::Shrink
    } else {
        Length::Fixed(44.0)
    };
    area(
        container(r).height(h).align_y(Alignment::Center),
        false,
        press,
    )
    .width(Length::Fill)
    .into()
}

/// A row of a master list beside its detail pane: the picked one raised with a border.
pub fn side_row<'a, M: Clone + 'a>(
    title: Element<'a, M>,
    sub: Element<'a, M>,
    right: Element<'a, M>,
    on: bool,
    press: M,
) -> Element<'a, M> {
    let r = row![column![title, sub].spacing(2).width(Length::Fill), right]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .padding([SP2, SP3]);
    let r = container(r).width(Length::Fill);
    area(
        if on {
            r.style(|_| surface(RAISED, LINE_2, R_M))
        } else {
            r
        },
        false,
        press,
    )
    .width(Length::Fill)
    .into()
}

/// `.list.boxed`
pub fn boxed_list<'a, M: 'a>(rows: Vec<Element<'a, M>>) -> Element<'a, M> {
    boxed(column(rows).spacing(2), RAISED, LINE, R_L)
        .padding(SP1)
        .width(Length::Fill)
        .into()
}

pub enum Block<'a, M> {
    Empty {
        title: String,
        why: String,
        action: Option<(&'a str, M)>,
    },
    /// skeleton lines under the title
    Loading { title: String },
    Error {
        title: String,
        /// last terminal lines: (text, bold)
        lines: Vec<(String, bool)>,
        restart: M,
        terminal: M,
        /// None: the agent cannot fork this session, no button
        fork: Option<M>,
    },
    /// an error with its own buttons (a paused pipeline run); the first one is primary
    Failed {
        title: String,
        why: String,
        lines: Vec<(String, bool)>,
        actions: Vec<(String, M)>,
    },
}

pub fn state_block<'a, M: Clone + 'a>(b: Block<'a, M>) -> Element<'a, M> {
    match b {
        Block::Empty { title, why, action } => {
            let head = row![
                boxed(
                    iced::widget::container(super::primitives::icon(
                        super::primitives::ICON_EMPTY,
                        15.0,
                        crate::theme::FG_3,
                    ))
                    .center(26),
                    OVERLAY,
                    LINE_2,
                    R_S,
                ),
                semi(title, T_BODY, FG).wrapping(text::Wrapping::Word),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);
            // the one prose exception to one-line `t`: a side panel is too narrow for `why`
            let mut c =
                column![head, t(why, T_BODY, FG_2).wrapping(text::Wrapping::Word)].spacing(SP2);
            if let Some((l, m)) = action {
                c = c.push(btn(l, Kind::Normal, true, None, m));
            }
            boxed(c, RAISED, LINE, R_L)
                .padding(SP4)
                .width(Length::Fill)
                .into()
        }
        Block::Loading { title } => {
            // skeleton lines at 60 / 100 / 80 % of the width
            let bar = |pct| {
                frac(
                    container(space::horizontal())
                        .width(Length::Fill)
                        .height(10)
                        .style(|_| surface(OVERLAY, OVERLAY, R_S)),
                    pct,
                )
            };
            boxed(
                column![label(title), bar(60), bar(100), bar(80)].spacing(SP2),
                RAISED,
                LINE,
                R_L,
            )
            .padding(SP3)
            .width(Length::Fill)
            .into()
        }
        Block::Error {
            title,
            lines,
            restart,
            terminal,
            fork,
        } => {
            let mut actions = vec![
                ("Restart".into(), restart),
                ("Open terminal".into(), terminal),
            ];
            actions.extend(fork.map(|f| ("Fork".into(), f)));
            error_box(title, None, lines, actions)
        }
        Block::Failed {
            title,
            why,
            lines,
            actions,
        } => error_box(title, Some(why), lines, actions),
    }
}

/// The error StateBlock: title, why, the output tail, buttons (Primary, Normal, then Quiet).
fn error_box<'a, M: Clone + 'a>(
    title: String,
    why: Option<String>,
    lines: Vec<(String, bool)>,
    actions: Vec<(String, M)>,
) -> Element<'a, M> {
    // show the output tail box only when there is actual output
    let tail = !lines.is_empty();
    let lines = column(
        lines
            .into_iter()
            .map(|(s, bold)| t(s, T_META, if bold { FG } else { FG_2 }).font(MONO).into()),
    );
    let buttons = row(actions.into_iter().enumerate().map(|(i, (l, m))| {
        let kind = if i == 0 { Kind::Primary } else { Kind::Normal };
        btn(&l, kind, true, None, m).into()
    }))
    .spacing(SP2);
    let mut c = column![
        row![state_mark(SessionState::Error), semi(title, T_BODY, ERR_T)]
            .spacing(SP2)
            .align_y(Alignment::Center)
    ]
    .spacing(SP2);
    if let Some(w) = why {
        c = c.push(t(w, T_BODY, FG_2).wrapping(text::Wrapping::Word));
    }
    if tail {
        c = c.push(
            boxed(lines, CANVAS, CANVAS, R_M)
                .padding([SP2, SP3])
                .width(Length::Fill)
                .clip(true),
        );
    }
    boxed(c.push(buttons), ERR_B, ERR_B, R_L)
        .padding(SP4)
        .width(Length::Fill)
        .into()
}

/// One line of a [`notice`]: prose, or an identifier block (a command, ssh's own output).
pub enum Part {
    Text(String),
    Cmd(String),
}

/// StateBlock for the system (a node, a token), not a session: mark + title, prose and
/// commands, actions. `error`: the user must act (`.sb.error`), else the neutral `.sb`.
pub fn notice<'a, M: Clone + 'a>(
    error: bool,
    mark: Option<NodeTone>,
    title: String,
    parts: Vec<Part>,
    actions: Vec<(String, Kind, M)>,
) -> Element<'a, M> {
    let mut head = row![].spacing(SP2).align_y(Alignment::Center);
    if let Some(m) = mark {
        head = head.push(node_mark(m));
    }
    head = head.push(semi(title, T_BODY, if error { ERR_T } else { FG }));
    let mut c = column![head].spacing(SP2);
    for p in parts {
        c = c.push(match p {
            Part::Text(s) => Element::from(t(s, T_BODY, FG_2).wrapping(text::Wrapping::Word)),
            Part::Cmd(s) => boxed(
                t(s, T_META, if error { FG_2 } else { FG }).font(MONO),
                CANVAS,
                if error { CANVAS } else { LINE },
                R_M,
            )
            .padding([SP2, SP3])
            .width(Length::Fill)
            .clip(true)
            .into(),
        });
    }
    if !actions.is_empty() {
        c = c.push(
            iced::widget::Row::with_children(
                actions
                    .into_iter()
                    .map(|(l, k, m)| btn(&l, k, true, None, m).into()),
            )
            .spacing(SP2),
        );
    }
    let (bg, line) = if error {
        (ERR_B, ERR_B)
    } else {
        (Color::TRANSPARENT, LINE_2)
    };
    boxed(c, bg, line, R_L)
        .padding(SP4)
        .width(Length::Fill)
        .into()
}

/// full-width system banner: "Daemon is not running", "Daemon is outdated"
pub fn banner<'a, M: Clone + 'a>(title: &str, why: &str, action: &str, msg: M) -> Element<'a, M> {
    container(
        row![
            state_mark(SessionState::Error),
            semi(title.to_string(), T_BODY, ERR_T),
            t(why.to_string(), T_BODY, FG_2),
            space::horizontal(),
            btn(action, Kind::Normal, true, None, msg)
        ]
        .spacing(SP3)
        .align_y(Alignment::Center),
    )
    .padding([SP2, SP5])
    .width(Length::Fill)
    .style(|_| container::Style {
        background: Some(Background::Color(ERR_B)),
        ..Default::default()
    })
    .into()
}

/// Compact inline error bar for a pane header (e.g. failed session resume).
pub fn err_bar<'a, M: 'a>(msg: &'a str) -> Element<'a, M> {
    container(t(msg, T_META, ERR_T))
        .width(Length::Fill)
        .padding([SP1, SP3])
        .style(|_| container::Style {
            background: Some(Background::Color(ERR_B)),
            ..Default::default()
        })
        .into()
}

/// full-width banner of a state the user chose, not a failure ("All sessions stopped"):
/// no hue, `RAISED` with a `LINE` edge
pub fn banner_quiet<'a, M: Clone + 'a>(
    title: &str,
    why: &str,
    action: &str,
    msg: M,
) -> Element<'a, M> {
    container(
        row![
            semi(title.to_string(), T_BODY, FG),
            t(why.to_string(), T_BODY, FG_2),
            space::horizontal(),
            btn(action, Kind::Primary, false, None, msg)
        ]
        .spacing(SP3)
        .align_y(Alignment::Center),
    )
    .padding([SP2, SP5])
    .width(Length::Fill)
    .style(|_| surface(RAISED, LINE, 0.0))
    .into()
}
