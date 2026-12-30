//! Custom widgets iced lacks and `components` does not need: `popover`, `clip`, `tab_box`, and `split_bar`.

use iced::advanced::widget::{tree, Operation, Widget};
use iced::advanced::{layout, overlay, renderer, Clipboard, Layout, Renderer as _, Shell};
use iced::{mouse, Alignment, Color, Element, Event, Length, Point, Rectangle, Size, Vector};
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

/// Layer-clipping container that restricts both drawing (via `renderer.with_layer`) and
/// pointer hit-testing to its visible bounds while letting overlays (e.g. context menus)
/// escape unclipped.
///
/// With `.offset_x(ox)`, content is laid out with horizontal compression (matching `Scrollable`)
/// so `Length::Fill` width children resolve to their intrinsic width rather than `f32::INFINITY`,
/// and shifted left by `ox`. Non-finite or negative `offset_x` clamps to `0.0`.
pub(crate) fn clip<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Clip<'a, M> {
    Clip {
        content: content.into(),
        width: None,
        height: None,
        offset_x: None,
    }
}

pub(crate) struct Clip<'a, M> {
    content: Element<'a, M>,
    width: Option<Length>,
    height: Option<Length>,
    offset_x: Option<f32>,
}

impl<'a, M> Clip<'a, M> {
    pub(crate) fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = Some(width.into());
        self
    }

    pub(crate) fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = Some(height.into());
        self
    }

    pub(crate) fn offset_x(mut self, offset_x: f32) -> Self {
        self.offset_x = Some(if offset_x.is_finite() {
            offset_x.max(0.0)
        } else {
            0.0
        });
        self
    }
}

impl<'a, M: 'a> From<Clip<'a, M>> for Element<'a, M> {
    fn from(clip: Clip<'a, M>) -> Self {
        Element::new(clip)
    }
}

impl<M> Widget<M, iced::Theme, iced::Renderer> for Clip<'_, M> {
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
        let inner = self.content.as_widget().size();
        let default_w = if self.offset_x.is_some() {
            Length::Fill
        } else {
            inner.width
        };
        let default_h = if self.offset_x.is_some() {
            Length::Fill
        } else {
            inner.height
        };
        Size::new(
            self.width.unwrap_or(default_w),
            self.height.unwrap_or(default_h),
        )
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = self.size();
        let limits = limits.width(size.width).height(size.height);
        let node = match self.offset_x {
            Some(ox) => {
                let child_limits = layout::Limits::with_compression(
                    Size::ZERO,
                    Size::new(f32::INFINITY, limits.max().height),
                    Size::new(true, limits.compression().height),
                );
                self.content
                    .as_widget_mut()
                    .layout(tree, renderer, &child_limits)
                    .move_to(Point::new(-ox, 0.0))
            }
            None => self
                .content
                .as_widget_mut()
                .layout(tree, renderer, &limits.loose()),
        };
        let resolved = limits.resolve(size.width, size.height, node.size());
        layout::Node::with_children(resolved, vec![node])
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

/// Tab container that paints its background and a 2px top accent bar in the current renderer
/// layer without creating an extra `Stack` layer per tab.
///
/// Because `top_line` shares the renderer layer with `content`, iced paints it above child
/// background quads but below child text and SVGs; callers must keep the top 2px clear of glyphs.
pub(crate) fn tab_box<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    bg: Color,
    top_line: Color,
) -> Element<'a, M> {
    Element::new(TabBox {
        content: content.into(),
        bg,
        top_line,
    })
}

struct TabBox<'a, M> {
    content: Element<'a, M>,
    bg: Color,
    top_line: Color,
}

impl<M> Widget<M, iced::Theme, iced::Renderer> for TabBox<'_, M> {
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
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content.as_widget_mut().layout(tree, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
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
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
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
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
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
        let bounds = layout.bounds();
        if bounds.intersection(viewport).is_none() {
            return;
        }
        renderer.fill_quad(
            renderer::Quad {
                bounds,
                ..renderer::Quad::default()
            },
            self.bg,
        );
        self.content
            .as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
        if self.top_line != self.bg {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        height: 2.0_f32.min(bounds.height),
                        ..bounds
                    },
                    ..renderer::Quad::default()
                },
                self.top_line,
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, iced::Theme, iced::Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

