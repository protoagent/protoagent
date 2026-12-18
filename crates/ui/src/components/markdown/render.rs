//! `MdDoc` to iced elements: blocks, inline runs, tables, code with a copy button, images
//! and task checkboxes.

use super::*;
use crate::components::oi;
use crate::theme::{OVERLAY, SP_S};

/// Resolved local image asset for a Markdown `![alt](url)` node.
#[derive(Debug, Clone)]
pub enum MdImage {
    Raster(iced::widget::image::Handle),
    Svg(iced::widget::svg::Handle),
}

/// Renders a pre-parsed [`MdDoc`] as a scrollable full-document preview (with optional
/// interactive task toggles, copy-code buttons, and resolved images).
pub fn view_markdown<'a, M, FLink, FImg, FCopy, FTask>(
    doc: &MdDoc,
    on_link: FLink,
    image_for: FImg,
    on_copy_code: FCopy,
    on_toggle_task: Option<FTask>,
    scroll_id: Option<iced::widget::Id>,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
    FImg: Fn(&str) -> Option<MdImage>,
    FCopy: Fn(String) -> M,
    FTask: Fn(Range<usize>) -> M,
{
    if doc.blocks.is_empty() {
        return container(t("Empty Markdown document", T_META, FG_3))
            .padding(SP4)
            .width(Length::Fill)
            .into();
    }
    let ctx = RenderCtx {
        on_link,
        image_for: &image_for,
        on_copy_code: Some(&on_copy_code),
        on_toggle_task: on_toggle_task.as_ref(),
        compact: false,
        _marker: std::marker::PhantomData,
    };
    let body = render_blocks(&doc.blocks, &ctx, SP3);
    let mut sc = scrollable(
        container(body)
            .padding([SP4, SP4 + SP2])
            .width(Length::Fill)
            .max_width(880.0),
    )
    .width(Length::Fill)
    .height(Length::Fill);
    if let Some(id) = scroll_id {
        sc = sc.id(id);
    }
    sc.into()
}

/// Renders a pre-parsed [`MdDoc`] inline without an outer `scrollable` (for embedding inside
/// feed turns or cards). Borrows `doc` only during widget construction, so it works behind locks.
pub fn view_markdown_blocks<'a, M, FLink>(doc: &MdDoc, on_link: FLink) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
{
    let no_img = |_: &str| None;
    let no_copy: Option<&fn(String) -> M> = None;
    let no_task: Option<&fn(Range<usize>) -> M> = None;
    let ctx = RenderCtx {
        on_link,
        image_for: &no_img,
        on_copy_code: no_copy,
        on_toggle_task: no_task,
        compact: true,
        _marker: std::marker::PhantomData,
    };
    render_blocks(&doc.blocks, &ctx, SP3)
}

pub(super) struct RenderCtx<'c, M, FLink, FImg, FCopy, FTask> {
    on_link: FLink,
    image_for: &'c FImg,
    on_copy_code: Option<&'c FCopy>,
    on_toggle_task: Option<&'c FTask>,
    compact: bool,
    _marker: std::marker::PhantomData<M>,
}

