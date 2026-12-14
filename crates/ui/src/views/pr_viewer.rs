//! Built-in PR Viewer workspace tab (`views::pr_viewer`): compact GitHub-styled PR header +
//! interactive Review bar, Overview (`MdDoc` + conversation + threads with Reply/Resolve/Send to
//! agent + comment composer), Files (file list + virtualized Unified/Split `PrecomputedDiff` +
//! Viewed toggle + inline comment composer + Send to agent), Checks (runs + log viewer + Re-run
//! failed + Send log), and Commits.

use super::*;
use crate::app::{FileDiffLoad, JobLogLoad, PrTabState, PrViewerMsg, PrViewerTab};
use components::{
    area, boxed, btn, check_run_icon, fit, hline, icon, icon_btn_s, label, oi, pr_state_badge,
    scroll, semi, state_block, surface, t, verdict, view_markdown_blocks, view_precomputed_diff,
    vline, Block, Kind, Verdict, ICON_EXTERNAL, ICON_PANEL_L, ICON_RESTART, ICON_SEARCH,
};
use iced::widget::{column, container, row, scrollable, space, text_input, Column, Row};
use iced::{Alignment, Length};
use protoagent_core::github::{PrOverview, State};
use protoagent_ui_lib::diff_model::{is_generated_or_lockfile, split_path, DiffViewMode};
use theme::{
    CANVAS, FG, FG_2, FG_3, LINE, LINE_2, MONO, MONO_SEMI, NEG, OVERLAY, PICKED, POS, RAISED, R_L,
    R_M, R_S, SANS, SANS_SEMI, SP1, SP2, SP3, SP4, SP_S, SP_XS, TERM_BG, T_BODY, T_CAP, T_HEAD,
    T_META, T_TITLE,
};

const FILE_LIST_W: f32 = 260.0;
const CHECKS_LIST_W: f32 = 300.0;

/// Main entry point rendered inside a `pane_grid` group when its active tab is a PR (`id.is_pr()`).
pub(super) fn panel<'a>(app: &'a App, key: &'a SessionKey) -> El<'a> {
    let Some(pr_key) = key.pr_key() else {
        return loading();
    };
    let Some(st) = app.pr_viewer.open.get(&pr_key) else {
        return loading();
    };
    let body: El<'a> = if st.loading && st.overview.is_none() {
        container(state_block(Block::Loading {
            title: format!("Loading {}…", pr_key.short_label()),
        }))
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    } else if let Some(err) = &st.error {
        container(state_block(Block::Empty {
            title: format!("Could not load {}", pr_key.short_label()),
            why: err.clone(),
            action: Some((
                "Open on GitHub",
                Msg::Window(WindowMsg::OpenUrl(st.url.clone())),
            )),
        }))
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    } else if let Some(ov) = &st.overview {
        let content = match st.tab {
            PrViewerTab::Overview => overview_tab(st, ov),
            PrViewerTab::Files => files_tab(st, ov),
            PrViewerTab::Checks => checks_tab(st, ov),
            PrViewerTab::Commits => commits_tab(ov),
        };
        let mut root = column![pr_header(app, st, ov)];
        if st.review_open {
            root = root.push(hline()).push(review_bar(st));
        }
        root.push(hline())
            .push(tab_bar(st, ov))
            .push(hline())
            .push(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    } else {
        loading()
    };

    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| surface(CANVAS, CANVAS, 0.0))
        .into()
}

