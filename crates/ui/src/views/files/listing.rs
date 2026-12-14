//! The listing in each view mode: table, tree, grid and Miller columns with the detail card.

use super::*;
use iced::widget::{column, row};

fn git_status_badge(status: GitFileStatus) -> El<'static> {
    let (ch, color) = match status {
        GitFileStatus::Modified => ("M", FG_2),
        GitFileStatus::Added => ("A", POS),
        GitFileStatus::Untracked => ("U", POS),
        GitFileStatus::Deleted => ("D", NEG),
        GitFileStatus::Renamed => ("R", FG_2),
    };
    mono(ch, T_CAP, color).into()
}

pub(in crate::views) fn table_cols(app: &App) -> (bool, bool) {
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

pub(in crate::views) fn table_view(app: &App) -> El<'_> {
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

pub(in crate::views) fn table_row<'a>(
    app: &'a App,
    e: &'a FileEntry,
    show_mode: bool,
    show_mtime: bool,
) -> El<'a> {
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
    let mut name_row = row![
        icon(entry_icon(e), 14.0, if e.is_dir_like() { FG } else { FG_2 }),
        components::fit(name_label, T_META, name_fg, theme::SANS),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center)
    .width(Length::Fill)
    .clip(true);
    if let Some(&st) = app.files.git_status.get(&e.path) {
        name_row = name_row.push(git_status_badge(st));
    }
    let mut row_content = Row::new()
        .spacing(SP2)
        .align_y(Alignment::Center)
        .push(name_row)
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

pub(in crate::views) fn tree_view(app: &App) -> El<'_> {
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
            let mut content = row![
                space::horizontal().width(indent),
                chevron,
                icon(entry_icon(e), 14.0, if e.is_dir_like() { FG } else { FG_2 }),
                t(e.name.clone(), T_META, if e.hidden { FG_3 } else { FG }),
                space::horizontal(),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center);
            if let Some(&st) = app.files.git_status.get(&e.path) {
                content = content.push(git_status_badge(st));
            }
            let content = content
                .push(mono(meta_right, T_CAP, FG_3))
                .push(row_menu_trigger(app, e));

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

pub(in crate::views) fn grid_view(app: &App) -> El<'_> {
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

pub(in crate::views) fn grid_card<'a>(app: &'a App, e: &'a FileEntry) -> El<'a> {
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

pub(in crate::views) fn columns_view(app: &App) -> El<'_> {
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

pub(in crate::views) fn column_detail_card<'a>(app: &'a App, e: &'a FileEntry) -> El<'a> {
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

pub(in crate::views) fn kv_line<'a>(k: &'static str, v: impl Into<String>) -> El<'a> {
    row![t(k, T_CAP, FG_3), space::horizontal(), mono(v, T_CAP, FG_2)]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into()
}

// ═══ Context Menu ═══
