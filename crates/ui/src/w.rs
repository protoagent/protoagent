//! Custom widgets iced lacks and `components` does not need: `popover` and `clip_x`.

use iced::advanced::widget::{tree, Operation, Widget};
use iced::advanced::{layout, overlay, renderer, Clipboard, Layout, Renderer as _, Shell};
use iced::{mouse, Element, Event, Length, Point, Rectangle, Size, Vector};
use tree::Tree;

/// Anchor with an optional popup drawn over everything, below the anchor with right
/// edges aligned (above it when there is no room below). A click outside the popup,
/// a click inside it (after its buttons handled it) and Escape send `dismiss`.
/// iced has no context menu; this is the row `⋯` menu.
pub fn popover<'a, M: Clone + 'a>(
    anchor: impl Into<Element<'a, M>>,
    popup: Option<Element<'a, M>>,
    dismiss: M,
) -> Element<'a, M> {
    Element::new(Popover {
        anchor: anchor.into(),
        popup,
        dismiss,
    })
}

struct Popover<'a, M> {
    anchor: Element<'a, M>,
    popup: Option<Element<'a, M>>,
    dismiss: M,
}

impl<M: Clone> Widget<M, iced::Theme, iced::Renderer> for Popover<'_, M> {
    fn children(&self) -> Vec<Tree> {
        std::iter::once(&self.anchor)
            .chain(&self.popup)
            .map(Tree::new)
            .collect()
    }
    fn diff(&self, tree: &mut Tree) {
        let mut v = vec![self.anchor.as_widget()];
        v.extend(self.popup.as_ref().map(|p| p.as_widget()));
        tree.diff_children(&v);
    }
    fn size(&self) -> Size<Length> {
        self.anchor.as_widget().size()
    }
    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.anchor
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        self.anchor.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        )
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.anchor.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }
    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.anchor.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        )
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.anchor
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation)
    }
    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, iced::Theme, iced::Renderer>> {
        let (first, rest) = tree.children.split_at_mut(1);
        let anchor = self.anchor.as_widget_mut().overlay(
            &mut first[0],
            layout,
            renderer,
            viewport,
            translation,
        );
        let popup = self.popup.as_mut().zip(rest.first_mut()).map(|(el, tree)| {
            overlay::Element::new(Box::new(Popup {
                el,
                tree,
                anchor: layout.bounds() + translation,
                dismiss: self.dismiss.clone(),
            }))
        });
        let all: Vec<_> = anchor.into_iter().chain(popup).collect();
        (!all.is_empty()).then(|| overlay::Group::with_children(all).overlay())
    }
}

struct Popup<'a, 'b, M> {
    el: &'b mut Element<'a, M>,
    tree: &'b mut Tree,
    anchor: Rectangle,
    dismiss: M,
}

impl<M: Clone> overlay::Overlay<M, iced::Theme, iced::Renderer> for Popup<'_, '_, M> {
    fn layout(&mut self, renderer: &iced::Renderer, bounds: Size) -> layout::Node {
        let node = self.el.as_widget_mut().layout(
            self.tree,
            renderer,
            &layout::Limits::new(Size::ZERO, bounds),
        );
        let s = node.size();
        let x = (self.anchor.x + self.anchor.width - s.width).max(0.0);
        let below = self.anchor.y + self.anchor.height + 4.0;
        let y = if below + s.height <= bounds.height {
            below
        } else {
            (self.anchor.y - s.height - 4.0).max(0.0)
        };
        node.move_to(iced::Point::new(x, y))
    }
    fn draw(
        &self,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
    ) {
        self.el.as_widget().draw(
            self.tree,
            renderer,
            theme,
            style,
            layout,
            cursor,
            &layout.bounds(),
        )
    }
    fn update(
        &mut self,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
    ) {
        use iced::keyboard::{key::Named, Event as K, Key};
        let inside = cursor.is_over(layout.bounds());
        let close = match event {
            Event::Mouse(mouse::Event::ButtonPressed(_)) => !inside,
            Event::Keyboard(K::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            }) => true,
            _ => false,
        };
        if close {
            shell.publish(self.dismiss.clone());
            shell.capture_event();
            return;
        }
        self.el.as_widget_mut().update(
            self.tree,
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            &layout.bounds(),
        );
        // a menu item fired (buttons publish on release): close the menu after it
        if inside && matches!(event, Event::Mouse(mouse::Event::ButtonReleased(_))) {
            shell.publish(self.dismiss.clone());
        }
    }
    fn mouse_interaction(
        &self,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.el
            .as_widget()
            .mouse_interaction(self.tree, layout, cursor, &layout.bounds(), renderer)
    }
}

/// Horizontal viewport shifted left by `offset_x` that clips its child's rendering layer
/// and pointer hit-testing to its own bounds, while letting overlays (e.g. context menus)
/// escape unclipped.
///
/// Compresses the child along the horizontal axis (matching `Scrollable`) so `Length::Fill`
/// width children resolve to their intrinsic width rather than `f32::INFINITY`. Expects finite,
/// non-shrinking parent limits. Non-finite or negative `offset_x` clamps to `0.0`.
pub(crate) fn clip_x<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    offset_x: f32,
) -> Element<'a, M> {
    let offset_x = if offset_x.is_finite() {
        offset_x.max(0.0)
    } else {
        0.0
    };
    Element::new(ClipX {
        content: content.into(),
        offset_x,
    })
}

