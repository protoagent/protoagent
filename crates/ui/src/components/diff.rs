//! Shared B4 rich diff renderer (Unified and side-by-side Split), generic over message type `M`.
//!
//! Renders tinted rows (`DIFF_POS_BG`, `DIFF_NEG_BG`, `DIFF_HUNK_BG`), dual-column line-number
//! gutters, intra-line word-diff highlights, and `syntect` syntax spans. Reused by both the
//! headless feed (`views/feed/diff.rs`), the Files editor conflict/Git diff overlay
//! (`views/files_editor/body.rs`), and Markdown `diff` fences (`components/markdown/render.rs`).

use crate::components::markdown::code_spans;
use crate::components::t;
use crate::diff_model::{pair_split_rows, DiffLine, DiffViewMode, SplitPair};
use crate::theme::{
    CANVAS, DIFF_HUNK_BG, DIFF_NEG_BG, DIFF_NEG_GUTTER, DIFF_NEG_WORD, DIFF_POS_BG,
    DIFF_POS_GUTTER, DIFF_POS_WORD, FG, FG_2, FG_3, LINE, MONO, MONO_SEMI, NEG, POS, SP1, SP2,
    SP3, SP_XS, SYN_COMMENT, T_CAP, T_META,
};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{container, rich_text, row, space, Column};
use iced::{Alignment, Background, Border, Color, Element, Length};
use std::ops::Range;

/// Options controlling how [`view_diff`] renders a slice of [`DiffLine`]s.
#[derive(Debug, Clone, Copy)]
pub struct DiffRenderOpts<'a> {
    pub lang: &'a str,
    pub shown: usize,
    pub mode: DiffViewMode,
}

/// Renders `lines` in Unified or Split mode using the shared `syntect` + `two-face` highlighter.
pub fn view_diff<'a, M: 'a>(lines: &[DiffLine], opts: DiffRenderOpts<'a>) -> Element<'a, M> {
    view_diff_with(lines, opts, code_spans)
}

/// Renders `lines` in Unified or Split mode using a custom per-line span highlighter (e.g. the
/// headless feed's Bash-aware tokenizer).
pub fn view_diff_with<'a, M: 'a, F>(
    lines: &[DiffLine],
    opts: DiffRenderOpts<'a>,
    span_fn: F,
) -> Element<'a, M>
where
    F: Fn(&str, &str) -> Vec<Span<'static, ()>>,
{
    match opts.mode {
        DiffViewMode::Unified => unified_diff_rows(lines, opts.shown, opts.lang, &span_fn),
        DiffViewMode::Split => split_diff_rows(lines, opts.shown, opts.lang, &span_fn),
    }
}

/// Applies optional intra-line word-diff emphasis background over syntax-highlighted spans.
fn emphasized_code_spans<F>(
    lang: &str,
    text: &str,
    emphasis: Option<&Range<usize>>,
    word_bg: Color,
    span_fn: &F,
) -> Vec<Span<'static, ()>>
where
    F: Fn(&str, &str) -> Vec<Span<'static, ()>>,
{
    let base = span_fn(lang, text);
    let Some(em) = emphasis else {
        return base;
    };
    let mut out = Vec::with_capacity(base.len() + 2);
    let mut pos = 0usize;
    for sp in base {
        let len = sp.text.len();
        let start = pos;
        let end = pos + len;
        pos = end;
        if end <= em.start || start >= em.end {
            out.push(sp);
            continue;
        }
        let s_str = sp.text.as_ref();
        let hi_start = em.start.saturating_sub(start);
        let hi_end = (em.end - start).min(len);
        if hi_start > 0 && s_str.is_char_boundary(hi_start) {
            out.push(Span {
                text: s_str[..hi_start].to_string().into(),
                ..sp.clone()
            });
        }
        if hi_start < hi_end && s_str.is_char_boundary(hi_start) && s_str.is_char_boundary(hi_end) {
            let mut mid = Span {
                text: s_str[hi_start..hi_end].to_string().into(),
                ..sp.clone()
            };
            mid = mid.background(word_bg).border(Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 2.0.into(),
            });
            out.push(mid);
        }
        if hi_end < len && s_str.is_char_boundary(hi_end) {
            out.push(Span {
                text: s_str[hi_end..].to_string().into(),
                ..sp
            });
        }
    }
    out
}

