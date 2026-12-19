//! GFM Markdown renderer for the headless feed (`protoagent_ui_lib::feed_md::MdBlock`):
//! headings, paragraphs, links, real GFM tables, lists/task checkboxes, blockquotes, and
//! syntax-highlighted code blocks with Copy buttons.

use super::current_selection;
use super::diff::markdown_diff_rows;
use super::fs;
use super::selectable::selectable_rich;
use crate::views::El;
use crate::{Msg, TermMsg, WindowMsg};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{column, container, row, scrollable, space, Column, Row};
use iced::{Alignment, Background, Length, Padding};
use protoagent_ui_lib::components::markdown::style;
use protoagent_ui_lib::components::{icon_btn_s, surface, t, Kind, ICON_COPY};
use protoagent_ui_lib::feed_md::{InlineSpan, MdBlock, TableAlign};
use protoagent_ui_lib::termw::{CachedCodeBlock, CachedMd};
use protoagent_ui_lib::theme::{
    DEPTH, FG, FG_2, FG_3, ITALIC, LINE, LINE_2, MONO, MONO_SEMI, RAISED, RUN, R_M, SANS,
    SANS_SEMI, SP1, SP2, SP3, SP_XS, T_BODY, T_CAP, T_HEAD, T_META, T_PAGE, T_TITLE,
};

/// Render a pre-parsed and pre-highlighted [`CachedMd`] without running `syntect` or joining lines.
pub(crate) fn render_cached_blocks<'a>(node: &crate::NodeId, cached: &CachedMd) -> El<'a> {
    let mut cursor = 0usize;
    render_blocks_spaced(
        node,
        &cached.blocks,
        &cached.code_blocks,
        &mut cursor,
        style::BLOCK_SPACING,
    )
}

fn render_blocks_spaced<'a>(
    node: &crate::NodeId,
    blocks: &[MdBlock],
    code_blocks: &[CachedCodeBlock],
    cursor: &mut usize,
    spacing: f32,
) -> El<'a> {
    Column::with_children(
        blocks
            .iter()
            .map(|b| render_block(node, b, code_blocks, cursor)),
    )
    .spacing(spacing)
    .width(Length::Fill)
    .into()
}

fn render_block<'a>(
    node: &crate::NodeId,
    block: &MdBlock,
    code_blocks: &[CachedCodeBlock],
    cursor: &mut usize,
) -> El<'a> {
    match block {
        MdBlock::Heading { level, spans } => {
            let size = match level {
                1 => fs(T_PAGE),
                2 => fs(T_HEAD),
                _ => fs(T_TITLE),
            };
            style::heading_block(*level, render_inlines(node, spans, size, true))
        }
        MdBlock::Paragraph(spans) => render_inlines(node, spans, fs(T_BODY), false),
        MdBlock::CodeBlock { lang, lines } => {
            let cached = code_blocks.get(*cursor);
            *cursor += 1;
            code_block(lang, lines, cached)
        }
        MdBlock::Table {
            alignments,
            headers,
            rows,
        } => render_table(node, alignments, headers, rows),
        MdBlock::List { start, items } => {
            let has_tasks = items.iter().any(|i| i.task.is_some());
            let rows = items.iter().enumerate().map(|(n, item)| {
                let marker = style::list_marker(item.task, *start, n, fs(T_BODY));
                row![
                    marker,
                    render_blocks_spaced(
                        node,
                        &item.blocks,
                        code_blocks,
                        cursor,
                        style::LIST_SUBBLOCK_SPACING
                    )
                ]
                .spacing(SP2)
                .width(Length::Fill)
                .into()
            });
            style::list_container(rows, has_tasks)
        }
        MdBlock::Quote(inner) => row![
            container(space::vertical())
                .width(2)
                .height(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(LINE_2)),
                    ..Default::default()
                }),
            render_blocks_spaced(node, inner, code_blocks, cursor, style::BLOCK_SPACING),
        ]
        .spacing(SP3)
        .height(Length::Shrink)
        .into(),
        MdBlock::Rule => container(space::horizontal())
            .height(1)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(LINE)),
                ..Default::default()
            })
            .into(),
    }
}

fn render_inlines<'a>(
    node: &crate::NodeId,
    spans: &[InlineSpan],
    size: f32,
    heading: bool,
) -> El<'a> {
    let out: Vec<Span<'static, String>> = spans
        .iter()
        .map(|s| {
            let mut sp = if s.code {
                style::inline_code_span(s.text.clone(), size, heading || s.bold)
            } else {
                let font = if heading || s.bold {
                    SANS_SEMI
                } else if s.italic {
                    ITALIC
                } else {
                    SANS
                };
                let color = if s.link.is_some() {
                    RUN
                } else if s.strike {
                    FG_3
                } else {
                    FG
                };
                Span::new(s.text.clone()).font(font).color(color)
            };
            if s.strike {
                sp = sp.strikethrough(true);
            }
            if let Some(url) = &s.link {
                sp = sp.link(url.clone()).underline(true);
            }
            sp
        })
        .collect();

    let node = node.clone();
    selectable_rich(out)
        .selection(current_selection())
        .size(size)
        .line_height(style::LINE_HEIGHT)
        .color(FG)
        .wrapping(Wrapping::Word)
        .on_link_click(move |url: String| Msg::Window(WindowMsg::open_on(&node, url)))
        .into()
}

