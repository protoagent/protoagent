//! Shared B4 rich diff renderer (Unified and side-by-side Split), generic over message type `M`.
//!
//! Renders tinted rows (`DIFF_POS_BG`, `DIFF_NEG_BG`, `DIFF_HUNK_BG`), dual-column line-number
//! gutters, multi-span intra-line word-diff highlights, and `syntect` syntax spans. Reused by the
//! headless feed (`views/feed/diff.rs`), the Files editor conflict/Git diff overlay
//! (`views/files_editor/body.rs`), Markdown `diff` fences (`components/markdown/render.rs`), and
//! the built-in PR Viewer (`views/pr_viewer/`).
//!
//! For large diffs (PR Viewer), [`PrecomputedDiff`] runs `syntect` once off the hot `view()` path
//! and [`view_precomputed_diff`] virtualizes rows to the visible scroll viewport.

use crate::components::markdown::{code_spans, highlight_lines_spans};
use crate::components::t;
use crate::diff_model::{pair_split_rows, DiffLine, DiffViewMode, SplitPair};
use crate::theme::{
    CANVAS, DIFF_HUNK_BG, DIFF_NEG_BG, DIFF_NEG_GUTTER, DIFF_NEG_WORD, DIFF_POS_BG,
    DIFF_POS_GUTTER, DIFF_POS_WORD, FG, FG_2, FG_3, LINE, MONO, MONO_SEMI, NEG, POS, SP1, SP2, SP3,
    SP_XS, SYN_COMMENT, T_CAP, T_META,
};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{container, rich_text, row, space, Column};
use iced::{Alignment, Background, Border, Color, Element, Length};
use std::ops::Range;

/// Fixed row height used by [`view_precomputed_diff`] for viewport virtualization.
pub const DIFF_ROW_H: f32 = 20.0;
const OVERSCAN_ROWS: usize = 25;

/// Options controlling how [`view_diff`] renders a slice of [`DiffLine`]s.
#[derive(Debug, Clone, Copy)]
pub struct DiffRenderOpts<'a> {
    pub lang: &'a str,
    pub shown: usize,
    pub mode: DiffViewMode,
}

/// One diff line with pre-highlighted syntax + word-diff spans so `view()` never runs `syntect`.
#[derive(Debug, Clone)]
pub struct PrecomputedLine {
    pub line: DiffLine,
    pub spans: Vec<Span<'static, ()>>,
}

/// Split-view row referencing indices into [`PrecomputedDiff::lines`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitIndex {
    Hunk(usize),
    Both(usize),
    Side {
        left: Option<usize>,
        right: Option<usize>,
    },
}

/// Syntax-highlighted diff cached once when a file loads; cheap to render on every frame.
#[derive(Debug, Clone, Default)]
pub struct PrecomputedDiff {
    pub lines: Vec<PrecomputedLine>,
    pub split: Vec<SplitIndex>,
    pub added: usize,
    pub removed: usize,
}

impl PrecomputedDiff {
    /// Highlights `lines` once using the shared `syntect` + `two-face` engine and pre-computes
    /// side-by-side split indices.
    pub fn new(lines: Vec<DiffLine>, lang: &str) -> Self {
        Self::new_with_highlighter(lines, lang, |l, ls| {
            highlight_lines_spans(l, ls.iter().copied())
        })
    }

