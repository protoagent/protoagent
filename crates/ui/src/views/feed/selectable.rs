//! Native mouse text selection for the headless `feed` view.
//!
//! Implements the Halloy pattern on `iced 0.14.0`:
//! - [`SelectionRange`]: content-space anchor/focus pair (inside `scrollable`).
//! - [`SelectableRich`]: custom rich-text widget backed by `iced::advanced::graphics::text::Paragraph`
//!   and `cosmic_text::Buffer` (`buffer.hit` + `layout_runs().highlight`).
//! - [`SelectionArea`]: coordinator wrapping `feed_col` inside `scrollable`, scoped by [`SessionKey`].
//! - [`CollectSelection`]: `widget::Operation` that gathers selected text across blocks in reading order.

#![allow(dead_code)]

use crate::SessionKey;
use iced::advanced::graphics::text::{cosmic_text, Paragraph as GraphicsParagraph};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Renderer as _};
use iced::advanced::text::{self, Paragraph as _, Renderer as _, Span};
use iced::advanced::widget::operation::{Operation, Outcome};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::keyboard::{self, key};
use iced::mouse;
use iced::widget::text::{Alignment, LineHeight, Shaping, Wrapping};
use iced::{
    alignment, Background, Color, Element, Event, Font, Length, Pixels, Point, Rectangle, Size,
    Theme, Vector,
};
use std::any::Any;
use std::ops::Range;
use std::time::{Duration, Instant};

/// Minimum pointer travel (in logical px) before a press becomes a drag selection.
const DRAG_THRESHOLD: f32 = 4.0;

/// Distance from the top/bottom edge of the scrollable viewport that triggers drag auto-scroll.
const AUTO_SCROLL_EDGE: f32 = 36.0;

/// Maximum per-frame auto-scroll step in logical px.
const AUTO_SCROLL_MAX_STEP: f32 = 36.0;

/// Computes the vertical content-space scroll delta (`< 0` = scroll up, `> 0` = scroll down)
/// when `cursor_y` is near or outside the top/bottom edge of `viewport`.
pub(crate) fn auto_scroll_delta(cursor_y: f32, viewport: Rectangle) -> f32 {
    let top_zone = viewport.y + AUTO_SCROLL_EDGE;
    let bottom_zone = viewport.y + viewport.height - AUTO_SCROLL_EDGE;
    if cursor_y < top_zone {
        -((top_zone - cursor_y) * 0.25).clamp(4.0, AUTO_SCROLL_MAX_STEP)
    } else if cursor_y > bottom_zone {
        ((cursor_y - bottom_zone) * 0.25).clamp(4.0, AUTO_SCROLL_MAX_STEP)
    } else {
        0.0
    }
}

/// Maximum interval between clicks to count as a double- or triple-click.
const MULTI_CLICK_WINDOW: Duration = Duration::from_millis(450);

use crate::theme::{MD_LINK_UNDERLINE, SELECTION_BG};

/// Active selection range in content coordinates (inside `scrollable`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionRange {
    pub anchor: Point,
    pub focus: Point,
}

impl SelectionRange {
    /// Normalizes `(anchor, focus)` into reading order `(top-left, bottom-right)` by `Y`, then `X`.
    pub fn ordered(self) -> (Point, Point) {
        let a = self.anchor;
        let b = self.focus;
        if a.y < b.y || (a.y == b.y && a.x <= b.x) {
            (a, b)
        } else {
            (b, a)
        }
    }

    /// Returns `true` when anchor and focus coincide.
    pub fn is_empty(self) -> bool {
        (self.anchor.x - self.focus.x).abs() < f32::EPSILON
            && (self.anchor.y - self.focus.y).abs() < f32::EPSILON
    }
}

