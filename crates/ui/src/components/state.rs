//! StateMark (hue + shape + semantic glyph) and StateWord (the only coloured text), SYSTEM.md §4.
//! Marks are static: §9 forbids endless animation, and any redraw in iced repaints the whole window.

use super::text::semi;
use crate::model::SessionState;
use crate::theme::{ERR_T, FG_3, MARK, READY_T, RUN_T, T_META, WAIT, WAIT_T};
use iced::widget::{svg, Text};
use iced::Element;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    State(SessionState),
    /// system healthy (daemon)
    Ok,
}

const MARK_OK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="9.2" fill="#30a46c" fill-opacity="0.20" stroke="#30a46c" stroke-opacity="0.7" stroke-width="1.7"/><circle cx="12" cy="12" r="4.0" fill="#30a46c"/></svg>"##;
const MARK_OK_CHECK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#30a46c" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="m5 12.5 4.5 4.5 9.5-10"/></svg>"##;
const MARK_RUNNING: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="9.2" fill="#0090ff" fill-opacity="0.20" stroke="#0090ff" stroke-opacity="0.7" stroke-width="1.7"/><path d="M10.2 8.4 16 12l-5.8 3.6Z" fill="#70b8ff"/></svg>"##;
const MARK_WAITING: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="9.2" fill="#ffc53d" fill-opacity="0.20" stroke="#ffc53d" stroke-opacity="0.75" stroke-width="1.7"/><path d="M9.7 9.4a2.4 2.4 0 0 1 4.6.8c0 1.4-2.3 1.7-2.3 3" fill="none" stroke="#ffc53d" stroke-width="2.1" stroke-linecap="round"/><circle cx="12" cy="16.4" r="1.2" fill="#ffc53d"/></svg>"##;
const MARK_READY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="3.2" y="3.2" width="17.6" height="17.6" rx="4.5" fill="#f76b15" fill-opacity="0.20" stroke="#f76b15" stroke-opacity="0.75" stroke-width="1.7"/><path d="m8.2 12.2 2.6 2.6 5.2-5.4" fill="none" stroke="#ff801f" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round"/></svg>"##;
const MARK_ERROR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 2.2 21.8 12 12 21.8 2.2 12Z" fill="#e5484d" fill-opacity="0.22" stroke="#e5484d" stroke-opacity="0.8" stroke-width="1.7" stroke-linejoin="round"/><path d="M12 7.8v4.8" stroke="#ff9592" stroke-width="2.2" stroke-linecap="round"/><circle cx="12" cy="15.8" r="1.25" fill="#ff9592"/></svg>"##;
const MARK_DONE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8.6" fill="#696e77" fill-opacity="0.14" stroke="#696e77" stroke-opacity="0.5" stroke-width="1.6"/><path d="m8.6 12.2 2.3 2.3 4.6-4.7" fill="none" stroke="#8b8d98" stroke-width="2.0" stroke-linecap="round" stroke-linejoin="round"/></svg>"##;
const MARK_STOPPED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="4.2" y="4.2" width="15.6" height="15.6" rx="3.8" fill="#696e77" fill-opacity="0.14" stroke="#696e77" stroke-opacity="0.5" stroke-width="1.6"/><rect x="9" y="9" width="6" height="6" rx="1.2" fill="#8b8d98"/></svg>"##;
const MARK_OFFLINE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="7.5" fill="none" stroke="#696e77" stroke-opacity="0.65" stroke-width="1.8"/></svg>"##;

/// `MARK` px mark
pub fn mark<'a, M: 'a>(kind: MarkKind) -> Element<'a, M> {
    mark_sized(kind, MARK)
}

/// StateMark rendered at an explicit square pixel size.
pub fn mark_sized<'a, M: 'a>(kind: MarkKind, size: f32) -> Element<'a, M> {
    use SessionState::*;
    let src = match kind {
        MarkKind::Ok => MARK_OK,
        MarkKind::State(Running) => MARK_RUNNING,
        MarkKind::State(Waiting) => MARK_WAITING,
        MarkKind::State(Ready) => MARK_READY,
        MarkKind::State(Error) => MARK_ERROR,
        MarkKind::State(Done) => MARK_DONE,
        MarkKind::State(Stopped) => MARK_STOPPED,
    };
    svg(svg::Handle::from_memory(src.as_bytes()))
        .width(size)
        .height(size)
        .style(|_, _| svg::Style { color: None })
        .into()
}

pub fn state_mark<'a, M: 'a>(s: SessionState) -> Element<'a, M> {
    mark(MarkKind::State(s))
}

pub fn state_mark_sized<'a, M: 'a>(s: SessionState, size: f32) -> Element<'a, M> {
    mark_sized(MarkKind::State(s), size)
}

/// Small green checkmark (`OK` hue) for healthy capability indicators like `gh`.
pub fn ok_check<'a, M: 'a>() -> Element<'a, M> {
    svg(svg::Handle::from_memory(MARK_OK_CHECK.as_bytes()))
        .width(13)
        .height(13)
        .style(|_, _| svg::Style { color: None })
        .into()
}

pub fn state_word<'a>(s: SessionState) -> Text<'a> {
    state_word_as(s, s.label())
}

/// StateWord in the hue of `s` with another word: a run is `paused`, `failed`, `aborted`
pub fn state_word_as<'a>(s: SessionState, word: &str) -> Text<'a> {
    state_word_at(s, word, T_META)
}

/// StateWord at `size`: the small caption under a header's name
pub fn state_word_at<'a>(s: SessionState, word: &str, size: f32) -> Text<'a> {
    let c = match s {
        SessionState::Running => RUN_T,
        SessionState::Waiting => WAIT_T,
        SessionState::Ready => READY_T,
        SessionState::Error => ERR_T,
        SessionState::Done | SessionState::Stopped => FG_3,
    };
    semi(word.to_string(), size, c)
}

/// The ring of a terminal pane whose session waits for my answer (SYSTEM.md §1, the
/// question frame): the pane is framed, not the question lines of the agent's own TUI.
pub fn wait_ring(s: SessionState) -> Option<iced::Color> {
    (s == SessionState::Waiting).then_some(WAIT)
}

/// How a node state reads (docs/ui/FLEET-DESIGN.md §3): healthy, passing or expected
/// (connecting, offline: neutral, a laptop asleep must not turn red), or the user must act.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeTone {
    Ok,
    Quiet,
    Err,
}

/// The node's StateMark: ● OK, ✓ done, ◆! error.
pub fn node_mark<'a, M: 'a>(tone: NodeTone) -> Element<'a, M> {
    mark(match tone {
        NodeTone::Ok => MarkKind::Ok,
        NodeTone::Quiet => MarkKind::State(SessionState::Done),
        NodeTone::Err => MarkKind::State(SessionState::Error),
    })
}

/// The node's state word: coloured only when the user must act.
pub fn node_word<'a>(s: impl Into<String>, tone: NodeTone) -> Text<'a> {
    let c = if tone == NodeTone::Err { ERR_T } else { FG_3 };
    semi(s, T_META, c)
}

/// Hollow muted ring mark for an offline node.
pub fn node_mark_offline<'a, M: 'a>() -> Element<'a, M> {
    svg(svg::Handle::from_memory(MARK_OFFLINE.as_bytes()))
        .width(MARK)
        .height(MARK)
        .style(|_, _| svg::Style { color: None })
        .into()
}
