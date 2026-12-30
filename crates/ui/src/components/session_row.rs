//! SessionRow (SYSTEM.md §4): one component, four variants.

use super::primitives::{ag, area, btn, icon_btn_s, kbd, surface, Kind, ICON_TERM};
use super::state::{state_mark, state_word, state_word_at};
use super::text::{fit, id, t};
use crate::model::SessionState;
use crate::theme::{
    FG, FG_2, FG_3, H_ROW, H_ROW_C, ICON_S, ICON_XS, LINE, MONO, SANS, SANS_SEMI, SP1, SP2, SP3,
    SP_XS, T_BODY, T_CAP, T_META,
};
use iced::widget::{column, container, row, space};
use iced::{Alignment, Color, Element, Length, Padding};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Var {
    /// rail: mark, name, age while it needs you, agent emblem, Ctrl number
    Compact,
    /// table: every slot
    Standard,
    /// queue / Today: standard without secondary and resources, project name on the right
    Queue,
    /// inspector, peek, terminal pane: two lines, fixed height
    Header,
}

/// What a session row shows. The app maps `SessionInfo` into it, the gallery its fixtures.
#[derive(Debug, Clone)]
pub struct SessionView {
    pub name: String,
    pub state: SessionState,
    /// time in the current state, "4m"
    pub age: String,
    /// why it is in that state: the question, the error, the PR
    pub why: String,
    pub agent: String,
    pub branch: String,
    /// subagents: (active, total)
    pub sub: Option<(u32, u32)>,
    /// CPU, % of the whole machine
    pub cpu: f32,
    pub ram: String,
    /// started from a role (`roles.json`)
    pub role: bool,
    /// a `/loop` is scheduled in it
    pub looping: bool,
    /// compact loop periodicity label, e.g. "10m", "3h", "1d"
    pub loop_interval: Option<String>,
}

/// Row context: selection, Ctrl number, right slot and the messages.
pub struct RowCtx<'a, M> {
    pub on: bool,
    /// position in rail order: Ctrl 1–0 shows `(num + 1) % 10`
    pub num: Option<usize>,
    pub show_num: bool,
    /// Header: the right slot. Compact: a second line under the name, inside the row's hover area
    pub right: Option<Element<'a, M>>,
    /// Compact: a mark at the row's right end, inside the row's hover area
    pub end: Option<Element<'a, M>>,
    /// Queue: project name on the right
    pub project: &'a str,
    /// click on the row (not Header)
    pub press: M,
    /// Standard: the state's action (Answer / Restart / Review)
    pub action: M,
    /// Standard: the terminal button
    pub terminal: M,
}

/// CPU share as the table shows it: one decimal under 10 %.
pub fn cpu_label(pct: f32) -> String {
    if pct >= 10.0 {
        format!("{pct:.0}%")
    } else {
        format!("{pct:.1}%")
    }
}

/// Compact rows show the age only while the session needs you.
fn compact_age(s: SessionState) -> bool {
    matches!(s, SessionState::Waiting | SessionState::Error)
}

/// the state's action button label in the Standard row
fn action_label(s: SessionState) -> Option<&'static str> {
    match s {
        SessionState::Waiting => Some("Answer"),
        SessionState::Error => Some("Restart"),
        SessionState::Ready => Some("Review"),
        SessionState::Running | SessionState::Done | SessionState::Stopped => None,
    }
}

fn line2<'a, M: 'a>(s: &SessionView) -> Element<'a, M> {
    row![
        state_word(s.state),
        t(s.age.clone(), T_META, FG_3),
        fit(s.why.clone(), T_META, FG_2, SANS)
    ]
    .spacing(SP2)
    .align_y(Alignment::Center)
    .into()
}

