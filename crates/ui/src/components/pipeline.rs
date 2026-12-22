//! PipelineGraph (docs/ui/mockup/pipeline.html): step nodes are widgets in one row; only the
//! edges and the loop-back arcs are a canvas under them. Nothing here ticks (SYSTEM.md §9):
//! the graph redraws when the run it is built from changes.

use super::primitives::surface;
use super::state::{state_mark, state_word};
use super::text::{fit, t};
use crate::model::SessionState;
use crate::pipeline_view::{graph_height, node_x, Arc, Look, NodeKind, NodeView, NODE_GAP};
use crate::pipeline_view::{NODE_H, NODE_W};
use crate::theme::{
    CANVAS, DECOR, ERR, FG, FG_2, FG_3, LINE, LINE_2, MONO, RAISED, RUN, R_L, SANS, SANS_SEMI, SP1,
    SP2, SP3, SP_S, T_BODY, T_META, WAIT,
};
use iced::widget::{button, canvas, column, container, row, space, stack};
use iced::{mouse, Alignment, Background, Border, Element, Length, Point, Rectangle};

/// The graph of a run (`pipeline_view::nodes` / `arcs`) or of a pipeline preview
/// (`preview_nodes` / `preview_arcs`). `sel` rings a step the user picked; `pick` is the
/// message a node click sends.
pub fn pipeline_graph<'a, M: Clone + 'a>(
    nodes: &[NodeView],
    arcs: &[Arc],
    sel: Option<usize>,
    pick: impl Fn(usize) -> M,
) -> Element<'a, M> {
    let w = node_x(nodes.len().saturating_sub(1)) + NODE_W;
    let h = graph_height(arcs.len());
    // a loop is live while the run is on a step; a finished run or a preview shows it quiet
    let live = nodes.iter().any(|n| matches!(n.look, Look::Current(_)));
    let wires = Wires {
        // an edge is walked once the step it leads to was reached
        reached: nodes
            .iter()
            .skip(1)
            .map(|n| n.look != Look::Pending)
            .collect(),
        arcs: arcs
            .iter()
            .map(|a| (*a, arc_label(a, nodes.get(a.to))))
            .collect(),
        live,
    };
    let row = row(nodes
        .iter()
        .enumerate()
        .map(|(i, n)| node(n, sel == Some(i), pick(i))))
    .spacing(NODE_GAP);
    stack![
        canvas(wires).width(w).height(h),
        container(row).width(w).height(h)
    ]
    .into()
}

/// `on_fail · 1 return`, `on_fail · 3 of 3 used` once the returns are spent; none
/// before the loop was taken.
fn arc_label(a: &Arc, to: Option<&NodeView>) -> String {
    match (a.returns, to.and_then(|n| n.attempt)) {
        (0, _) => String::new(),
        (r, Some((_, max))) if max > 0 && r >= max => format!("on_fail · {max} of {max} used"),
        (1, _) => "on_fail · 1 return".into(),
        (r, _) => format!("on_fail · {r} returns"),
    }
}

fn node<'a, M: Clone + 'a>(n: &NodeView, sel: bool, msg: M) -> Element<'a, M> {
    let pending = n.look == Look::Pending;
    let name: Element<'a, M> = match n.look {
        Look::Pending => fit(n.id.clone(), T_BODY, FG_2, SANS),
        Look::Done => fit(n.id.clone(), T_BODY, FG_2, SANS_SEMI),
        Look::Current(_) => fit(n.id.clone(), T_BODY, FG, SANS_SEMI),
    };
    let mut head = row![glyph(&n.kind, pending), name]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .height(18);
    if let Some((a, max)) = n.attempt {
        let s = if max > 0 {
            format!("{a}/{max}")
        } else {
            a.to_string()
        };
        head = head.push(t(s, T_META, FG_2));
    }
    let status: Element<'a, M> = match n.look {
        Look::Pending => t(n.line2.clone(), T_META, FG_3).into(),
        Look::Done => row![
            state_mark(SessionState::Done),
            t(n.line2.clone(), T_META, FG_3)
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center)
        .into(),
        Look::Current(s) => row![
            state_mark(s),
            state_word(s),
            t(n.line2.clone(), T_META, FG_3)
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center)
        .into(),
    };
    let font = if n.kind == NodeKind::Run { MONO } else { SANS };
    let mut line3 = row![fit(n.line3.clone(), T_META, FG_3, font)]
        .spacing(SP_S)
        .align_y(Alignment::Center);
    if let Some(model) = &n.model {
        line3 = line3.push(t(format!("· {model}"), T_META, FG_2));
    }
    if n.stale {
        line3 = line3.push(t("stale", T_META, WAIT));
    } else if let Some((ok, count)) = n.verdict_label {
        let (lbl, col) = if ok {
            ("ok".to_string(), FG_2)
        } else {
            (format!("rej({count})"), ERR)
        };
        line3 = line3.push(t(lbl, T_META, col));
    }
    let body = column![
        head,
        container(status).height(16).align_y(Alignment::Center),
        container(line3).height(16).align_y(Alignment::Center),
    ]
    .spacing(SP1);

    let (bg, line) = match n.look {
        // needs me: the state hue reaches the frame, the only node border that takes a hue
        Look::Current(SessionState::Waiting) => (RAISED, WAIT),
        Look::Current(SessionState::Error) => (RAISED, ERR),
        Look::Current(_) => (RAISED, DECOR),
        _ => (CANVAS, LINE),
    };
    let mut face = stack![container(body).padding([SP2, SP3])];
    if n.look == Look::Current(SessionState::Running) {
        // the static running bar on the bottom edge (§9: no pulse)
        face = face.push(
            container(
                container(space::horizontal())
                    .width(Length::Fill)
                    .height(2)
                    .style(|_| surface(RUN, RUN, 1.0)),
            )
            .padding([0.0, SP3])
            .height(Length::Fill)
            .align_y(Alignment::End),
        );
    }
    button(face)
        .width(NODE_W)
        .height(NODE_H)
        .padding(0)
        .style(move |_, s| {
            let hover = matches!(s, button::Status::Hovered | button::Status::Pressed);
            let (bg, line) = if hover && bg == CANVAS {
                (RAISED, LINE_2)
            } else {
                (bg, line)
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: FG,
                // shortcut: iced has no box-shadow, so the picked ring replaces the frame
                border: Border {
                    color: if sel { FG } else { line },
                    width: 1.0,
                    radius: R_L.into(),
                },
                ..Default::default()
            }
        })
        .on_press(msg)
        .into()
}

