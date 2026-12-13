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
use protoagent_protocol::{format_mode, format_size, FileEntry, FileKind};
use protoagent_ui_lib::files_model::{DirState, SortBy, ViewMode};
use theme::{
    CANVAS, FG, FG_2, FG_3, H_CTL, LINE, LINE_2, MONO, OVERLAY, RAISED, R_L, R_M, R_S, SP1, SP2,
    SP3, T_BODY, T_CAP, T_META,
};

fn mono<'a>(s: impl Into<String>, size: f32, color: iced::Color) -> iced::widget::Text<'a> {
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

fn toolbar(app: &App) -> El<'_> {
    let f = &app.files;
    let m = &f.model;
    let compact = f.editor.has_tabs();
    // with a fleet the node is a choice; alone, a remote node still names itself
    let node_badge: El = if app.has_fleet() && !compact {
        node_picker(app)
    } else if f.node.is_local() {
        space::horizontal().width(0).into()
    } else {
        boxed(
            t(format!("@{}", app.node_host(&f.node)), T_CAP, FG_2),
            RAISED,
            LINE,
            R_S,
        )
        .padding([1.0, SP2])
        .into()
    };

    let mode_btn = |mode: ViewMode, svg: &'static str| -> El<'_> {
        let active = m.view == mode;
        let bg = if active { RAISED } else { CANVAS };
        let border = if active { LINE_2 } else { CANVAS };
        let fg = if active { FG } else { FG_3 };
        button(container(icon(svg, 14.0, fg)).center(24))
            .padding(0)
            .style(move |_, _| button::Style {
                background: Some(bg.into()),
                border: edge(border, R_S),
                ..Default::default()
            })
            .on_press(Msg::Files(FilesMsg::SetView(mode)))
            .into()
    };

    let mut bar = Row::new()
        .spacing(SP1)
        .align_y(Alignment::Center)
        .push(icon(ICON_FOLDER, 14.0, FG_2))
        .push(semi("Files", T_BODY, FG))
        .push(node_badge)
        .push(space::horizontal());
    if compact {
        bar = bar
            .push(mode_btn(ViewMode::Table, ICON_VIEW_TABLE))
            .push(mode_btn(ViewMode::Tree, ICON_VIEW_TREE));
    } else {
        bar = bar
            .push(mode_btn(ViewMode::Table, ICON_VIEW_TABLE))
            .push(mode_btn(ViewMode::Tree, ICON_VIEW_TREE))
            .push(mode_btn(ViewMode::Grid, ICON_VIEW_GRID))
            .push(mode_btn(ViewMode::Columns, ICON_VIEW_COLS));
    }
    bar = bar
        .push(icon_btn(
            ICON_SEARCH,
            Kind::Quiet,
            Msg::Files(FilesMsg::OpenProjectSearch),
        ))
        .push(icon_btn(
            ICON_EDIT,
            Kind::Quiet,
            Msg::Files(FilesMsg::PromptNewFile),
        ))
        .push(icon_btn(
            ICON_PLUS,
            Kind::Quiet,
            Msg::Files(FilesMsg::PromptNewFolder),
        ))
        .push(icon_btn(ICON_UP, Kind::Quiet, Msg::Files(FilesMsg::Up)))
        .push(icon_btn(
            ICON_RESTART,
            Kind::Quiet,
            Msg::Files(FilesMsg::Refresh),
        ));
    if !compact {
        bar = bar.push(icon_btn(
            ICON_CLOSE,
            Kind::Quiet,
            Msg::Files(FilesMsg::Close),
        ));
    }

    container(bar)
        .padding([SP1, SP2])
        .height(34.0)
        .align_y(Alignment::Center)
        .into()
}

/// A node of the fleet in the browser's node picker.
#[derive(Debug, Clone, PartialEq)]
struct NodeChoice {
    id: crate::NodeId,
    host: String,
}

impl std::fmt::Display for NodeChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.host)
    }
}

/// Which node the browser lists: picking another reopens it there.
fn node_picker(app: &App) -> El<'_> {
    let choices: Vec<NodeChoice> = app
        .node_ids()
        .into_iter()
        .map(|id| NodeChoice {
            host: app.node_host(&id),
            id,
        })
        .collect();
    let on = choices.iter().find(|c| c.id == app.files.node).cloned();
    iced::widget::pick_list(choices, on, |c| Msg::Files(FilesMsg::OpenNode(c.id)))
        .text_size(T_META)
        .padding([2.0, SP2])
        .style(|_, s| components::picker_style(s))
        .into()
}