/// Compact rail row with optional semibold title.
pub fn compact_session_row<'a, M: Clone + 'a>(
    s: &SessionView,
    cx: RowCtx<'a, M>,
    title_bold: bool,
) -> Element<'a, M> {
    let m = state_mark(s.state);
    let age = if compact_age(s.state) {
        s.age.as_str()
    } else {
        ""
    };
    let num: Element<'a, M> = match (cx.show_num, cx.num) {
        (true, Some(n)) => kbd(&((n + 1) % 10).to_string()),
        _ => space::horizontal().width(0).into(),
    };
    let title_font = if title_bold { SANS_SEMI } else { SANS };
    let r = row![
        m,
        fit(s.name.clone(), T_BODY, FG, title_font),
        badges(s),
        t(age.to_string(), T_META, FG_2),
        ag(&s.agent),
        num
    ]
    .push(
        cx.end
            .unwrap_or_else(|| space::horizontal().width(0).into()),
    )
    .spacing(SP2)
    .align_y(Alignment::Center)
    .padding(Padding {
        left: SP3,
        right: SP2,
        ..Padding::ZERO
    })
    .height(H_ROW_C);
    let body: Element<'a, M> = match cx.right {
        // the name line gives up its lower air: the two lines read as one row
        Some(sub) => column![r.height(H_ROW_C - SP2), sub].into(),
        None => r.into(),
    };
    area(sel_bar(body, cx.on), cx.on, cx.press)
        .width(Length::Fill)
        .into()
}

pub fn session_row<'a, M: Clone + 'a>(
    s: &SessionView,
    v: Var,
    cx: RowCtx<'a, M>,
) -> Element<'a, M> {
    let m = state_mark(s.state);
    match v {
        Var::Compact => compact_session_row(s, cx, false),
        Var::Header => {
            let (name, sub) = (crate::theme::T_HEAD, crate::theme::T_CAP);
            let cap = row![
                state_word_at(s.state, s.state.label(), sub),
                t(s.age.clone(), sub, FG_3),
                fit(s.why.clone(), sub, FG_2, SANS)
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);
            let main = column![fit(s.name.clone(), name, FG, SANS_SEMI), cap];
            let mut r = row![m, container(main).width(Length::Fill)]
                .spacing(SP3)
                .align_y(Alignment::Center)
                .height(H_ROW);
            if let Some(x) = cx.right {
                r = r.push(x);
            }
            r.into()
        }
        Var::Queue => {
            let main = column![fit(s.name.clone(), T_BODY, FG, SANS), line2(s)].spacing(2);
            let mut r = row![
                m,
                container(main).width(Length::Fill),
                id(cx.project.to_string(), FG_3)
            ]
            .spacing(SP3)
            .align_y(Alignment::Center)
            .padding([SP2, SP3]);
            if let Some(l) = action_label(s.state) {
                r = r.push(btn(l, Kind::Normal, true, None, cx.action));
            }
            area(
                container(r).height(H_ROW).align_y(Alignment::Center),
                cx.on,
                cx.press,
            )
            .width(Length::Fill)
            .into()
        }
        Var::Standard => {
            // omit bare "done" subtitle when there is no age or reason so active/errored rows stand out
            let quiet_done = s.state == SessionState::Done && s.age.is_empty() && s.why.is_empty();
            let main = if quiet_done {
                column![fit(s.name.clone(), T_BODY, FG, SANS)]
            } else {
                column![fit(s.name.clone(), T_BODY, FG, SANS), line2(s)].spacing(2)
            };
            let mut sec = row![ag(&s.agent), fit(s.branch.clone(), T_META, FG_3, MONO)]
                .spacing(SP2)
                .align_y(Alignment::Center);
            if let Some((a, n)) = s.sub {
                let tx = if a > 0 {
                    format!("↳ {a}/{n}")
                } else {
                    format!("↳ {n}")
                };
                sec = sec.push(t(tx, T_META, FG_3));
            }
            let share = s.cpu.clamp(0.0, 100.0);
            // the bar fills `share` % of its track: a portion row does it without measuring
            let track = row![
                container(space::horizontal())
                    .width(Length::FillPortion((share * 10.0) as u16 + 1))
                    .height(3)
                    .style(move |_| surface(
                        if share > 50.0 { FG } else { FG_3 },
                        Color::TRANSPARENT,
                        2.0
                    )),
                space::horizontal().width(Length::FillPortion(((100.0 - share) * 10.0) as u16 + 1)),
            ];
            let res_txt = if s.ram.is_empty() {
                if share < 0.5 {
                    "—".to_string()
                } else {
                    cpu_label(s.cpu)
                }
            } else {
                format!("{} · {}", cpu_label(s.cpu), s.ram)
            };
            // hide empty CPU progress track when idle so inactive rows stay calm
            let res = if share < 0.5 {
                column![t(res_txt, T_META, FG_3)].spacing(SP1).width(96)
            } else {
                column![
                    t(res_txt, T_META, FG_2),
                    container(track)
                        .width(Length::Fill)
                        .style(|_| surface(LINE, LINE, 2.0))
                ]
                .spacing(SP1)
                .width(96)
            };
            let mut acts = row![].spacing(SP1).align_y(Alignment::Center);
            if let Some(l) = action_label(s.state) {
                acts = acts.push(btn(l, Kind::Normal, true, None, cx.action));
            }
            acts = acts.push(icon_btn_s(ICON_TERM, Kind::Quiet, cx.terminal));
            let mut r = row![m, container(main).width(Length::Fill)];
            if !cx.project.is_empty() {
                r = r.push(container(fit(cx.project.to_string(), T_META, FG_2, SANS)).width(120));
            }
            let r = r
                .push(container(sec).width(150))
                .push(res)
                .push(container(acts).width(116).align_x(Alignment::End))
                .spacing(SP3)
                .align_y(Alignment::Center)
                .padding([SP2, SP3]);
            area(
                sel_bar(
                    container(r).height(H_ROW).align_y(Alignment::Center).into(),
                    cx.on,
                ),
                cx.on,
                cx.press,
            )
            .width(Length::Fill)
            .into()
        }
    }
}

