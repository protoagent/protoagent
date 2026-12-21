//! A tab's body: text in the code editor, paged large files, rendered Markdown, images and
//! the diff overlay.

use super::*;
use iced::widget::{column, row};

pub(in crate::views) fn tab_body<'a>(app: &'a App, tab: &'a OpenFileTab) -> El<'a> {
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
                        Msg::Files(FilesMsg::Editor(EditorMsg::OpenExternal {
                            node: tab.key.node.clone(),
                            path: tab.key.path.clone(),
                        })),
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
                        Msg::Files(FilesMsg::Editor(EditorMsg::OpenExternal {
                            node: tab.key.node.clone(),
                            path: tab.key.path.clone(),
                        })),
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
        TabBody::Svg { handle, size } => {
            let content = Column::new()
                .spacing(SP3)
                .align_x(Alignment::Center)
                .push(iced::widget::svg(handle.clone()).width(Length::Shrink))
                .push(
                    row![
                        mono(format!("SVG · {}", format_size(*size)), T_CAP, FG_3),
                        btn(
                            "Edit XML",
                            Kind::Quiet,
                            false,
                            None,
                            Msg::Files(FilesMsg::Editor(EditorMsg::EditSvgSource)),
                        ),
                    ]
                    .spacing(SP2)
                    .align_y(Alignment::Center),
                );
            scrollable(container(content).padding(SP4).center_x(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        }
        TabBody::Text(doc) => text_doc_body(app, doc),
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::views) fn large_text_body<'a>(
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

pub(in crate::views) fn code_editor_with_lsp(doc: &TextDoc) -> El<'_> {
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

pub(in crate::views) fn text_doc_body<'a>(app: &'a App, doc: &'a TextDoc) -> El<'a> {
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

pub(in crate::views) fn render_md_doc(doc: &TextDoc) -> El<'_> {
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

pub(in crate::views) fn diff_overlay_view(overlay: &DiffOverlay) -> El<'_> {
    let mut mode_segs = Row::new().spacing(2).align_y(Alignment::Center);
    for mode in DiffViewMode::ALL {
        let on = mode == overlay.mode;
        let bg = if on { PICKED } else { CANVAS };
        let border = if on { LINE_2 } else { CANVAS };
        let fg = if on { FG } else { FG_3 };
        mode_segs = mode_segs.push(
            button(t(mode.label(), T_CAP, fg))
                .padding([3.0, SP2])
                .style(move |_, _| button::Style {
                    background: Some(bg.into()),
                    border: edge(border, R_S),
                    ..Default::default()
                })
                .on_press(Msg::Files(FilesMsg::Editor(EditorMsg::SetDiffMode(mode)))),
        );
    }
    let mode_toggle = boxed(mode_segs, CANVAS, LINE, R_S).padding(2.0);

    let mut header = row![
        semi(overlay.title.clone(), T_META, FG),
        space::horizontal(),
        mode_toggle,
    ]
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
    } else if overlay.confirm_revert {
        header = header
            .push(t("Revert to HEAD?", T_CAP, FG_2))
            .push(btn(
                "Revert",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::ConfirmRevert)),
            ))
            .push(btn(
                "Cancel",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::Editor(EditorMsg::CancelRevert)),
            ));
    } else {
        header = header.push(btn(
            "Revert to HEAD",
            Kind::Quiet,
            false,
            None,
            Msg::Files(FilesMsg::Editor(EditorMsg::RequestRevert)),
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

    let diff_content: El<'_> = if overlay.precomputed.is_empty() {
        container(t("No textual differences.", T_META, FG_3))
            .padding(SP3)
            .into()
    } else {
        components::view_precomputed_diff(
            &overlay.precomputed,
            overlay.mode,
            overlay.scroll_y,
            overlay.viewport_h,
        )
    };

    let body = scrollable(diff_content)
        .id(overlay.scroll_id.clone())
        .on_scroll(|vp| {
            Msg::Files(FilesMsg::Editor(EditorMsg::DiffScrolled {
                offset_y: vp.absolute_offset().y,
                viewport_h: vp.bounds().height,
            }))
        })
        .width(Length::Fill)
        .height(Length::Fill);

    column![head_bar, hline(), body]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}