fn pr_header<'a>(app: &'a App, st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    let key = &st.key;
    let title_row = row![
        pr_state_badge(ov.state),
        fit(ov.title.clone(), T_HEAD, FG, SANS_SEMI),
        t(format!("#{}", ov.number), T_TITLE, FG_3).font(MONO),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let meta_row = row![
        t(format!("{} → {}", ov.head_ref, ov.base_ref), T_META, FG_2).font(MONO),
        t("·", T_META, FG_3),
        t(format!("by {}", ov.author), T_META, FG_3),
        t("·", T_META, FG_3),
        t(format!("+{}", ov.additions), T_META, POS).font(MONO_SEMI),
        t(format!("−{}", ov.deletions), T_META, NEG).font(MONO_SEMI),
        t(format!("({} files)", ov.changed_files), T_META, FG_3),
    ]
    .spacing(SP1)
    .align_y(Alignment::Center)
    .wrap();

    let mut actions = Row::new().spacing(SP2).align_y(Alignment::Center);
    if let Some(sess) = &st.session {
        if let Some((proj, _)) = app.find(sess) {
            actions = actions.push(btn(
                "Session",
                Kind::Quiet,
                true,
                None,
                Msg::Session(SessionMsg::OpenTerminal {
                    project: proj.key(),
                    session: sess.clone(),
                }),
            ));
        }
    }
    let is_open = matches!(ov.state, State::Open | State::Draft);
    if is_open {
        actions = actions.push(btn(
            if st.review_open {
                "Close review"
            } else {
                "Review"
            },
            Kind::Normal,
            true,
            None,
            Msg::PrViewer(PrViewerMsg::ToggleReview(key.clone())),
        ));
        actions = actions.push(btn(
            if ov.is_draft { "Ready" } else { "Draft" },
            Kind::Quiet,
            true,
            None,
            Msg::PrViewer(PrViewerMsg::SetDraft(key.clone(), !ov.is_draft)),
        ));
        actions = actions.push(btn(
            "Update branch",
            Kind::Quiet,
            true,
            None,
            Msg::PrViewer(PrViewerMsg::UpdateBranch(key.clone())),
        ));
    }
    if ov.state == State::Open && !ov.is_draft && ov.mergeable == "MERGEABLE" {
        actions = actions.push(btn(
            "Merge",
            Kind::Primary,
            true,
            None,
            Msg::Pr(PrMsg::Merge(key.node.clone(), st.url.clone())),
        ));
    }
    actions = actions.push(btn(
        "New window",
        Kind::Quiet,
        true,
        None,
        Msg::PrViewer(PrViewerMsg::PopOut(key.clone())),
    ));
    actions = actions.push(icon_btn_s(
        ICON_RESTART,
        Kind::Quiet,
        Msg::PrViewer(PrViewerMsg::Refresh(key.clone())),
    ));
    actions = actions.push(icon_btn_s(
        ICON_EXTERNAL,
        Kind::Quiet,
        Msg::Window(WindowMsg::OpenUrl(st.url.clone())),
    ));

    container(
        row![
            column![title_row, meta_row]
                .spacing(SP1)
                .width(Length::Fill),
            actions,
        ]
        .spacing(SP3)
        .align_y(Alignment::Center),
    )
    .padding([SP3, SP4])
    .width(Length::Fill)
    .into()
}

fn review_bar<'a>(st: &'a PrTabState) -> El<'a> {
    let key = &st.key;
    let input = text_input("Leave a review summary…", &st.review_draft)
        .on_input({
            let k = key.clone();
            move |s| Msg::PrViewer(PrViewerMsg::ReviewDraft(k.clone(), s))
        })
        .size(T_META)
        .padding([SP1, SP2])
        .width(Length::Fill)
        .style(|_, s| components::input_style(s));

    let bar = row![
        input,
        btn(
            "Comment",
            Kind::Normal,
            true,
            None,
            Msg::PrViewer(PrViewerMsg::SubmitReview(key.clone(), "COMMENT".into())),
        ),
        btn(
            "Request changes",
            Kind::Normal,
            true,
            None,
            Msg::PrViewer(PrViewerMsg::SubmitReview(
                key.clone(),
                "REQUEST_CHANGES".into()
            )),
        ),
        btn(
            "Approve",
            Kind::Primary,
            true,
            None,
            Msg::PrViewer(PrViewerMsg::SubmitReview(key.clone(), "APPROVE".into())),
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);

    container(bar)
        .padding([SP2, SP4])
        .width(Length::Fill)
        .style(|_| surface(OVERLAY, OVERLAY, 0.0))
        .into()
}