fn breadcrumbs_bar(app: &App) -> El<'_> {
    let crumbs = app.files.model.breadcrumbs();
    let mut r = Row::new().spacing(SP1).align_y(Alignment::Center);
    let last = crumbs.len().saturating_sub(1);
    for (idx, c) in crumbs.into_iter().enumerate() {
        if idx > 0 {
            r = r.push(t("/", T_META, FG_3));
        }
        let color = if idx == last { FG } else { FG_2 };
        let path = c.path;
        let seg = mouse_area(t(c.label, T_META, color))
            .interaction(iced::mouse::Interaction::Pointer)
            .on_press(Msg::Files(FilesMsg::Navigate(path)));
        r = r.push(seg);
    }
    container(scrollable(r).direction(scrollable::Direction::Horizontal(
        scrollable::Scrollbar::new().width(2).scroller_width(2),
    )))
    .padding([SP1, SP2])
    .width(Length::Fill)
    .into()
}

fn filter_row(app: &App) -> El<'_> {
    let m = &app.files.model;
    let input = text_input("Filter files…", &m.filter)
        .on_input(|s| Msg::Files(FilesMsg::Filter(s)))
        .size(T_META)
        .padding([4.0, SP2])
        .width(Length::Fill);

    let hidden_fg = if m.show_hidden { FG } else { FG_3 };
    let hidden_bg = if m.show_hidden { RAISED } else { CANVAS };
    let hidden_btn = button(
        row![
            icon(ICON_EYE, 13.0, hidden_fg),
            t("Hidden", T_CAP, hidden_fg)
        ]
        .spacing(SP1)
        .align_y(Alignment::Center),
    )
    .padding([3.0, SP2])
    .style(move |_, _| button::Style {
        background: Some(hidden_bg.into()),
        border: edge(if m.show_hidden { LINE_2 } else { LINE }, R_S),
        ..Default::default()
    })
    .on_press(Msg::Files(FilesMsg::ToggleHidden));

    container(
        row![input, hidden_btn]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .height(H_CTL + SP1)
    .align_y(Alignment::Center)
    .into()
}

fn inline_action_bar(app: &App) -> El<'_> {
    let Some(action) = &app.files.inline else {
        return space::horizontal().width(0).into();
    };
    let bar: El = match action {
        InlineAction::NewFile { name } => row![
            text_input("New file name…", name)
                .on_input(|s| Msg::Files(FilesMsg::InlineInput(s)))
                .on_submit(Msg::Files(FilesMsg::InlineSubmit))
                .size(T_META)
                .padding([4.0, SP2])
                .width(Length::Fill),
            btn(
                "Create",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::InlineSubmit)
            ),
            btn(
                "Cancel",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::InlineCancel)
            ),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into(),
        InlineAction::NewFolder { name } => row![
            text_input("New folder name…", name)
                .on_input(|s| Msg::Files(FilesMsg::InlineInput(s)))
                .on_submit(Msg::Files(FilesMsg::InlineSubmit))
                .size(T_META)
                .padding([4.0, SP2])
                .width(Length::Fill),
            btn(
                "Create",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::InlineSubmit)
            ),
            btn(
                "Cancel",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::InlineCancel)
            ),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into(),
        InlineAction::Rename { name, .. } => row![
            text_input("New name…", name)
                .on_input(|s| Msg::Files(FilesMsg::InlineInput(s)))
                .on_submit(Msg::Files(FilesMsg::InlineSubmit))
                .size(T_META)
                .padding([4.0, SP2])
                .width(Length::Fill),
            btn(
                "Rename",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::InlineSubmit)
            ),
            btn(
                "Cancel",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::InlineCancel)
            ),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into(),
        InlineAction::ConfirmDelete { name, is_dir, .. } => {
            let prompt = if *is_dir {
                format!("Delete folder \"{name}\" and contents?")
            } else {
                format!("Delete \"{name}\"?")
            };
            row![
                components::fit(prompt, T_META, FG, theme::SANS),
                btn(
                    "Delete",
                    Kind::Primary,
                    false,
                    None,
                    Msg::Files(FilesMsg::InlineSubmit)
                ),
                btn(
                    "Cancel",
                    Kind::Quiet,
                    false,
                    None,
                    Msg::Files(FilesMsg::InlineCancel)
                ),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .into()
        }
    };
    container(bar)
        .padding([SP1, SP2])
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE, 0.0))
        .into()
}

