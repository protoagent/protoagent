//! Rich unified/split diff cards for the headless feed (`Edit`, `MultiEdit`, `Write`, permission
//! previews, and Markdown `diff` fences), delegating core diff math and row/split rendering to
//! [`protoagent_ui_lib::diff_model`] and [`protoagent_ui_lib::components::diff`].

use super::current_selection;
use super::fs;
use super::highlight::{code_lines_spans, lang_from_path};
use super::selectable::selectable_rich;
use crate::views::El;
use crate::Msg;
use iced::widget::text::{Span, Wrapping};
use iced::widget::{column, container, mouse_area, row, space};
use iced::{Alignment, Background, Border, Color, Length, Padding};
use protoagent_core::feed::{diff_lines_for, PatchHunk, ToolKind};
use protoagent_ui_lib::components::ICON_COPY;
use protoagent_ui_lib::components::{
    chevron, icon, icon_btn_s, state_mark, surface, t, view_markdown_diff_with,
    view_precomputed_diff_with_renderer, Kind, PrecomputedDiff, ICON_EXTERNAL, ICON_FILE_DIFF,
    ICON_VIEW_COLS,
};
use protoagent_ui_lib::diff_model::mark_word_diffs;
pub(crate) use protoagent_ui_lib::diff_model::{split_path, DiffLine, DiffViewMode};
use protoagent_ui_lib::theme::{
    DEPTH, FG, FG_2, FG_3, LINE, MONO, MONO_SEMI, NEG, POS, RAISED, R_M, R_S, SP1, SP2, SP_XS,
    T_CAP, T_META,
};
use serde_json::Value;

