//! Built-in VS Code-style file viewer & code editor pane rendered beside the file browser:
//! tab strip (with middle-click close), dirty-close confirmation, deleted/conflict banners,
//! Markdown `Preview | Split | Source` toggle + Outline popover + interactive tasklist checkboxes,
//! draggable Split divider, `iced_code_editor::CodeEditor` with live config diagnostics, paged
//! read-only large-file viewer, full-size image viewer, and status bar.

use super::*;
use crate::app::{
    DiffOverlay, DiffViewMode, EditorDivider, EditorMsg, FilesMsg, OpenFileTab, TabBody, TextDoc,
};
use components::{
    boxed, btn, edge, hline, icon, icon_btn, icon_btn_s, semi, surface, t, view_markdown, vline,
    Kind, ICON_BACK, ICON_CLOSE, ICON_EDIT, ICON_EXTERNAL, ICON_FILE, ICON_FILE_CODE,
    ICON_FILE_IMAGE, ICON_OUTLINE, ICON_PANEL_L, ICON_RESTART, ICON_SEARCH, ICON_WRAP,
};
use iced::widget::{button, column, container, mouse_area, scrollable, space, Column, Row};
use iced::{Alignment, Length};
use protoagent_protocol::format_size;
use protoagent_ui_lib::files_model::{
    is_image_ext, is_markdown_ext, MdMode, LARGE_FILE_PAGE_BYTES,
};
use theme::{
    CANVAS, FG, FG_2, FG_3, LINE, LINE_2, MONO, OVERLAY, PICKED, RAISED, R_L, R_S, SP1, SP2, SP3,
    SP4, T_BODY, T_CAP, T_META,
};

// one monospace text helper for both Files views
use super::files::mono;

mod body;
mod status;
mod tabs;
mod toolbar;
use body::*;
use status::*;
use tabs::*;
use toolbar::*;

/// Quiet button returning to the view from which a file was opened directly.
pub(super) fn back_label_btn<'a>(label: &str) -> El<'a> {
    button(
        container(
            row![
                icon(ICON_BACK, theme::ICON_BTN_S, FG_2),
                t(label.to_string(), T_META, FG_2),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center),
        )
        .height(Length::Fill)
        .align_y(Alignment::Center),
    )
    .height(theme::H_CTL_S)
    .padding([0.0, SP2])
    .style(|_, st| button::Style {
        background: matches!(st, button::Status::Hovered | button::Status::Pressed)
            .then_some(theme::HOVER.into()),
        border: edge(iced::Color::TRANSPARENT, R_S),
        ..Default::default()
    })
    .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::GoBack)))
    .into()
}

/// Explicit `Edit` button shown in clean Markdown `Preview` to switch to editable `Source` mode.
pub(super) fn edit_preview_btn<'a>() -> El<'a> {
    button(
        container(
            row![icon(ICON_EDIT, 12.0, FG), semi("Edit", T_CAP, FG)]
                .spacing(SP1)
                .align_y(Alignment::Center),
        )
        .height(Length::Fill)
        .align_y(Alignment::Center),
    )
    .height(theme::H_CTL_S)
    .padding([0.0, SP2])
    .style(move |_, st| {
        let hot = matches!(st, button::Status::Hovered | button::Status::Pressed);
        let bg = if hot { OVERLAY } else { theme::BTN_BG };
        let border = if hot { theme::DECOR } else { LINE_2 };
        button::Style {
            background: Some(bg.into()),
            text_color: FG,
            border: edge(border, theme::R_M),
            ..Default::default()
        }
    })
    .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::SetMdMode(
        MdMode::Source,
    ))))
    .into()
}

/// Draggable 5px vertical split handle (draws a subtle 1px line in the middle).
pub(super) fn drag_divider<'a>(which: EditorDivider) -> El<'a> {
    mouse_area(
        container(vline())
            .width(Length::Fixed(5.0))
            .height(Length::Fill)
            .center_x(Length::Fixed(5.0)),
    )
    .interaction(iced::mouse::Interaction::ResizingHorizontally)
    .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::DividerDrag(Some(
        which,
    )))))
    .into()
}

/// Right-hand editor/viewer pane shown whenever one or more files are open.
pub(super) fn editor_pane(app: &App) -> El<'_> {
    let tabs_bar = tab_strip(app);
    let close_all_bar = close_workspace_bar(app);
    let close_bar = close_confirm_bar(app);
    let Some(tab) = app.files.editor.active_tab() else {
        return container(column![tabs_bar, hline()])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| surface(CANVAS, CANVAS, 0.0))
            .into();
    };

    let head = file_toolbar(app, tab);
    let banner = status_banner(tab);
    let body = tab_body(app, tab);
    let problems = problems_drawer(app, tab);
    let footer = editor_status_bar(app, tab);

    container(column![
        tabs_bar,
        hline(),
        close_all_bar,
        close_bar,
        head,
        hline(),
        banner,
        body,
        problems,
        hline(),
        footer,
    ])
    .width(Length::Fill)
    .height(Length::Fill)
    .clip(true)
    .style(|_| surface(CANVAS, CANVAS, 0.0))
    .into()
}

fn tab_icon(path: &str) -> &'static str {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if is_image_ext(&ext) {
        ICON_FILE_IMAGE
    } else if is_markdown_ext(&ext) {
        ICON_FILE
    } else if matches!(
        ext.as_str(),
        "rs" | "toml"
            | "yaml"
            | "yml"
            | "json"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "py"
            | "go"
            | "sh"
            | "bash"
            | "zsh"
            | "c"
            | "cpp"
            | "h"
            | "hpp"
            | "sql"
            | "html"
            | "css"
            | "nix"
    ) {
        ICON_FILE_CODE
    } else {
        ICON_FILE
    }
}