/// Clamps `range` to valid UTF-8 character boundaries of `text` and returns the slice.
pub(crate) fn safe_slice(text: &str, range: Range<usize>) -> &str {
    let len = text.len();
    let mut start = range.start.min(len);
    let mut end = range.end.min(len);
    if start > end {
        std::mem::swap(&mut start, &mut end);
    }
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    while end < len && !text.is_char_boundary(end) {
        end += 1;
    }
    text.get(start..end).unwrap_or("")
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Returns the byte range of the word surrounding `byte_idx` (for double-click selection).
pub(crate) fn word_bounds(text: &str, byte_idx: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let mut idx = byte_idx.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    if idx == text.len() {
        if let Some((last_i, _)) = text.char_indices().next_back() {
            idx = last_i;
        }
    }
    let target_is_word = text[idx..].chars().next().is_some_and(is_word_char);
    let mut start = idx;
    for (i, ch) in text[..idx].char_indices().rev() {
        if is_word_char(ch) == target_is_word {
            start = i;
        } else {
            break;
        }
    }
    let mut end = idx;
    for (i, ch) in text[idx..].char_indices() {
        if is_word_char(ch) == target_is_word {
            end = idx + i + ch.len_utf8();
        } else {
            break;
        }
    }
    start..end
}

/// Returns the byte range of the line surrounding `byte_idx` (for triple-click selection).
pub(crate) fn line_bounds(text: &str, byte_idx: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let mut idx = byte_idx.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    let start = text[..idx].rfind('\n').map_or(0, |pos| pos + 1);
    let end = text[idx..].find('\n').map_or(text.len(), |off| idx + off);
    start..end
}

/// Extracts the selected UTF-8 substring from a `cosmic_text::Buffer` between two ordered cursors.
fn extract_buffer_selection(
    buffer: &cosmic_text::Buffer,
    start: cosmic_text::Cursor,
    end: cosmic_text::Cursor,
) -> String {
    let (start, end) = if (start.line, start.index) <= (end.line, end.index) {
        (start, end)
    } else {
        (end, start)
    };
    let mut out = String::new();
    for line_i in start.line..=end.line {
        let Some(line) = buffer.lines.get(line_i) else {
            break;
        };
        let line_text = line.text();
        let from = if line_i == start.line { start.index } else { 0 };
        let to = if line_i == end.line {
            end.index
        } else {
            line_text.len()
        };
        if line_i > start.line {
            out.push('\n');
        }
        out.push_str(safe_slice(line_text, from..to));
    }
    out
}

/// Computes the `(start, end)` `cosmic_text::Cursor` pair inside `buffer` for a content-space
/// `SelectionRange` and widget `bounds`, or `None` if the selection does not intersect `bounds`.
fn selection_cursors(
    buffer: &cosmic_text::Buffer,
    bounds: Rectangle,
    selection: SelectionRange,
) -> Option<(cosmic_text::Cursor, cosmic_text::Cursor)> {
    if selection.is_empty() || buffer.lines.is_empty() {
        return None;
    }
    let (top, bottom) = selection.ordered();
    if bottom.y < bounds.y || top.y > bounds.y + bounds.height {
        return None;
    }

    let first_cursor = cosmic_text::Cursor::new(0, 0);
    let last_line = buffer.lines.len().saturating_sub(1);
    let last_len = buffer.lines.get(last_line).map_or(0, |l| l.text().len());
    let last_cursor = cosmic_text::Cursor::new(last_line, last_len);

    let start = if top.y < bounds.y {
        first_cursor
    } else {
        let lx = (top.x - bounds.x).max(0.0);
        let ly = (top.y - bounds.y).clamp(0.0, bounds.height);
        buffer.hit(lx, ly).unwrap_or(first_cursor)
    };

    let end = if bottom.y > bounds.y + bounds.height {
        last_cursor
    } else {
        let lx = (bottom.x - bounds.x).max(0.0);
        let ly = (bottom.y - bounds.y).clamp(0.0, bounds.height);
        buffer.hit(lx, ly).unwrap_or(last_cursor)
    };

    if (start.line, start.index) == (end.line, end.index) {
        return None;
    }
    if (start.line, start.index) <= (end.line, end.index) {
        Some((start, end))
    } else {
        Some((end, start))
    }
}

/// Tree `Operation` that collects selected text from all [`SelectableRich`] widgets inside the
/// [`SelectionArea`] matching `session`.
pub(crate) struct CollectSelection {
    session: SessionKey,
    in_target_area: bool,
    fragments: Vec<String>,
}

impl CollectSelection {
    pub fn new(session: SessionKey) -> Self {
        Self {
            session,
            in_target_area: false,
            fragments: Vec::new(),
        }
    }

    pub fn session(&self) -> &SessionKey {
        &self.session
    }

    pub fn push(&mut self, fragment: String) {
        if !fragment.is_empty() {
            self.fragments.push(fragment);
        }
    }
}

impl Operation<Option<String>> for CollectSelection {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Option<String>>)) {
        operate(self);
    }

    fn custom(
        &mut self,
        _id: Option<&iced::advanced::widget::Id>,
        _bounds: Rectangle,
        state: &mut dyn Any,
    ) {
        if let Some(area_session) = state.downcast_ref::<SessionKey>() {
            self.in_target_area = *area_session == self.session;
            return;
        }
        if self.in_target_area {
            if let Some(chunk) = state.downcast_mut::<Option<String>>() {
                if let Some(text) = chunk.take() {
                    self.push(text);
                }
            }
        }
    }

    fn finish(&self) -> Outcome<Option<String>> {
        if self.fragments.is_empty() {
            Outcome::Some(None)
        } else {
            Outcome::Some(Some(self.fragments.join("\n")))
        }
    }
}

