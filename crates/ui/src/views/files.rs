//! File browser panel, the body of its workspace tab (`SessionKey::files`):
//! toolbar, breadcrumbs, filter, 4 display modes (Table, Tree, Grid with thumbnails,
//! Miller columns), row context menu, and cursor-following drag ghost.

use super::*;
use crate::app::{EditorDivider, EditorMsg, FileDrag, FilesMsg, InlineAction, ThumbKey};
use components::{
    boxed, btn, edge, hline, icon, icon_btn, semi, surface, t, vline, Kind, ICON_CLOSE, ICON_COPY,
    ICON_EDIT, ICON_EYE, ICON_FILE, ICON_FILE_ARCHIVE, ICON_FILE_CODE, ICON_FILE_IMAGE,
    ICON_FOLDER, ICON_MORE, ICON_PLUS, ICON_RESTART, ICON_SEARCH, ICON_SYMLINK, ICON_UP,
    ICON_VIEW_COLS, ICON_VIEW_GRID, ICON_VIEW_TABLE, ICON_VIEW_TREE,
};
use iced::widget::{button, column, container, mouse_area, scrollable, text_input, Column, Row};
use iced::{Alignment, Length};
use protoagent_protocol::{format_mode, format_size, FileEntry, FileKind, GitFileStatus};
use protoagent_ui_lib::files_model::{DirState, SortBy, ViewMode};
use theme::{
    CANVAS, FG, FG_2, FG_3, H_CTL, LINE, LINE_2, MONO, NEG, OVERLAY, POS, RAISED, R_L, R_M, R_S,
    SP1, SP2, SP3, T_BODY, T_CAP, T_META,
};

mod chrome;
mod listing;
mod menu;
mod search;
use chrome::*;
use listing::*;
pub(crate) use menu::file_drag_ghost;
use menu::*;
use search::*;

pub(in crate::views) fn mono<'a>(
    s: impl Into<String>,
    size: f32,
    color: iced::Color,
) -> iced::widget::Text<'a> {
    t(s, size, color).font(MONO)
}

/// Main file browser panel: fills its group. When files are open in tabs, splits into a
/// collapsible, resizable Explorer sidebar on the left and the VS Code-style editor on the right.
pub(super) fn panel(app: &App) -> El<'_> {
    let f = &app.files;
    if !f.editor.has_tabs() {
        return browser_column(app, Length::Fill);
    }
    let editor = super::files_editor::editor_pane(app);
    if !f.editor.sidebar_open {
        return editor;
    }
    let explorer = browser_column(app, Length::Fixed(f.editor.sidebar_w));
    row![
        explorer,
        super::files_editor::drag_divider(EditorDivider::Sidebar),
        editor
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn browser_column(app: &App, width: Length) -> El<'_> {
    if app.files.search.open {
        return search_sidebar(app, width);
    }
    let f = &app.files;
    let m = &f.model;
    let header_bar = toolbar(app);
    let crumbs = breadcrumbs_bar(app);
    let filter_bar = filter_row(app);
    let inline_bar = inline_action_bar(app);

    let body: El = match m.cache.get(&m.cwd) {
        None | Some(DirState::Loading(_)) if m.cache.get_ready(&m.cwd).is_none() => {
            container(t("Loading directory…", T_BODY, FG_3))
                .padding(SP3)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        }
        Some(DirState::Failed(err)) => {
            let msg = err.to_string();
            container(
                column![
                    semi("Cannot read directory", T_BODY, FG),
                    t(msg, T_META, FG_2),
                    btn(
                        "Retry",
                        Kind::Quiet,
                        false,
                        None,
                        Msg::Files(FilesMsg::Refresh)
                    ),
                ]
                .spacing(SP2),
            )
            .padding(SP3)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        }
        _ => match m.view {
            ViewMode::Table => table_view(app),
            ViewMode::Tree => tree_view(app),
            ViewMode::Grid => grid_view(app),
            ViewMode::Columns => columns_view(app),
        },
    };

    let footer = status_footer(app);

    container(column![
        header_bar,
        hline(),
        crumbs,
        filter_bar,
        inline_bar,
        hline(),
        body,
        hline(),
        footer
    ])
    .width(width)
    .height(Length::Fill)
    .clip(true)
    .style(|_| surface(CANVAS, CANVAS, 0.0))
    .into()
}

pub(in crate::views) fn entry_icon(e: &FileEntry) -> &'static str {
    if e.kind == FileKind::Symlink {
        return ICON_SYMLINK;
    }
    if e.is_dir_like() {
        return ICON_FOLDER;
    }
    match e.ext.as_str() {
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "cpp" | "h" | "hpp" | "java"
        | "kt" | "swift" | "sh" | "zsh" | "bash" | "toml" | "json" | "yaml" | "yml" | "sql"
        | "html" | "css" => ICON_FILE_CODE,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" | "bmp" => ICON_FILE_IMAGE,
        "zip" | "tar" | "gz" | "xz" | "zst" | "7z" | "rar" | "bz2" => ICON_FILE_ARCHIVE,
        _ => ICON_FILE,
    }
}

pub(in crate::views) fn format_mtime(mtime_ms: i64) -> String {
    if mtime_ms <= 0 {
        return "—".to_string();
    }
    let secs = (mtime_ms / 1000) as u64;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let h = rem / 3_600;
    let m = (rem % 3_600) / 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mth <= 2 { y + 1 } else { y };
    format!("{y:04}-{mth:02}-{d:02} {h:02}:{m:02}")
}