fn tab_bar<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    let key = &st.key;
    let mut tabs = Row::new().spacing(SP2).align_y(Alignment::Center);
    for tab in PrViewerTab::ALL {
        let on = st.tab == tab;
        let count: Option<String> = match tab {
            PrViewerTab::Overview => {
                let n = ov.comments.len() + ov.threads.len();
                (n > 0).then(|| n.to_string())
            }
            PrViewerTab::Files => {
                let viewed = ov.files.iter().filter(|f| f.viewed).count();
                if viewed > 0 {
                    Some(format!("{viewed}/{}", ov.files.len()))
                } else {
                    Some(ov.files.len().to_string())
                }
            }
            PrViewerTab::Checks => Some(ov.checks.len().to_string()),
            PrViewerTab::Commits => Some(ov.commits.len().to_string()),
        };
        let fg = if on { FG } else { FG_3 };
        let bg = if on { PICKED } else { iced::Color::TRANSPARENT };
        let bd = if on { LINE_2 } else { iced::Color::TRANSPARENT };
        let mut inner = row![semi(tab.label(), T_META, fg)]
            .spacing(SP1)
            .align_y(Alignment::Center);
        if let Some(c) = count {
            inner = inner.push(t(c, T_CAP, FG_3).font(MONO));
        }
        tabs = tabs.push(area(
            container(inner)
                .padding([SP1, SP2])
                .style(move |_| surface(bg, bd, R_M)),
            false,
            Msg::PrViewer(PrViewerMsg::SetTab(key.clone(), tab)),
        ));
    }
    container(tabs)
        .padding([SP2, SP4])
        .width(Length::Fill)
        .style(|_| surface(RAISED, RAISED, 0.0))
        .into()
}