/// Selectable rich-text widget backed by `iced::advanced::graphics::text::Paragraph`.
pub(crate) struct SelectableRich<'a, Link, Message>
where
    Link: Clone + 'static,
{
    spans: Vec<Span<'a, Link, Font>>,
    selection: Option<SelectionRange>,
    size: Option<Pixels>,
    line_height: LineHeight,
    font: Option<Font>,
    color: Option<Color>,
    width: Length,
    height: Length,
    align_x: Alignment,
    align_y: alignment::Vertical,
    wrapping: Wrapping,
    on_link_click: Option<Box<dyn Fn(Link) -> Message + 'a>>,
}

/// Convenience constructor for [`SelectableRich`].
pub(crate) fn selectable_rich<'a, Link, Message>(
    spans: impl Into<Vec<Span<'a, Link, Font>>>,
) -> SelectableRich<'a, Link, Message>
where
    Link: Clone + 'static,
{
    SelectableRich {
        spans: spans.into(),
        selection: None,
        size: None,
        line_height: LineHeight::default(),
        font: None,
        color: None,
        width: Length::Shrink,
        height: Length::Shrink,
        align_x: Alignment::Default,
        align_y: alignment::Vertical::Top,
        wrapping: Wrapping::default(),
        on_link_click: None,
    }
}