fn unified_diff_rows<'a, M: 'a, F>(
    lines: &[DiffLine],
    shown: usize,
    lang: &str,
    span_fn: &F,
) -> Element<'a, M>
where
    F: Fn(&str, &str) -> Vec<Span<'static, ()>>,
{
    let mut rows: Vec<Element<'a, M>> = Vec::with_capacity(lines.len().min(shown) + 1);

    for l in lines.iter().take(shown) {
        if l.sign == '@' {
            rows.push(
                container(t(l.text.clone(), T_CAP, FG_3).font(MONO))
                    .padding([SP_XS, SP3])
                    .width(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(Background::Color(DIFF_HUNK_BG)),
                        ..Default::default()
                    })
                    .into(),
            );
            continue;
        }

        let (row_bg, gutter_bg, word_bg, sign_color) = match l.sign {
            '+' => (Some(DIFF_POS_BG), Some(DIFF_POS_GUTTER), DIFF_POS_WORD, POS),
            '-' => (Some(DIFF_NEG_BG), Some(DIFF_NEG_GUTTER), DIFF_NEG_WORD, NEG),
            _ => (None, None, Color::TRANSPARENT, FG_3),
        };

        let old_s = l.old_no.map_or_else(String::new, |n| n.to_string());
        let new_s = l.new_no.map_or_else(String::new, |n| n.to_string());
        let gutter = container(
            row![
                container(t(old_s, T_CAP, SYN_COMMENT).font(MONO))
                    .width(28)
                    .align_x(Alignment::End),
                container(t(new_s, T_CAP, SYN_COMMENT).font(MONO))
                    .width(28)
                    .align_x(Alignment::End),
            ]
            .spacing(SP1),
        )
        .padding([1.0, SP1 + SP_XS])
        .style(move |_| container::Style {
            background: gutter_bg.map(Background::Color),
            ..Default::default()
        });

        let sign_cell = container(t(l.sign.to_string(), T_META, sign_color).font(MONO_SEMI))
            .width(16)
            .align_x(Alignment::Center);

        let code_cell: Element<'a, M> = if l.text.is_empty() {
            t(" ", T_META, FG).font(MONO).into()
        } else {
            rich_text(emphasized_code_spans(
                lang,
                &l.text,
                l.emphasis.as_ref(),
                word_bg,
                span_fn,
            ))
            .size(T_META)
            .line_height(1.4)
            .wrapping(Wrapping::Word)
            .into()
        };

        let line_el = container(
            row![
                gutter,
                sign_cell,
                container(code_cell).padding([1.0, SP2]).width(Length::Fill),
            ]
            .align_y(Alignment::Start)
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: row_bg.map(Background::Color),
            ..Default::default()
        });

        rows.push(line_el.into());
    }

    if lines.len() > shown {
        rows.push(
            container(t(format!("… {} more lines", lines.len() - shown), T_CAP, FG_3).font(MONO))
                .padding([SP1, SP3])
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(CANVAS)),
                    ..Default::default()
                })
                .into(),
        );
    }

    Column::with_children(rows)
        .padding([SP1, 0.0])
        .width(Length::Fill)
        .into()
}