fn status_footer(app: &App) -> El<'_> {
    let m = &app.files.model;
    let visible = m.visible_entries(&m.cwd).len();
    let total = m.cache.get_ready(&m.cwd).map_or(0, |d| d.total);
    let truncated = m.cache.get_ready(&m.cwd).is_some_and(|d| d.truncated);
    let sel = m.selection.len();

    let summary = if sel > 0 {
        format!("{visible} / {total} items · {sel} selected")
    } else {
        format!("{visible} / {total} items")
    };

    let mut r = row![t(summary, T_CAP, FG_3), space::horizontal()]
        .spacing(SP2)
        .align_y(Alignment::Center);

    if sel > 0 && !app.files.editor.has_tabs() {
        if let Some(first) = m.selection.iter().next().cloned() {
            r = r.push(btn(
                "Copy path",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::CopyPath(first.clone())),
            ));
            r = r.push(btn(
                "→ Session",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::InsertIntoSession(first)),
            ));
        }
    }
    if truncated {
        r = r.push(btn(
            "Load more",
            Kind::Quiet,
            false,
            None,
            Msg::Files(FilesMsg::LoadMore),
        ));
    }
    container(r).padding([SP1, SP2]).width(Length::Fill).into()
}

// ═══ Mode 1: Table ═══

fn table_cols(app: &App) -> (bool, bool) {
    if app.files.editor.has_tabs() {
        let w = app.files.editor.sidebar_w;
        return (w >= 440.0, false);
    }
    // the group's share of the centre: the window less the open side panels, split between
    // the main window's groups (a rough share: splits need not be even)
    let l = &app.layout;
    let side = |open: bool, w: f32| if open { w } else { 0.0 };
    let centre = l.window_w - side(l.rail_open, l.rail_w) - side(l.inspector_open, l.insp_w);
    let groups = app.ws.panes_in(crate::workspace::Win::Main).len().max(1);
    let w = centre / groups as f32;
    (w >= 440.0, w >= 580.0)
}

fn table_view(app: &App) -> El<'_> {
    let m = &app.files.model;
    let entries = m.visible_entries(&m.cwd);
    let sort = m.sort;
    let (show_mode, show_mtime) = table_cols(app);

    let col_hdr = |label: &'static str, by: SortBy, width: Length| -> El<'_> {
        let text = if sort.by == by {
            format!("{} {}", label, if sort.asc { "↑" } else { "↓" })
        } else {
            label.to_string()
        };
        let fg = if sort.by == by { FG } else { FG_3 };
        mouse_area(container(t(text, T_CAP, fg)).width(width))
            .interaction(iced::mouse::Interaction::Pointer)
            .on_press(Msg::Files(FilesMsg::Sort(by)))
            .into()
    };

    let mut hdr_row = Row::new()
        .spacing(SP2)
        .align_y(Alignment::Center)
        .push(col_hdr("Name", SortBy::Name, Length::Fill))
        .push(col_hdr("Ext", SortBy::Ext, Length::Fixed(44.0)))
        .push(col_hdr("Size", SortBy::Size, Length::Fixed(62.0)));
    if show_mode {
        hdr_row = hdr_row.push(container(t("Mode", T_CAP, FG_3)).width(Length::Fixed(78.0)));
    }
    if show_mtime {
        hdr_row = hdr_row.push(col_hdr("Modified", SortBy::Modified, Length::Fixed(112.0)));
    }
    hdr_row = hdr_row.push(space::horizontal().width(24.0));

    let header = container(hdr_row)
        .padding([SP1, SP2])
        .style(|_| surface(RAISED, LINE, 0.0));

    let mut list = Column::new().spacing(1).width(Length::Fill);
    if entries.is_empty() {
        list = list.push(container(t("Empty directory", T_META, FG_3)).padding(SP3));
    } else {
        for e in entries {
            list = list.push(table_row(app, e, show_mode, show_mtime));
        }
    }

    column![
        header,
        hline(),
        scrollable(list).height(Length::Fill).width(Length::Fill)
    ]
    .height(Length::Fill)
    .into()
}