/// selected row: 2 px bar in FG on the left edge
fn sel_bar<'a, M: 'a>(content: Element<'a, M>, on: bool) -> Element<'a, M> {
    if !on {
        return content;
    }
    row![
        container(space::vertical())
            .width(2)
            .height(Length::Fill)
            .style(|_| surface(FG, FG, 0.0)),
        content
    ]
    .height(Length::Shrink)
    .into()
}

/// Role and loop marks after the name; nothing when neither applies.
fn badges<'a, M: 'a>(s: &SessionView) -> Element<'a, M> {
    let mut r = row![].spacing(SP1).align_y(Alignment::Center);
    if s.role {
        r = r.push(super::oi("person", FG_3, ICON_S));
    }
    if s.looping {
        r = r.push(loop_badge(s.loop_interval.as_deref()));
    }
    r.into()
}

fn loop_badge<'a, M: 'a>(interval: Option<&str>) -> Element<'a, M> {
    match interval {
        Some(iv) => row![
            super::oi("sync", FG_3, ICON_XS),
            t(iv.to_string(), T_CAP, FG_2).font(SANS_SEMI),
        ]
        .spacing(SP_XS)
        .align_y(Alignment::Center)
        .into(),
        None => super::oi("sync", FG_2, ICON_S),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionState::*;

    #[test]
    fn cpu_label_precision() {
        assert_eq!(cpu_label(0.0), "0.0%");
        assert_eq!(cpu_label(9.94), "9.9%");
        assert_eq!(cpu_label(10.0), "10%");
        assert_eq!(cpu_label(87.6), "88%");
    }

    #[test]
    fn row_slots_by_state() {
        let need_you = [Waiting, Error];
        for s in [Waiting, Error, Ready, Running, Done] {
            assert_eq!(compact_age(s), need_you.contains(&s), "{s:?}");
        }
        assert_eq!(action_label(Waiting), Some("Answer"));
        assert_eq!(action_label(Error), Some("Restart"));
        assert_eq!(action_label(Ready), Some("Review"));
        assert_eq!(action_label(Running), None);
        assert_eq!(action_label(Done), None);
    }
}