fn split_diff_rows<'a, M: 'a, F>(
    lines: &[DiffLine],
    shown: usize,
    lang: &str,
    span_fn: &F,
) -> Element<'a, M>
where
    F: Fn(&str, &str) -> Vec<Span<'static, ()>>,
{
    let capped = &lines[..lines.len().min(shown)];
    let pairs = pair_split_rows(capped);

    let cell = |line: Option<&DiffLine>, is_right: bool| -> Element<'a, M> {
        let Some(l) = line else {
            return container(t(" ", T_META, FG_3).font(MONO))
                .width(Length::FillPortion(1))
                .padding([1.0, SP2])
                .into();
        };
        let (row_bg, gutter_bg, word_bg, sign_color, num) = match l.sign {
            '+' => (
                Some(DIFF_POS_BG),
                Some(DIFF_POS_GUTTER),
                DIFF_POS_WORD,
                POS,
                l.new_no,
            ),
            '-' => (
                Some(DIFF_NEG_BG),
                Some(DIFF_NEG_GUTTER),
                DIFF_NEG_WORD,
                NEG,
                l.old_no,
            ),
            _ => (
                None,
                None,
                Color::TRANSPARENT,
                FG_3,
                if is_right { l.new_no } else { l.old_no },
            ),
        };
        let n_s = num.map_or_else(String::new, |n| n.to_string());
        let gutter = container(t(n_s, T_CAP, SYN_COMMENT).font(MONO))
            .width(30)
            .align_x(Alignment::End)
            .padding([1.0, SP1])
            .style(move |_| container::Style {
                background: gutter_bg.map(Background::Color),
                ..Default::default()
            });
        let sign = container(t(l.sign.to_string(), T_META, sign_color).font(MONO_SEMI))
            .width(14)
            .align_x(Alignment::Center);
        let code: Element<'a, M> = if l.text.is_empty() {
            t(" ", T_META, FG).font(MONO).into()
        } else {
            rich_text(emphasized_code_spans(
                lang,
                &l.text,
                l.emphasis.as_ref(),
                word_bg,
                span_fn,
            ))
            .size(T_META)
            .line_height(1.4)
            .wrapping(Wrapping::Word)
            .into()
        };
        container(
            row![
                gutter,
                sign,
                container(code)
                    .padding([1.0, SP1 + SP_XS])
                    .width(Length::Fill),
            ]
            .align_y(Alignment::Start)
            .width(Length::Fill),
        )
        .width(Length::FillPortion(1))
        .style(move |_| container::Style {
            background: row_bg.map(Background::Color),
            ..Default::default()
        })
        .into()
    };

    let mut rows: Vec<Element<'a, M>> = Vec::with_capacity(pairs.len() + 1);
    for p in pairs {
        match p {
            SplitPair::Hunk(h) => {
                rows.push(
                    container(t(h.text.clone(), T_CAP, FG_3).font(MONO))
                        .padding([SP_XS, SP3])
                        .width(Length::Fill)
                        .style(|_| container::Style {
                            background: Some(Background::Color(DIFF_HUNK_BG)),
                            ..Default::default()
                        })
                        .into(),
                );
            }
            SplitPair::Both(l) => {
                rows.push(
                    row![
                        cell(Some(l), false),
                        container(space::vertical())
                            .width(1)
                            .height(Length::Fill)
                            .style(|_| container::Style {
                                background: Some(Background::Color(LINE)),
                                ..Default::default()
                            }),
                        cell(Some(l), true),
                    ]
                    .height(Length::Shrink)
                    .width(Length::Fill)
                    .into(),
                );
            }
            SplitPair::Side { left, right } => {
                rows.push(
                    row![
                        cell(left, false),
                        container(space::vertical())
                            .width(1)
                            .height(Length::Fill)
                            .style(|_| container::Style {
                                background: Some(Background::Color(LINE)),
                                ..Default::default()
                            }),
                        cell(right, true),
                    ]
                    .height(Length::Shrink)
                    .width(Length::Fill)
                    .into(),
                );
            }
        }
    }

    if lines.len() > shown {
        rows.push(
            container(t(format!("… {} more lines", lines.len() - shown), T_CAP, FG_3).font(MONO))
                .padding([SP1, SP3])
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(CANVAS)),
                    ..Default::default()
                })
                .into(),
        );
    }

    Column::with_children(rows)
        .padding([SP1, 0.0])
        .width(Length::Fill)
        .into()
}

/// Renders a fenced Markdown `diff` block with row tints and hunk header bands.
pub fn view_markdown_diff<'a, M: 'a>(raw_lines: &[String]) -> Element<'a, M> {
    let mut rows: Vec<Element<'a, M>> = Vec::with_capacity(raw_lines.len());
    for text in raw_lines {
        let (bg, fg, font) = if text.starts_with("@@") {
            (Some(DIFF_HUNK_BG), FG_3, MONO)
        } else if text.starts_with('+') && !text.starts_with("+++") {
            (Some(DIFF_POS_BG), POS, MONO)
        } else if text.starts_with('-') && !text.starts_with("---") {
            (Some(DIFF_NEG_BG), NEG, MONO)
        } else {
            (None, FG_2, MONO)
        };
        let display = if text.is_empty() {
            " ".to_string()
        } else {
            text.clone()
        };
        rows.push(
            container(
                t(display, T_META, fg)
                    .font(font)
                    .line_height(1.4)
                    .wrapping(Wrapping::Word),
            )
            .padding([1.0, SP3])
            .width(Length::Fill)
            .style(move |_| container::Style {
                background: bg.map(Background::Color),
                ..Default::default()
            })
            .into(),
        );
    }
    Column::with_children(rows)
        .padding([SP1, 0.0])
        .width(Length::Fill)
        .into()
}
