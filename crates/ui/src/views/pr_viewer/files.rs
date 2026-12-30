//! Files tab: the file tree, the selected file's diff with inline comment slots, image diffs.

use super::*;
use iced::widget::{column, row};

/// Counts unresolved review threads per file path in a single O(T) pass.
fn count_unresolved_by_file(threads: &[PrThread]) -> std::collections::HashMap<&str, usize> {
    let mut counts = std::collections::HashMap::new();
    for th in threads {
        if !th.is_resolved {
            *counts.entry(th.path.as_str()).or_insert(0) += 1;
        }
    }
    counts
}

pub(super) fn files_tab<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    let key = &st.key;
    let q = st.file_filter.to_lowercase();
    let unresolved_by_file = count_unresolved_by_file(&ov.threads);

    let mut split = Row::new().width(Length::Fill).height(Length::Fill);

    if st.sidebar_open {
        let search_in = text_input("Filter files…", &st.file_filter)
            .on_input({
                let key = key.clone();
                move |s| Msg::PrViewer(PrViewerMsg::FilterFiles(key.clone(), s))
            })
            .size(fs(T_META))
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

        // Group filtered files by directory into a collapsible folder tree
        let mut by_dir: BTreeMap<&str, Vec<&PrFileEntry>> = BTreeMap::new();
        for f in ov
            .files
            .iter()
            .filter(|f| q.is_empty() || f.path.to_lowercase().contains(&q))
        {
            let (dir, _) = split_path(&f.path);
            by_dir.entry(dir).or_default().push(f);
        }

        let mut list = Column::new().spacing(SP_XS).width(Length::Fill);
        for (dir, files) in by_dir {
            let open = !st.collapsed_dirs.contains(dir);
            if !dir.is_empty() {
                let dir_label = dir.trim_end_matches('/');
                list = list.push(
                    area(
                        row![
                            chevron(open),
                            fit(dir_label.to_string(), fs(T_CAP), FG_3, MONO),
                        ]
                        .spacing(SP1)
                        .padding([SP1, SP2])
                        .align_y(Alignment::Center),
                        false,
                        Msg::PrViewer(PrViewerMsg::ToggleDir(key.clone(), dir.to_string())),
                    )
                    .width(Length::Fill),
                );
            }
            if !dir.is_empty() && !open {
                continue;
            }
            for f in files {
                let selected = st.selected_file.as_deref() == Some(f.path.as_str());
                let (_, name) = split_path(&f.path);
                let badge = match f.change_type.as_str() {
                    "ADDED" => "A",
                    "DELETED" => "D",
                    "RENAMED" => "R",
                    _ => "M",
                };
                let threads = unresolved_by_file
                    .get(f.path.as_str())
                    .copied()
                    .unwrap_or(0);
                let mut meta = row![
                    t(format!("+{}", f.additions), fs(T_CAP), POS).font(MONO),
                    t(format!("−{}", f.deletions), fs(T_CAP), NEG).font(MONO),
                ]
                .spacing(SP1);
                if threads > 0 {
                    meta = meta.push(
                        row![
                            oi("comment", FG_3, theme::ICON_BTN_S),
                            t(threads.to_string(), fs(T_CAP), FG_3),
                        ]
                        .spacing(SP_XS),
                    );
                }
                if f.viewed {
                    meta = meta.push(t("viewed", fs(T_CAP), FG_3));
                }
                let indent = if dir.is_empty() { SP2 } else { SP4 };
                let row_body = row![
                    t(badge, fs(T_CAP), FG_3).font(MONO_SEMI),
                    column![fit(name.to_string(), fs(T_META), FG, MONO), meta]
                        .spacing(SP_XS)
                        .width(Length::Fill),
                ]
                .spacing(SP2)
                .padding(iced::Padding {
                    top: SP1,
                    right: SP2,
                    bottom: SP1,
                    left: indent,
                })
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
        let pill_btn = |label_txt: &'static str, on: bool, msg: Msg| {
            let bg = if on { PICKED } else { iced::Color::TRANSPARENT };
            let bd = if on { LINE_2 } else { iced::Color::TRANSPARENT };
            area(
                container(t(label_txt, fs(T_CAP), if on { FG } else { FG_3 }))
                    .padding([SP_XS, SP2])
                    .style(move |_| surface(bg, bd, R_S)),
                false,
                msg,
            )
        };
        let mut toolbar = row![
            icon_btn_s(
                ICON_PANEL_L,
                Kind::Quiet,
                Msg::PrViewer(PrViewerMsg::ToggleSidebar(key.clone())),
            ),
            fit(path.clone(), fs(T_META), FG, MONO),
            space::horizontal(),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center);

        if let Some((_, _, short)) = &st.commit_scope {
            toolbar = toolbar.push(btn(
                &format!("Commit {short} ×"),
                Kind::Normal,
                true,
                None,
                Msg::PrViewer(PrViewerMsg::SetCommitScope(key.clone(), None)),
            ));
        }

        if let Some(FileDiffLoad::Loaded { source, .. }) = st.diffs.get(path) {
            let src_label = if source == "local_git" {
                "local git"
            } else {
                "GitHub API"
            };
            toolbar = toolbar.push(t(src_label, fs(T_CAP), FG_3));
        }
        toolbar = toolbar
            .push(pill_btn(
                "-w",
                st.ignore_ws,
                Msg::PrViewer(PrViewerMsg::ToggleIgnoreWs(key.clone())),
            ))
            .push(pill_btn(
                "Full ctx",
                st.full_context,
                Msg::PrViewer(PrViewerMsg::ToggleFullContext(key.clone())),
            ))
            .push(pill_btn(
                DiffViewMode::Unified.label(),
                st.diff_mode == DiffViewMode::Unified,
                Msg::PrViewer(PrViewerMsg::SetDiffMode(key.clone(), DiffViewMode::Unified)),
            ))
            .push(pill_btn(
                DiffViewMode::Split.label(),
                st.diff_mode == DiffViewMode::Split,
                Msg::PrViewer(PrViewerMsg::SetDiffMode(key.clone(), DiffViewMode::Split)),
            ))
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
            Some(FileDiffLoad::ImageLoaded { base, head }) => {
                image_diff_view(st, base.as_ref(), head.as_ref())
            }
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
                    let key_click = key.clone();
                    let file_threads: Vec<&PrThread> =
                        ov.threads.iter().filter(|th| th.path == *path).collect();
                    let rendered = view_precomputed_diff_interactive(
                        diff,
                        st.diff_mode,
                        st.diff_scroll_y,
                        st.diff_viewport_h,
                        move |ln, side| {
                            Msg::PrViewer(PrViewerMsg::OpenInlineAt(
                                key_click.clone(),
                                ln,
                                side.into(),
                            ))
                        },
                        move |ln, side| inline_slot(st, &file_threads, ln, side),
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

        column![
            container(toolbar)
                .padding([SP1, SP3])
                .width(Length::Fill)
                .style(|_| surface(RAISED, RAISED, 0.0)),
            hline(),
            container(body).width(Length::Fill).height(Length::Fill),
        ]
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

/// Renders existing review threads and/or the active inline composer directly beneath `line`.
pub(super) fn inline_slot<'a>(
    st: &'a PrTabState,
    file_threads: &[&'a PrThread],
    line: u32,
    side: &'static str,
) -> Option<El<'a>> {
    let matching: Vec<&PrThread> = file_threads
        .iter()
        .copied()
        .filter(|th| th.line == Some(line as u64))
        .collect();
    let composing = st
        .inline_target
        .as_ref()
        .is_some_and(|(l, s)| *l == line && s == side);
    if matching.is_empty() && !composing {
        return None;
    }
    let key = &st.key;
    let mut col = Column::new().spacing(SP2).width(Length::Fill);
    for th in matching {
        col = col.push(thread_card(st, th, false));
    }
    if composing {
        let input = text_input(
            &format!("Comment on line {line} ({side})…"),
            &st.inline_draft,
        )
        .on_input({
            let k = key.clone();
            move |s| Msg::PrViewer(PrViewerMsg::InlineDraft(k.clone(), s))
        })
        .on_submit(Msg::PrViewer(PrViewerMsg::SubmitInlineComment(key.clone())))
        .size(fs(T_META))
        .padding([SP1, SP2])
        .width(Length::Fill)
        .style(|_, s| components::input_style(s));
        let composer = boxed(
            row![
                input,
                btn(
                    "Add to review",
                    Kind::Normal,
                    true,
                    None,
                    Msg::PrViewer(PrViewerMsg::QueueInlineComment(key.clone())),
                ),
                btn(
                    "Post now",
                    Kind::Primary,
                    true,
                    None,
                    Msg::PrViewer(PrViewerMsg::SubmitInlineComment(key.clone())),
                ),
                btn(
                    "Cancel",
                    Kind::Quiet,
                    true,
                    None,
                    Msg::PrViewer(PrViewerMsg::CloseInline(key.clone())),
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
            OVERLAY,
            LINE_2,
            R_M,
        )
        .padding(SP2)
        .width(Length::Fill);
        col = col.push(composer);
    }
    Some(
        container(col)
            .padding([SP2, SP4])
            .width(Length::Fill)
            .into(),
    )
}

pub(super) fn image_diff_view<'a>(
    st: &'a PrTabState,
    base: Option<&'a ImageHandle>,
    head: Option<&'a ImageHandle>,
) -> El<'a> {
    let key = &st.key;
    let mut mode_row = Row::new().spacing(SP2).align_y(Alignment::Center);
    for m in ImageDiffMode::ALL {
        let on = st.image_mode == m;
        let bg = if on { PICKED } else { iced::Color::TRANSPARENT };
        let bd = if on { LINE_2 } else { iced::Color::TRANSPARENT };
        mode_row = mode_row.push(area(
            container(t(m.label(), fs(T_CAP), if on { FG } else { FG_3 }))
                .padding([SP_XS, SP2])
                .style(move |_| surface(bg, bd, R_S)),
            false,
            Msg::PrViewer(PrViewerMsg::SetImageMode(key.clone(), m)),
        ));
    }

    let img_card = |title: &'static str, handle: Option<&'a ImageHandle>| -> El<'a> {
        let inner: El<'a> = match handle {
            Some(h) => image(h.clone()).width(Length::Fill).into(),
            None => t("Not present", fs(T_META), FG_3).into(),
        };
        boxed(
            column![label(title), inner]
                .spacing(SP2)
                .width(Length::Fill),
            RAISED,
            LINE,
            R_L,
        )
        .padding(SP3)
        .width(Length::FillPortion(1))
        .into()
    };

    let body: El<'a> = match st.image_mode {
        ImageDiffMode::SideBySide => row![img_card("Before", base), img_card("After", head)]
            .spacing(SP3)
            .width(Length::Fill)
            .into(),
        ImageDiffMode::Before => img_card("Before", base),
        ImageDiffMode::After => img_card("After", head),
    };

    scroll(
        column![mode_row, body]
            .spacing(SP3)
            .padding(SP4)
            .width(Length::Fill),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unresolved_thread_counts_per_file() {
        let mk = |path: &str, is_resolved: bool| PrThread {
            id: String::new(),
            path: path.into(),
            line: Some(1),
            is_resolved,
            is_outdated: false,
            comments: Vec::new(),
        };
        let threads = [
            mk("src/a.rs", false),
            mk("src/a.rs", true),
            mk("src/a.rs", false),
            mk("src/b.rs", true),
            mk("src/c.rs", false),
        ];
        let counts = count_unresolved_by_file(&threads);
        assert_eq!(counts.get("src/a.rs"), Some(&2));
        assert_eq!(counts.get("src/b.rs"), None);
        assert_eq!(counts.get("src/c.rs"), Some(&1));
        assert_eq!(counts.len(), 2);
    }
}