    /// Highlights `lines` once per hunk with a batch highlighter (avoiding per-line
    /// `HighlightLines::new` setup and preserving cross-line syntax state within each hunk).
    pub fn new_with_highlighter<F>(lines: Vec<DiffLine>, lang: &str, batch_hl: F) -> Self
    where
        F: Fn(&str, &[&str]) -> Vec<Vec<Span<'static, ()>>>,
    {
        let mut added = 0usize;
        let mut removed = 0usize;
        let mut pre: Vec<PrecomputedLine> = Vec::with_capacity(lines.len());
        let mut chunk_start = 0usize;

        while chunk_start < lines.len() {
            if lines[chunk_start].sign == '@' {
                pre.push(PrecomputedLine {
                    line: lines[chunk_start].clone(),
                    spans: Vec::new(),
                });
                chunk_start += 1;
                continue;
            }
            let mut chunk_end = chunk_start;
            while chunk_end < lines.len() && lines[chunk_end].sign != '@' {
                chunk_end += 1;
            }
            let batch_texts: Vec<&str> = lines[chunk_start..chunk_end]
                .iter()
                .filter(|l| !l.text.is_empty())
                .map(|l| l.text.as_str())
                .collect();
            let mut highlighted = if batch_texts.is_empty() {
                Vec::new()
            } else {
                batch_hl(lang, &batch_texts)
            }
            .into_iter();
            for line in &lines[chunk_start..chunk_end] {
                let word_bg = match line.sign {
                    '+' => {
                        added += 1;
                        DIFF_POS_WORD
                    }
                    '-' => {
                        removed += 1;
                        DIFF_NEG_WORD
                    }
                    _ => Color::TRANSPARENT,
                };
                let spans = if line.text.is_empty() {
                    Vec::new()
                } else {
                    let base = highlighted
                        .next()
                        .unwrap_or_else(|| vec![Span::new(line.text.clone()).font(MONO).color(FG)]);
                    apply_emphasis_to_spans(base, &line.emphasis, word_bg)
                };
                pre.push(PrecomputedLine {
                    line: line.clone(),
                    spans,
                });
            }
            chunk_start = chunk_end;
        }
        let split = build_split_indices(&pre);
        Self {
            lines: pre,
            split,
            added,
            removed,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn row_count(&self, mode: DiffViewMode) -> usize {
        match mode {
            DiffViewMode::Unified => self.lines.len(),
            DiffViewMode::Split => self.split.len(),
        }
    }
}

fn build_split_indices(lines: &[PrecomputedLine]) -> Vec<SplitIndex> {
    let mut out = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        match lines[i].line.sign {
            '@' => {
                out.push(SplitIndex::Hunk(i));
                i += 1;
            }
            ' ' => {
                out.push(SplitIndex::Both(i));
                i += 1;
            }
            '-' => {
                let d0 = i;
                while i < lines.len() && lines[i].line.sign == '-' {
                    i += 1;
                }
                let d1 = i;
                let a0 = i;
                while i < lines.len() && lines[i].line.sign == '+' {
                    i += 1;
                }
                let a1 = i;
                let n = (d1 - d0).max(a1 - a0);
                for k in 0..n {
                    out.push(SplitIndex::Side {
                        left: (d0 + k < d1).then_some(d0 + k),
                        right: (a0 + k < a1).then_some(a0 + k),
                    });
                }
            }
            '+' => {
                out.push(SplitIndex::Side {
                    left: None,
                    right: Some(i),
                });
                i += 1;
            }
            _ => {
                out.push(SplitIndex::Both(i));
                i += 1;
            }
        }
    }
    out
}

/// Renders a [`PrecomputedDiff`] using viewport windowing so only visible rows (± overscan) are
/// materialized in `view()`.
pub fn view_precomputed_diff<'a, M: Clone + 'a>(
    diff: &'a PrecomputedDiff,
    mode: DiffViewMode,
    scroll_y: f32,
    viewport_h: f32,
) -> Element<'a, M> {
    let no_click: Option<&dyn Fn(u32, &'static str) -> M> = None;
    let no_slot: Option<&dyn Fn(u32, &'static str) -> Option<Element<'a, M>>> = None;
    render_precomputed_window(diff, mode, scroll_y, viewport_h, no_click, no_slot)
}

/// Interactive variant of [`view_precomputed_diff`] for the PR Viewer: renders a clickable `+`
/// button on each code line's gutter (`on_comment_line(line, side)`) and optional inline widgets
/// (review threads, inline comment composer) directly below matching lines (`slot_after`).
pub fn view_precomputed_diff_interactive<'a, M: Clone + 'a, FClick, FSlot>(
    diff: &'a PrecomputedDiff,
    mode: DiffViewMode,
    scroll_y: f32,
    viewport_h: f32,
    on_comment_line: FClick,
    slot_after: FSlot,
) -> Element<'a, M>
where
    FClick: Fn(u32, &'static str) -> M,
    FSlot: Fn(u32, &'static str) -> Option<Element<'a, M>>,
{
    render_precomputed_window(
        diff,
        mode,
        scroll_y,
        viewport_h,
        Some(&on_comment_line),
        Some(&slot_after),
    )
}

fn render_precomputed_window<'a, M: Clone + 'a>(
    diff: &'a PrecomputedDiff,
    mode: DiffViewMode,
    scroll_y: f32,
    viewport_h: f32,
    on_comment_line: Option<&dyn Fn(u32, &'static str) -> M>,
    slot_after: Option<&dyn Fn(u32, &'static str) -> Option<Element<'a, M>>>,
) -> Element<'a, M> {
    let total = diff.row_count(mode);
    if total == 0 {
        return space::horizontal().into();
    }
    let vh = if viewport_h > 1.0 { viewport_h } else { 800.0 };
    let row_h = DIFF_ROW_H * crate::components::content_scale();
    let first = ((scroll_y.max(0.0) / row_h).floor() as usize).saturating_sub(OVERSCAN_ROWS);
    let visible = (vh / row_h).ceil() as usize + OVERSCAN_ROWS * 2;
    let end = (first + visible).min(total);
    let top_h = first as f32 * row_h;
    let bot_h = (total.saturating_sub(end)) as f32 * row_h;

    let mut rows: Vec<Element<'a, M>> = Vec::with_capacity(end.saturating_sub(first) + 8);
    if top_h > 0.0 {
        rows.push(space::vertical().height(top_h).into());
    }
    match mode {
        DiffViewMode::Unified => {
            for p in &diff.lines[first..end] {
                rows.push(render_precomputed_unified_row(p, on_comment_line));
                if let Some(slot_fn) = slot_after {
                    if let Some((ln, side)) = line_target(&p.line) {
                        if let Some(el) = slot_fn(ln, side) {
                            rows.push(el);
                        }
                    }
                }
            }
        }
        DiffViewMode::Split => {
            for &pair in &diff.split[first..end] {
                rows.push(render_precomputed_split_row(
                    &diff.lines,
                    pair,
                    on_comment_line,
                ));
                if let Some(slot_fn) = slot_after {
                    let target = match pair {
                        SplitIndex::Both(i) => line_target(&diff.lines[i].line),
                        SplitIndex::Side { right: Some(i), .. } => line_target(&diff.lines[i].line),
                        SplitIndex::Side {
                            left: Some(i),
                            right: None,
                        } => line_target(&diff.lines[i].line),
                        _ => None,
                    };
                    if let Some((ln, side)) = target {
                        if let Some(el) = slot_fn(ln, side) {
                            rows.push(el);
                        }
                    }
                }
            }
        }
    }
    if bot_h > 0.0 {
        rows.push(space::vertical().height(bot_h).into());
    }
    Column::with_children(rows)
        .padding([SP1, 0.0])
        .width(Length::Fill)
        .into()
}

fn line_target(l: &DiffLine) -> Option<(u32, &'static str)> {
    match l.sign {
        '@' => None,
        '-' => l
            .old_no
            .and_then(|n| u32::try_from(n).ok())
            .map(|n| (n, "LEFT")),
        _ => l
            .new_no
            .or(l.old_no)
            .and_then(|n| u32::try_from(n).ok())
            .map(|n| (n, "RIGHT")),
    }
}

fn render_precomputed_unified_row<'a, M: Clone + 'a>(
    p: &'a PrecomputedLine,
    on_comment_line: Option<&dyn Fn(u32, &'static str) -> M>,
) -> Element<'a, M> {
    let sc = crate::components::content_scale();
    let row_h = DIFF_ROW_H * sc;
    let t_cap = T_CAP * sc;
    let t_meta = T_META * sc;
    let num_w = (34.0 * sc).round();
    let sign_w = (16.0 * sc).round();
    let l = &p.line;
    if l.sign == '@' {
        return container(t(l.text.clone(), t_cap, FG_3).font(MONO))
            .padding([0.0, SP3])
            .height(Length::Fixed(row_h))
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(DIFF_HUNK_BG)),
                ..Default::default()
            })
            .into();
    }

    let (row_bg, gutter_bg, sign_color) = match l.sign {
        '+' => (Some(DIFF_POS_BG), Some(DIFF_POS_GUTTER), POS),
        '-' => (Some(DIFF_NEG_BG), Some(DIFF_NEG_GUTTER), NEG),
        _ => (None, None, FG_3),
    };

    let old_s = l.old_no.map_or_else(String::new, |n| n.to_string());
    let new_s = l.new_no.map_or_else(String::new, |n| n.to_string());
    let mut gutter_row = row![
        container(t(old_s, t_cap, SYN_COMMENT).font(MONO))
            .width(num_w)
            .align_x(Alignment::End),
        container(t(new_s, t_cap, SYN_COMMENT).font(MONO))
            .width(num_w)
            .align_x(Alignment::End),
    ]
    .spacing(SP1)
    .align_y(Alignment::Center);
    if let (Some(cb), Some((ln, side))) = (on_comment_line, line_target(l)) {
        gutter_row = gutter_row.push(
            iced::widget::mouse_area(
                container(t("+", t_cap, FG_3).font(MONO_SEMI))
                    .width(sign_w)
                    .height(Length::Fixed(row_h))
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
            )
            .interaction(iced::mouse::Interaction::Pointer)
            .on_press(cb(ln, side)),
        );
    }
    let gutter = container(gutter_row)
        .padding([0.0, SP1 + SP_XS])
        .height(Length::Fixed(row_h))
        .align_y(Alignment::Center)
        .style(move |_| container::Style {
            background: gutter_bg.map(Background::Color),
            ..Default::default()
        });

    let sign_cell = container(t(l.sign.to_string(), t_meta, sign_color).font(MONO_SEMI))
        .width(sign_w)
        .height(Length::Fixed(row_h))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center);

    let code_cell: Element<'a, M> = if p.spans.is_empty() {
        t(" ", t_meta, FG).font(MONO).into()
    } else {
        rich_text(p.spans.as_slice())
            .size(t_meta)
            .wrapping(Wrapping::None)
            .into()
    };