struct ClipX<'a, M> {
    content: Element<'a, M>,
    offset_x: f32,
}

impl<M> Widget<M, iced::Theme, iced::Renderer> for ClipX<'_, M> {
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let limits = limits.width(Length::Fill).height(Length::Fill);
        let child_limits = layout::Limits::with_compression(
            Size::ZERO,
            Size::new(f32::INFINITY, limits.max().height),
            Size::new(true, limits.compression().height),
        );
        let node = self
            .content
            .as_widget_mut()
            .layout(tree, renderer, &child_limits)
            .move_to(Point::new(-self.offset_x, 0.0));
        let size = limits.resolve(Length::Fill, Length::Fill, node.size());
        layout::Node::with_children(size, vec![node])
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.container(None, layout.bounds());
        operation.traverse(&mut |operation| {
            if let Some(child_layout) = layout.children().next() {
                self.content
                    .as_widget_mut()
                    .operate(tree, child_layout, renderer, operation);
            }
        });
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(child_layout) = layout.children().next() else {
            return;
        };
        let clipped = bounds.intersection(viewport);
        // Levitate (rather than Unavailable) so pressed children still see ButtonReleased
        // outside the viewport and reset their pressed state.
        let child_cursor = if clipped.is_some_and(|v| cursor.is_over(v)) {
            cursor
        } else {
            cursor.levitate()
        };
        let child_viewport = clipped.unwrap_or_default();
        self.content.as_widget_mut().update(
            tree,
            event,
            child_layout,
            child_cursor,
            renderer,
            clipboard,
            shell,
            &child_viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let Some(clipped) = layout.bounds().intersection(viewport) else {
            return mouse::Interaction::None;
        };
        if !cursor.is_over(clipped) {
            return mouse::Interaction::None;
        }
        let Some(child_layout) = layout.children().next() else {
            return mouse::Interaction::None;
        };
        self.content
            .as_widget()
            .mouse_interaction(tree, child_layout, cursor, &clipped, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let Some(clipped_viewport) = layout.bounds().intersection(viewport) else {
            return;
        };
        let Some(child_layout) = layout.children().next() else {
            return;
        };
        let child_cursor = if cursor.is_over(clipped_viewport) {
            cursor
        } else {
            mouse::Cursor::Unavailable
        };
        renderer.with_layer(clipped_viewport, |renderer| {
            self.content.as_widget().draw(
                tree,
                renderer,
                theme,
                style,
                child_layout,
                child_cursor,
                &clipped_viewport,
            );
        });
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, iced::Theme, iced::Renderer>> {
        let child_layout = layout.children().next()?;
        self.content
            .as_widget_mut()
            .overlay(tree, child_layout, renderer, viewport, translation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::{button, container, mouse_area, row, space, text};
    use iced::{Point, Settings};
    use std::cell::Cell;
    use std::rc::Rc;

    struct NarrowViewport<'a, M> {
        inner: Element<'a, M>,
        viewport: Rectangle,
        last_interaction: Rc<Cell<mouse::Interaction>>,
    }

    impl<M> Widget<M, iced::Theme, iced::Renderer> for NarrowViewport<'_, M> {
        fn children(&self) -> Vec<Tree> {
            vec![Tree::new(&self.inner)]
        }

        fn diff(&self, tree: &mut Tree) {
            tree.diff_children(std::slice::from_ref(&self.inner));
        }

        fn size(&self) -> Size<Length> {
            self.inner.as_widget().size()
        }

        fn layout(
            &mut self,
            tree: &mut Tree,
            renderer: &iced::Renderer,
            limits: &layout::Limits,
        ) -> layout::Node {
            let node = self
                .inner
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, limits);
            let size = node.size();
            layout::Node::with_children(size, vec![node])
        }

        fn update(
            &mut self,
            tree: &mut Tree,
            event: &Event,
            layout: Layout<'_>,
            cursor: mouse::Cursor,
            renderer: &iced::Renderer,
            clipboard: &mut dyn Clipboard,
            shell: &mut Shell<'_, M>,
            _viewport: &Rectangle,
        ) {
            let child_layout = layout.children().next().expect("child layout");
            self.last_interaction
                .set(self.inner.as_widget().mouse_interaction(
                    &tree.children[0],
                    child_layout,
                    cursor,
                    &self.viewport,
                    renderer,
                ));
            self.inner.as_widget_mut().update(
                &mut tree.children[0],
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                &self.viewport,
            );
        }

        fn mouse_interaction(
            &self,
            tree: &Tree,
            layout: Layout<'_>,
            cursor: mouse::Cursor,
            _viewport: &Rectangle,
            renderer: &iced::Renderer,
        ) -> mouse::Interaction {
            let child_layout = layout.children().next().expect("child layout");
            self.inner.as_widget().mouse_interaction(
                &tree.children[0],
                child_layout,
                cursor,
                &self.viewport,
                renderer,
            )
        }

        fn draw(
            &self,
            tree: &Tree,
            renderer: &mut iced::Renderer,
            theme: &iced::Theme,
            style: &renderer::Style,
            layout: Layout<'_>,
            cursor: mouse::Cursor,
            _viewport: &Rectangle,
        ) {
            let child_layout = layout.children().next().expect("child layout");
            self.inner.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                child_layout,
                cursor,
                &self.viewport,
            );
        }
    }

    #[test]
    fn clip_x_sanitizes_offset_and_compresses_fill_children() {
        for offset in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0] {
            let inner = mouse_area(
                container(row![space::horizontal().width(80), text("inside")])
                    .width(Length::Fill)
                    .height(34),
            )
            .on_press(42u32);
            let el = clip_x(inner, offset);
            let mut sim = iced_test::Simulator::with_size(Settings::default(), (300.0, 34.0), el);
            // `operate` traverses through `ClipX` to reach the inner text.
            sim.find("inside").expect("text reachable through clip_x");
            // Rendering must succeed with finite layout and sanitized offset.
            let _ = sim.snapshot(&iced::Theme::Dark).expect("snapshot renders");
            sim.point_at(Point::new(10.0, 17.0));
            let _ = sim.simulate(iced_test::simulator::click());
            let msgs: Vec<u32> = sim.into_messages().collect();
            assert_eq!(msgs, vec![42], "offset={offset:?} should clamp to 0.0");
        }
    }

    #[test]
    fn clip_x_masks_cursor_against_ancestor_viewport() {
        let interaction = Rc::new(Cell::new(mouse::Interaction::Idle));
        let build =
            |vp: Rectangle, interaction: Rc<Cell<mouse::Interaction>>| -> Element<'_, u32> {
                let inner = clip_x(
                    mouse_area(container(space::horizontal()).width(200).height(34))
                        .interaction(mouse::Interaction::Pointer)
                        .on_press(1),
                    0.0,
                );
                Element::new(NarrowViewport {
                    inner,
                    viewport: vp,
                    last_interaction: interaction,
                })
            };

        // Ancestor clips bounds (0..200) to (50..150).
        let vp = Rectangle::new(Point::new(50.0, 0.0), Size::new(100.0, 34.0));
        let mut sim = iced_test::Simulator::with_size(
            Settings::default(),
            (200.0, 34.0),
            build(vp, Rc::clone(&interaction)),
        );
        // Inside ClipX bounds, outside ancestor viewport: masked.
        sim.point_at(Point::new(25.0, 17.0));
        let _ = sim.simulate(iced_test::simulator::click());
        assert_eq!(interaction.get(), mouse::Interaction::None);
        // Inside both ClipX bounds and ancestor viewport: interactive.
        sim.point_at(Point::new(100.0, 17.0));
        let _ = sim.simulate(iced_test::simulator::click());
        assert_eq!(interaction.get(), mouse::Interaction::Pointer);
        let msgs: Vec<u32> = sim.into_messages().collect();
        assert_eq!(msgs, vec![1]);

        // Disjoint ancestor viewport masks everything cleanly.
        let disjoint = Rectangle::new(Point::new(500.0, 0.0), Size::new(100.0, 34.0));
        let mut sim = iced_test::Simulator::with_size(
            Settings::default(),
            (200.0, 34.0),
            build(disjoint, Rc::clone(&interaction)),
        );
        sim.point_at(Point::new(100.0, 17.0));
        let _ = sim.simulate(iced_test::simulator::click());
        assert_eq!(interaction.get(), mouse::Interaction::None);
        assert_eq!(sim.into_messages().count(), 0);
    }

    #[test]
    fn clip_x_press_inside_release_outside_resets_button_state() {
        let el: Element<'_, u32> = row![
            container(clip_x(
                button(space::horizontal().width(80).height(34))
                    .padding(0)
                    .on_press(7),
                0.0,
            ))
            .width(100)
            .height(34),
            container(space::horizontal()).width(100).height(34),
        ]
        .into();

        let mut sim = iced_test::Simulator::with_size(Settings::default(), (200.0, 34.0), el);
        sim.point_at(Point::new(40.0, 17.0));
        let press_status = sim.simulate([Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Left,
        ))]);
        assert_eq!(press_status, vec![iced::event::Status::Captured]);

        // Move outside `clip_x` into the margin and release: button clears `is_pressed`
        // (captures the release) without emitting `on_press`.
        let outside = Point::new(150.0, 17.0);
        sim.point_at(outside);
        let release_status = sim.simulate([
            Event::Mouse(mouse::Event::CursorMoved { position: outside }),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ]);
        assert_eq!(release_status[1], iced::event::Status::Captured);

        // Subsequent click inside still fires exactly once.
        sim.point_at(Point::new(40.0, 17.0));
        let _ = sim.simulate(iced_test::simulator::click());
        let msgs: Vec<u32> = sim.into_messages().collect();
        assert_eq!(msgs, vec![7]);
    }
}
