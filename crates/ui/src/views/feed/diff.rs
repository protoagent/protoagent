//! Rich unified/split diff cards for the headless feed (`Edit`, `MultiEdit`, `Write`, permission
//! previews, and Markdown `diff` fences), delegating core diff math and row/split rendering to
//! [`protoagent_ui_lib::diff_model`] and [`protoagent_ui_lib::components::diff`].

use super::current_selection;
use super::fs;
use super::highlight::{code_spans, lang_from_path};
use super::selectable::selectable_rich;
use crate::views::El;
use crate::{Msg, TermMsg};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{column, container, mouse_area, row, space};
use iced::{Alignment, Background, Border, Color, Length, Padding};
use protoagent_core::feed::{diff_lines, PatchHunk};
use protoagent_ui_lib::components::{
    chevron, icon, icon_btn_s, state_mark, surface, t, view_diff_with_renderer,
    view_markdown_diff_with, DiffRenderOpts, Kind, ICON_COPY, ICON_EXTERNAL, ICON_FILE_DIFF,
    ICON_VIEW_COLS,
};
use protoagent_ui_lib::diff_model::mark_word_diffs;
pub(crate) use protoagent_ui_lib::diff_model::{diff_stats, split_path, DiffLine, DiffViewMode};
use protoagent_ui_lib::theme::{
    DEPTH, FG, FG_2, FG_3, LINE, MONO, MONO_SEMI, NEG, POS, RAISED, R_M, R_S, SP1, SP2, SP_XS,
    T_CAP, T_META,
};
use serde_json::Value;

/// Build numbered diff lines from `structuredPatch` when present (real file line numbers),
/// falling back to `diff_lines(tool, input)` when the tool is still pending/running.
pub(crate) fn diff_from_tool(tool: &str, input: &Value, patch: &[PatchHunk]) -> Vec<DiffLine> {
    let mut lines = if !patch.is_empty() {
        from_hunks(patch)
    } else {
        numbered_diff(tool, input)
    };
    mark_word_diffs(&mut lines);
    lines
}

/// Build numbered diff lines for `Edit`, `MultiEdit`, or `Write` from tool input (1-based).
pub(crate) fn numbered_diff(tool: &str, input: &Value) -> Vec<DiffLine> {
    let raw = diff_lines(tool, input);
    let mut old_n = 1usize;
    let mut new_n = 1usize;
    let mut lines: Vec<DiffLine> = raw
        .into_iter()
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
        .collect();
    mark_word_diffs(&mut lines);
    lines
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
/// file path, `+N −M` counts, Unified/Split toggle, copy button, and tinted syntax-highlighted body.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tool_diff_card<'a>(
    state: crate::data::SessionState,
    tool_name: &str,
    file_path: &str,
    lines: &[DiffLine],
    shown: usize,
    open: bool,
    split: bool,
    on_toggle: Msg,
    on_split: Msg,
    on_open: Option<Msg>,
) -> El<'a> {
    let (added, removed) = diff_stats(lines);
    let (dir, name) = split_path(file_path);
    let lang = lang_from_path(file_path);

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

    let copy_text: String = lines
        .iter()
        .filter(|l| l.sign != '@')
        .map(|l| format!("{}{}", l.sign, l.text))
        .collect::<Vec<_>>()
        .join("\n");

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
        .push(icon_btn_s(
            ICON_COPY,
            Kind::Quiet,
            Msg::Term(TermMsg::FeedCopy(copy_text)),
        ));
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

    if !open {
        return container(header)
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_M))
            .into();
    }

    let mode = if split {
        DiffViewMode::Split
    } else {
        DiffViewMode::Unified
    };
    let body = view_diff_with_renderer(
        lines,
        DiffRenderOpts { lang, shown, mode },
        code_spans,
        render_diff_spans,
    );
    let divider = container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE)),
            ..Default::default()
        });

    container(column![header, divider, body])
        .width(Length::Fill)
        .clip(true)
        .style(|_| surface(DEPTH, LINE, R_M))
        .into()
}

/// Embedded diff preview inside an `Allow Edit?` / `Allow Write?` permission card.
pub(crate) fn inline_diff<'a>(file_path: &str, lines: &[DiffLine], shown: usize) -> El<'a> {
    let lang = lang_from_path(file_path);
    container(view_diff_with_renderer(
        lines,
        DiffRenderOpts {
            lang,
            shown,
            mode: DiffViewMode::Unified,
        },
        code_spans,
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
