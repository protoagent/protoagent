//! Built-in VS Code-style file viewer & code editor pane rendered beside the file browser:
//! tab strip (with middle-click close), dirty-close confirmation, deleted/conflict banners,
//! Markdown `Preview | Split | Source` toggle + Outline popover + interactive tasklist checkboxes,
//! draggable Split divider, `iced_code_editor::CodeEditor` with live config diagnostics, paged
//! read-only large-file viewer, full-size image viewer, and status bar.

use super::*;
use crate::app::{
    DiffOverlay, DiffTag, EditorDivider, EditorMsg, FilesMsg, OpenFileTab, TabBody, TextDoc,
};
use components::{
    boxed, btn, edge, hline, icon, icon_btn, icon_btn_s, semi, surface, t, view_markdown, vline,
    Kind, ICON_CLOSE, ICON_EXTERNAL, ICON_FILE, ICON_FILE_CODE, ICON_FILE_IMAGE, ICON_OUTLINE,
    ICON_PANEL_L, ICON_RESTART, ICON_SEARCH, ICON_WRAP,
};
use iced::widget::{button, column, container, mouse_area, scrollable, space, Column, Row};
use iced::{Alignment, Length};
use protoagent_protocol::format_size;
use protoagent_ui_lib::files_model::{
    is_image_ext, is_markdown_ext, MdMode, LARGE_FILE_PAGE_BYTES,
};
use theme::{
    CANVAS, FG, FG_2, FG_3, LINE, LINE_2, MONO, NEG, OVERLAY, PICKED, POS, RAISED, R_L, R_S, SP1,
    SP2, SP3, SP4, T_BODY, T_CAP, T_META,
};

fn mono<'a>(s: impl Into<String>, size: f32, color: iced::Color) -> iced::widget::Text<'a> {
    t(s, size, color).font(MONO)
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
    let footer = editor_status_bar(tab);

    container(column![
        tabs_bar,
        hline(),
        close_all_bar,
        close_bar,
        head,
        hline(),
        banner,
        body,
        hline(),
        footer,
    ])
    .width(Length::Fill)
    .height(Length::Fill)
    .clip(true)
    .style(|_| surface(CANVAS, CANVAS, 0.0))
    .into()
}

