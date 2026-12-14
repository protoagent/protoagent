//! Rich unified diff view for the headless feed (`Edit`, `MultiEdit`, `Write`, permission previews,
//! and Markdown `diff` fences): file header with `+N −M` counts, real file line numbers from
//! `structuredPatch`, intra-line word-diff highlights, tinted rows, and per-language syntax spans.

use super::highlight::{code_spans, lang_from_path};
use crate::views::El;
use crate::{Msg, TermMsg};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{column, container, mouse_area, rich_text, row, space, Column};
use iced::{Alignment, Background, Border, Color, Length, Padding};
use protoagent_core::feed::{diff_lines, PatchHunk};
use protoagent_ui_lib::components::{
    chevron, icon, icon_btn_s, state_mark, surface, t, Kind, ICON_COPY, ICON_EXTERNAL,
    ICON_FILE_DIFF, ICON_VIEW_COLS,
};
use protoagent_ui_lib::theme::{
    CANVAS, DEPTH, DIFF_HUNK_BG, DIFF_NEG_BG, DIFF_NEG_GUTTER, DIFF_NEG_WORD, DIFF_POS_BG,
    DIFF_POS_GUTTER, DIFF_POS_WORD, FG, FG_2, FG_3, LINE, MONO, MONO_SEMI, NEG, POS, RAISED, R_M,
    R_S, SP1, SP2, SP3, SP_XS, SYN_COMMENT, T_CAP, T_META,
};
use serde_json::Value;
use std::ops::Range;

/// One line of a unified diff (or a hunk separator header).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffLine {
    pub old_no: Option<usize>,
    pub new_no: Option<usize>,
    pub sign: char,
    pub text: String,
    /// Optional byte range inside `text` to emphasize with an intra-line word-diff tint.
    pub emphasis: Option<Range<usize>>,
}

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
                    emphasis: None,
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
                    emphasis: None,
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
                    emphasis: None,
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
                emphasis: None,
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
                        emphasis: None,
                    });
                    old_n += 1;
                }
                '+' => {
                    out.push(DiffLine {
                        old_no: None,
                        new_no: Some(new_n),
                        sign,
                        text: rest.to_string(),
                        emphasis: None,
                    });
                    new_n += 1;
                }
                _ => {
                    out.push(DiffLine {
                        old_no: Some(old_n),
                        new_no: Some(new_n),
                        sign: ' ',
                        text: rest.to_string(),
                        emphasis: None,
                    });
                    old_n += 1;
                    new_n += 1;
                }
            }
        }
    }
    out
}

/// Pair consecutive `-` and `+` blocks and mark the differing middle span on each paired line.
fn mark_word_diffs(lines: &mut [DiffLine]) {
    let mut i = 0;
    while i < lines.len() {
        if lines[i].sign != '-' {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < lines.len() && lines[i].sign == '-' {
            i += 1;
        }
        let del_end = i;
        let add_start = i;
        while i < lines.len() && lines[i].sign == '+' {
            i += 1;
        }
        let add_end = i;
        let pairs = (del_end - del_start).min(add_end - add_start);
        for p in 0..pairs {
            let (old_r, new_r) =
                changed_ranges(&lines[del_start + p].text, &lines[add_start + p].text);
            lines[del_start + p].emphasis = old_r;
            lines[add_start + p].emphasis = new_r;
        }
    }
}

/// Find the changed middle byte range of two similar lines by stripping shared prefix and suffix.
fn changed_ranges(old: &str, new: &str) -> (Option<Range<usize>>, Option<Range<usize>>) {
    if old == new || old.is_empty() || new.is_empty() {
        return (None, None);
    }
    let a: Vec<(usize, char)> = old.char_indices().collect();
    let b: Vec<(usize, char)> = new.char_indices().collect();
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre].1 == b[pre].1 {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre
        && suf < b.len() - pre
        && a[a.len() - 1 - suf].1 == b[b.len() - 1 - suf].1
    {
        suf += 1;
    }
    // Only highlight if there is meaningful shared context (at least 3 chars).
    if pre + suf < 3 {
        return (None, None);
    }
    let to_range =
        |s: &str, chars: &[(usize, char)], pre: usize, suf: usize| -> Option<Range<usize>> {
            let start = if pre < chars.len() {
                chars[pre].0
            } else {
                s.len()
            };
            let end = if suf == 0 {
                s.len()
            } else {
                chars[chars.len() - suf].0
            };
            (start < end).then_some(start..end)
        };
    (to_range(old, &a, pre, suf), to_range(new, &b, pre, suf))
}

/// Count `(added, removed)` lines in a diff.
pub(crate) fn diff_stats(lines: &[DiffLine]) -> (usize, usize) {
    let mut added = 0;
    let mut removed = 0;
    for l in lines {
        match l.sign {
            '+' => added += 1,
            '-' => removed += 1,
            _ => {}
        }
    }
    (added, removed)
}

/// Split a path into `(dir_prefix, file_name)` for high-contrast file headers.
pub(crate) fn split_path(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(idx) => (&path[..=idx], &path[idx + 1..]),
        None => ("", path),
    }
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
        path_text = path_text.push(t(dir.to_string(), T_META, FG_3).font(MONO));
    }
    path_text = path_text.push(t(name.to_string(), T_META, FG).font(MONO_SEMI));

    let path_row = row![
        chevron(open),
        state_mark(state),
        icon(ICON_FILE_DIFF, 13.0, FG_3),
        t(tool_name.to_string(), T_META, FG_2).font(MONO_SEMI),
        path_text,
    ]
    .spacing(SP1 + SP_XS)
    .align_y(Alignment::Center);

    let mut stats = row![].spacing(SP1).align_y(Alignment::Center);
    if added > 0 {
        stats = stats.push(t(format!("+{added}"), T_CAP, POS).font(MONO_SEMI));
    }
    if removed > 0 {
        stats = stats.push(t(format!("−{removed}"), T_CAP, NEG).font(MONO_SEMI));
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

    let body = if split {
        split_diff_rows(lines, shown, lang)
    } else {
        diff_rows(lines, shown, lang)
    };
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
    container(diff_rows(lines, shown, lang))
        .width(Length::Fill)
        .clip(true)
        .style(|_| surface(DEPTH, LINE, R_S))
        .into()
}