    container(
        row![
            gutter,
            sign_cell,
            container(code_cell)
                .padding([0.0, SP2])
                .height(Length::Fixed(row_h))
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .clip(true),
        ]
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .height(Length::Fixed(row_h))
    .width(Length::Fill)
    .style(move |_| container::Style {
        background: row_bg.map(Background::Color),
        ..Default::default()
    })
    .into()
}

fn render_precomputed_split_row<'a, M: Clone + 'a>(
    lines: &'a [PrecomputedLine],
    pair: SplitIndex,
    on_comment_line: Option<&dyn Fn(u32, &'static str) -> M>,
) -> Element<'a, M> {
    let sc = crate::components::content_scale();
    let row_h = DIFF_ROW_H * sc;
    let t_cap = T_CAP * sc;
    let t_meta = T_META * sc;
    let num_w = (34.0 * sc).round();
    let sign_w = (14.0 * sc).round();
    let cell = |idx: Option<usize>, is_right: bool| -> Element<'a, M> {
        let Some(p) = idx.and_then(|i| lines.get(i)) else {
            return container(t(" ", t_meta, FG_3).font(MONO))
                .width(Length::FillPortion(1))
                .height(Length::Fixed(row_h))
                .padding([0.0, SP2])
                .into();
        };
        let l = &p.line;
        let (row_bg, gutter_bg, sign_color, num) = match l.sign {
            '+' => (Some(DIFF_POS_BG), Some(DIFF_POS_GUTTER), POS, l.new_no),
            '-' => (Some(DIFF_NEG_BG), Some(DIFF_NEG_GUTTER), NEG, l.old_no),
            _ => (None, None, FG_3, if is_right { l.new_no } else { l.old_no }),
        };
        let n_s = num.map_or_else(String::new, |n| n.to_string());
        let gutter_inner: Element<'a, M> =
            match (on_comment_line, num.and_then(|n| u32::try_from(n).ok())) {
                (Some(cb), Some(ln)) => iced::widget::mouse_area(
                    container(t(n_s, t_cap, SYN_COMMENT).font(MONO))
                        .width(num_w)
                        .height(Length::Fixed(row_h))
                        .align_x(Alignment::End)
                        .align_y(Alignment::Center),
                )
                .interaction(iced::mouse::Interaction::Pointer)
                .on_press(cb(ln, if is_right { "RIGHT" } else { "LEFT" }))
                .into(),
                _ => container(t(n_s, t_cap, SYN_COMMENT).font(MONO))
                    .width(num_w)
                    .height(Length::Fixed(row_h))
                    .align_x(Alignment::End)
                    .align_y(Alignment::Center)
                    .into(),
            };
        let gutter = container(gutter_inner)
            .padding([0.0, SP1])
            .style(move |_| container::Style {
                background: gutter_bg.map(Background::Color),
                ..Default::default()
            });
        let sign = container(t(l.sign.to_string(), t_meta, sign_color).font(MONO_SEMI))
            .width(sign_w)
            .height(Length::Fixed(row_h))
            .align_x(Alignment::Center)
            .align_y(Alignment::Center);
        let code: Element<'a, M> = if p.spans.is_empty() {
            t(" ", t_meta, FG).font(MONO).into()
        } else {
            rich_text(p.spans.as_slice())
                .size(t_meta)
                .wrapping(Wrapping::None)
                .into()
        };
        container(
            row![
                gutter,
                sign,
                container(code)
                    .padding([0.0, SP1 + SP_XS])
                    .height(Length::Fixed(row_h))
                    .align_y(Alignment::Center)
                    .width(Length::Fill)
                    .clip(true),
            ]
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .width(Length::FillPortion(1))
        .height(Length::Fixed(row_h))
        .style(move |_| container::Style {
            background: row_bg.map(Background::Color),
            ..Default::default()
        })
        .into()
    };