fn table_row<'a>(app: &'a App, e: &'a FileEntry, show_mode: bool, show_mtime: bool) -> El<'a> {
    let is_open = app.files.editor.active_path_on(&app.files.node) == Some(e.path.as_str());
    let selected = app.files.model.selection.contains(&e.path) || is_open;
    let bg = if selected { RAISED } else { CANVAS };
    let border = if is_open {
        theme::DECOR
    } else if selected {
        LINE_2
    } else {
        CANVAS
    };

    let name_label = if e.kind == FileKind::Symlink {
        match &e.symlink_target {
            Some(tgt) => format!("{} → {}", e.name, tgt),
            None => e.name.clone(),
        }
    } else {
        e.name.clone()
    };
    let name_fg = if e.symlink_broken == Some(true) || e.hidden {
        FG_3
    } else {
        FG
    };

    let ext_str = if e.is_dir_like() {
        "dir".to_string()
    } else if e.ext.is_empty() {
        "—".to_string()
    } else {
        e.ext.clone()
    };
    let size_str = if e.is_dir_like() {
        "—".to_string()
    } else {
        format_size(e.size)
    };
    let mode_str = format_mode(e.mode);
    let mtime_str = format_mtime(e.mtime_ms);

    let path_press = e.path.clone();
    let path_rclick = e.path.clone();
    let mut row_content = Row::new()
        .spacing(SP2)
        .align_y(Alignment::Center)
        .push(
            row![
                icon(entry_icon(e), 14.0, if e.is_dir_like() { FG } else { FG_2 }),
                components::fit(name_label, T_META, name_fg, theme::SANS),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .clip(true),
        )
        .push(
            container(mono(ext_str, T_CAP, FG_3))
                .width(Length::Fixed(44.0))
                .clip(true),
        )
        .push(
            container(mono(size_str, T_CAP, FG_2))
                .width(Length::Fixed(62.0))
                .clip(true),
        );
    if show_mode {
        row_content = row_content.push(
            container(mono(mode_str, T_CAP, FG_3))
                .width(Length::Fixed(78.0))
                .clip(true),
        );
    }
    if show_mtime {
        row_content = row_content.push(
            container(mono(mtime_str, T_CAP, FG_3))
                .width(Length::Fixed(112.0))
                .clip(true),
        );
    }
    row_content = row_content.push(row_menu_trigger(app, e));

    let line = container(row_content)
        .padding([4.0, SP2])
        .width(Length::Fill)
        .style(move |_| surface(bg, border, R_S));

    mouse_area(line)
        .interaction(iced::mouse::Interaction::Pointer)
        .on_press(Msg::Files(FilesMsg::RowPress(path_press)))
        .on_right_press(Msg::Files(FilesMsg::Menu(Some(path_rclick))))
        .into()
}

// ═══ Mode 2: Tree ═══

fn tree_view(app: &App) -> El<'_> {
    let rows = app.files.model.tree_rows();
    let mut list = Column::new().spacing(1).width(Length::Fill);
    if rows.is_empty() {
        list = list.push(container(t("Empty directory", T_META, FG_3)).padding(SP3));
    } else {
        for r in rows {
            let e = r.entry;
            let is_open = app.files.editor.active_path_on(&app.files.node) == Some(e.path.as_str());
            let selected = app.files.model.selection.contains(&e.path) || is_open;
            let bg = if selected { RAISED } else { CANVAS };
            let border = if is_open {
                theme::DECOR
            } else if selected {
                LINE_2
            } else {
                CANVAS
            };
            let indent = f32::from(r.depth) * 16.0;

            let chevron: El = if e.is_dir_like() {
                let p = e.path.clone();
                let glyph: El = if r.loading {
                    t("…", T_META, FG_2).into()
                } else {
                    components::chevron(r.expanded).into()
                };
                mouse_area(container(glyph).center_x(16))
                    .interaction(iced::mouse::Interaction::Pointer)
                    .on_press(Msg::Files(FilesMsg::ToggleExpand(p)))
                    .into()
            } else {
                space::horizontal().width(16).into()
            };

            let meta_right = if e.is_dir_like() {
                String::new()
            } else {
                format_size(e.size)
            };

            let path_press = e.path.clone();
            let path_rclick = e.path.clone();
            let content = row![
                space::horizontal().width(indent),
                chevron,
                icon(entry_icon(e), 14.0, if e.is_dir_like() { FG } else { FG_2 }),
                t(e.name.clone(), T_META, if e.hidden { FG_3 } else { FG }),
                space::horizontal(),
                mono(meta_right, T_CAP, FG_3),
                row_menu_trigger(app, e),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center);

            let item = container(content)
                .padding([3.0, SP2])
                .width(Length::Fill)
                .style(move |_| surface(bg, border, R_S));

            list = list.push(
                mouse_area(item)
                    .interaction(iced::mouse::Interaction::Pointer)
                    .on_press(Msg::Files(FilesMsg::RowPress(path_press)))
                    .on_right_press(Msg::Files(FilesMsg::Menu(Some(path_rclick)))),
            );
        }
    }
    scrollable(list)
        .height(Length::Fill)
        .width(Length::Fill)
        .into()
}