fn tab_strip(app: &App) -> El<'_> {
    let ed = &app.files.editor;
    let sidebar_btn = icon_btn(
        ICON_PANEL_L,
        Kind::Quiet,
        Msg::Files(FilesMsg::Editor(EditorMsg::ToggleSidebar)),
    );

    let mut strip = Row::new().spacing(SP1).align_y(Alignment::Center);
    let tab_count = ed.tabs.len();
    for (idx, tab) in ed.tabs.iter().enumerate() {
        let active = ed.active == Some(idx);
        let dirty = tab.is_dirty();
        let bg = if active { RAISED } else { CANVAS };
        let border = if active { LINE_2 } else { CANVAS };
        let fg = if active {
            if tab.preview {
                FG_2
            } else {
                FG
            }
        } else {
            FG_2
        };
        let ic = tab_icon(&tab.key.path);
        let title_font = if tab.preview {
            theme::ITALIC
        } else {
            theme::SANS
        };

        let mut inner = row![
            icon(ic, 13.0, if active { FG } else { FG_3 }),
            t(tab.name.clone(), T_META, fg).font(title_font),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center);
        if dirty {
            inner = inner.push(t("●", T_CAP, FG_2));
        }
        let close_btn = button(container(icon(ICON_CLOSE, 11.0, FG_3)).center(18))
            .padding(0)
            .style(|_, st| button::Style {
                background: Some(
                    if matches!(st, button::Status::Hovered | button::Status::Pressed) {
                        PICKED
                    } else {
                        iced::Color::TRANSPARENT
                    }
                    .into(),
                ),
                border: edge(iced::Color::TRANSPARENT, R_S),
                ..Default::default()
            })
            .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::CloseTab(idx))));
        inner = inner.push(close_btn);

        let pill = container(inner)
            .padding([3.0, SP2])
            .style(move |_| surface(bg, border, R_S));

        let tab_btn: El = mouse_area(pill)
            .interaction(iced::mouse::Interaction::Pointer)
            .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::SelectTab(idx))))
            .on_double_click(Msg::Files(FilesMsg::Editor(EditorMsg::PinTab(idx))))
            .on_middle_press(Msg::Files(FilesMsg::Editor(EditorMsg::CloseTab(idx))))
            .on_right_press(Msg::Files(FilesMsg::Editor(EditorMsg::TabMenu(Some(idx)))))
            .into();

        let menu = (ed.tab_menu == Some(idx)).then(|| {
            let mut items = Column::new().spacing(1).width(Length::Fixed(170.0));
            let mbtn = |label: &'static str, msg: Msg| -> El<'_> {
                button(t(label, T_META, FG))
                    .width(Length::Fill)
                    .padding([4.0, SP2])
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
            if tab.preview {
                items = items.push(mbtn(
                    "Keep Open",
                    Msg::Files(FilesMsg::Editor(EditorMsg::PinTab(idx))),
                ));
            }
            if idx > 0 {
                items = items.push(mbtn(
                    "Move Left",
                    Msg::Files(FilesMsg::Editor(EditorMsg::MoveTab(idx, -1))),
                ));
            }
            if idx + 1 < tab_count {
                items = items.push(mbtn(
                    "Move Right",
                    Msg::Files(FilesMsg::Editor(EditorMsg::MoveTab(idx, 1))),
                ));
            }
            items = items.push(hline());
            items = items.push(mbtn(
                "Close",
                Msg::Files(FilesMsg::Editor(EditorMsg::CloseTab(idx))),
            ));
            if tab_count > 1 {
                items = items.push(mbtn(
                    "Close Others",
                    Msg::Files(FilesMsg::Editor(EditorMsg::CloseOtherTabs(idx))),
                ));
            }
            items = items.push(mbtn(
                "Close Saved",
                Msg::Files(FilesMsg::Editor(EditorMsg::CloseSavedTabs)),
            ));
            items = items.push(hline());
            items = items.push(mbtn(
                "Copy Path",
                Msg::Files(FilesMsg::CopyPath(tab.key.path.clone())),
            ));
            if tab.key.node.is_local() {
                items = items.push(mbtn(
                    "Reveal in File Manager",
                    Msg::Files(FilesMsg::Reveal(tab.key.path.clone())),
                ));
            }
            boxed(items, OVERLAY, LINE_2, R_L).padding(SP1).into()
        });

        strip = strip.push(crate::w::popover(
            tab_btn,
            menu,
            Msg::Files(FilesMsg::Editor(EditorMsg::TabMenu(None))),
        ));
    }

    let tabs_scroll = scrollable(strip).direction(scrollable::Direction::Horizontal(
        scrollable::Scrollbar::new().width(2).scroller_width(2),
    ));

    container(
        row![sidebar_btn, tabs_scroll]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .height(34.0)
    .width(Length::Fill)
    .align_y(Alignment::Center)
    .into()
}

fn close_workspace_bar(app: &App) -> El<'_> {
    if !app.files.editor.confirm_close_all {
        return space::horizontal().width(0).into();
    }
    let dirty_count = app
        .files
        .editor
        .tabs
        .iter()
        .filter(|t| t.is_dirty())
        .count();
    let msg = if dirty_count == 1 {
        "1 file has unsaved changes. Close Files tab anyway?".to_string()
    } else {
        format!("{dirty_count} files have unsaved changes. Close Files tab anyway?")
    };
    let bar = row![
        components::fit(msg, T_META, FG, theme::SANS),
        btn(
            "Discard all & Close",
            Kind::Primary,
            false,
            None,
            Msg::Files(FilesMsg::Editor(EditorMsg::ConfirmCloseWorkspace)),
        ),
        btn(
            "Cancel",
            Kind::Quiet,
            false,
            None,
            Msg::Files(FilesMsg::Editor(EditorMsg::CancelCloseWorkspace)),
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);

    container(bar)
        .padding([SP1, SP3])
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE_2, 0.0))
        .into()
}