    match pair {
        SplitIndex::Hunk(i) => container(t(lines[i].line.text.clone(), t_cap, FG_3).font(MONO))
            .padding([0.0, SP3])
            .height(Length::Fixed(row_h))
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(DIFF_HUNK_BG)),
                ..Default::default()
            })
            .into(),
        SplitIndex::Both(i) => row![
            cell(Some(i), false),
            container(space::vertical())
                .width(1)
                .height(Length::Fixed(row_h))
                .style(|_| container::Style {
                    background: Some(Background::Color(LINE)),
                    ..Default::default()
                }),
            cell(Some(i), true),
        ]
        .height(Length::Fixed(row_h))
        .width(Length::Fill)
        .into(),
        SplitIndex::Side { left, right } => row![
            cell(left, false),
            container(space::vertical())
                .width(1)
                .height(Length::Fixed(row_h))
                .style(|_| container::Style {
                    background: Some(Background::Color(LINE)),
                    ..Default::default()
                }),
            cell(right, true),
        ]
        .height(Length::Fixed(row_h))
        .width(Length::Fill)
        .into(),
    }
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
    view_diff_with_renderer(lines, opts, span_fn, default_diff_spans)
}

/// Renders a diff with both a custom span highlighter and a custom span-to-element renderer
/// (used by the headless feed to render rows with `SelectableRich`).
pub fn view_diff_with_renderer<'a, M: 'a, F, R>(
    lines: &[DiffLine],
    opts: DiffRenderOpts<'a>,
    span_fn: F,
    render_spans: R,
) -> Element<'a, M>
where
    F: Fn(&str, &str) -> Vec<Span<'static, ()>>,
    R: Fn(Vec<Span<'static, ()>>) -> Element<'a, M>,
{
    match opts.mode {
        DiffViewMode::Unified => {
            unified_diff_rows(lines, opts.shown, opts.lang, &span_fn, &render_spans)
        }
        DiffViewMode::Split => {
            split_diff_rows(lines, opts.shown, opts.lang, &span_fn, &render_spans)
        }
    }
}

/// Renders a [`PrecomputedDiff`] in non-virtualized feed layout with the exact same gutters,
/// padding, line cap (`shown`), and truncation footer as [`view_diff_with_renderer`], without
/// re-running `syntect` on every frame.
pub fn view_precomputed_diff_with_renderer<'a, M: 'a, R>(
    diff: &PrecomputedDiff,
    shown: usize,
    mode: DiffViewMode,
    render_spans: R,
) -> Element<'a, M>
where
    R: Fn(Vec<Span<'static, ()>>) -> Element<'a, M>,
{
    match mode {
        DiffViewMode::Unified => precomputed_unified_rows(diff, shown, &render_spans),
        DiffViewMode::Split => precomputed_split_rows(diff, shown, &render_spans),
    }
}

fn precomputed_unified_rows<'a, M: 'a, R>(
    diff: &PrecomputedDiff,
    shown: usize,
    render_spans: &R,
) -> Element<'a, M>
where
    R: Fn(Vec<Span<'static, ()>>) -> Element<'a, M>,
{
    let lines = &diff.lines;
    let mut rows: Vec<Element<'a, M>> = Vec::with_capacity(lines.len().min(shown) + 1);

    for p in lines.iter().take(shown) {
        let l = &p.line;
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

        let (row_bg, gutter_bg, sign_color) = match l.sign {
            '+' => (Some(DIFF_POS_BG), Some(DIFF_POS_GUTTER), POS),
            '-' => (Some(DIFF_NEG_BG), Some(DIFF_NEG_GUTTER), NEG),
            _ => (None, None, FG_3),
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

        let code_cell: Element<'a, M> = if l.text.is_empty() || p.spans.is_empty() {
            t(" ", T_META, FG).font(MONO).into()
        } else {
            render_spans(p.spans.clone())
        };

        rows.push(
            container(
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
            })
            .into(),
        );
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

fn precomputed_split_rows<'a, M: 'a, R>(
    diff: &PrecomputedDiff,
    shown: usize,
    render_spans: &R,
) -> Element<'a, M>
where
    R: Fn(Vec<Span<'static, ()>>) -> Element<'a, M>,
{
    let lines = &diff.lines;
    let cap = lines.len().min(shown);
    let owned_split;
    let pairs: &[SplitIndex] = if cap == lines.len() {
        &diff.split
    } else {
        owned_split = build_split_indices(&lines[..cap]);
        &owned_split
    };

    let cell = |idx: Option<usize>, is_right: bool| -> Element<'a, M> {
        let Some(p) = idx.and_then(|i| lines.get(i)) else {
            return container(t(" ", T_META, FG_3).font(MONO))
                .width(Length::FillPortion(1))
                .padding([1.0, SP2])
                .into();
        };
        let l = &p.line;
        let (row_bg, gutter_bg, sign_color, num) = match l.sign {
            '+' => (Some(DIFF_POS_BG), Some(DIFF_POS_GUTTER), POS, l.new_no),
            '-' => (Some(DIFF_NEG_BG), Some(DIFF_NEG_GUTTER), NEG, l.old_no),
            _ => (None, None, FG_3, if is_right { l.new_no } else { l.old_no }),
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
        let code: Element<'a, M> = if l.text.is_empty() || p.spans.is_empty() {
            t(" ", T_META, FG).font(MONO).into()
        } else {
            render_spans(p.spans.clone())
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
    for &p in pairs {
        match p {
            SplitIndex::Hunk(i) => {
                rows.push(
                    container(t(lines[i].line.text.clone(), T_CAP, FG_3).font(MONO))
                        .padding([SP_XS, SP3])
                        .width(Length::Fill)
                        .style(|_| container::Style {
                            background: Some(Background::Color(DIFF_HUNK_BG)),
                            ..Default::default()
                        })
                        .into(),
                );
            }
            SplitIndex::Both(i) => {
                rows.push(
                    row![
                        cell(Some(i), false),
                        container(space::vertical())
                            .width(1)
                            .height(Length::Fill)
                            .style(|_| container::Style {
                                background: Some(Background::Color(LINE)),
                                ..Default::default()
                            }),
                        cell(Some(i), true),
                    ]
                    .height(Length::Shrink)
                    .width(Length::Fill)
                    .into(),
                );
            }
            SplitIndex::Side { left, right } => {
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

fn default_diff_spans<'a, M: 'a>(spans: Vec<Span<'static, ()>>) -> Element<'a, M> {
    rich_text(spans)
        .size(T_META * crate::components::content_scale())
        .line_height(1.4)
        .wrapping(Wrapping::Word)
        .into()
}

/// Applies optional multi-span intra-line word-diff emphasis background over syntax-highlighted
/// spans.
fn emphasized_code_spans<F>(
    lang: &str,
    text: &str,
    emphasis: &[Range<usize>],
    word_bg: Color,
    span_fn: &F,
) -> Vec<Span<'static, ()>>
where
    F: Fn(&str, &str) -> Vec<Span<'static, ()>>,
{
    apply_emphasis_to_spans(span_fn(lang, text), emphasis, word_bg)
}

fn apply_emphasis_to_spans(
    base: Vec<Span<'static, ()>>,
    emphasis: &[Range<usize>],
    word_bg: Color,
) -> Vec<Span<'static, ()>> {
    if emphasis.is_empty() {
        return base;
    }
    let mut out = Vec::with_capacity(base.len() + emphasis.len() * 2);
    let mut pos = 0usize;
    for sp in base {
        let len = sp.text.len();
        let start = pos;
        let end = pos + len;
        pos = end;
        let s_str = sp.text.as_ref();
        let mut cursor = 0usize;
        for em in emphasis {
            if em.end <= start || em.start >= end {
                continue;
            }
            let hi_start = em.start.saturating_sub(start).max(cursor);
            let hi_end = (em.end - start).min(len);
            if hi_start > cursor
                && s_str.is_char_boundary(cursor)
                && s_str.is_char_boundary(hi_start)
            {
                out.push(Span {
                    text: s_str[cursor..hi_start].to_string().into(),
                    ..sp.clone()
                });
            }
            if hi_start < hi_end
                && s_str.is_char_boundary(hi_start)
                && s_str.is_char_boundary(hi_end)
            {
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
                cursor = hi_end;
            }
        }
        if cursor == 0 {
            out.push(sp);
        } else if cursor < len && s_str.is_char_boundary(cursor) {
            out.push(Span {
                text: s_str[cursor..].to_string().into(),
                ..sp
            });
        }
    }
    out
}

fn unified_diff_rows<'a, M: 'a, F, R>(
    lines: &[DiffLine],
    shown: usize,
    lang: &str,
    span_fn: &F,
    render_spans: &R,
) -> Element<'a, M>
where
    F: Fn(&str, &str) -> Vec<Span<'static, ()>>,
    R: Fn(Vec<Span<'static, ()>>) -> Element<'a, M>,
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
            render_spans(emphasized_code_spans(
                lang,
                &l.text,
                &l.emphasis,
                word_bg,
                span_fn,
            ))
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

fn split_diff_rows<'a, M: 'a, F, R>(
    lines: &[DiffLine],
    shown: usize,
    lang: &str,
    span_fn: &F,
    render_spans: &R,
) -> Element<'a, M>
where
    F: Fn(&str, &str) -> Vec<Span<'static, ()>>,
    R: Fn(Vec<Span<'static, ()>>) -> Element<'a, M>,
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
            render_spans(emphasized_code_spans(
                lang,
                &l.text,
                &l.emphasis,
                word_bg,
                span_fn,
            ))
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
    view_markdown_diff_with(raw_lines, default_diff_spans)
}

/// Renders a fenced Markdown `diff` block using a custom span-to-element renderer.
pub fn view_markdown_diff_with<'a, M: 'a, R>(
    raw_lines: &[String],
    render_spans: R,
) -> Element<'a, M>
where
    R: Fn(Vec<Span<'static, ()>>) -> Element<'a, M>,
{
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
            container(render_spans(vec![Span::new(display).font(font).color(fg)]))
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