/// The glyph slot: the agent glyph as `primitives::ag`, shell for a command, gate SVG for a gate;
/// a pending step's glyph steps back.
fn glyph<'a, M: 'a>(kind: &NodeKind, pending: bool) -> Element<'a, M> {
    match kind {
        NodeKind::Agent(a) => super::primitives::ag(a),
        NodeKind::Run => super::primitives::ag("shell"),
        NodeKind::Gate => container(super::primitives::icon(
            super::primitives::ICON_GATE,
            14.0,
            if pending { FG_3 } else { FG_2 },
        ))
        .center(18)
        .into(),
    }
}

/// Edges between the nodes and the loop-back arcs below them; neutral colours only.
struct Wires {
    reached: Vec<bool>,
    arcs: Vec<(Arc, String)>,
    live: bool,
}

impl<M> canvas::Program<M> for Wires {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        b: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        use canvas::{LineDash, Path, Stroke};
        let mut f = canvas::Frame::new(renderer, b.size());
        let stroke = |c| Stroke::default().with_color(c).with_width(1.5);
        let y = NODE_H / 2.0;
        for (i, &reached) in self.reached.iter().enumerate() {
            let (x1, x2) = (node_x(i) + NODE_W, node_x(i + 1) - 6.0);
            let c = if reached { DECOR } else { LINE_2 };
            let mut s = stroke(c);
            if !reached {
                s.line_dash = LineDash {
                    segments: &[4.0, 4.0],
                    offset: 0,
                };
            }
            f.stroke(&Path::line(Point::new(x1, y), Point::new(x2, y)), s);
            f.fill(
                &Path::new(|p| {
                    p.move_to(Point::new(x2, y - 4.0));
                    p.line_to(Point::new(x2 + 6.0, y));
                    p.line_to(Point::new(x2, y + 4.0));
                    p.close();
                }),
                c,
            );
        }
        // deeper for later arcs, the targets spread so that shared ones stay apart
        let n = self.arcs.len() as f32;
        for (k, (a, label)) in self.arcs.iter().enumerate() {
            let spread = (k as f32 - (n - 1.0) / 2.0) * 16.0;
            let xa = node_x(a.from) + NODE_W / 2.0;
            let xb = node_x(a.to) + NODE_W / 2.0 + spread;
            let (y0, y1) = (NODE_H + 2.0, NODE_H + 20.0 + k as f32 * 14.0);
            let c = if self.live { FG_3 } else { LINE_2 };
            let path = Path::new(|p| {
                p.move_to(Point::new(xa, y0));
                p.line_to(Point::new(xa, y1 - 8.0));
                p.quadratic_curve_to(Point::new(xa, y1), Point::new(xa - 8.0, y1));
                p.line_to(Point::new(xb + 8.0, y1));
                p.quadratic_curve_to(Point::new(xb, y1), Point::new(xb, y1 - 8.0));
                p.line_to(Point::new(xb, y0 + 6.0));
            });
            f.stroke(&path, stroke(c));
            f.fill(
                &Path::new(|p| {
                    p.move_to(Point::new(xb - 4.0, y0 + 6.0));
                    p.line_to(Point::new(xb, y0));
                    p.line_to(Point::new(xb + 4.0, y0 + 6.0));
                    p.close();
                }),
                c,
            );
            if !label.is_empty() {
                f.fill_text(canvas::Text {
                    content: label.clone(),
                    position: Point::new((xa + xb) / 2.0, y1 + 4.0),
                    color: if self.live { FG_2 } else { FG_3 },
                    size: T_META.into(),
                    font: SANS,
                    align_x: iced::advanced::text::Alignment::Center,
                    ..Default::default()
                });
            }
        }
        vec![f.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(attempt: Option<(u32, u32)>) -> NodeView {
        NodeView {
            id: "code".into(),
            kind: NodeKind::Run,
            line2: String::new(),
            line3: String::new(),
            attempt,
            look: Look::Done,
            parallel: None,
            model: None,
            verdict_label: None,
            stale: false,
            sandbox: None,
        }
    }

    #[test]
    fn arc_labels() {
        let a = |returns| Arc {
            from: 4,
            to: 2,
            returns,
        };
        assert_eq!(arc_label(&a(0), None), "");
        assert_eq!(
            arc_label(&a(1), Some(&n(Some((2, 3))))),
            "on_fail · 1 return"
        );
        assert_eq!(
            arc_label(&a(2), Some(&n(Some((3, 3))))),
            "on_fail · 2 returns"
        );
        assert_eq!(
            arc_label(&a(3), Some(&n(Some((3, 3))))),
            "on_fail · 3 of 3 used"
        );
    }
}
