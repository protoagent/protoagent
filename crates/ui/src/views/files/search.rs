//! The project-wide search sidebar (Ctrl+Shift+F).

use super::*;
use iced::widget::{column, row};

pub(in crate::views) fn search_sidebar(app: &App, width: Length) -> El<'_> {
    let s = &app.files.search;
    let root = app.files.model.root.trim_end_matches('/');

    let head = container(
        row![
            icon(ICON_SEARCH, 14.0, FG_2),
            semi("Search", T_BODY, FG),
            space::horizontal(),
            icon_btn(
                ICON_CLOSE,
                Kind::Quiet,
                Msg::Files(FilesMsg::CloseProjectSearch),
            ),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .height(34.0)
    .align_y(Alignment::Center);

    let input = text_input("Search in project…", &s.query)
        .id(s.input_id.clone())
        .size(T_META)
        .padding([SP1, SP2])
        .on_input(|q| Msg::Files(FilesMsg::SearchQuery(q)))
        .on_submit(Msg::Files(FilesMsg::SearchSubmit));

    let case_btn = btn(
        "Aa",
        if s.case_sensitive {
            Kind::Primary
        } else {
            Kind::Quiet
        },
        false,
        None,
        Msg::Files(FilesMsg::SearchToggleCase),
    );
    let regex_btn = btn(
        ".*",
        if s.regex { Kind::Primary } else { Kind::Quiet },
        false,
        None,
        Msg::Files(FilesMsg::SearchToggleRegex),
    );
    let glob_input = text_input("Files to include (e.g. *.rs)", &s.include_glob)
        .size(T_CAP)
        .padding([SP1, SP2])
        .on_input(|g| Msg::Files(FilesMsg::SearchGlob(g)))
        .on_submit(Msg::Files(FilesMsg::SearchSubmit));

    let replace_input = text_input("Replace with…", &s.replace)
        .size(T_CAP)
        .padding([SP1, SP2])
        .on_input(|r| Msg::Files(FilesMsg::ReplaceQuery(r)));
    let can_replace = !s.query.trim().is_empty() && !s.matches.is_empty() && !s.replacing;
    let replace_btn = btn(
        if s.replacing { "Replacing…" } else { "All" },
        Kind::Quiet,
        !can_replace,
        None,
        Msg::Files(FilesMsg::ReplaceRequest),
    );

    let mut controls_col = column![
        row![input, case_btn, regex_btn]
            .spacing(SP1)
            .align_y(Alignment::Center),
        row![replace_input, replace_btn]
            .spacing(SP1)
            .align_y(Alignment::Center),
        glob_input,
    ]
    .spacing(SP1);

    if s.confirm_replace {
        controls_col = controls_col.push(
            container(
                row![
                    t("Replace all matches?", T_CAP, FG_2),
                    space::horizontal(),
                    btn(
                        "Replace",
                        Kind::Primary,
                        false,
                        None,
                        Msg::Files(FilesMsg::ReplaceConfirm),
                    ),
                    btn(
                        "Cancel",
                        Kind::Quiet,
                        false,
                        None,
                        Msg::Files(FilesMsg::ReplaceCancel),
                    ),
                ]
                .spacing(SP1)
                .align_y(Alignment::Center),
            )
            .padding([SP1, SP2])
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_S)),
        );
    }

    let controls = container(controls_col).padding([SP1, SP2]);

    let mut summary_text = if s.loading {
        "Searching…".to_string()
    } else if let Some(err) = &s.error {
        format!("Error: {err}")
    } else if s.query.trim().is_empty() {
        format!("Root: {}", super::tilde(root))
    } else {
        let mut files_count = 0usize;
        let mut prev_path = "";
        for m in &s.matches {
            if m.path != prev_path {
                files_count += 1;
                prev_path = &m.path;
            }
        }
        if s.truncated {
            format!("{}+ matches in {files_count} files", s.matches.len())
        } else {
            format!("{} matches in {files_count} files", s.matches.len())
        }
    };
    if summary_text.len() > 80 {
        summary_text = super::short(&summary_text, 80);
    }
    let summary = container(t(summary_text, T_CAP, FG_3)).padding([2.0, SP2]);

    let mut list = Column::new().spacing(1).padding(SP1);
    let mut last_file: Option<&str> = None;
    for m in &s.matches {
        if last_file != Some(m.path.as_str()) {
            last_file = Some(m.path.as_str());
            let rel = m
                .path
                .strip_prefix(root)
                .map(|r| r.trim_start_matches('/'))
                .unwrap_or(&m.path);
            list = list.push(
                container(
                    row![
                        icon(ICON_FILE_CODE, 12.0, FG_3),
                        components::fit(rel.to_string(), T_CAP, FG_2, MONO),
                    ]
                    .spacing(SP1)
                    .align_y(Alignment::Center),
                )
                .padding([SP1, SP1]),
            );
        }
        let path = m.path.clone();
        let line = m.line.saturating_sub(1) as usize;
        let col = m.col as usize;
        let row_el = button(
            row![
                mono(format!("{:>4}", m.line), T_CAP, FG_3),
                components::fit(m.text.trim().to_string(), T_META, FG, MONO),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([3.0, SP2])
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
        list = list.push(row_el);
    }

    let body = scrollable(list).width(Length::Fill).height(Length::Fill);

    container(column![head, hline(), controls, summary, hline(), body])
        .width(width)
        .height(Length::Fill)
        .clip(true)
        .style(|_| surface(CANVAS, CANVAS, 0.0))
        .into()
}

// ═══ Helpers ═══