/// Two-slot responsive bar that keeps `left` and `right` on a single flush-right row when
/// both fit inside the available width, and wraps `right` onto a second row before it can
/// overflow the container.
pub fn split_bar<'a, M: 'a>(
    left: impl Into<Element<'a, M>>,
    right: impl Into<Element<'a, M>>,
) -> SplitBar<'a, M> {
    SplitBar {
        left: left.into(),
        right: right.into(),
        spacing: 0.0,
        vertical_spacing: 0.0,
        align_y: Alignment::Center,
    }
}

/// Builder for [`split_bar`].
pub struct SplitBar<'a, M> {
    left: Element<'a, M>,
    right: Element<'a, M>,
    spacing: f32,
    vertical_spacing: f32,
    align_y: Alignment,
}

impl<'a, M> SplitBar<'a, M> {
    /// Minimum horizontal gap between `left` and `right` when both sit on one row.
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.spacing = if spacing.is_finite() {
            spacing.max(0.0)
        } else {
            0.0
        };
        self
    }

    /// Vertical gap between `left` and `right` when `right` wraps onto a second row.
    pub fn vertical_spacing(mut self, spacing: f32) -> Self {
        self.vertical_spacing = if spacing.is_finite() {
            spacing.max(0.0)
        } else {
            0.0
        };
        self
    }

    /// Vertical alignment of `left` and `right` when both sit on one row.
    pub fn align_y(mut self, align_y: Alignment) -> Self {
        self.align_y = align_y;
        self
    }
}

impl<'a, M: 'a> From<SplitBar<'a, M>> for Element<'a, M> {
    fn from(bar: SplitBar<'a, M>) -> Self {
        Element::new(bar)
    }
}