fn close_confirm_bar(app: &App) -> El<'_> {
    let Some(idx) = app.files.editor.confirm_close else {
        return space::horizontal().width(0).into();
    };
    let Some(tab) = app.files.editor.tabs.get(idx) else {
        return space::horizontal().width(0).into();
    };
    let bar = row![
        components::fit(
            format!("Save changes to \"{}\" before closing?", tab.name),
            T_META,
            FG,
            theme::SANS,
        ),
        btn(
            "Save",
            Kind::Primary,
            false,
            None,
            Msg::Files(FilesMsg::Editor(EditorMsg::ConfirmSaveAndClose(idx))),
        ),
        btn(
            "Discard",
            Kind::Quiet,
            false,
            None,
            Msg::Files(FilesMsg::Editor(EditorMsg::ConfirmDiscard(idx))),
        ),
        btn(
            "Cancel",
            Kind::Quiet,
            false,
            None,
            Msg::Files(FilesMsg::Editor(EditorMsg::CancelClose)),
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);

    container(bar)
        .padding([SP1, SP3])
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE_2, 0.0))
        .into()
}

fn file_toolbar<'a>(app: &'a App, tab: &'a OpenFileTab) -> El<'a> {
    let mut left = Row::new()
        .spacing(SP2)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .clip(true);
    if !tab.key.node.is_local() {
        left = left.push(
            boxed(
                t(format!("@{}", app.node_host(&tab.key.node)), T_CAP, FG_2),
                RAISED,
                LINE,
                R_S,
            )
            .padding([1.0, SP1]),
        );
    }
    left = left.push(components::fit(
        super::tilde(&tab.key.path),
        T_CAP,
        FG_3,
        MONO,
    ));

    let mut right = Row::new().spacing(SP1).align_y(Alignment::Center);

    if let TabBody::Text(doc) = &tab.body {
        if doc.is_markdown {
            right = right.push(md_mode_segmented(doc.md_mode));
            if let Some(md) = &doc.md_doc {
                if !md.outline().is_empty() {
                    right = right.push(outline_trigger(doc));
                }
            }
        }
        let code_visible = !doc.is_markdown || doc.md_mode != MdMode::Preview;
        if code_visible {
            if crate::app::can_format_config(&tab.key.path) {
                right = right.push(btn(
                    "Format",
                    Kind::Quiet,
                    false,
                    None,
                    Msg::Files(FilesMsg::Editor(EditorMsg::Format)),
                ));
            }
            right = right.push(icon_btn_s(
                ICON_SEARCH,
                Kind::Quiet,
                Msg::Files(FilesMsg::Editor(EditorMsg::OpenSearch)),
            ));
            let wrap_on = doc.editor.wrap_enabled();
            let wrap_bg = if wrap_on { PICKED } else { CANVAS };
            let wrap_fg = if wrap_on { FG } else { FG_3 };
            let wrap_border = if wrap_on { LINE_2 } else { CANVAS };
            right = right.push(
                button(container(icon(ICON_WRAP, 13.0, wrap_fg)).center(24))
                    .padding(0)
                    .style(move |_, _| button::Style {
                        background: Some(wrap_bg.into()),
                        border: edge(wrap_border, R_S),
                        ..Default::default()
                    })
                    .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::ToggleWrap))),
            );
        }
        right = right.push(icon_btn_s(
            ICON_RESTART,
            Kind::Quiet,
            Msg::Files(FilesMsg::Editor(EditorMsg::Reload)),
        ));
        if doc.can_write {
            let save_label = if doc.saving { "Saving…" } else { "Save" };
            let save_kind = if (doc.is_dirty() || doc.deleted_on_disk) && !doc.saving {
                Kind::Primary
            } else {
                Kind::Quiet
            };
            right = right.push(btn(
                save_label,
                save_kind,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::Save { force: false })),
            ));
        } else {
            right = right.push(
                boxed(
                    t("Read-only (update daemon)", T_CAP, FG_3),
                    RAISED,
                    LINE,
                    R_S,
                )
                .padding([SP1, SP2]),
            );
        }
    }

    right = right.push(icon_btn_s(
        ICON_EXTERNAL,
        Kind::Quiet,
        Msg::Files(FilesMsg::Editor(EditorMsg::OpenExternal(
            tab.key.path.clone(),
        ))),
    ));

    container(row![left, right].spacing(SP2).align_y(Alignment::Center))
        .padding([SP1, SP2])
        .height(32.0)
        .width(Length::Fill)
        .align_y(Alignment::Center)
        .into()
}

