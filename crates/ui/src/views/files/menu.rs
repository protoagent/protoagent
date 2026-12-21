//! An entry's context menu and the ghost of files dragged to a session.

use super::*;
use iced::widget::row;

pub(in crate::views) fn row_menu_trigger<'a>(app: &'a App, e: &'a FileEntry) -> El<'a> {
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

pub(in crate::views) fn entry_menu<'a>(app: &'a App, e: &'a FileEntry) -> El<'a> {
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
            Msg::Files(FilesMsg::Editor(EditorMsg::OpenExternal {
                node: app.files.node.clone(),
                path: e.path.clone(),
            })),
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
