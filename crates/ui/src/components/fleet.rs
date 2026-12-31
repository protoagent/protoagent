//! Fleet components (docs/ui/FLEET-DESIGN.md § Components): NodeHeader, Gauge, Step, Where,
//! Toast. B4 tokens only; node marks come from `state::node_mark`.

use super::primitives::{area, boxed, surface};
use super::state::{node_mark, node_word, NodeTone};
use super::text::{fit, semi, t};
use crate::theme::{
    FG, FG_2, FG_3, H_CTL_S, H_ROW_C, LINE, LINE_2, MONO, MONO_SEMI, OVERLAY, R_L, SP1, SP2, SP3,
    SP4, T_META, T_TITLE,
};
use iced::widget::{column, container, row, space};
use iced::{Alignment, Color, Element, Length, Padding};

/// `.nh`: the rail row of a machine, one level above the project header. `why` is the
/// state word when the node is not fine (or "this machine"), `word` true colours it by tone.
/// `action` is an optional trailing control (e.g. `Connect` for an offline node), rendered as a
/// sibling of the clickable header row rather than nested inside it.
#[allow(clippy::too_many_arguments)] // the fold chevron and optional trailing action each need their own slot
pub fn node_header<'a, M: Clone + 'a>(
    host: &str,
    glyph: Option<Element<'a, M>>,
    tone: NodeTone,
    why: String,
    word: bool,
    on: bool,
    press: M,
    open: bool,
    fold: M,
    action: Option<Element<'a, M>>,
) -> Element<'a, M> {
    let why: Element<'a, M> = if word {
        node_word(why, tone).into()
    } else {
        t(why, T_META, FG_3).into()
    };
    let r = row![
        area(
            container(super::text::chevron(open)).center_x(12),
            false,
            fold
        ),
        node_mark(tone),
    ]
    .push(glyph)
    .push(fit(host.to_string(), T_META, FG, MONO_SEMI))
    .push(why)
    .spacing(SP2)
    .align_y(Alignment::Center)
    .padding(Padding::from([0.0, SP2]).left(SP1))
    .height(H_ROW_C);
    let body: Element<'a, M> = if on {
        // selected: RAISED plus the 2 px FG bar (SYSTEM.md §1)
        row![
            container(space::vertical())
                .width(2)
                .height(H_ROW_C)
                .style(|_| surface(FG, FG, 0.0)),
            r
        ]
        .into()
    } else {
        r.into()
    };
    let left = area(body, on, press).width(Length::Fill);
    match action {
        Some(act) => row![left, container(act).padding(Padding::from([0.0, SP1]))]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .height(H_ROW_C)
            .width(Length::Fill)
            .into(),
        None => left.into(),
    }
}

/// `.bar`: 3 px track, `pct` filled; brighter than FG_3 only above 50 % (SYSTEM.md §1).
pub fn bar<'a, M: 'a>(pct: f32) -> Element<'a, M> {
    let p = pct.clamp(0.0, 100.0);
    container(row![
        container(space::horizontal())
            .width(Length::FillPortion((p * 10.0) as u16 + 1))
            .height(3)
            .style(move |_| surface(if p > 50.0 { FG } else { FG_3 }, Color::TRANSPARENT, 2.0)),
        space::horizontal().width(Length::FillPortion(((100.0 - p) * 10.0) as u16 + 1)),
    ])
    .width(Length::Fill)
    .style(|_| surface(LINE, LINE, 2.0))
    .into()
}

/// `.gauge`: label · value 15/600 · bar · caption.
pub fn gauge<'a, M: 'a>(label: &str, value: String, pct: f32, unit: String) -> Element<'a, M> {
    column![
        semi(label.to_string(), T_META, FG_3),
        semi(value, T_TITLE, FG),
        bar(pct),
        fit(unit, T_META, FG_3, crate::theme::SANS),
    ]
    .spacing(SP1)
    .width(Length::Fill)
    .into()
}

/// `.step`: one add-node check. `tone` None = not reached yet (an empty ring).
pub fn step<'a, M: 'a>(tone: Option<NodeTone>, label: String, result: String) -> Element<'a, M> {
    let mark: Element<'a, M> = match tone {
        Some(k) => node_mark(k),
        None => container(space::horizontal())
            .width(8)
            .height(8)
            .style(|_| surface(Color::TRANSPARENT, crate::theme::DECOR, 4.0))
            .into(),
    };
    row![
        container(mark).center_x(16),
        container(t(label, T_META, FG_2).font(MONO)).width(Length::Fill),
        t(result, T_META, FG_3),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center)
    .height(H_CTL_S)
    .into()
}

/// `.toast`: bottom right, over everything; it does not take clicks around it.
pub fn toast<'a, M: Clone + 'a>(tone: NodeTone, text: String, close: M) -> Element<'a, M> {
    let card = boxed(
        row![
            node_mark(tone),
            t(text, crate::theme::T_BODY, FG),
            area(t("×", T_META, FG_3), false, close).padding([0.0, SP1]),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
        OVERLAY,
        LINE_2,
        R_L,
    )
    .padding([SP2, SP3]);
    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::End)
        .align_y(Alignment::End)
        .padding(SP4)
        .into()
}
