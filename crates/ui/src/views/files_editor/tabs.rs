//! The editor's tab strip and the close prompts (one tab, the whole Files workspace).

use super::*;
use iced::widget::row;

pub(in crate::views) fn tab_strip(app: &App) -> El<'_> {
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
            theme::SANS_ITALIC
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

    let mut left_ctls = Row::new().spacing(SP1).align_y(Alignment::Center);
    if let Some(ret) = app.valid_return_target() {
        left_ctls = left_ctls
            .push(back_label_btn(&ret.label))
            .push(space::horizontal().width(SP1))
            .push(container(vline()).height(16.0))
            .push(space::horizontal().width(SP1));
    }
    left_ctls = left_ctls.push(sidebar_btn);

    container(
        row![left_ctls, tabs_scroll]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .height(34.0)
    .width(Length::Fill)
    .align_y(Alignment::Center)
    .into()
}

pub(in crate::views) fn close_workspace_bar(app: &App) -> El<'_> {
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

pub(in crate::views) fn close_confirm_bar(app: &App) -> El<'_> {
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
