//! Popover: the one widget iced lacks and `components` does not need.

use iced::advanced::widget::{tree::Tree, Operation, Widget};
use iced::advanced::{layout, overlay, renderer, Clipboard, Layout, Shell};
use iced::{mouse, Element, Event, Length, Rectangle, Size, Vector};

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