// ═══ Mode 3: Grid ═══

fn grid_view(app: &App) -> El<'_> {
    let m = &app.files.model;
    let entries = m.visible_entries(&m.cwd);
    if entries.is_empty() {
        return container(t("Empty directory", T_META, FG_3))
            .padding(SP3)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
    }

    let cards: Vec<El<'_>> = entries.into_iter().map(|e| grid_card(app, e)).collect();

    let grid = iced::widget::grid(cards).fluid(120.0).spacing(SP2).height(
        iced::widget::grid::Sizing::EvenlyDistribute(Length::Fixed(116.0)),
    );

    scrollable(container(grid).padding(SP2).width(Length::Fill))
        .height(Length::Fill)
        .width(Length::Fill)
        .into()
}

fn grid_card<'a>(app: &'a App, e: &'a FileEntry) -> El<'a> {
    let selected = app.files.model.selection.contains(&e.path);
    let bg = if selected { RAISED } else { CANVAS };
    let border = if selected { LINE_2 } else { LINE };

    let key = ThumbKey {
        node: app.files.node.clone(),
        path: e.path.clone(),
        mtime_ms: e.mtime_ms,
    };
    let preview: El = match app.files.thumbs.get(&key) {
        Some(Some(handle)) => iced::widget::image(handle.clone())
            .width(Length::Fixed(56.0))
            .height(Length::Fixed(56.0))
            .into(),
        _ => container(icon(
            entry_icon(e),
            28.0,
            if e.is_dir_like() { FG } else { FG_2 },
        ))
        .center(56)
        .into(),
    };

    let sub = if e.is_dir_like() {
        "folder".to_string()
    } else if e.ext.is_empty() {
        format_size(e.size)
    } else {
        format!("{} · {}", e.ext, format_size(e.size))
    };

    let path_press = e.path.clone();
    let path_rclick = e.path.clone();
    let card = container(
        column![
            preview,
            t(
                super::short(&e.name, 16),
                T_META,
                if e.hidden { FG_3 } else { FG }
            ),
            mono(sub, T_CAP, FG_3),
        ]
        .spacing(SP1)
        .align_x(Alignment::Center),
    )
    .padding(SP2)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .style(move |_| surface(bg, border, R_M));

    mouse_area(card)
        .interaction(iced::mouse::Interaction::Pointer)
        .on_press(Msg::Files(FilesMsg::RowPress(path_press)))
        .on_right_press(Msg::Files(FilesMsg::Menu(Some(path_rclick))))
        .into()
}

// ═══ Mode 4: Miller Columns ═══

