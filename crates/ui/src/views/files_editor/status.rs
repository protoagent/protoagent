//! The editor's status bar.

use super::*;
use iced::widget::row;

pub(in crate::views) fn editor_status_bar<'a>(app: &'a App, tab: &'a OpenFileTab) -> El<'a> {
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
                        "{n} problems · L{}: {}",
                        first.range.start.line + 1,
                        super::short(&first.message, 32)
                    )
                };
                let open = app.files.editor.problems_open;
                let bg = if open { PICKED } else { CANVAS };
                let diag_pill = button(mono(summary, T_CAP, FG))
                    .padding([1.0, SP1])
                    .style(move |_, _| button::Style {
                        background: Some(bg.into()),
                        border: edge(LINE, R_S),
                        ..Default::default()
                    })
                    .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::ToggleProblems)));
                left_row = left_row.push(t("·", T_CAP, FG_3)).push(diag_pill);
            }

            let mut right_row = Row::new().spacing(SP2).align_y(Alignment::Center);
            if let Some(srv) = doc.lsp_server {
                let label = match app.files.editor.lsp.progress_for(srv) {
                    Some(p) => format!("LSP: {srv} · {}", super::short(p, 24)),
                    None => format!("LSP: {srv}"),
                };
                right_row = right_row
                    .push(boxed(mono(label, T_CAP, FG_2), RAISED, LINE, R_S).padding([1.0, SP1]));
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
        TabBody::Svg { size, .. } => row![
            mono("SVG vector", T_CAP, FG_2),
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

/// Collapsible Problems drawer listing config + LSP diagnostics for the active text tab.
pub(in crate::views) fn problems_drawer<'a>(app: &'a App, tab: &'a OpenFileTab) -> El<'a> {
    if !app.files.editor.problems_open {
        return space::horizontal().width(0).into();
    }
    let Some(doc) = tab.text_doc() else {
        return space::horizontal().width(0).into();
    };
    if doc.diagnostics.is_empty() {
        return space::horizontal().width(0).into();
    }

    let head = container(
        row![
            semi(format!("Problems ({})", doc.diagnostics.len()), T_CAP, FG),
            space::horizontal(),
            icon_btn_s(
                ICON_CLOSE,
                Kind::Quiet,
                Msg::Files(FilesMsg::Editor(EditorMsg::ToggleProblems)),
            ),
        ]
        .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .width(Length::Fill)
    .style(|_| surface(RAISED, LINE, 0.0));

    let mut list = Column::new().spacing(1).padding(SP1);
    for d in doc.diagnostics.iter().take(100) {
        let line = d.range.start.line as usize;
        let col = d.range.start.character as usize;
        let sev = match d.severity {
            iced_code_editor::DiagnosticSeverity::Error => "E",
            iced_code_editor::DiagnosticSeverity::Warning => "W",
            iced_code_editor::DiagnosticSeverity::Information => "I",
            iced_code_editor::DiagnosticSeverity::Hint => "H",
        };
        let path = tab.key.path.clone();
        let row_btn = button(
            row![
                mono(sev, T_CAP, FG),
                mono(format!("L{}:{}", line + 1, col + 1), T_CAP, FG_3),
                components::fit(d.message.clone(), T_CAP, FG_2, theme::SANS),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([2.0, SP2])
        .style(|_, st| button::Style {
            background: Some(
                if matches!(st, button::Status::Hovered | button::Status::Pressed) {
                    RAISED
                } else {
                    CANVAS
                }
                .into(),
            ),
            border: edge(CANVAS, R_S),
            ..Default::default()
        })
        .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::OpenAtLine {
            path,
            line,
            col,
        })));
        list = list.push(row_btn);
    }

    let body = scrollable(list).width(Length::Fill).height(Length::Shrink);

    iced::widget::column![
        hline(),
        head,
        hline(),
        container(body).max_height(150.0).width(Length::Fill),
    ]
    .width(Length::Fill)
    .into()
}
