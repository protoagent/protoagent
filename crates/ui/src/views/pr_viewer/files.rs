//! Files tab: the changed-file list and the selected file's diff.

use super::*;
use iced::widget::{column, row};

pub(super) fn files_tab<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    let key = &st.key;
    let q = st.file_filter.to_lowercase();

    let mut split = Row::new().width(Length::Fill).height(Length::Fill);

    if st.sidebar_open {
        let search_in = text_input("Filter files…", &st.file_filter)
            .on_input({
                let key = key.clone();
                move |s| Msg::PrViewer(PrViewerMsg::FilterFiles(key.clone(), s))
            })
            .size(T_META)
            .padding([SP1, SP1])
            .style(|_, s| {
                let mut st = components::input_style(s);
                st.background = iced::Background::Color(iced::Color::TRANSPARENT);
                st.border.color = iced::Color::TRANSPARENT;
                st
            });
        let search = boxed(
            row![icon(ICON_SEARCH, theme::ICON_BTN_S, FG_3), search_in]
                .spacing(SP1)
                .align_y(Alignment::Center)
                .padding([0.0, SP2]),
            CANVAS,
            LINE_2,
            R_M,
        );

        let mut list = Column::new().spacing(SP_XS).width(Length::Fill);
        for f in ov
            .files
            .iter()
            .filter(|f| q.is_empty() || f.path.to_lowercase().contains(&q))
        {
            let selected = st.selected_file.as_deref() == Some(f.path.as_str());
            let (dir, name) = split_path(&f.path);
            let badge = match f.change_type.as_str() {
                "ADDED" => "A",
                "DELETED" => "D",
                "RENAMED" => "R",
                _ => "M",
            };
            let threads = ov
                .threads
                .iter()
                .filter(|th| th.path == f.path && !th.is_resolved)
                .count();
            let mut meta = row![
                t(format!("+{}", f.additions), T_CAP, POS).font(MONO),
                t(format!("−{}", f.deletions), T_CAP, NEG).font(MONO),
            ]
            .spacing(SP1);
            if threads > 0 {
                meta = meta.push(
                    row![
                        oi("comment", FG_3, theme::ICON_BTN_S),
                        t(threads.to_string(), T_CAP, FG_3),
                    ]
                    .spacing(SP_XS),
                );
            }
            if f.viewed {
                meta = meta.push(t("viewed", T_CAP, FG_3));
            }
            let row_body = row![
                t(badge, T_CAP, FG_3).font(MONO_SEMI),
                column![
                    fit(name.to_string(), T_META, FG, MONO),
                    if dir.is_empty() {
                        El::from(meta)
                    } else {
                        column![fit(dir.to_string(), T_CAP, FG_3, MONO), meta]
                            .spacing(SP_XS)
                            .into()
                    }
                ]
                .spacing(SP_XS)
                .width(Length::Fill),
            ]
            .spacing(SP2)
            .padding([SP1, SP2])
            .align_y(Alignment::Start);

            list = list.push(
                area(
                    row_body,
                    selected,
                    Msg::PrViewer(PrViewerMsg::SelectFile(key.clone(), f.path.clone())),
                )
                .width(Length::Fill),
            );
        }

        let sidebar = column![
            container(search).padding(SP2),
            hline(),
            scroll(container(list).padding(SP1)),
        ]
        .width(Length::Fixed(FILE_LIST_W))
        .height(Length::Fill);

        split = split.push(sidebar).push(vline());
    }

    // Right diff pane
    let diff_pane: El<'a> = if let Some(path) = &st.selected_file {
        let viewed = ov
            .files
            .iter()
            .find(|f| f.path == *path)
            .is_some_and(|f| f.viewed);
        let mode_btn = |m: DiffViewMode| {
            let on = st.diff_mode == m;
            let bg = if on { PICKED } else { iced::Color::TRANSPARENT };
            let bd = if on { LINE_2 } else { iced::Color::TRANSPARENT };
            area(
                container(t(m.label(), T_CAP, if on { FG } else { FG_3 }))
                    .padding([SP_XS, SP2])
                    .style(move |_| surface(bg, bd, R_S)),
                false,
                Msg::PrViewer(PrViewerMsg::SetDiffMode(key.clone(), m)),
            )
        };
        let mut toolbar = row![
            icon_btn_s(
                ICON_PANEL_L,
                Kind::Quiet,
                Msg::PrViewer(PrViewerMsg::ToggleSidebar(key.clone())),
            ),
            fit(path.clone(), T_META, FG, MONO),
            space::horizontal(),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center);

        if let Some(FileDiffLoad::Loaded { source, .. }) = st.diffs.get(path) {
            let src_label = if source == "local_git" {
                "local git"
            } else {
                "GitHub API"
            };
            toolbar = toolbar.push(t(src_label, T_CAP, FG_3));
        }
        toolbar = toolbar
            .push(mode_btn(DiffViewMode::Unified))
            .push(mode_btn(DiffViewMode::Split))
            .push(btn(
                if viewed { "Viewed ✓" } else { "Mark viewed" },
                if viewed { Kind::Normal } else { Kind::Quiet },
                true,
                None,
                Msg::PrViewer(PrViewerMsg::ToggleFileViewed(
                    key.clone(),
                    path.clone(),
                    !viewed,
                )),
            ))
            .push(btn(
                "Comment line",
                Kind::Quiet,
                true,
                None,
                Msg::PrViewer(PrViewerMsg::ToggleInlineComposer(key.clone())),
            ));
        if st.session.is_some() {
            toolbar = toolbar.push(btn(
                "Send to agent",
                Kind::Quiet,
                true,
                None,
                Msg::PrViewer(PrViewerMsg::SendFileToAgent(key.clone(), path.clone())),
            ));
        }
        if !st.workdir.is_empty() {
            toolbar = toolbar.push(btn(
                "Edit in Files",
                Kind::Quiet,
                true,
                None,
                Msg::PrViewer(PrViewerMsg::OpenFileInEditor(key.clone(), path.clone())),
            ));
        }

        let body: El<'a> = match st.diffs.get(path) {
            None if is_generated_or_lockfile(path) => container(state_block(Block::Empty {
                title: "Generated or lockfile hidden".into(),
                why: "Collapsed by default to keep large PRs fast.".into(),
                action: Some((
                    "Load diff anyway",
                    Msg::PrViewer(PrViewerMsg::ForceLoadFile(key.clone(), path.clone())),
                )),
            }))
            .padding(SP4)
            .into(),
            None | Some(FileDiffLoad::Idle | FileDiffLoad::Loading) => {
                container(state_block(Block::Loading {
                    title: format!("Loading diff for {path}…"),
                }))
                .padding(SP4)
                .into()
            }
            Some(FileDiffLoad::Error(e)) => container(state_block(Block::Empty {
                title: "Could not load file diff".into(),
                why: e.clone(),
                action: Some((
                    "Retry",
                    Msg::PrViewer(PrViewerMsg::ForceLoadFile(key.clone(), path.clone())),
                )),
            }))
            .padding(SP4)
            .into(),
            Some(FileDiffLoad::Loaded {
                diff, truncated, ..
            }) => {
                if diff.is_empty() {
                    container(state_block(Block::Empty {
                        title: if *truncated {
                            "Binary or oversized diff".into()
                        } else {
                            "No textual changes".into()
                        },
                        why: "Open on GitHub to inspect raw binary or truncated patches.".into(),
                        action: Some((
                            "Open on GitHub",
                            Msg::Window(WindowMsg::OpenUrl(st.url.clone())),
                        )),
                    }))
                    .padding(SP4)
                    .into()
                } else {
                    let key_sc = key.clone();
                    let rendered = view_precomputed_diff(
                        diff,
                        st.diff_mode,
                        st.diff_scroll_y,
                        st.diff_viewport_h,
                    );
                    scrollable(rendered)
                        .on_scroll(move |vp| {
                            Msg::PrViewer(PrViewerMsg::DiffScrolled(
                                key_sc.clone(),
                                vp.absolute_offset().y,
                                vp.bounds().height,
                            ))
                        })
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .into()
                }
            }
        };

        let mut col = column![container(toolbar)
            .padding([SP1, SP3])
            .width(Length::Fill)
            .style(|_| surface(RAISED, RAISED, 0.0))];
        if st.inline_open {
            let line_in = text_input("Line #", &st.inline_line)
                .on_input({
                    let k = key.clone();
                    move |s| Msg::PrViewer(PrViewerMsg::InlineLine(k.clone(), s))
                })
                .size(T_META)
                .padding([SP1, SP2])
                .width(Length::Fixed(80.0))
                .style(|_, s| components::input_style(s));
            let body_in = text_input("Inline comment on this file…", &st.inline_draft)
                .on_input({
                    let k = key.clone();
                    move |s| Msg::PrViewer(PrViewerMsg::InlineDraft(k.clone(), s))
                })
                .on_submit(Msg::PrViewer(PrViewerMsg::SubmitInlineComment(key.clone())))
                .size(T_META)
                .padding([SP1, SP2])
                .width(Length::Fill)
                .style(|_, s| components::input_style(s));
            col = col.push(hline()).push(
                container(
                    row![
                        line_in,
                        body_in,
                        btn(
                            "Post",
                            Kind::Primary,
                            true,
                            None,
                            Msg::PrViewer(PrViewerMsg::SubmitInlineComment(key.clone())),
                        ),
                    ]
                    .spacing(SP2)
                    .align_y(Alignment::Center),
                )
                .padding([SP2, SP3])
                .width(Length::Fill)
                .style(|_| surface(OVERLAY, OVERLAY, 0.0)),
            );
        }
        col.push(hline())
            .push(container(body).width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    } else {
        container(state_block(Block::Empty {
            title: "No files changed".into(),
            why: "This pull request has no changed files.".into(),
            action: None,
        }))
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    };

    split.push(diff_pane).into()
}