/// Apply optional intra-line word-diff emphasis background over syntax-highlighted spans.
fn emphasized_code_spans(
    lang: &str,
    text: &str,
    emphasis: Option<&Range<usize>>,
    word_bg: Color,
) -> Vec<Span<'static, ()>> {
    let base = code_spans(lang, text);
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

/// Render unified diff lines with tinted row backgrounds, dual-column line-number gutter,
/// intra-line word-diff highlights, and syntax spans.
fn diff_rows<'a>(lines: &[DiffLine], shown: usize, lang: &str) -> El<'a> {
    let mut rows: Vec<El<'a>> = Vec::with_capacity(lines.len().min(shown) + 1);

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

        let code_cell: El<'a> = if l.text.is_empty() {
            t(" ", T_META, FG).font(MONO).into()
        } else {
            rich_text(emphasized_code_spans(
                lang,
                &l.text,
                l.emphasis.as_ref(),
                word_bg,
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

/// Side-by-side Split diff rows: pairs consecutive `-` and `+` blocks onto left/right halves.
fn split_diff_rows<'a>(lines: &[DiffLine], shown: usize, lang: &str) -> El<'a> {
    enum Pair<'b> {
        Hunk(&'b DiffLine),
        Both(&'b DiffLine),
        Side(Option<&'b DiffLine>, Option<&'b DiffLine>),
    }

    let capped = &lines[..lines.len().min(shown)];
    let mut pairs: Vec<Pair<'_>> = Vec::with_capacity(capped.len());
    let mut i = 0;
    while i < capped.len() {
        match capped[i].sign {
            '@' => {
                pairs.push(Pair::Hunk(&capped[i]));
                i += 1;
            }
            ' ' => {
                pairs.push(Pair::Both(&capped[i]));
                i += 1;
            }
            '-' => {
                let d0 = i;
                while i < capped.len() && capped[i].sign == '-' {
                    i += 1;
                }
                let d1 = i;
                let a0 = i;
                while i < capped.len() && capped[i].sign == '+' {
                    i += 1;
                }
                let a1 = i;
                let n = (d1 - d0).max(a1 - a0);
                for k in 0..n {
                    let left = (d0 + k < d1).then(|| &capped[d0 + k]);
                    let right = (a0 + k < a1).then(|| &capped[a0 + k]);
                    pairs.push(Pair::Side(left, right));
                }
            }
            '+' => {
                pairs.push(Pair::Side(None, Some(&capped[i])));
                i += 1;
            }
            _ => {
                pairs.push(Pair::Both(&capped[i]));
                i += 1;
            }
        }
    }

    let cell = |line: Option<&DiffLine>, is_right: bool| -> El<'a> {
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
        let code: El<'a> = if l.text.is_empty() {
            t(" ", T_META, FG).font(MONO).into()
        } else {
            rich_text(emphasized_code_spans(
                lang,
                &l.text,
                l.emphasis.as_ref(),
                word_bg,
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

    let mut rows: Vec<El<'a>> = Vec::with_capacity(pairs.len() + 1);
    for p in pairs {
        match p {
            Pair::Hunk(h) => {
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
            Pair::Both(l) => {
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
            Pair::Side(l, r) => {
                rows.push(
                    row![
                        cell(l, false),
                        container(space::vertical())
                            .width(1)
                            .height(Length::Fill)
                            .style(|_| container::Style {
                                background: Some(Background::Color(LINE)),
                                ..Default::default()
                            }),
                        cell(r, true),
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

/// Render a fenced Markdown `diff` block with row tints and hunk header bands.
pub(crate) fn markdown_diff_rows<'a>(raw_lines: &[String]) -> El<'a> {
    let mut rows: Vec<El<'a>> = Vec::with_capacity(raw_lines.len());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_diff_highlights_only_changed_middle_span() {
        let (a, b) = changed_ranges(
            "    let app = App::new();",
            "    let app = App::with_theme();",
        );
        assert_eq!(a.map(|r| &"    let app = App::new();"[r]), Some("new"));
        assert_eq!(
            b.map(|r| &"    let app = App::with_theme();"[r]),
            Some("with_theme")
        );
    }

    #[test]
    fn structured_patch_preserves_real_file_line_numbers() {
        let hunks = vec![PatchHunk {
            old_start: 140,
            new_start: 140,
            lines: vec![
                " fn a() {".into(),
                "-    old();".into(),
                "+    new();".into(),
            ],
        }];
        let lines = diff_from_tool("Edit", &serde_json::json!({}), &hunks);
        assert_eq!(lines[0].sign, '@');
        assert_eq!(lines[1].old_no, Some(140));
        assert_eq!(lines[1].new_no, Some(140));
        assert_eq!(lines[2].old_no, Some(141));
        assert_eq!(lines[2].new_no, None);
        assert_eq!(lines[3].old_no, None);
        assert_eq!(lines[3].new_no, Some(141));
        assert!(lines[2].emphasis.is_some());
        assert!(lines[3].emphasis.is_some());
    }
}