fn columns_view(app: &App) -> El<'_> {
    let m = &app.files.model;
    let mut cols = Row::new().spacing(0).height(Length::Fill);

    for (idx, col_path) in m.columns.iter().enumerate() {
        let next_selected = m.columns.get(idx + 1).map(String::as_str);
        let entries = m.visible_entries(col_path);
        let mut list = Column::new().spacing(1).width(Length::Fill);

        match m.cache.get(col_path) {
            None | Some(DirState::Loading(_)) if m.cache.get_ready(col_path).is_none() => {
                list = list.push(container(t("Loading…", T_CAP, FG_3)).padding(SP2));
            }
            Some(DirState::Failed(err)) => {
                list = list.push(container(t(err.to_string(), T_CAP, FG_3)).padding(SP2));
            }
            _ => {
                for e in entries {
                    let active_dir = next_selected == Some(e.path.as_str());
                    let selected = active_dir || m.selection.contains(&e.path);
                    let bg = if selected { RAISED } else { CANVAS };
                    let border = if selected { LINE_2 } else { CANVAS };
                    let path_click = e.path.clone();
                    let path_rclick = e.path.clone();
                    let is_dir = e.is_dir_like();
                    let chevron: El = if is_dir {
                        components::chevron(false).into()
                    } else {
                        space::horizontal().width(0).into()
                    };
                    let item = container(
                        row![
                            icon(entry_icon(e), 13.0, if is_dir { FG } else { FG_2 }),
                            t(e.name.clone(), T_META, if e.hidden { FG_3 } else { FG }),
                            space::horizontal(),
                            chevron,
                        ]
                        .spacing(SP1)
                        .align_y(Alignment::Center),
                    )
                    .padding([4.0, SP2])
                    .width(Length::Fill)
                    .style(move |_| surface(bg, border, R_S));

                    let press_msg = if is_dir {
                        Msg::Files(FilesMsg::OpenColumn(idx, path_click))
                    } else {
                        Msg::Files(FilesMsg::RowPress(path_click))
                    };
                    list = list.push(
                        mouse_area(item)
                            .interaction(iced::mouse::Interaction::Pointer)
                            .on_press(press_msg)
                            .on_right_press(Msg::Files(FilesMsg::Menu(Some(path_rclick)))),
                    );
                }
            }
        }

        cols = cols.push(
            container(scrollable(list).height(Length::Fill).width(Length::Fill))
                .width(Length::Fixed(200.0))
                .height(Length::Fill),
        );
        cols = cols.push(vline());
    }

    // Right-hand inspector card for the selected entry (if any)
    if let Some(sel_path) = m.selection.iter().next() {
        if let Some(e) = m.find_entry(sel_path) {
            cols = cols.push(column_detail_card(app, e));
        }
    }

    scrollable(cols)
        .direction(scrollable::Direction::Horizontal(
            scrollable::Scrollbar::new().width(4).scroller_width(4),
        ))
        .height(Length::Fill)
        .width(Length::Fill)
        .into()
}

fn column_detail_card<'a>(app: &'a App, e: &'a FileEntry) -> El<'a> {
    let mut info = Column::new().spacing(SP2).width(Length::Fixed(220.0));
    info = info
        .push(
            row![
                icon(entry_icon(e), 18.0, FG),
                semi(e.name.clone(), T_BODY, FG)
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        )
        .push(hline())
        .push(kv_line(
            "Type",
            if e.is_dir_like() {
                "Directory"
            } else if e.ext.is_empty() {
                "File"
            } else {
                &e.ext
            },
        ))
        .push(kv_line("Size", format_size(e.size)))
        .push(kv_line("Mode", format_mode(e.mode)))
        .push(kv_line("Modified", format_mtime(e.mtime_ms)));
    if let Some(tgt) = &e.symlink_target {
        info = info.push(kv_line("Target", tgt.clone()));
    }
    info = info.push(hline()).push(
        column![
            btn(
                "Open",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::OpenEntry(e.path.clone()))
            ),
            btn(
                "Copy path",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::CopyPath(e.path.clone()))
            ),
            btn(
                "→ Session",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::InsertIntoSession(e.path.clone()))
            ),
        ]
        .spacing(SP1),
    );
    if app.files.node.is_local() {
        info = info.push(btn(
            "Copy file",
            Kind::Quiet,
            false,
            None,
            Msg::Files(FilesMsg::CopyFile(e.path.clone())),
        ));
        info = info.push(btn(
            "Reveal",
            Kind::Quiet,
            false,
            None,
            Msg::Files(FilesMsg::Reveal(e.path.clone())),
        ));
    }
    if let Some(prev) = &app.files.preview {
        if prev.key.path == e.path && prev.key.node == app.files.node && !prev.lines.is_empty() {
            let mut body = Column::new().spacing(1);
            for line in &prev.lines {
                body = body.push(mono(line.clone(), T_CAP, FG_2));
            }
            if prev.truncated {
                body = body.push(mono("…", T_CAP, FG_3));
            }
            info = info.push(hline()).push(
                boxed(
                    scrollable(container(body).padding(SP2))
                        .height(Length::Fixed(180.0))
                        .width(Length::Fill),
                    RAISED,
                    LINE,
                    R_M,
                )
                .width(Length::Fill),
            );
        }
    }
    container(info).padding(SP3).height(Length::Fill).into()
}

fn kv_line<'a>(k: &'static str, v: impl Into<String>) -> El<'a> {
    row![t(k, T_CAP, FG_3), space::horizontal(), mono(v, T_CAP, FG_2)]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into()
}

// ═══ Context Menu ═══