#[cfg(test)]
thread_local! {
    pub(super) static WORD_DIFF_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn run_mark_word_diffs(lines: &mut [DiffLine]) {
    #[cfg(test)]
    WORD_DIFF_CALLS.with(|c| c.set(c.get() + 1));
    mark_word_diffs(lines);
}

/// Build numbered diff lines from `structuredPatch` when present (real file line numbers),
/// falling back to `diff_lines_for(kind, input)` when the tool is still pending/running.
/// Runs intra-line word diffing exactly once.
pub(crate) fn diff_from_tool(
    kind: ToolKind,
    tool: &str,
    input: &Value,
    patch: &[PatchHunk],
) -> Vec<DiffLine> {
    let mut lines = if !patch.is_empty() {
        from_hunks(patch)
    } else {
        numbered_diff_raw(kind, tool, input)
    };
    run_mark_word_diffs(&mut lines);
    lines
}

/// Precompute syntax-highlighted diff lines and split indices for an expanded tool card.
pub(crate) fn precompute_tool_diff(
    kind: ToolKind,
    tool: &str,
    input: &Value,
    patch: &[PatchHunk],
    file_path: &str,
) -> PrecomputedDiff {
    let lines = diff_from_tool(kind, tool, input, patch);
    if lines.is_empty() {
        return PrecomputedDiff::default();
    }
    let lang = lang_from_path(file_path);
    PrecomputedDiff::new_with_highlighter(lines, lang, code_lines_spans)
}

/// Precompute syntax-highlighted diff lines for a pending permission card.
pub(crate) fn precompute_numbered_diff(
    kind: ToolKind,
    tool: &str,
    input: &Value,
    file_path: &str,
) -> PrecomputedDiff {
    let lines = numbered_diff(kind, tool, input);
    if lines.is_empty() {
        return PrecomputedDiff::default();
    }
    let lang = lang_from_path(file_path);
    PrecomputedDiff::new_with_highlighter(lines, lang, code_lines_spans)
}

/// Lightweight `+added −removed` header stats for a collapsed tool diff card, computed without
/// allocating `Vec<DiffLine>`, running `imara-diff`, `mark_word_diffs`, `syntect`, or `copy_text`.
pub(super) fn tool_diff_header_stats(
    kind: ToolKind,
    tool: &str,
    input: &Value,
    patch: &[PatchHunk],
) -> Option<(usize, usize)> {
    if !patch.is_empty() {
        let mut added = 0usize;
        let mut removed = 0usize;
        let mut any = false;
        for h in patch {
            for raw in &h.lines {
                any = true;
                if raw.starts_with('+') {
                    added += 1;
                } else if raw.starts_with('-') {
                    removed += 1;
                }
            }
        }
        return any.then_some((added, removed));
    }

    match kind.resolve(tool) {
        ToolKind::Write => {
            let n = input["content"]
                .as_str()
                .unwrap_or_default()
                .lines()
                .count();
            (n > 0).then_some((n, 0))
        }
        ToolKind::Edit => {
            if let Some(arr) = input["edits"].as_array() {
                sum_edit_stats(arr)
            } else {
                edit_pair_stats(input)
            }
        }
        ToolKind::Read
        | ToolKind::Search
        | ToolKind::Shell
        | ToolKind::Subagent
        | ToolKind::Ask
        | ToolKind::Plan
        | ToolKind::Fetch
        | ToolKind::Other => None,
    }
}

fn sum_edit_stats(edits: &[Value]) -> Option<(usize, usize)> {
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut any = false;
    for e in edits {
        if let Some((a, r)) = edit_pair_stats(e) {
            any = true;
            added += a;
            removed += r;
        }
    }
    any.then_some((added, removed))
}

fn edit_pair_stats(entry: &Value) -> Option<(usize, usize)> {
    let old = entry["old_string"].as_str().unwrap_or_default();
    let new = entry["new_string"].as_str().unwrap_or_default();
    if old.is_empty() && new.is_empty() {
        return None;
    }
    // Trim shared prefix/suffix lines without allocating a Vec or running LCS.
    let mut o_iter = old.lines();
    let mut n_iter = new.lines();
    let mut added = 0usize;
    let mut removed = 0usize;
    loop {
        match (o_iter.next(), n_iter.next()) {
            (Some(ol), Some(nl)) if ol == nl => continue,
            (Some(_), Some(_)) => {
                // Trim shared suffix from the remaining slices using byte-reversed line iterators.
                let mut o_rem = 1 + o_iter.count();
                let mut n_rem = 1 + n_iter.count();
                let mut o_rev = old.lines().rev();
                let mut n_rev = new.lines().rev();
                let mut common_tail = 0usize;
                let max_tail = o_rem.min(n_rem);
                while common_tail < max_tail {
                    match (o_rev.next(), n_rev.next()) {
                        (Some(ol), Some(nl)) if ol == nl => common_tail += 1,
                        _ => break,
                    }
                }
                o_rem -= common_tail;
                n_rem -= common_tail;
                removed += o_rem;
                added += n_rem;
                break;
            }
            (Some(_), None) => {
                removed += 1 + o_iter.count();
                break;
            }
            (None, Some(_)) => {
                added += 1 + n_iter.count();
                break;
            }
            (None, None) => break,
        }
    }
    Some((added, removed))
}

/// On-demand plain unified diff text for the Copy button (never computed during `view()`).
pub(crate) fn tool_diff_copy_text(
    kind: ToolKind,
    tool: &str,
    input: &Value,
    patch: &[PatchHunk],
) -> String {
    let lines = if !patch.is_empty() {
        from_hunks(patch)
    } else {
        numbered_diff_raw(kind, tool, input)
    };
    let mut out = String::new();
    for l in lines {
        if l.sign == '@' {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push(l.sign);
        out.push_str(&l.text);
    }
    out
}

/// Build numbered diff lines for file edit/write tools from tool input (1-based).
pub(crate) fn numbered_diff(kind: ToolKind, tool: &str, input: &Value) -> Vec<DiffLine> {
    let mut lines = numbered_diff_raw(kind, tool, input);
    run_mark_word_diffs(&mut lines);
    lines
}

fn numbered_diff_raw(kind: ToolKind, tool: &str, input: &Value) -> Vec<DiffLine> {
    let raw = diff_lines_for(kind.resolve(tool), input);
    let mut old_n = 1usize;
    let mut new_n = 1usize;
    raw.into_iter()
        .map(|(sign, text)| match sign {
            '-' => {
                let d = DiffLine {
                    old_no: Some(old_n),
                    new_no: None,
                    sign,
                    text,
                    emphasis: Vec::new(),
                };
                old_n += 1;
                d
            }
            '+' => {
                let d = DiffLine {
                    old_no: None,
                    new_no: Some(new_n),
                    sign,
                    text,
                    emphasis: Vec::new(),
                };
                new_n += 1;
                d
            }
            _ => {
                let d = DiffLine {
                    old_no: Some(old_n),
                    new_no: Some(new_n),
                    sign,
                    text,
                    emphasis: Vec::new(),
                };
                old_n += 1;
                new_n += 1;
                d
            }
        })
        .collect()
}

fn from_hunks(hunks: &[PatchHunk]) -> Vec<DiffLine> {
    let mut out = Vec::new();
    let multi = hunks.len() > 1;
    for (hi, h) in hunks.iter().enumerate() {
        if (multi || h.old_start > 1 || h.new_start > 1) && (hi > 0 || h.old_start > 1) {
            out.push(DiffLine {
                old_no: None,
                new_no: None,
                sign: '@',
                text: format!("@@ -{}, +{} @@", h.old_start, h.new_start),
                emphasis: Vec::new(),
            });
        }
        let mut old_n = h.old_start;
        let mut new_n = h.new_start;
        for raw in &h.lines {
            let (sign, rest) = match raw.chars().next() {
                Some(c @ ('+' | '-' | ' ')) => (c, &raw[c.len_utf8()..]),
                _ => (' ', raw.as_str()),
            };
            match sign {
                '-' => {
                    out.push(DiffLine {
                        old_no: Some(old_n),
                        new_no: None,
                        sign,
                        text: rest.to_string(),
                        emphasis: Vec::new(),
                    });
                    old_n += 1;
                }
                '+' => {
                    out.push(DiffLine {
                        old_no: None,
                        new_no: Some(new_n),
                        sign,
                        text: rest.to_string(),
                        emphasis: Vec::new(),
                    });
                    new_n += 1;
                }
                _ => {
                    out.push(DiffLine {
                        old_no: Some(old_n),
                        new_no: Some(new_n),
                        sign: ' ',
                        text: rest.to_string(),
                        emphasis: Vec::new(),
                    });
                    old_n += 1;
                    new_n += 1;
                }
            }
        }
    }
    out
}

/// A full diff card for a file tool (`Edit`, `MultiEdit`, `Write`): collapsible header with
/// file path, `+N −M` counts, Unified/Split toggle, lazy copy button, and precomputed tinted
/// syntax-highlighted body (skipped completely when collapsed).
#[allow(clippy::too_many_arguments)]
pub(crate) fn tool_diff_card<'a>(
    state: crate::data::SessionState,
    tool_name: &str,
    file_path: &str,
    added: usize,
    removed: usize,
    body: Option<&PrecomputedDiff>,
    shown: usize,
    open: bool,
    split: bool,
    on_toggle: Msg,
    on_split: Msg,
    on_copy: Msg,
    on_open: Option<Msg>,
) -> El<'a> {
    let (dir, name) = split_path(file_path);

    let mut path_text = row![].align_y(Alignment::Center);
    if !dir.is_empty() {
        path_text = path_text.push(t(dir.to_string(), fs(T_META), FG_3).font(MONO));
    }
    path_text = path_text.push(t(name.to_string(), fs(T_META), FG).font(MONO_SEMI));

    let path_row = row![
        chevron(open),
        state_mark(state),
        icon(ICON_FILE_DIFF, 13.0, FG_3),
        t(tool_name.to_string(), fs(T_META), FG_2).font(MONO_SEMI),
        path_text,
    ]
    .spacing(SP1 + SP_XS)
    .align_y(Alignment::Center);

    let mut stats = row![].spacing(SP1).align_y(Alignment::Center);
    if added > 0 {
        stats = stats.push(t(format!("+{added}"), fs(T_CAP), POS).font(MONO_SEMI));
    }
    if removed > 0 {
        stats = stats.push(t(format!("−{removed}"), fs(T_CAP), NEG).font(MONO_SEMI));
    }

    let header_left = mouse_area(
        row![path_row, space::horizontal(), stats]
            .spacing(SP2)
            .align_y(Alignment::Center)
            .width(Length::Fill),
    )
    .on_press(on_toggle)
    .interaction(iced::mouse::Interaction::Pointer);

    let split_kind = if split { Kind::Normal } else { Kind::Quiet };
    let mut header_row = row![header_left].spacing(SP1).align_y(Alignment::Center);
    if let Some(open_msg) = on_open {
        header_row = header_row.push(icon_btn_s(ICON_EXTERNAL, Kind::Quiet, open_msg));
    }
    header_row = header_row
        .push(icon_btn_s(ICON_VIEW_COLS, split_kind, on_split))
        .push(icon_btn_s(ICON_COPY, Kind::Quiet, on_copy));
    let header = container(header_row)
        .padding(Padding::from([SP1 + SP_XS, SP2]))
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(RAISED)),
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: iced::border::Radius {
                    top_left: R_M,
                    top_right: R_M,
                    bottom_right: if open { 0.0 } else { R_M },
                    bottom_left: if open { 0.0 } else { R_M },
                },
            },
            ..Default::default()
        });

    let Some(pre) = body.filter(|_| open) else {
        return container(header)
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_M))
            .into();
    };

    let mode = if split {
        DiffViewMode::Split
    } else {
        DiffViewMode::Unified
    };
    let rendered_body = view_precomputed_diff_with_renderer(pre, shown, mode, render_diff_spans);
    let divider = container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE)),
            ..Default::default()
        });

    container(column![header, divider, rendered_body])
        .width(Length::Fill)
        .clip(true)
        .style(|_| surface(DEPTH, LINE, R_M))
        .into()
}

/// Embedded diff preview inside an `Allow Edit?` / `Allow Write?` permission card.
pub(crate) fn inline_diff<'a>(diff: &PrecomputedDiff, shown: usize) -> El<'a> {
    container(view_precomputed_diff_with_renderer(
        diff,
        shown,
        DiffViewMode::Unified,
        render_diff_spans,
    ))
    .width(Length::Fill)
    .clip(true)
    .style(|_| surface(DEPTH, LINE, R_S))
    .into()
}

/// Render a fenced Markdown `diff` block with row tints and hunk header bands.
pub(crate) fn markdown_diff_rows<'a>(raw_lines: &[String]) -> El<'a> {
    view_markdown_diff_with(raw_lines, render_diff_spans)
}

fn render_diff_spans<'a>(spans: Vec<Span<'static, ()>>) -> El<'a> {
    selectable_rich(spans)
        .selection(current_selection())
        .size(T_META)
        .line_height(1.4)
        .wrapping(Wrapping::Word)
        .into()
}