pub(super) fn render_blocks<'a, 'c, M, FLink, FImg, FCopy, FTask>(
    blocks: &[MdBlock],
    ctx: &RenderCtx<'c, M, FLink, FImg, FCopy, FTask>,
    spacing: f32,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
    FImg: Fn(&str) -> Option<MdImage>,
    FCopy: Fn(String) -> M,
    FTask: Fn(Range<usize>) -> M,
{
    Column::with_children(blocks.iter().map(|b| render_block(b, ctx)))
        .spacing(spacing)
        .width(Length::Fill)
        .into()
}

pub(super) fn render_inlines<'a, M, FLink>(
    inlines: &[MdInline],
    size: f32,
    base_color: Color,
    heading: bool,
    on_link: FLink,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
{
    let spans: Vec<Span<'static, String>> = inlines
        .iter()
        .map(|r| {
            let font: Font = if r.code {
                if r.strong || heading {
                    MONO_SEMI
                } else {
                    MONO
                }
            } else if r.strong || heading {
                SANS_SEMI
            } else if r.emphasis {
                theme::ITALIC
            } else {
                SANS
            };
            let color = if r.link.is_some() {
                MD_LINK
            } else if r.code {
                FG
            } else {
                base_color
            };
            let mut sp = Span::new(r.text.clone()).font(font).color(color);
            if r.code {
                sp = sp
                    .size((size * 0.85).max(10.0))
                    .background(OVERLAY)
                    .padding(Padding::from([0.0, 5.0]))
                    .border(iced::border::rounded(R_S).width(1.0).color(LINE_2));
            }
            if r.strike {
                sp = sp.strikethrough(true);
            }
            if let Some(url) = &r.link {
                sp = sp.link(url.clone()).underline(true);
            }
            sp
        })
        .collect();

    rich_text(spans)
        .size(size)
        .line_height(iced::widget::text::LineHeight::Relative(1.5))
        .color(base_color)
        .wrapping(Wrapping::Word)
        .on_link_click(on_link)
        .into()
}

pub(super) fn render_block<'a, 'c, M, FLink, FImg, FCopy, FTask>(
    block: &MdBlock,
    ctx: &RenderCtx<'c, M, FLink, FImg, FCopy, FTask>,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
    FImg: Fn(&str) -> Option<MdImage>,
    FCopy: Fn(String) -> M,
    FTask: Fn(Range<usize>) -> M,
{
    match block {
        MdBlock::Heading { level, inlines, .. } => {
            let size = if ctx.compact {
                match level {
                    1 => T_PAGE,
                    2 => T_HEAD,
                    _ => T_TITLE,
                }
            } else {
                match level {
                    1 => T_PAGE + 4.0,
                    2 => T_PAGE,
                    3 => T_HEAD,
                    4 => T_TITLE,
                    _ => T_BODY,
                }
            };
            let color = if *level <= 4 { FG } else { FG_2 };
            let text_el = render_inlines(inlines, size, color, true, ctx.on_link);
            if *level <= 2 {
                container(
                    Column::new()
                        .spacing(SP_S)
                        .push(text_el)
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
                container(text_el)
                    .padding(Padding {
                        top: SP2,
                        ..Padding::ZERO
                    })
                    .width(Length::Fill)
                    .into()
            }
        }
        MdBlock::Paragraph(inlines) => render_inlines(inlines, T_BODY, FG, false, ctx.on_link),
        MdBlock::CodeBlock { lang, raw, lines } => {
            let is_diff = lang.trim().eq_ignore_ascii_case("diff");
            let code_body: Element<'a, M> = if is_diff {
                let raw_lines: Vec<String> = raw.lines().map(str::to_string).collect();
                crate::components::diff::view_markdown_diff(&raw_lines)
            } else {
                let code_rows = Column::with_children(lines.iter().map(|line| {
                    let spans: Vec<Span<'static, ()>> = line
                        .iter()
                        .map(|(txt, col)| Span::new(txt.clone()).font(MONO).color(*col))
                        .collect();
                    rich_text(spans)
                        .size(T_META)
                        .color(FG)
                        .wrapping(Wrapping::None)
                        .into()
                }))
                .spacing(1.0)
                .padding(if ctx.compact {
                    Padding::from(SP2)
                } else {
                    Padding::from([SP2, SP3])
                });

                scrollable(code_rows)
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(4).scroller_width(4),
                    ))
                    .into()
            };

            if let Some(on_copy) = ctx.on_copy_code {
                let lang_label = if lang.trim().is_empty() {
                    "text".to_string()
                } else {
                    lang.split_whitespace().next().unwrap_or("text").to_string()
                };
                let header = container(
                    row![
                        t(lang_label, T_CAP, FG_3).font(MONO),
                        space::horizontal(),
                        icon_btn_s(ICON_COPY, Kind::Quiet, on_copy(raw.clone())),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding([SP1, SP2])
                .width(Length::Fill);

                container(
                    Column::new()
                        .push(header)
                        .push(hline())
                        .push(code_body)
                        .width(Length::Fill),
                )
                .width(Length::Fill)
                .style(|_| surface(RAISED, LINE, R_M))
                .into()
            } else if is_diff {
                code_body
            } else {
                container(code_body)
                    .width(Length::Fill)
                    .style(|_| surface(RAISED, LINE, R_S))
                    .into()
            }
        }
        MdBlock::List { start, items } => {
            Column::with_children(items.iter().enumerate().map(|(idx, item)| {
                let marker: Element<'a, M> = match (item.task, &item.task_range, ctx.on_toggle_task)
                {
                    (Some(done), Some(range), Some(on_toggle)) => {
                        let box_el = task_checkbox(done);
                        button(box_el)
                            .padding([2.0, 2.0])
                            .style(|_, st| button::Style {
                                background: Some(
                                    if matches!(
                                        st,
                                        button::Status::Hovered | button::Status::Pressed
                                    ) {
                                        HOVER
                                    } else {
                                        Color::TRANSPARENT
                                    }
                                    .into(),
                                ),
                                border: edge(Color::TRANSPARENT, R_S),
                                ..Default::default()
                            })
                            .on_press(on_toggle(range.clone()))
                            .into()
                    }
                    (Some(done), _, _) => container(task_checkbox(done))
                        .padding(Padding {
                            top: 3.0,
                            ..Padding::ZERO
                        })
                        .width(Length::Fixed(18.0))
                        .into(),
                    (None, _, _) => {
                        let (s, w) = match start {
                            Some(n) => (format!("{}.", n + idx as u64), 22.0),
                            None => ("•".to_string(), 14.0),
                        };
                        container(
                            t(s, T_BODY, FG_2)
                                .line_height(iced::widget::text::LineHeight::Relative(1.5)),
                        )
                        .width(Length::Fixed(w))
                        .into()
                    }
                };
                row![marker, render_blocks(&item.blocks, ctx, SP1)]
                    .spacing(SP2)
                    .width(Length::Fill)
                    .into()
            }))
            .spacing(SP_S)
            .padding(Padding {
                left: if items.iter().any(|i| i.task.is_some()) {
                    0.0
                } else {
                    SP2
                },
                ..Padding::ZERO
            })
            .width(Length::Fill)
            .into()
        }
        MdBlock::BlockQuote(inner) => container(
            row![rule::vertical(2), render_blocks(inner, ctx, SP2)]
                .spacing(SP3)
                .height(Length::Shrink),
        )
        .padding([SP1, SP2])
        .width(Length::Fill)
        .into(),
        MdBlock::Rule => container(space())
            .height(1)
            .width(Length::Fill)
            .style(|_| surface(LINE_2, LINE_2, 0.0))
            .into(),
        MdBlock::Table {
            alignments,
            headers,
            rows,
        } => render_table(alignments, headers, rows, ctx.on_link),
        MdBlock::Image { url, alt } => {
            if let Some(img) = (ctx.image_for)(url) {
                let visual: Element<'a, M> = match img {
                    MdImage::Raster(handle) => {
                        iced::widget::image(handle).width(Length::Shrink).into()
                    }
                    MdImage::Svg(handle) => iced::widget::svg(handle).width(Length::Shrink).into(),
                };
                let mut col = Column::new().spacing(SP1).push(visual);
                if !alt.is_empty() {
                    col = col.push(t(alt.clone(), T_CAP, FG_3));
                }
                container(col)
                    .padding(SP2)
                    .style(|_| surface(RAISED, LINE, R_M))
                    .into()
            } else {
                let label = if alt.is_empty() {
                    format!("Image: {url}")
                } else {
                    format!("{alt} ({url})")
                };
                container(t(label, T_META, FG_3))
                    .padding([SP2, SP3])
                    .style(|_| surface(RAISED, LINE, R_S))
                    .into()
            }
        }
    }
}

fn task_checkbox<'a, M: 'a>(done: bool) -> Element<'a, M> {
    if done {
        container(oi("check", CANVAS, 10.0))
            .width(Length::Fixed(14.0))
            .height(Length::Fixed(14.0))
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(|_| surface(POS, POS, R_S))
            .into()
    } else {
        container(space())
            .width(Length::Fixed(14.0))
            .height(Length::Fixed(14.0))
            .style(|_| surface(Color::TRANSPARENT, LINE_2, R_S))
            .into()
    }
}