fn row_menu_trigger<'a>(app: &'a App, e: &'a FileEntry) -> El<'a> {
    let open = app.files.menu.as_deref() == Some(e.path.as_str());
    let path = e.path.clone();
    let trigger = icon_btn(
        ICON_MORE,
        Kind::Quiet,
        Msg::Files(FilesMsg::Menu(if open { None } else { Some(path) })),
    );
    let menu = open.then(|| entry_menu(app, e));
    crate::w::popover(trigger, menu, Msg::Files(FilesMsg::Menu(None)))
}

fn entry_menu<'a>(app: &'a App, e: &'a FileEntry) -> El<'a> {
    let item = |label: &'static str, msg: Msg| -> El<'a> {
        button(t(label, T_META, FG))
            .width(Length::Fill)
            .padding([5.0, SP2])
            .style(|_, st| button::Style {
                background: Some(
                    if matches!(st, button::Status::Hovered | button::Status::Pressed) {
                        RAISED
                    } else {
                        OVERLAY
                    }
                    .into(),
                ),
                border: edge(OVERLAY, R_S),
                ..Default::default()
            })
            .on_press(msg)
            .into()
    };

    let mut c = Column::new().spacing(1).width(Length::Fixed(180.0));
    c = c.push(item(
        if e.is_dir_like() {
            "Open folder"
        } else {
            "Open"
        },
        Msg::Files(FilesMsg::OpenEntry(e.path.clone())),
    ));
    if !e.is_dir_like() {
        c = c.push(item(
            "Edit",
            Msg::Files(FilesMsg::Editor(EditorMsg::Open {
                path: e.path.clone(),
                edit: true,
            })),
        ));
        c = c.push(item(
            "Open externally",
            Msg::Files(FilesMsg::Editor(EditorMsg::OpenExternal(e.path.clone()))),
        ));
    }
    c = c.push(item(
        "Copy absolute path",
        Msg::Files(FilesMsg::CopyPath(e.path.clone())),
    ));
    c = c.push(item(
        "Insert path into session",
        Msg::Files(FilesMsg::InsertIntoSession(e.path.clone())),
    ));
    c = c.push(hline());
    c = c.push(item(
        "Rename…",
        Msg::Files(FilesMsg::PromptRename(e.path.clone())),
    ));
    c = c.push(item(
        "Delete…",
        Msg::Files(FilesMsg::PromptDelete(e.path.clone())),
    ));
    if app.files.node.is_local() {
        c = c.push(hline());
        c = c.push(item(
            "Copy file",
            Msg::Files(FilesMsg::CopyFile(e.path.clone())),
        ));
        c = c.push(item(
            "Reveal in folder",
            Msg::Files(FilesMsg::Reveal(e.path.clone())),
        ));
    }
    boxed(c, OVERLAY, LINE_2, R_L).padding(SP1).into()
}

// ═══ Drag Ghost ═══

/// Floating chip under the pointer while dragging file(s) toward a terminal pane.
pub(crate) fn file_drag_ghost(app: &App) -> El<'_> {
    let FileDrag::Active { at, paths, .. } = &app.files.drag else {
        return space::horizontal().width(0).into();
    };
    let label = if paths.len() == 1 {
        std::path::Path::new(&paths[0])
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| paths[0].clone())
    } else {
        format!("{} files", paths.len())
    };
    let chip = row![
        icon(ICON_COPY, 13.0, FG_2),
        t(
            components::cut(&label, 220.0, T_BODY, theme::SANS),
            T_BODY,
            FG
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    let chip = boxed(container(chip).padding([SP1, SP2]), OVERLAY, LINE_2, R_L);
    iced::widget::pin(chip)
        .x(at.x + SP3)
        .y(at.y + SP3)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn search_sidebar(app: &App, width: Length) -> El<'_> {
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
    let controls = container(
        row![input, case_btn]
            .spacing(SP1)
            .align_y(Alignment::Center),
    )
    .padding([SP1, SP2]);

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

    let body = scrollable(list)
        .width(Length::Fill)
        .height(Length::Fill);

    container(column![head, hline(), controls, summary, hline(), body])
        .width(width)
        .height(Length::Fill)
        .clip(true)
        .style(|_| surface(CANVAS, CANVAS, 0.0))
        .into()
}

// ═══ Helpers ═══

fn entry_icon(e: &FileEntry) -> &'static str {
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

fn format_mtime(mtime_ms: i64) -> String {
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