/// Real GFM table: `RAISED` header band, `LINE` dividers, column alignment, inline spans in cells.
fn render_table<'a>(
    node: &crate::NodeId,
    alignments: &[TableAlign],
    headers: &[Vec<InlineSpan>],
    rows: &[Vec<Vec<InlineSpan>>],
) -> El<'a> {
    let cols = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if cols == 0 {
        return space::horizontal().width(0).into();
    }

    let align_of = |c: usize| match alignments.get(c).copied().unwrap_or(TableAlign::Left) {
        TableAlign::Left => Alignment::Start,
        TableAlign::Center => Alignment::Center,
        TableAlign::Right => Alignment::End,
    };

    let make_row = |cells: &[Vec<InlineSpan>], is_head: bool| -> El<'a> {
        let mut r = Row::new().width(Length::Fill);
        for c in 0..cols {
            let content: El<'a> = match cells.get(c) {
                Some(spans) if !spans.is_empty() => {
                    render_inlines(node, spans, fs(T_META), is_head)
                }
                _ => t(" ", fs(T_META), FG_2).into(),
            };
            r = r.push(
                container(content)
                    .width(Length::FillPortion(1))
                    .align_x(align_of(c))
                    .padding([SP1 + SP_XS, SP2]),
            );
        }
        container(r)
            .width(Length::Fill)
            .style(move |_| container::Style {
                background: is_head.then_some(Background::Color(RAISED)),
                ..Default::default()
            })
            .into()
    };

    let divider = || -> El<'a> {
        container(space::horizontal())
            .width(Length::Fill)
            .height(1)
            .style(|_| container::Style {
                background: Some(Background::Color(LINE)),
                ..Default::default()
            })
            .into()
    };

    let mut table_rows: Vec<El<'a>> = Vec::with_capacity(rows.len() * 2 + 2);
    if !headers.is_empty() {
        table_rows.push(make_row(headers, true));
    }
    for r in rows {
        table_rows.push(divider());
        table_rows.push(make_row(r, false));
    }

    container(Column::with_children(table_rows).width(Length::Fill))
        .width(Length::Fill)
        .clip(true)
        .style(|_| surface(DEPTH, LINE, R_M))
        .into()
}

/// Fenced code block with language header, Copy button, and pre-highlighted syntax/diff body.
fn code_block<'a>(lang: &str, lines: &[String], cached: Option<&CachedCodeBlock>) -> El<'a> {
    let copy_text = cached.map_or_else(|| lines.join("\n"), |c| c.copy_text.clone());
    let label = if lang.is_empty() { "code" } else { lang };
    let header = container(
        row![
            t(label.to_string(), fs(T_CAP), FG_3).font(MONO_SEMI),
            space::horizontal(),
            icon_btn_s(
                ICON_COPY,
                Kind::Quiet,
                Msg::Term(TermMsg::FeedCopy(copy_text)),
            ),
        ]
        .align_y(Alignment::Center),
    )
    .padding(Padding {
        top: SP_XS,
        right: SP2,
        bottom: SP_XS,
        left: SP3,
    })
    .width(Length::Fill)
    .style(|_| container::Style {
        background: Some(Background::Color(RAISED)),
        ..Default::default()
    });

    let divider = container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE)),
            ..Default::default()
        });

    let body: El<'a> = if lang.eq_ignore_ascii_case("diff") {
        markdown_diff_rows(lines)
    } else {
        let rows: Vec<El<'a>> = cached
            .into_iter()
            .flat_map(|c| c.spans.iter())
            .map(|spans| {
                if spans.is_empty() || (spans.len() == 1 && spans[0].text.is_empty()) {
                    t(" ", fs(T_META), FG).font(MONO).into()
                } else {
                    selectable_rich(spans.clone())
                        .selection(current_selection())
                        .size(fs(T_META))
                        .line_height(1.4)
                        .wrapping(Wrapping::None)
                        .into()
                }
            })
            .collect();
        scrollable(Column::with_children(rows).padding([SP2, SP3]))
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(4).scroller_width(4),
            ))
            .width(Length::Fill)
            .into()
    };

    container(column![header, divider, body])
        .width(Length::Fill)
        .clip(true)
        .style(|_| surface(DEPTH, LINE, R_M))
        .into()
}
