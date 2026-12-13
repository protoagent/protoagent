//! The editor's status bar.

use super::*;
use iced::widget::row;

pub(in crate::views) fn editor_status_bar(tab: &OpenFileTab) -> El<'_> {
    let content: El<'_> = match &tab.body {
        TabBody::Text(doc) => {
            let (line, col) = doc.editor.cursor_position();
            let state = if doc.saving {
                "Saving…"
            } else if doc.deleted_on_disk {
                "Deleted on disk"
            } else if doc.is_dirty() {
                "Modified"
            } else {
                "Saved"
            };
            let vim_label = match doc.editor.vim_mode() {
                Some(m) => format!("VIM: {m:?}"),
                None => "Vim".to_string(),
            };
            let vim_pill = button(mono(
                vim_label,
                T_CAP,
                if doc.editor.vim_enabled() { FG } else { FG_3 },
            ))
            .padding([1.0, SP1])
            .style(move |_, _| button::Style {
                background: Some(
                    if doc.editor.vim_enabled() {
                        PICKED
                    } else {
                        CANVAS
                    }
                    .into(),
                ),
                border: edge(LINE, R_S),
                ..Default::default()
            })
            .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::ToggleVim)));

            let mut left_row = row![
                mono(format!("Ln {}, Col {}", line + 1, col + 1), T_CAP, FG_2),
                t("·", T_CAP, FG_3),
                t(state, T_CAP, if doc.is_dirty() { FG } else { FG_3 }),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);

            if let Some(git) = doc.git_diff.as_ref().filter(|g| g.tracked) {
                let changed = git.added + git.modified + git.deleted;
                if changed > 0 {
                    let mut parts = Vec::new();
                    if git.added > 0 {
                        parts.push(format!("+{}", git.added));
                    }
                    if git.modified > 0 {
                        parts.push(format!("~{}", git.modified));
                    }
                    if git.deleted > 0 {
                        parts.push(format!("-{}", git.deleted));
                    }
                    let active = doc.diff_view.as_ref().is_some_and(|d| !d.is_conflict);
                    let bg = if active { PICKED } else { CANVAS };
                    let git_pill = button(mono(format!("Git {}", parts.join(" ")), T_CAP, FG_2))
                        .padding([1.0, SP1])
                        .style(move |_, _| button::Style {
                            background: Some(bg.into()),
                            border: edge(LINE, R_S),
                            ..Default::default()
                        })
                        .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::ShowGitDiff)));
                    left_row = left_row.push(t("·", T_CAP, FG_3)).push(git_pill);
                }
            }

            if let Some(first) = doc.diagnostics.first() {
                let n = doc.diagnostics.len();
                let summary = if n == 1 {
                    format!(
                        "L{}: {}",
                        first.range.start.line + 1,
                        super::short(&first.message, 48)
                    )
                } else {
                    format!(
                        "{n} syntax errors · L{}: {}",
                        first.range.start.line + 1,
                        super::short(&first.message, 32)
                    )
                };
                left_row = left_row
                    .push(t("·", T_CAP, FG_3))
                    .push(mono(summary, T_CAP, FG));
            }

            let mut right_row = Row::new().spacing(SP2).align_y(Alignment::Center);
            if let Some(srv) = doc.lsp_server {
                right_row = right_row.push(
                    boxed(mono(format!("LSP: {srv}"), T_CAP, FG_2), RAISED, LINE, R_S)
                        .padding([1.0, SP1]),
                );
            }
            right_row = right_row
                .push(vim_pill)
                .push(mono(doc.editor.syntax_name(), T_CAP, FG_2))
                .push(t("·", T_CAP, FG_3))
                .push(mono(format_size(doc.size), T_CAP, FG_3))
                .push(t("·", T_CAP, FG_3))
                .push(mono("UTF-8", T_CAP, FG_3));

            row![left_row, space::horizontal(), right_row]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .into()
        }
        TabBody::LargeText { total_size, .. } => row![
            t("Read-only (paged)", T_CAP, FG_2),
            space::horizontal(),
            mono(format_size(*total_size), T_CAP, FG_3),
            t("·", T_CAP, FG_3),
            mono("UTF-8", T_CAP, FG_3),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into(),
        TabBody::Image {
            size,
            width,
            height,
            ..
        } => row![
            mono(format!("{width} x {height} px"), T_CAP, FG_2),
            space::horizontal(),
            mono(format_size(*size), T_CAP, FG_3),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into(),
        TabBody::Unsupported { size, .. } => row![
            t("Read-only", T_CAP, FG_3),
            space::horizontal(),
            mono(format_size(*size), T_CAP, FG_3),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into(),
        TabBody::Loading => t("Loading…", T_CAP, FG_3).into(),
        TabBody::Error(_) => t("Error", T_CAP, FG_3).into(),
    };

    container(content)
        .padding([SP1, SP2])
        .width(Length::Fill)
        .into()
}