impl<'a, Link, Message> SelectableRich<'a, Link, Message>
where
    Link: Clone + 'static,
{
    pub fn selection(mut self, selection: Option<SelectionRange>) -> Self {
        self.selection = selection;
        self
    }

    pub fn size(mut self, size: impl Into<Pixels>) -> Self {
        self.size = Some(size.into());
        self
    }

    pub fn line_height(mut self, line_height: impl Into<LineHeight>) -> Self {
        self.line_height = line_height.into();
        self
    }

    pub fn font(mut self, font: impl Into<Font>) -> Self {
        self.font = Some(font.into());
        self
    }

    pub fn color(mut self, color: impl Into<Color>) -> Self {
        self.color = Some(color.into());
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    pub fn wrapping(mut self, wrapping: Wrapping) -> Self {
        self.wrapping = wrapping;
        self
    }

    pub fn on_link_click(mut self, f: impl Fn(Link) -> Message + 'a) -> Self {
        self.on_link_click = Some(Box::new(f));
        self
    }
}

struct RichState<Link> {
    paragraph: GraphicsParagraph,
    flat_text: String,
    spans_sig: Vec<Span<'static, Link, Font>>,
    hovered_link: Option<usize>,
    pressed_link: Option<(usize, Point)>,
}

impl<Link> Default for RichState<Link> {
    fn default() -> Self {
        Self {
            paragraph: GraphicsParagraph::default(),
            flat_text: String::new(),
            spans_sig: Vec::new(),
            hovered_link: None,
            pressed_link: None,
        }
    }
}

impl<'a, Link, Message> Widget<Message, Theme, iced::Renderer> for SelectableRich<'a, Link, Message>
where
    Link: Clone + PartialEq + 'static,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<RichState<Link>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(RichState::<Link>::default())
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: self.width,
            height: self.height,
        }
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = tree.state.downcast_mut::<RichState<Link>>();
        let size = self.size.unwrap_or_else(|| renderer.default_size());
        let font = self.font.unwrap_or_else(|| renderer.default_font());
        let bounds = limits.resolve(self.width, self.height, Size::INFINITE);

        let spans_changed = state.spans_sig.len() != self.spans.len()
            || state
                .spans_sig
                .iter()
                .zip(self.spans.iter())
                .any(|(a, b)| a != b);

        let meta_diff = state.paragraph.compare(text::Text {
            content: (),
            bounds,
            size,
            line_height: self.line_height,
            font,
            align_x: self.align_x,
            align_y: self.align_y,
            shaping: Shaping::Advanced,
            wrapping: self.wrapping,
        });

        if spans_changed || meta_diff == text::Difference::Shape {
            state.paragraph = GraphicsParagraph::with_spans(text::Text {
                content: self.spans.as_slice(),
                bounds,
                size,
                line_height: self.line_height,
                font,
                align_x: self.align_x,
                align_y: self.align_y,
                shaping: Shaping::Advanced,
                wrapping: self.wrapping,
            });
            state.flat_text.clear();
            for sp in &self.spans {
                state.flat_text.push_str(sp.text.as_ref());
            }
            state.spans_sig = self.spans.iter().cloned().map(Span::to_static).collect();
        } else if meta_diff == text::Difference::Bounds {
            state.paragraph.resize(bounds);
        }

        let min_bounds = state.paragraph.min_bounds();
        layout::Node::new(limits.resolve(self.width, self.height, min_bounds))
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        defaults: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if !bounds.intersects(viewport) {
            return;
        }
        let state = tree.state.downcast_ref::<RichState<Link>>();
        let translation = bounds.position() - Point::ORIGIN;

        // 1. Span backgrounds (e.g. inline code pills) & decorations.
        for (index, span) in self.spans.iter().enumerate() {
            let is_hovered = self.on_link_click.is_some() && state.hovered_link == Some(index);
            if span.highlight.is_some() || span.underline || span.strikethrough || is_hovered {
                let regions = state.paragraph.span_bounds(index);
                if let Some(highlight) = span.highlight {
                    for region in &regions {
                        let rect = Rectangle::new(
                            region.position() - Vector::new(span.padding.left, span.padding.top),
                            region.size() + Size::new(span.padding.x(), span.padding.y()),
                        );
                        renderer.fill_quad(
                            renderer::Quad {
                                bounds: rect + translation,
                                border: highlight.border,
                                ..Default::default()
                            },
                            highlight.background,
                        );
                    }
                }
                if span.underline || span.strikethrough || is_hovered {
                    let size = span
                        .size
                        .or(self.size)
                        .unwrap_or_else(|| renderer.default_size());
                    let line_height = span
                        .line_height
                        .unwrap_or(self.line_height)
                        .to_absolute(size);
                    let span_color = span.color.or(self.color).unwrap_or(defaults.text_color);
                    let baseline =
                        translation + Vector::new(0.0, size.0 + (line_height.0 - size.0) / 2.0);
                    if span.underline || is_hovered {
                        let line_color = if is_hovered {
                            span_color
                        } else if span.link.is_some() {
                            MD_LINK_UNDERLINE
                        } else {
                            span_color
                        };
                        for region in &regions {
                            renderer.fill_quad(
                                renderer::Quad {
                                    bounds: Rectangle::new(
                                        region.position() + baseline
                                            - Vector::new(0.0, size.0 * 0.02),
                                        Size::new(region.width, 1.0),
                                    ),
                                    ..Default::default()
                                },
                                line_color,
                            );
                        }
                    }
                    if span.strikethrough {
                        for region in &regions {
                            renderer.fill_quad(
                                renderer::Quad {
                                    bounds: Rectangle::new(
                                        region.position() + baseline
                                            - Vector::new(0.0, size.0 * 0.42),
                                        Size::new(region.width, 1.0),
                                    ),
                                    ..Default::default()
                                },
                                span_color,
                            );
                        }
                    }
                }
            }
        }

        // 2. Selection highlight quads (drawn before text glyphs).
        if let Some(sel) = self.selection {
            if let Some((start, end)) = selection_cursors(state.paragraph.buffer(), bounds, sel) {
                for run in state.paragraph.buffer().layout_runs() {
                    if let Some((x, w)) = run.highlight(start, end) {
                        if w > 0.0 {
                            renderer.fill_quad(
                                renderer::Quad {
                                    bounds: Rectangle {
                                        x: bounds.x + x,
                                        y: bounds.y + run.line_top,
                                        width: w,
                                        height: run.line_height,
                                    },
                                    ..Default::default()
                                },
                                Background::Color(SELECTION_BG),
                            );
                        }
                    }
                }
            }
        }

        // 3. Text glyphs.
        let color = self.color.unwrap_or(defaults.text_color);
        renderer.fill_paragraph(&state.paragraph, bounds.position(), color, *viewport);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        if self.on_link_click.is_none() {
            return;
        }
        let state = tree.state.downcast_mut::<RichState<Link>>();
        let bounds = layout.bounds();

        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                state.hovered_link = cursor.position_in(bounds).and_then(|local| {
                    let idx = state.paragraph.hit_span(local)?;
                    self.spans.get(idx)?.link.as_ref().map(|_| idx)
                });
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(local) = cursor.position_in(bounds) {
                    if let Some(idx) = state.paragraph.hit_span(local) {
                        if self.spans.get(idx).and_then(|s| s.link.as_ref()).is_some() {
                            state.pressed_link = Some((idx, local));
                        }
                    }
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some((pressed_idx, origin)) = state.pressed_link.take() {
                    if let Some(local) = cursor.position_in(bounds) {
                        let dist = origin.distance(local);
                        if dist < DRAG_THRESHOLD {
                            if let Some(hit_idx) = state.paragraph.hit_span(local) {
                                if hit_idx == pressed_idx {
                                    if let (Some(cb), Some(link)) = (
                                        &self.on_link_click,
                                        self.spans.get(hit_idx).and_then(|s| s.link.as_ref()),
                                    ) {
                                        shell.publish(cb(link.clone()));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<RichState<Link>>();
        if self.on_link_click.is_some() && state.hovered_link.is_some() {
            return mouse::Interaction::Pointer;
        }
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Text
        } else {
            mouse::Interaction::None
        }
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        let Some(sel) = self.selection else {
            return;
        };
        let state = tree.state.downcast_ref::<RichState<Link>>();
        let bounds = layout.bounds();
        if let Some((start, end)) = selection_cursors(state.paragraph.buffer(), bounds, sel) {
            let text = extract_buffer_selection(state.paragraph.buffer(), start, end);
            if !text.is_empty() {
                let mut payload = Some(text);
                operation.custom(None, bounds, &mut payload);
            }
        }
    }
}

impl<'a, Link, Message> From<SelectableRich<'a, Link, Message>>
    for Element<'a, Message, Theme, iced::Renderer>
where
    Link: Clone + PartialEq + 'static,
    Message: 'a,
{
    fn from(w: SelectableRich<'a, Link, Message>) -> Self {
        Element::new(w)
    }
}

/// Container that coordinates mouse drag selection over a feed column inside a `scrollable`.
pub(crate) struct SelectionArea<'a, Message> {
    session: SessionKey,
    content: Element<'a, Message, Theme, iced::Renderer>,
    on_select: Box<dyn Fn(Option<SelectionRange>) -> Message + 'a>,
    on_auto_scroll: Option<Box<dyn Fn(f32) -> Message + 'a>>,
    on_select_end: Option<Box<dyn Fn() -> Message + 'a>>,
}

/// Convenience constructor for [`SelectionArea`].
pub(crate) fn selection_area<'a, Message>(
    session: SessionKey,
    content: impl Into<Element<'a, Message, Theme, iced::Renderer>>,
    on_select: impl Fn(Option<SelectionRange>) -> Message + 'a,
) -> SelectionArea<'a, Message> {
    SelectionArea {
        session,
        content: content.into(),
        on_select: Box::new(on_select),
        on_auto_scroll: None,
        on_select_end: None,
    }
}

impl<'a, Message> SelectionArea<'a, Message> {
    /// Registers a callback invoked with a vertical content-space delta (`< 0` up, `> 0` down)
    /// while dragging near or past the top/bottom edges of the scrollable viewport.
    pub fn on_auto_scroll(mut self, f: impl Fn(f32) -> Message + 'a) -> Self {
        self.on_auto_scroll = Some(Box::new(f));
        self
    }

    /// Registers a callback invoked when a non-empty drag or multi-click selection finishes
    /// (used for copy-on-select, matching terminal behavior).
    pub fn on_select_end(mut self, f: impl Fn() -> Message + 'a) -> Self {
        self.on_select_end = Some(Box::new(f));
        self
    }
}

#[derive(Default)]
struct AreaState {
    dragging: bool,
    dragged: bool,
    press_origin: Option<Point>,
    last_click: Option<(Instant, Point, u8)>,
}

impl<'a, Message> Widget<Message, Theme, iced::Renderer> for SelectionArea<'a, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<AreaState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(AreaState::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        // Forward to children first so buttons and links handle short clicks normally.
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );

        let state = tree.state.downcast_mut::<AreaState>();
        let bounds = layout.bounds();

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_over(bounds) {
                    let now = Instant::now();
                    let clicks = match state.last_click {
                        Some((prev_t, prev_p, count))
                            if now.duration_since(prev_t) <= MULTI_CLICK_WINDOW
                                && prev_p.distance(pos) < DRAG_THRESHOLD =>
                        {
                            (count % 3) + 1
                        }
                        _ => 1,
                    };
                    state.last_click = Some((now, pos, clicks));
                    state.press_origin = Some(pos);
                    state.dragging = true;
                    state.dragged = false;

                    if clicks == 3 {
                        // Triple-click: select full horizontal span at this Y.
                        let range = SelectionRange {
                            anchor: Point::new(bounds.x, pos.y),
                            focus: Point::new(bounds.x + bounds.width, pos.y),
                        };
                        state.dragged = true;
                        shell.publish((self.on_select)(Some(range)));
                    } else {
                        shell.publish((self.on_select)(None));
                    }
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if state.dragging => {
                // Use `cursor.position()` (not `position_in`) so drag keeps updating when
                // `scrollable` passes `Cursor::Levitating` outside the viewport.
                if let (Some(origin), Some(pos)) = (state.press_origin, cursor.position()) {
                    if origin.distance(pos) >= DRAG_THRESHOLD {
                        state.dragged = true;
                        shell.publish((self.on_select)(Some(SelectionRange {
                            anchor: origin,
                            focus: pos,
                        })));
                        if self.on_auto_scroll.is_some()
                            && auto_scroll_delta(pos.y, *viewport) != 0.0
                        {
                            shell.request_redraw();
                        }
                    }
                }
            }
            Event::Window(iced::window::Event::RedrawRequested(_)) if state.dragging => {
                if let (Some(cb), Some(origin), Some(pos)) =
                    (&self.on_auto_scroll, state.press_origin, cursor.position())
                {
                    let dy = auto_scroll_delta(pos.y, *viewport);
                    if dy != 0.0 {
                        shell.publish(cb(dy));
                        shell.publish((self.on_select)(Some(SelectionRange {
                            anchor: origin,
                            focus: Point::new(pos.x, pos.y + dy),
                        })));
                        shell.request_redraw();
                    }
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.dragging => {
                state.dragging = false;
                state.press_origin = None;
                if std::mem::take(&mut state.dragged) {
                    if let Some(cb) = &self.on_select_end {
                        shell.publish(cb());
                    }
                }
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(key::Named::Escape),
                ..
            }) => {
                state.dragging = false;
                state.press_origin = None;
                shell.publish((self.on_select)(None));
            }
            _ => {}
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
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        // Scope `CollectSelection` to this pane's `SessionKey` so split panes don't collide.
        let mut probe = self.session.clone();
        operation.custom(None, layout.bounds(), &mut probe);
        operation.traverse(&mut |op| {
            self.content
                .as_widget_mut()
                .operate(&mut tree.children[0], layout, renderer, op);
        });
    }
}

impl<'a, Message> From<SelectionArea<'a, Message>> for Element<'a, Message, Theme, iced::Renderer>
where
    Message: 'a,
{
    fn from(w: SelectionArea<'a, Message>) -> Self {
        Element::new(w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_range_ordered_handles_all_directions() {
        let a = Point::new(10.0, 20.0);
        let b = Point::new(50.0, 80.0);
        assert_eq!(
            SelectionRange {
                anchor: a,
                focus: b
            }
            .ordered(),
            (a, b)
        );
        assert_eq!(
            SelectionRange {
                anchor: b,
                focus: a
            }
            .ordered(),
            (a, b)
        );

        let left = Point::new(5.0, 30.0);
        let right = Point::new(40.0, 30.0);
        assert_eq!(
            SelectionRange {
                anchor: right,
                focus: left,
            }
            .ordered(),
            (left, right)
        );
        assert!(SelectionRange {
            anchor: a,
            focus: a
        }
        .is_empty());
        assert!(!SelectionRange {
            anchor: a,
            focus: b
        }
        .is_empty());
    }

    #[test]
    fn word_bounds_handles_latin_cyrillic_snake_case_and_punctuation() {
        let s = "hello snake_case, привет мир!";
        assert_eq!(&s[word_bounds(s, 2)], "hello");
        assert_eq!(&s[word_bounds(s, 8)], "snake_case");
        let cyr_pos = s.find("привет").unwrap() + 2;
        assert_eq!(&s[word_bounds(s, cyr_pos)], "привет");
        let comma_pos = s.find(',').unwrap();
        assert_eq!(&s[word_bounds(s, comma_pos)], ", ");
        assert_eq!(word_bounds("", 0), 0..0);
    }

    #[test]
    fn line_bounds_handles_multiline_text() {
        let s = "first line\nsecond line\nthird";
        let pos = s.find("second").unwrap() + 3;
        assert_eq!(&s[line_bounds(s, pos)], "second line");
        assert_eq!(&s[line_bounds(s, 0)], "first line");
        assert_eq!(&s[line_bounds(s, s.len())], "third");
    }

    #[test]
    fn safe_slice_handles_utf8_emoji_and_out_of_bounds() {
        let s = "привет 🚀 мир";
        // Mid-codepoint indices must not panic and must align to valid char boundaries.
        let sliced = safe_slice(s, 1..s.len() + 100);
        assert!(sliced.starts_with("привет"));
        assert!(sliced.ends_with("мир"));
        // Reversed range is normalized.
        assert_eq!(safe_slice("abcdef", Range { start: 4, end: 2 }), "cd");
        assert_eq!(safe_slice("", 0..10), "");
    }

    #[derive(Debug, Clone, PartialEq)]
    enum TestMsg {
        Select(Option<SelectionRange>),
        Link(String),
    }

    fn test_session() -> SessionKey {
        SessionKey {
            node: crate::NodeId::local(),
            id: "test-session".to_string(),
        }
    }

    #[test]
    fn simulator_drag_emits_selection_range_across_paragraphs() {
        std::env::set_var("ICED_TEST_BACKEND", "tiny-skia");
        let content = iced::widget::column![
            selectable_rich::<(), TestMsg>(vec![Span::new("First selectable paragraph")])
                .size(crate::theme::T_TITLE),
            selectable_rich::<(), TestMsg>(vec![Span::new("Second selectable paragraph")])
                .size(crate::theme::T_TITLE),
        ]
        .spacing(8.0);
        let el: Element<'_, TestMsg, Theme, iced::Renderer> =
            selection_area(test_session(), content, TestMsg::Select).into();

        let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), (400.0, 120.0), el);
        ui.point_at(Point::new(10.0, 10.0));
        let _ = ui.simulate([Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Left,
        ))]);
        ui.point_at(Point::new(180.0, 45.0));
        let _ = ui.simulate([
            Event::Mouse(mouse::Event::CursorMoved {
                position: Point::new(180.0, 45.0),
            }),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ]);
        let msgs: Vec<TestMsg> = ui.into_messages().collect();
        let last_sel = msgs
            .iter()
            .rev()
            .find_map(|m| match m {
                TestMsg::Select(Some(r)) => Some(*r),
                _ => None,
            })
            .expect("drag should emit SelectionRange");
        assert_eq!(last_sel.anchor, Point::new(10.0, 10.0));
        assert_eq!(last_sel.focus, Point::new(180.0, 45.0));
    }

    #[test]
    fn simulator_short_click_triggers_link_without_selection() {
        std::env::set_var("ICED_TEST_BACKEND", "tiny-skia");
        let content = selectable_rich::<String, TestMsg>(vec![
            Span::new("click here").link("https://example.com".to_string())
        ])
        .size(crate::theme::T_TITLE)
        .on_link_click(TestMsg::Link);
        let el: Element<'_, TestMsg, Theme, iced::Renderer> =
            selection_area(test_session(), content, TestMsg::Select).into();

        let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), (400.0, 80.0), el);
        ui.point_at(Point::new(15.0, 10.0));
        let _ = ui.simulate([
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ]);
        let msgs: Vec<TestMsg> = ui.into_messages().collect();
        assert!(
            msgs.contains(&TestMsg::Link("https://example.com".to_string())),
            "short click should trigger on_link_click, got: {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| matches!(m, TestMsg::Select(Some(_)))),
            "short click must not create a drag selection, got: {msgs:?}"
        );
    }

    #[test]
    fn auto_scroll_delta_computes_signed_speed_at_edges() {
        let vp = Rectangle {
            x: 0.0,
            y: 100.0,
            width: 400.0,
            height: 300.0,
        };
        assert_eq!(auto_scroll_delta(250.0, vp), 0.0);
        assert!(auto_scroll_delta(110.0, vp) < 0.0);
        assert!(auto_scroll_delta(80.0, vp) < auto_scroll_delta(110.0, vp));
        assert!(auto_scroll_delta(390.0, vp) > 0.0);
        assert!(auto_scroll_delta(440.0, vp) > auto_scroll_delta(390.0, vp));
    }
}