fn outline_trigger(doc: &TextDoc) -> El<'_> {
    let trigger = icon_btn_s(
        ICON_OUTLINE,
        Kind::Quiet,
        Msg::Files(FilesMsg::Editor(EditorMsg::SetOutline(!doc.outline_open))),
    );
    let menu = doc.outline_open.then(|| {
        let headings = doc.md_doc.as_ref().map(|m| m.outline()).unwrap_or_default();
        let mut col = Column::new().spacing(1).width(Length::Fixed(240.0));
        col = col.push(container(semi("Outline", T_CAP, FG_3)).padding([SP1, SP2]));
        col = col.push(hline());
        for h in headings.into_iter().take(40) {
            let indent = f32::from(h.level.saturating_sub(1).min(4)) * 10.0;
            let line = h.line;
            col = col.push(
                button(
                    row![
                        space::horizontal().width(indent),
                        components::fit(h.text, T_META, FG, theme::SANS),
                    ]
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([4.0, SP2])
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
                .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::JumpToLine(line)))),
            );
        }
        boxed(scrollable(col).height(Length::Shrink), OVERLAY, LINE_2, R_L)
            .padding(SP1)
            .max_height(320.0)
            .into()
    });
    crate::w::popover(
        trigger,
        menu,
        Msg::Files(FilesMsg::Editor(EditorMsg::SetOutline(false))),
    )
}

fn md_mode_segmented<'a>(active: MdMode) -> El<'a> {
    let mut segs = Row::new().spacing(2).align_y(Alignment::Center);
    for mode in MdMode::ALL {
        let on = mode == active;
        let bg = if on { PICKED } else { CANVAS };
        let border = if on { LINE_2 } else { CANVAS };
        let fg = if on { FG } else { FG_3 };
        segs = segs.push(
            button(t(mode.label(), T_CAP, fg))
                .padding([3.0, SP2])
                .style(move |_, _| button::Style {
                    background: Some(bg.into()),
                    border: edge(border, R_S),
                    ..Default::default()
                })
                .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::SetMdMode(mode)))),
        );
    }
    boxed(segs, CANVAS, LINE, R_S).padding(2.0).into()
}

fn status_banner(tab: &OpenFileTab) -> El<'_> {
    let TabBody::Text(doc) = &tab.body else {
        return space::horizontal().width(0).into();
    };
    if doc.deleted_on_disk {
        let bar = row![
            components::fit("This file was deleted on disk.", T_META, FG, theme::SANS,),
            btn(
                "Save again",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::Save { force: true })),
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center);
        return container(bar)
            .padding([SP1, SP3])
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE_2, 0.0))
            .into();
    }
    if let Some(conflict) = &doc.conflict {
        let bar = row![
            components::fit(
                format!("Changed on disk: {conflict}"),
                T_META,
                FG,
                theme::SANS,
            ),
            btn(
                "Diff",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::ShowConflictDiff)),
            ),
            btn(
                "Reload",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::Reload)),
            ),
            btn(
                "Overwrite",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::Save { force: true })),
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center);
        return container(bar)
            .padding([SP1, SP3])
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE_2, 0.0))
            .into();
    }
    if let Some(err) = &doc.save_error {
        let bar = row![
            components::fit(format!("Save error: {err}"), T_META, FG, theme::SANS),
            btn(
                "Retry",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::Save { force: false })),
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center);
        return container(bar)
            .padding([SP1, SP3])
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE_2, 0.0))
            .into();
    }
    space::horizontal().width(0).into()
}

