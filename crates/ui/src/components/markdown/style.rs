//! Shared Markdown typography tokens and reusable iced widget builders for all Markdown
//! surfaces (PR Viewer, Files Preview, Feed, and future clients).

use crate::components::{hline, oi, surface, t};
use crate::theme::{
    CANVAS, FG_2, LINE_2, MD_CODE_BG, MD_CODE_FG, MD_LINK, MONO, POS, R_S, SANS, SANS_ITALIC,
    SANS_SEMI, SANS_SEMI_ITALIC, SP1, SP2, SP3, SP_S,
};
use iced::widget::text::Span;
use iced::widget::{container, space, Column};
use iced::{Alignment, Border, Color, Element, Font, Length, Padding};

/// Unified line height for Markdown paragraphs, lists, and headings.
pub const LINE_HEIGHT: f32 = 1.5;

/// Vertical spacing between top-level Markdown blocks.
pub const BLOCK_SPACING: f32 = SP3;

/// Vertical spacing between items in a list.
pub const LIST_ITEM_SPACING: f32 = SP_S;

/// Vertical spacing between sub-blocks inside a single list item.
pub const LIST_SUBBLOCK_SPACING: f32 = SP1;

/// Scale factor for inline code relative to the surrounding text size.
pub const INLINE_CODE_SCALE: f32 = 0.90;

/// Minimum font size for inline code spans.
pub const INLINE_CODE_MIN_SIZE: f32 = 10.0;

/// Horizontal padding for inline code pills (kept small so `rich_text` does not swallow spaces).
pub const INLINE_CODE_PAD_X: f32 = 2.0;

/// Side length of a GFM task checkbox.
pub const TASK_BOX_SIZE: f32 = 14.0;

/// Width reserved for a task checkbox marker column.
pub const TASK_MARKER_WIDTH: f32 = 18.0;

/// Width reserved for an unordered bullet marker (`•`).
pub const BULLET_MARKER_WIDTH: f32 = 14.0;

/// Width reserved for an ordered list number marker (`1.`).
pub const ORDERED_MARKER_WIDTH: f32 = 22.0;

/// Chooses the matching Geist sans face for prose emphasis (never falls back to mono italic).
pub fn prose_font(bold: bool, italic: bool) -> Font {
    match (bold, italic) {
        (true, true) => SANS_SEMI_ITALIC,
        (true, false) => SANS_SEMI,
        (false, true) => SANS_ITALIC,
        (false, false) => SANS,
    }
}

/// Styles an inline code `Span` consistently across all Markdown renderers.
pub fn inline_code_span<L>(text: String, base_size: f32, is_link: bool) -> Span<'static, L> {
    let color = if is_link { MD_LINK } else { MD_CODE_FG };
    Span::new(text)
        .font(MONO)
        .size((base_size * INLINE_CODE_SCALE).max(INLINE_CODE_MIN_SIZE))
        .color(color)
        .background(MD_CODE_BG)
        .border(Border {
            radius: R_S.into(),
            ..Default::default()
        })
        .padding(Padding::from([0.0, INLINE_CODE_PAD_X]))
}

/// Wraps a rendered heading element with GitHub-style top breathing room and an underline
/// divider for H1/H2.
pub fn heading_block<'a, M: 'a>(level: u8, text: Element<'a, M>) -> Element<'a, M> {
    if level <= 2 {
        container(
            Column::new()
                .spacing(SP_S)
                .push(text)
                .push(hline())
                .width(Length::Fill),
        )
        .padding(Padding {
            top: SP3,
            ..Padding::ZERO
        })
        .width(Length::Fill)
        .into()
    } else {
        container(text)
            .padding(Padding {
                top: SP2,
                ..Padding::ZERO
            })
            .width(Length::Fill)
            .into()
    }
}

/// Renders a 14×14 GFM task checkbox (`done` = green fill + check icon; open = subtle border).
pub fn task_checkbox<'a, M: 'a>(done: bool) -> Element<'a, M> {
    if done {
        container(oi("check", CANVAS, 10.0))
            .width(Length::Fixed(TASK_BOX_SIZE))
            .height(Length::Fixed(TASK_BOX_SIZE))
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(|_| surface(POS, POS, R_S))
            .into()
    } else {
        container(space())
            .width(Length::Fixed(TASK_BOX_SIZE))
            .height(Length::Fixed(TASK_BOX_SIZE))
            .style(|_| surface(Color::TRANSPARENT, LINE_2, R_S))
            .into()
    }
}

/// Renders the marker column for a Markdown list item (task checkbox, ordered number, or bullet).
pub fn list_marker<'a, M: 'a>(
    task: Option<bool>,
    start: Option<u64>,
    index: usize,
    text_size: f32,
) -> Element<'a, M> {
    match task {
        Some(done) => container(task_checkbox(done))
            .padding(Padding {
                top: 3.0,
                ..Padding::ZERO
            })
            .width(Length::Fixed(TASK_MARKER_WIDTH))
            .into(),
        None => {
            let (mark, width) = match start {
                Some(n) => (format!("{}.", n + index as u64), ORDERED_MARKER_WIDTH),
                None => ("•".to_string(), BULLET_MARKER_WIDTH),
            };
            container(t(mark, text_size, FG_2).line_height(LINE_HEIGHT))
                .width(Length::Fixed(width))
                .into()
        }
    }
}

/// Wraps list item rows with consistent spacing and left indentation (flush left for task lists).
pub fn list_container<'a, M: 'a>(
    rows: impl IntoIterator<Item = Element<'a, M>>,
    has_tasks: bool,
) -> Element<'a, M> {
    Column::with_children(rows)
        .spacing(LIST_ITEM_SPACING)
        .padding(Padding {
            left: if has_tasks { 0.0 } else { SP2 },
            ..Padding::ZERO
        })
        .width(Length::Fill)
        .into()
}
