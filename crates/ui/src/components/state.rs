//! StateMark (hue + shape) and StateWord (the only coloured text), SYSTEM.md §4. Marks are
//! static: §9 forbids endless animation, and any redraw in iced repaints the whole window.

use super::text::semi;
use crate::model::SessionState;
use crate::theme::{
    DONE, ERR, ERR_T, FG_3, MARK, OK, READY, READY_T, RUN, RUN_T, T_META, WAIT, WAIT_T,
};
use iced::widget::{canvas, Text};
use iced::{mouse, Element, Point, Rectangle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    State(SessionState),
    /// system healthy (daemon)
    Ok,
}

struct Mark(MarkKind);

impl<M> canvas::Program<M> for Mark {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        b: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        use canvas::{Path, Stroke};
        use SessionState::*;
        let mut f = canvas::Frame::new(renderer, b.size());
        let c = f.center();
        // shapes are drawn for 8 px; a bigger MARK scales them
        let k = b.width / 8.0;
        match self.0 {
            MarkKind::Ok => f.fill(&Path::circle(c, 4.0 * k), OK),
            MarkKind::State(Running) => f.fill(&Path::circle(c, 4.0 * k), RUN),
            MarkKind::State(Waiting) => f.stroke(
                &Path::circle(c, 3.0 * k),
                Stroke::default().with_color(WAIT).with_width(2.0 * k),
            ),
            MarkKind::State(Ready) => f.fill(
                &Path::rounded_rectangle(Point::ORIGIN, b.size(), (2.0 * k).into()),
                READY,
            ),
            MarkKind::State(Error) => {
                let p = Path::new(|p| {
                    p.move_to(Point::new(c.x, 0.6));
                    p.line_to(Point::new(b.width - 0.6, c.y));
                    p.line_to(Point::new(c.x, b.height - 0.6));
                    p.line_to(Point::new(0.6, c.y));
                    p.close();
                });
                f.fill(&p, ERR);
            }
            MarkKind::State(Done) => f.fill(&Path::circle(c, 2.4 * k), DONE),
            // a hollow "stop" square: the process is gone, a key resumes it
            MarkKind::State(Stopped) => f.stroke(
                &Path::rectangle(
                    Point::new(c.x - 2.5 * k, c.y - 2.5 * k),
                    iced::Size::new(5.0 * k, 5.0 * k),
                ),
                Stroke::default().with_color(DONE).with_width(1.2 * k),
            ),
        }
        vec![f.into_geometry()]
    }
}

/// `MARK` px mark
pub fn mark<'a, M: 'a>(kind: MarkKind) -> Element<'a, M> {
    canvas(Mark(kind)).width(MARK).height(MARK).into()
}

pub fn state_mark<'a, M: 'a>(s: SessionState) -> Element<'a, M> {
    mark(MarkKind::State(s))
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

/// The node's StateMark: ● OK, · done, ◆ error.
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