fn tab_body<'a>(app: &'a App, tab: &'a OpenFileTab) -> El<'a> {
    match &tab.body {
        TabBody::Loading => container(t("Loading file…", T_BODY, FG_3))
            .padding(SP4)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
        TabBody::Error(err) => container(
            column![
                semi("Cannot open file", T_BODY, FG),
                t(err.clone(), T_META, FG_2),
                row![
                    btn(
                        "Retry",
                        Kind::Quiet,
                        false,
                        None,
                        Msg::Files(FilesMsg::Editor(EditorMsg::Reload)),
                    ),
                    btn(
                        "Open externally",
                        Kind::Quiet,
                        false,
                        None,
                        Msg::Files(FilesMsg::Editor(EditorMsg::OpenExternal(
                            tab.key.path.clone(),
                        ))),
                    ),
                ]
                .spacing(SP2),
            ]
            .spacing(SP2),
        )
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into(),
        TabBody::Unsupported { reason, size } => container(
            boxed(
                column![
                    row![
                        icon(tab_icon(&tab.key.path), 18.0, FG_2),
                        semi(tab.name.clone(), T_BODY, FG),
                    ]
                    .spacing(SP2)
                    .align_y(Alignment::Center),
                    t(reason.clone(), T_META, FG_2),
                    mono(format_size(*size), T_CAP, FG_3),
                    btn(
                        "Open externally",
                        Kind::Primary,
                        false,
                        None,
                        Msg::Files(FilesMsg::Editor(EditorMsg::OpenExternal(
                            tab.key.path.clone(),
                        ))),
                    ),
                ]
                .spacing(SP2),
                RAISED,
                LINE_2,
                R_L,
            )
            .padding(SP4),
        )
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into(),
        TabBody::LargeText {
            text,
            offset,
            total_size,
            page_len,
            loading_page,
            search_query,
            search_loading,
            search_matches,
            search_error,
        } => large_text_body(
            text,
            *offset,
            *total_size,
            *page_len,
            *loading_page,
            search_query,
            *search_loading,
            search_matches,
            search_error.as_deref(),
        ),
        TabBody::Image {
            handle,
            size,
            width,
            height,
        } => {
            let content = Column::new()
                .spacing(SP3)
                .align_x(Alignment::Center)
                .push(iced::widget::image(handle.clone()))
                .push(mono(
                    format!("{width} x {height} px · {}", format_size(*size)),
                    T_CAP,
                    FG_3,
                ));
            scrollable(container(content).padding(SP4).center_x(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        }
        TabBody::Text(doc) => text_doc_body(app, doc),
    }
}

#[allow(clippy::too_many_arguments)]
fn large_text_body<'a>(
    text: &'a str,
    offset: u64,
    total_size: u64,
    page_len: usize,
    loading_page: bool,
    search_query: &'a str,
    search_loading: bool,
    search_matches: &'a [protoagent_protocol::FileSearchMatch],
    search_error: Option<&'a str>,
) -> El<'a> {
    let page = u64::from(LARGE_FILE_PAGE_BYTES);
    let end = offset.saturating_add(page_len as u64).min(total_size);
    let prev_off = offset.saturating_sub(page);
    let next_off = offset
        .saturating_add(page_len.max(1) as u64)
        .min(total_size.saturating_sub(1));
    let tail_off = total_size.saturating_sub(page);

    let search_input = iced::widget::text_input("Find in file…", search_query)
        .size(T_CAP)
        .width(Length::Fixed(180.0))
        .padding([SP1, SP2])
        .on_input(|q| Msg::Files(FilesMsg::Editor(EditorMsg::LargeSearchQuery(q))))
        .on_submit(Msg::Files(FilesMsg::Editor(EditorMsg::LargeSearchSubmit)));

    let nav = container(
        row![
            mono(
                format!(
                    "Read-only large file · {}–{} of {}",
                    format_size(offset),
                    format_size(end),
                    format_size(total_size)
                ),
                T_CAP,
                FG_2,
            ),
            space::horizontal(),
            search_input,
            btn(
                if search_loading { "Finding…" } else { "Find" },
                Kind::Quiet,
                search_loading,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::LargeSearchSubmit)),
            ),
            btn(
                "Top",
                Kind::Quiet,
                offset == 0 || loading_page,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::LargePage(0))),
            ),
            btn(
                "Prev",
                Kind::Quiet,
                offset == 0 || loading_page,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::LargePage(prev_off))),
            ),
            btn(
                "Next",
                Kind::Quiet,
                end >= total_size || loading_page,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::LargePage(next_off))),
            ),
            btn(
                "Tail",
                Kind::Quiet,
                offset >= tail_off || loading_page,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::LargePage(tail_off))),
            ),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .width(Length::Fill)
    .style(|_| surface(RAISED, LINE, 0.0));

    let hits_bar: El<'a> = if let Some(err) = search_error {
        container(t(format!("Search error: {err}"), T_CAP, FG_2))
            .padding([SP1, SP2])
            .width(Length::Fill)
            .into()
    } else if !search_matches.is_empty() {
        let mut pills = Row::new().spacing(SP1).align_y(Alignment::Center);
        pills = pills.push(t(format!("{} matches:", search_matches.len()), T_CAP, FG_3));
        for m in search_matches.iter().take(24) {
            let off = m.offset;
            pills = pills.push(
                button(mono(format!("L{}", m.line), T_CAP, FG_2))
                    .padding([1.0, SP1])
                    .style(|_, st| button::Style {
                        background: Some(
                            if matches!(st, button::Status::Hovered | button::Status::Pressed) {
                                PICKED
                            } else {
                                RAISED
                            }
                            .into(),
                        ),
                        border: edge(LINE, R_S),
                        ..Default::default()
                    })
                    .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::LargePage(off)))),
            );
        }
        container(
            scrollable(pills).direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(2).scroller_width(2),
            )),
        )
        .padding([SP1, SP2])
        .width(Length::Fill)
        .style(|_| surface(CANVAS, LINE, 0.0))
        .into()
    } else {
        space::horizontal().width(0).into()
    };

    let body = scrollable(
        container(
            t(text.to_string(), T_META, FG)
                .font(MONO)
                .wrapping(iced::widget::text::Wrapping::None),
        )
        .padding(SP3),
    )
    .direction(scrollable::Direction::Both {
        vertical: scrollable::Scrollbar::default(),
        horizontal: scrollable::Scrollbar::default(),
    })
    .width(Length::Fill)
    .height(Length::Fill);

    column![nav, hline(), hits_bar, body]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn code_editor_with_lsp(doc: &TextDoc) -> El<'_> {
    let base = doc
        .editor
        .view()
        .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
    if doc.lsp_server.is_some()
        && (doc.lsp_overlay.hover_visible || doc.lsp_overlay.completion_visible)
    {
        let overlay = iced_code_editor::view_lsp_overlay(
            &doc.lsp_overlay,
            &doc.editor,
            &iced::Theme::Dark,
            doc.editor.font_size(),
            doc.editor.line_height(),
            |m| Msg::Files(FilesMsg::Editor(EditorMsg::LspOverlay(m))),
        );
        iced::widget::stack![base, overlay]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    } else {
        base
    }
}