pub(super) fn render_table<'a, M, FLink>(
    alignments: &[MdAlign],
    headers: &[Vec<MdInline>],
    rows: &[Vec<Vec<MdInline>>],
    on_link: FLink,
) -> Element<'a, M>
where
    M: Clone + 'a,
    FLink: Fn(String) -> M + Copy + 'a,
{
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0))
        .max(1);

    let cell_align = |idx: usize| match alignments.get(idx).copied().unwrap_or(MdAlign::None) {
        MdAlign::Center => Alignment::Center,
        MdAlign::Right => Alignment::End,
        MdAlign::Left | MdAlign::None => Alignment::Start,
    };

    let mut table_col = Column::new().width(Length::Fill);

    if !headers.is_empty() {
        let mut hrow = Row::new().width(Length::Fill);
        for c in 0..col_count {
            let inlines = headers.get(c).map(Vec::as_slice).unwrap_or(&[]);
            let cell = container(render_inlines(inlines, T_META, FG, true, on_link))
                .padding([SP1 + 2.0, SP2 + 2.0])
                .width(Length::FillPortion(1))
                .align_x(cell_align(c));
            hrow = hrow.push(cell);
        }
        table_col = table_col
            .push(
                container(hrow)
                    .width(Length::Fill)
                    .style(|_| surface(RAISED, LINE, 0.0)),
            )
            .push(hline());
    }

    for (r_idx, r) in rows.iter().enumerate() {
        let mut row_w = Row::new().width(Length::Fill);
        for c in 0..col_count {
            let inlines = r.get(c).map(Vec::as_slice).unwrap_or(&[]);
            let cell = container(render_inlines(inlines, T_META, FG_2, false, on_link))
                .padding([SP1 + 2.0, SP2 + 2.0])
                .width(Length::FillPortion(1))
                .align_x(cell_align(c));
            row_w = row_w.push(cell);
        }
        let bg = if r_idx % 2 == 1 { RAISED } else { CANVAS };
        table_col = table_col.push(
            container(row_w)
                .width(Length::Fill)
                .style(move |_| surface(bg, bg, 0.0)),
        );
        if r_idx + 1 < rows.len() {
            table_col = table_col.push(hline());
        }
    }

    container(table_col)
        .width(Length::Fill)
        .style(|_| surface(CANVAS, LINE_2, R_M))
        .into()
}