fn overview_tab<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    let key = &st.key;
    let mut left = Column::new().spacing(SP3).width(Length::Fill);

    // Description card
    let desc_body: El<'a> = match &st.body_doc {
        Some(doc) => view_markdown_blocks(doc, |url| Msg::Window(WindowMsg::OpenUrl(url))),
        None => t("No description provided.", T_META, FG_3).into(),
    };
    left = left.push(
        boxed(
            column![label("Description"), desc_body].spacing(SP2),
            RAISED,
            LINE,
            R_L,
        )
        .padding(SP3)
        .width(Length::Fill),
    );

    // Unresolved & resolved review threads
    if !ov.threads.is_empty() {
        let unresolved = ov.threads.iter().filter(|th| !th.is_resolved).count();
        let mut head = row![
            label(format!(
                "Review threads ({unresolved} unresolved / {} total)",
                ov.threads.len()
            )),
            space::horizontal(),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center);
        if unresolved > 0 && st.session.is_some() {
            head = head.push(btn(
                "Send unresolved to agent",
                Kind::Primary,
                true,
                None,
                Msg::PrViewer(PrViewerMsg::SendUnresolvedToAgent(key.clone())),
            ));
        }
        left = left.push(head);

        for th in &ov.threads {
            let status_txt = if th.is_resolved {
                "Resolved"
            } else if th.is_outdated {
                "Outdated"
            } else {
                "Unresolved"
            };
            let loc = match th.line {
                Some(l) => format!("{}:{l}", th.path),
                None => th.path.clone(),
            };
            let mut th_head = row![
                t(loc, T_META, FG_2).font(MONO),
                space::horizontal(),
                t(status_txt, T_CAP, FG_3),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);
            if st.session.is_some() {
                th_head = th_head.push(btn(
                    "Send to agent",
                    Kind::Quiet,
                    true,
                    None,
                    Msg::PrViewer(PrViewerMsg::SendThreadToAgent(key.clone(), th.id.clone())),
                ));
            }
            th_head = th_head.push(btn(
                if th.is_resolved {
                    "Unresolve"
                } else {
                    "Resolve"
                },
                Kind::Quiet,
                true,
                None,
                Msg::PrViewer(PrViewerMsg::ToggleResolveThread(
                    key.clone(),
                    th.id.clone(),
                    !th.is_resolved,
                )),
            ));

            let mut card = column![th_head].spacing(SP2);
            for c in &th.comments {
                let body: El<'a> = match st.comment_docs.get(&c.id) {
                    Some(doc) => {
                        view_markdown_blocks(doc, |url| Msg::Window(WindowMsg::OpenUrl(url)))
                    }
                    None => t(c.body.clone(), T_BODY, FG_2).into(),
                };
                card = card.push(hline()).push(
                    column![
                        row![
                            semi(c.author.clone(), T_META, FG),
                            t(data::ago(&c.created_at), T_CAP, FG_3),
                        ]
                        .spacing(SP2),
                        body,
                    ]
                    .spacing(SP1),
                );
            }

            // Reply input per thread
            let draft = st
                .thread_drafts
                .get(&th.id)
                .map(String::as_str)
                .unwrap_or("");
            let reply_in = text_input("Reply to thread…", draft)
                .on_input({
                    let k = key.clone();
                    let tid = th.id.clone();
                    move |s| Msg::PrViewer(PrViewerMsg::ThreadDraft(k.clone(), tid.clone(), s))
                })
                .on_submit(Msg::PrViewer(PrViewerMsg::ReplyThread(
                    key.clone(),
                    th.id.clone(),
                )))
                .size(T_META)
                .padding([SP1, SP2])
                .width(Length::Fill)
                .style(|_, s| components::input_style(s));
            card = card.push(hline()).push(
                row![
                    reply_in,
                    btn(
                        "Reply",
                        Kind::Normal,
                        true,
                        None,
                        Msg::PrViewer(PrViewerMsg::ReplyThread(key.clone(), th.id.clone())),
                    ),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            );

            left = left.push(
                boxed(card, RAISED, LINE, R_L)
                    .padding(SP3)
                    .width(Length::Fill),
            );
        }
    }

    // Top-level conversation comments
    if !ov.comments.is_empty() {
        left = left.push(label(format!("Conversation ({})", ov.comments.len())));
        for c in &ov.comments {
            let body: El<'a> = match st.comment_docs.get(&c.id) {
                Some(doc) => view_markdown_blocks(doc, |url| Msg::Window(WindowMsg::OpenUrl(url))),
                None => t(c.body.clone(), T_BODY, FG_2).into(),
            };
            left = left.push(
                boxed(
                    column![
                        row![
                            semi(c.author.clone(), T_META, FG),
                            t(data::ago(&c.created_at), T_CAP, FG_3),
                        ]
                        .spacing(SP2),
                        body,
                    ]
                    .spacing(SP2),
                    RAISED,
                    LINE,
                    R_L,
                )
                .padding(SP3)
                .width(Length::Fill),
            );
        }
    }

    // Add top-level comment composer
    let comment_in = text_input("Add a comment…", &st.comment_draft)
        .on_input({
            let k = key.clone();
            move |s| Msg::PrViewer(PrViewerMsg::CommentDraft(k.clone(), s))
        })
        .on_submit(Msg::PrViewer(PrViewerMsg::SubmitComment(key.clone())))
        .size(T_BODY)
        .padding([SP2, SP2])
        .width(Length::Fill)
        .style(|_, s| components::input_style(s));
    left = left.push(
        boxed(
            row![
                comment_in,
                btn(
                    "Comment",
                    Kind::Primary,
                    true,
                    None,
                    Msg::PrViewer(PrViewerMsg::SubmitComment(key.clone())),
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
            RAISED,
            LINE,
            R_L,
        )
        .padding(SP3)
        .width(Length::Fill),
    );

    // Right metadata summary card
    let mut meta = Column::new().spacing(SP3).width(Length::Fixed(240.0));
    let mut status_col = column![label("Status")].spacing(SP1);
    if !ov.review_decision.is_empty() {
        status_col = status_col.push(t(
            format!(
                "Review: {}",
                ov.review_decision.to_lowercase().replace('_', " ")
            ),
            T_META,
            FG_2,
        ));
    }
    if !ov.mergeable.is_empty() {
        status_col = status_col.push(t(
            format!("Mergeable: {}", ov.mergeable.to_lowercase()),
            T_META,
            FG_2,
        ));
    }
    if let Some(m) = &ov.merge_method {
        status_col = status_col.push(t(format!("Method: {m}"), T_META, FG_3));
    }
    meta = meta.push(
        boxed(status_col, RAISED, LINE, R_L)
            .padding(SP3)
            .width(Length::Fill),
    );

    if !ov.reviews.is_empty() {
        let mut rv_col = column![label("Reviews")].spacing(SP2);
        for rv in &ov.reviews {
            rv_col = rv_col.push(row![
                semi(rv.author.clone(), T_META, FG),
                space::horizontal(),
                verdict(
                    Verdict::from_review(&rv.state),
                    rv.state.to_lowercase().replace('_', " "),
                ),
            ]);
        }
        meta = meta.push(
            boxed(rv_col, RAISED, LINE, R_L)
                .padding(SP3)
                .width(Length::Fill),
        );
    }

    if !ov.labels.is_empty() {
        let mut lb_row = Row::new().spacing(SP1);
        for l in &ov.labels {
            lb_row = lb_row.push(
                container(t(l.name.clone(), T_CAP, FG_2))
                    .padding([SP_XS, SP2])
                    .style(|_| surface(OVERLAY, LINE_2, R_S)),
            );
        }
        meta = meta.push(
            boxed(
                column![label("Labels"), lb_row.wrap()].spacing(SP2),
                RAISED,
                LINE,
                R_L,
            )
            .padding(SP3)
            .width(Length::Fill),
        );
    }

    scroll(
        row![left, meta]
            .spacing(SP4)
            .padding(SP4)
            .width(Length::Fill),
    )
}

fn files_tab<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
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

fn checks_tab<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    if ov.checks.is_empty() {
        return container(state_block(Block::Empty {
            title: "No CI checks reported".into(),
            why: "Check runs on the head commit will appear here.".into(),
            action: None,
        }))
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into();
    }
    let key = &st.key;
    let mut list = Column::new().spacing(SP_XS).width(Length::Fill);
    for (i, c) in ov.checks.iter().enumerate() {
        let on = st.selected_check == Some(i);
        let sub = if c.workflow.is_empty() {
            c.conclusion.to_lowercase()
        } else {
            format!("{} · {}", c.workflow, c.conclusion.to_lowercase())
        };
        let row_body = row![
            check_run_icon(&c.status, &c.conclusion),
            column![
                fit(c.name.clone(), T_META, FG, SANS_SEMI),
                fit(sub, T_CAP, FG_3, SANS),
            ]
            .spacing(SP_XS)
            .width(Length::Fill),
        ]
        .spacing(SP2)
        .padding([SP2, SP2])
        .align_y(Alignment::Center);
        list = list.push(
            area(
                row_body,
                on,
                Msg::PrViewer(PrViewerMsg::SelectCheck(key.clone(), i)),
            )
            .width(Length::Fill),
        );
    }

    let log_pane: El<'a> = match st.selected_check.and_then(|i| ov.checks.get(i)) {
        Some(c) => {
            let mut bar = row![
                check_run_icon(&c.status, &c.conclusion),
                semi(c.name.clone(), T_BODY, FG),
                space::horizontal(),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);
            if let Some(run_id) = c.workflow_run_id.filter(|_| {
                matches!(
                    c.conclusion.as_str(),
                    "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "CANCELLED"
                )
            }) {
                bar = bar.push(btn(
                    "Re-run failed",
                    Kind::Normal,
                    true,
                    None,
                    Msg::PrViewer(PrViewerMsg::RerunFailedChecks(key.clone(), run_id)),
                ));
            }
            if let (Some(job_id), Some(_)) = (c.job_id, &st.session) {
                bar = bar.push(btn(
                    "Send log to agent",
                    Kind::Primary,
                    true,
                    None,
                    Msg::PrViewer(PrViewerMsg::SendJobLog(key.clone(), job_id)),
                ));
            }
            if !c.details_url.is_empty() {
                bar = bar.push(icon_btn_s(
                    ICON_EXTERNAL,
                    Kind::Quiet,
                    Msg::Window(WindowMsg::OpenUrl(c.details_url.clone())),
                ));
            }
            let body: El<'a> = match c.job_id {
                None => container(state_block(Block::Empty {
                    title: "External check".into(),
                    why: "Logs are available only for GitHub Actions jobs.".into(),
                    action: (!c.details_url.is_empty()).then(|| {
                        (
                            "Open details",
                            Msg::Window(WindowMsg::OpenUrl(c.details_url.clone())),
                        )
                    }),
                }))
                .padding(SP4)
                .into(),
                Some(job_id) => match st.job_logs.get(&job_id) {
                    None | Some(JobLogLoad::Idle | JobLogLoad::Loading) => {
                        container(state_block(Block::Loading {
                            title: format!("Loading log for job #{job_id}…"),
                        }))
                        .padding(SP4)
                        .into()
                    }
                    Some(JobLogLoad::Error(e)) => container(state_block(Block::Empty {
                        title: "Could not load job log".into(),
                        why: e.clone(),
                        action: None,
                    }))
                    .padding(SP4)
                    .into(),
                    Some(JobLogLoad::Loaded(text)) => {
                        let lines: Vec<El<'a>> = text
                            .lines()
                            .map(|l| t(l.to_string(), T_CAP, FG_2).font(MONO).into())
                            .collect();
                        container(scroll(
                            Column::with_children(lines)
                                .spacing(SP_XS)
                                .padding(SP3)
                                .width(Length::Fill),
                        ))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(|_| surface(TERM_BG, TERM_BG, 0.0))
                        .into()
                    }
                },
            };
            column![
                container(bar)
                    .padding([SP2, SP3])
                    .width(Length::Fill)
                    .style(|_| surface(RAISED, RAISED, 0.0)),
                hline(),
                body,
            ]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        }
        None => container(t("Select a check to inspect its log.", T_META, FG_3))
            .padding(SP4)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
    };

    row![
        container(scroll(container(list).padding(SP1)))
            .width(Length::Fixed(CHECKS_LIST_W))
            .height(Length::Fill),
        vline(),
        log_pane,
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn commits_tab<'a>(ov: &'a PrOverview) -> El<'a> {
    if ov.commits.is_empty() {
        return container(state_block(Block::Empty {
            title: "No commits".into(),
            why: "Commits in this pull request will appear here.".into(),
            action: None,
        }))
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into();
    }
    let mut rows: Vec<El<'a>> = Vec::with_capacity(ov.commits.len());
    for (i, c) in ov.commits.iter().enumerate() {
        if i > 0 {
            rows.push(hline());
        }
        let r = row![
            t(c.short_oid.clone(), T_META, FG_3).font(MONO),
            column![
                fit(c.message_headline.clone(), T_BODY, FG, SANS_SEMI),
                row![
                    t(c.author.clone(), T_META, FG_3),
                    t("·", T_META, FG_3),
                    t(data::ago(&c.committed_date), T_META, FG_3),
                ]
                .spacing(SP_S),
            ]
            .spacing(SP_XS)
            .width(Length::Fill),
        ]
        .spacing(SP3)
        .padding([SP2, SP3])
        .align_y(Alignment::Center);
        rows.push(r.into());
    }
    scroll(
        container(boxed(Column::with_children(rows), RAISED, LINE, R_L).width(Length::Fill))
            .padding(SP4)
            .width(Length::Fill),
    )
}