fn text_doc_body<'a>(app: &'a App, doc: &'a TextDoc) -> El<'a> {
    if let Some(overlay) = &doc.diff_view {
        return diff_overlay_view(overlay);
    }
    if doc.is_markdown {
        match doc.md_mode {
            MdMode::Preview => render_md_doc(doc),
            MdMode::Split => {
                let left_p = (app.files.editor.md_split_ratio * 100.0).round() as u16;
                let left_p = left_p.clamp(25, 75);
                let right_p = 100 - left_p;
                let left = container(code_editor_with_lsp(doc))
                    .width(Length::FillPortion(left_p))
                    .height(Length::Fill)
                    .clip(true);
                let right = container(render_md_doc(doc))
                    .width(Length::FillPortion(right_p))
                    .height(Length::Fill)
                    .clip(true);
                row![left, drag_divider(EditorDivider::MdSplit), right]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
            MdMode::Source => container(code_editor_with_lsp(doc))
                .width(Length::Fill)
                .height(Length::Fill)
                .clip(true)
                .into(),
        }
    } else {
        container(code_editor_with_lsp(doc))
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true)
            .into()
    }
}

fn render_md_doc(doc: &TextDoc) -> El<'_> {
    let Some(md) = &doc.md_doc else {
        return container(t("Rendering Markdown…", T_META, FG_3))
            .padding(SP4)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
    };
    view_markdown(
        md,
        |url| Msg::Files(FilesMsg::Editor(EditorMsg::MdLink(url))),
        |url| doc.md_images.get(url).and_then(Option::clone),
        |code| Msg::Files(FilesMsg::Editor(EditorMsg::MdCopyCode(code))),
        Some(|range| Msg::Files(FilesMsg::Editor(EditorMsg::ToggleMdTask(range)))),
        Some(doc.md_scroll_id.clone()),
    )
}

