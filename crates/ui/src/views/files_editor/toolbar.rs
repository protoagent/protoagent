//! A file tab's toolbar: path, Markdown mode, outline, actions, and the status banner.

use super::*;
use iced::widget::row;

pub(in crate::views) fn file_toolbar<'a>(app: &'a App, tab: &'a OpenFileTab) -> El<'a> {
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
            if doc.is_markdown
                && doc.md_mode == MdMode::Preview
                && !doc.is_dirty()
                && !doc.deleted_on_disk
                && !doc.saving
            {
                right = right.push(edit_preview_btn());
            } else {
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
            }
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
        Msg::Files(FilesMsg::Editor(EditorMsg::OpenExternal {
            node: tab.key.node.clone(),
            path: tab.key.path.clone(),
        })),
    ));

    container(row![left, right].spacing(SP2).align_y(Alignment::Center))
        .padding([SP1, SP2])
        .height(32.0)
        .width(Length::Fill)
        .align_y(Alignment::Center)
        .into()
}

pub(in crate::views) fn outline_trigger(doc: &TextDoc) -> El<'_> {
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

pub(in crate::views) fn md_mode_segmented<'a>(active: MdMode) -> El<'a> {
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

pub(in crate::views) fn status_banner(tab: &OpenFileTab) -> El<'_> {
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