impl<M> Widget<M, iced::Theme, iced::Renderer> for SplitBar<'_, M> {
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.left), Tree::new(&self.right)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&[self.left.as_widget(), self.right.as_widget()]);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let max_w = limits.max().width;
        let child_limits = layout::Limits::new(Size::ZERO, Size::new(max_w, limits.max().height));
        let mut left_node =
            self.left
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, &child_limits);
        let mut right_node =
            self.right
                .as_widget_mut()
                .layout(&mut tree.children[1], renderer, &child_limits);
        let left_size = left_node.size();
        let right_size = right_node.size();

        if max_w.is_finite() && left_size.width + self.spacing + right_size.width <= max_w {
            let row_h = left_size.height.max(right_size.height);
            let offset_y = |h: f32| match self.align_y {
                Alignment::Start => 0.0,
                Alignment::Center => (row_h - h) * 0.5,
                Alignment::End => row_h - h,
            };
            left_node.move_to_mut(Point::new(0.0, offset_y(left_size.height)));
            let rx = (max_w - right_size.width).max(left_size.width + self.spacing);
            right_node.move_to_mut(Point::new(rx, offset_y(right_size.height)));
            layout::Node::with_children(
                limits.resolve(Length::Fill, Length::Shrink, Size::new(max_w, row_h)),
                vec![left_node, right_node],
            )
        } else {
            left_node.move_to_mut(Point::new(0.0, 0.0));
            right_node.move_to_mut(Point::new(0.0, left_size.height + self.vertical_spacing));
            let content = Size::new(
                left_size.width.max(right_size.width),
                left_size.height + self.vertical_spacing + right_size.height,
            );
            layout::Node::with_children(
                limits.resolve(Length::Fill, Length::Shrink, content),
                vec![left_node, right_node],
            )
        }
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        let mut children = layout.children();
        if let Some(left_layout) = children.next() {
            self.left.as_widget_mut().operate(
                &mut tree.children[0],
                left_layout,
                renderer,
                operation,
            );
        }
        if let Some(right_layout) = children.next() {
            self.right.as_widget_mut().operate(
                &mut tree.children[1],
                right_layout,
                renderer,
                operation,
            );
        }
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
        let mut children = layout.children();
        if let Some(left_layout) = children.next() {
            self.left.as_widget_mut().update(
                &mut tree.children[0],
                event,
                left_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
        if let Some(right_layout) = children.next() {
            self.right.as_widget_mut().update(
                &mut tree.children[1],
                event,
                right_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let mut children = layout.children();
        let left = children
            .next()
            .map(|l| {
                self.left.as_widget().mouse_interaction(
                    &tree.children[0],
                    l,
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .unwrap_or_default();
        if left != mouse::Interaction::None {
            return left;
        }
        children
            .next()
            .map(|r| {
                self.right.as_widget().mouse_interaction(
                    &tree.children[1],
                    r,
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .unwrap_or_default()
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
        if layout.bounds().intersection(viewport).is_none() {
            return;
        }
        let mut children = layout.children();
        if let Some(left_layout) = children.next() {
            self.left.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                left_layout,
                cursor,
                viewport,
            );
        }
        if let Some(right_layout) = children.next() {
            self.right.as_widget().draw(
                &tree.children[1],
                renderer,
                theme,
                style,
                right_layout,
                cursor,
                viewport,
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, iced::Theme, iced::Renderer>> {
        let mut children = layout.children();
        let (first, rest) = tree.children.split_at_mut(1);
        let left = children.next().and_then(|l| {
            self.left
                .as_widget_mut()
                .overlay(&mut first[0], l, renderer, viewport, translation)
        });
        let right = children.next().and_then(|r| {
            self.right
                .as_widget_mut()
                .overlay(&mut rest[0], r, renderer, viewport, translation)
        });
        let all: Vec<_> = left.into_iter().chain(right).collect();
        (!all.is_empty()).then(|| overlay::Group::with_children(all).overlay())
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
    fn clip_sanitizes_offset_and_compresses_fill_children() {
        for offset in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0] {
            let inner = mouse_area(
                container(row![space::horizontal().width(80), text("inside")])
                    .width(Length::Fill)
                    .height(34),
            )
            .on_press(42u32);
            let el: Element<'_, u32> = clip(inner).offset_x(offset).into();
            let mut sim = iced_test::Simulator::with_size(Settings::default(), (300.0, 34.0), el);
            // `operate` traverses through `Clip` to reach the inner text.
            sim.find("inside").expect("text reachable through clip");
            // Rendering must succeed with finite layout and sanitized offset.
            let _ = sim.snapshot(&iced::Theme::Dark).expect("snapshot renders");
            sim.point_at(Point::new(10.0, 17.0));
            let _ = sim.simulate(iced_test::simulator::click());
            let msgs: Vec<u32> = sim.into_messages().collect();
            assert_eq!(msgs, vec![42], "offset={offset:?} should clamp to 0.0");
        }
    }

    #[test]
    fn clip_without_offset_clips_to_explicit_bounds() {
        // Use `pin` so the inner widget's layout bounds truly overflow the 80px clip width.
        let inner = iced::widget::pin(
            mouse_area(container(text("clipped")).width(180).height(34)).on_press(9u32),
        )
        .x(0);
        let el: Element<'_, u32> = clip(inner).width(80).height(34).into();
        let mut sim = iced_test::Simulator::with_size(Settings::default(), (200.0, 34.0), el);
        let _ = sim.snapshot(&iced::Theme::Dark).expect("snapshot renders");
        sim.point_at(Point::new(120.0, 17.0));
        let _ = sim.simulate(iced_test::simulator::click());
        sim.point_at(Point::new(40.0, 17.0));
        let _ = sim.simulate(iced_test::simulator::click());
        let msgs: Vec<u32> = sim.into_messages().collect();
        assert_eq!(msgs, vec![9]);
    }

    #[test]
    fn clip_masks_cursor_against_ancestor_viewport() {
        let interaction = Rc::new(Cell::new(mouse::Interaction::Idle));
        let build =
            |vp: Rectangle, interaction: Rc<Cell<mouse::Interaction>>| -> Element<'_, u32> {
                let inner = clip(
                    mouse_area(container(space::horizontal()).width(200).height(34))
                        .interaction(mouse::Interaction::Pointer)
                        .on_press(1),
                )
                .offset_x(0.0)
                .into();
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
        // Inside Clip bounds, outside ancestor viewport: masked.
        sim.point_at(Point::new(25.0, 17.0));
        let _ = sim.simulate(iced_test::simulator::click());
        assert_eq!(interaction.get(), mouse::Interaction::None);
        // Inside both Clip bounds and ancestor viewport: interactive.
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
    fn clip_press_inside_release_outside_resets_button_state() {
        let el: Element<'_, u32> = row![
            container(
                clip(
                    button(space::horizontal().width(80).height(34))
                        .padding(0)
                        .on_press(7),
                )
                .offset_x(0.0),
            )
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

        // Move outside `clip` into the margin and release: button clears `is_pressed`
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

    #[test]
    fn tab_box_forwards_events_and_renders_top_bar() {
        let el =
            tab_box(
                mouse_area(container(text("tab")).width(120).height(34).style(|_| {
                    container::Style {
                        background: Some(crate::theme::CANVAS.into()),
                        ..Default::default()
                    }
                }))
                .on_press(3u32),
                crate::theme::CANVAS,
                crate::theme::FG,
            );
        let mut sim = iced_test::Simulator::with_size(Settings::default(), (120.0, 34.0), el);
        sim.find("tab").expect("inner text reachable");
        let shot = sim.snapshot(&iced::Theme::Dark).expect("snapshot renders");
        let tmp_dir =
            std::env::temp_dir().join(format!("protoagent-tab-box-{}-top-bar", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
        shot.matches_image(tmp_dir.join("box"))
            .expect("write render");
        let out_png = std::fs::read_dir(&tmp_dir)
            .expect("read temp dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|ext| ext == "png"))
            .expect("png exists");
        let file = std::fs::File::open(&out_png).expect("open png");
        let decoder = png::Decoder::new(std::io::BufReader::new(file));
        let mut reader = decoder.read_info().expect("parse png");
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).expect("decode frame");
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let to_u8 = |c: f32| (c * 255.0).round() as u8;
        let top_px = &buf[0..4];
        assert_eq!(
            top_px,
            &[
                to_u8(crate::theme::FG.r),
                to_u8(crate::theme::FG.g),
                to_u8(crate::theme::FG.b),
                255
            ],
            "top accent bar must render above opaque content"
        );
        let bot_off = (info.height as usize - 1) * info.line_size;
        let bot_px = &buf[bot_off..bot_off + 4];
        assert_eq!(
            bot_px,
            &[
                to_u8(crate::theme::CANVAS.r),
                to_u8(crate::theme::CANVAS.g),
                to_u8(crate::theme::CANVAS.b),
                255
            ],
            "body must keep background colour"
        );
        sim.point_at(Point::new(60.0, 17.0));
        let _ = sim.simulate(iced_test::simulator::click());
        let msgs: Vec<u32> = sim.into_messages().collect();
        assert_eq!(msgs, vec![3]);
    }

    #[test]
    fn split_bar_single_row_when_it_fits() {
        let el: Element<'_, u32> = split_bar(
            mouse_area(container(space::horizontal()).width(120).height(20)).on_press(1),
            mouse_area(container(space::horizontal()).width(80).height(30)).on_press(2),
        )
        .spacing(10.0)
        .vertical_spacing(8.0)
        .align_y(Alignment::Center)
        .into();
        let mut sim = iced_test::Simulator::with_size(Settings::default(), (300.0, 100.0), el);
        sim.point_at(Point::new(60.0, 15.0));
        let _ = sim.simulate(iced_test::simulator::click());
        sim.point_at(Point::new(260.0, 15.0));
        let _ = sim.simulate(iced_test::simulator::click());
        let msgs: Vec<u32> = sim.into_messages().collect();
        assert_eq!(msgs, vec![1, 2]);
    }

    #[test]
    fn split_bar_wraps_when_it_overflows() {
        let el: Element<'_, u32> = split_bar(
            mouse_area(container(space::horizontal()).width(180).height(20)).on_press(1),
            mouse_area(container(space::horizontal()).width(120).height(30)).on_press(2),
        )
        .spacing(12.0)
        .vertical_spacing(8.0)
        .align_y(Alignment::Center)
        .into();
        let mut sim = iced_test::Simulator::with_size(Settings::default(), (250.0, 100.0), el);
        sim.point_at(Point::new(90.0, 10.0));
        let _ = sim.simulate(iced_test::simulator::click());
        sim.point_at(Point::new(200.0, 10.0));
        let _ = sim.simulate(iced_test::simulator::click());
        sim.point_at(Point::new(60.0, 40.0));
        let _ = sim.simulate(iced_test::simulator::click());
        let msgs: Vec<u32> = sim.into_messages().collect();
        assert_eq!(msgs, vec![1, 2]);
    }
}