fn diff_overlay_view(overlay: &DiffOverlay) -> El<'_> {
    let mut header = row![semi(overlay.title.clone(), T_META, FG), space::horizontal(),]
        .spacing(SP2)
        .align_y(Alignment::Center);

    if overlay.is_conflict {
        header = header
            .push(btn(
                "Reload from disk",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::Reload)),
            ))
            .push(btn(
                "Overwrite disk",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::Save { force: true })),
            ));
    }
    header = header.push(btn(
        "Close diff",
        Kind::Quiet,
        false,
        None,
        Msg::Files(FilesMsg::Editor(EditorMsg::CloseDiff)),
    ));

    let head_bar = container(header)
        .padding([SP1, SP3])
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE, 0.0));

    let mut list = Column::new().spacing(1).padding(SP2);
    if overlay.rows.is_empty() {
        list = list.push(container(t("No textual differences.", T_META, FG_3)).padding(SP2));
    } else {
        for r in &overlay.rows {
            let (prefix, fg, bg) = match r.tag {
                DiffTag::Header => ("@@", FG_3, RAISED),
                DiffTag::Equal => (" ", FG_2, CANVAS),
                DiffTag::Delete => ("-", NEG, CANVAS),
                DiffTag::Insert => ("+", POS, CANVAS),
            };
            let old_s = r
                .old_line
                .map_or_else(|| "    ".to_string(), |n| format!("{n:>4}"));
            let new_s = r
                .new_line
                .map_or_else(|| "    ".to_string(), |n| format!("{n:>4}"));
            let line_row = if r.tag == DiffTag::Header {
                row![mono(r.text.clone(), T_CAP, fg)]
            } else {
                row![
                    mono(old_s, T_CAP, FG_3),
                    mono(new_s, T_CAP, FG_3),
                    mono(format!("{prefix} {}", r.text), T_META, fg)
                        .wrapping(iced::widget::text::Wrapping::None),
                ]
                .spacing(SP2)
            };
            list = list.push(
                container(line_row)
                    .padding([1.0, SP2])
                    .width(Length::Fill)
                    .style(move |_| surface(bg, bg, 0.0)),
            );
        }
    }

    let body = scrollable(list)
        .direction(scrollable::Direction::Both {
            vertical: scrollable::Scrollbar::default(),
            horizontal: scrollable::Scrollbar::default(),
        })
        .width(Length::Fill)
        .height(Length::Fill);

    column![head_bar, hline(), body]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn editor_status_bar(tab: &OpenFileTab) -> El<'_> {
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
