//! The PR tab's chrome: the header (status, title, branches, actions), the review bar and the tab bar.

use super::*;
use crate::theme::ICON_S;
use iced::widget::text::{Span, Wrapping};
use iced::widget::{column, rich_text, row};

pub(super) fn pr_header<'a>(app: &'a App, st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    let title_row: El<'a> = rich_text::<(), _, _, _>([
        Span::new(ov.title.clone()).font(SANS_SEMI).color(FG),
        Span::new(format!("  #{}", ov.number))
            .font(MONO)
            .size(fs(T_TITLE))
            .color(FG_3),
    ])
    .size(fs(T_HEAD))
    .line_height(iced::widget::text::LineHeight::Relative(1.3))
    .wrapping(Wrapping::Word)
    .width(Length::Fill)
    .into();

    let badge = pr_state_badge(ov.state);
    let opened_ago = data::ago(&ov.created_at);
    let opened_txt = if opened_ago.is_empty() || opened_ago == "—" {
        "opened".to_string()
    } else if opened_ago == "now" {
        "opened now".to_string()
    } else {
        format!("opened {opened_ago} ago")
    };
    let base_pill = container(t(ov.base_ref.clone(), fs(T_CAP), FG_2).font(MONO))
        .padding([2.0, SP1 + 2.0])
        .style(|_| surface(OVERLAY, LINE_2, R_S));
    let head_pill = container(t(ov.head_ref.clone(), fs(T_CAP), FG_2).font(MONO))
        .padding([2.0, SP1 + 2.0])
        .style(|_| surface(OVERLAY, LINE_2, R_S));

    let mut meta_row = Row::new()
        .spacing(SP2)
        .align_y(Alignment::Center)
        .push(badge);
    if !st.key.owner.is_empty() && !st.key.repo.is_empty() {
        meta_row = meta_row.push(
            t(
                format!("{}/{}", st.key.owner, st.key.repo),
                fs(T_META),
                FG_2,
            )
            .font(MONO),
        );
    }
    let meta_row = meta_row
        .push(
            row![
                user_avatar(&app.avatars, &ov.author),
                semi(ov.author.clone(), fs(T_META), FG_2),
                t(opened_txt, fs(T_META), FG_3),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center),
        )
        .push(
            row![base_pill, t("←", fs(T_META), FG_3), head_pill]
                .spacing(SP1)
                .align_y(Alignment::Center),
        )
        .push(
            row![
                t(format!("+{}", ov.additions), fs(T_META), POS).font(MONO_SEMI),
                t(format!("−{}", ov.deletions), fs(T_META), NEG).font(MONO_SEMI),
                pr_diffstat_bar(ov.additions, ov.deletions, DIFFSTAT_BLOCKS),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center),
        )
        .wrap();

    let actions = pr_actions_row(app, st, ov);
    container(
        column![title_row, meta_row, actions.wrap()]
            .spacing(SP2)
            .width(Length::Fill),
    )
    .padding([SP3, SP4])
    .width(Length::Fill)
    .into()
}

fn pr_actions_row<'a>(app: &'a App, st: &'a PrTabState, ov: &'a PrOverview) -> Row<'a, Msg> {
    let key = &st.key;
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
        let rev_label = if st.review_open {
            "Close review".to_string()
        } else if !st.pending_comments.is_empty() {
            format!("Review ({})", st.pending_comments.len())
        } else {
            "Review".to_string()
        };
        actions = actions.push(btn(
            &rev_label,
            if !st.pending_comments.is_empty() {
                Kind::Primary
            } else {
                Kind::Normal
            },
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
    actions
}

pub(super) fn review_bar<'a>(st: &'a PrTabState) -> El<'a> {
    let key = &st.key;
    let input = text_input("Leave a review summary…", &st.review_draft)
        .on_input({
            let k = key.clone();
            move |s| Msg::PrViewer(PrViewerMsg::ReviewDraft(k.clone(), s))
        })
        .size(fs(T_META))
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

    let mut col = column![bar].spacing(SP2);
    if !st.pending_comments.is_empty() {
        let mut q = Column::new().spacing(SP_XS);
        q = q.push(t(
            format!(
                "Queued inline comments ({}) — submitted together with this review:",
                st.pending_comments.len()
            ),
            fs(T_CAP),
            FG_3,
        ));
        for (i, pc) in st.pending_comments.iter().enumerate() {
            q = q.push(
                row![
                    t(format!("{}:{}", pc.path, pc.line), fs(T_CAP), FG_2).font(MONO),
                    fit(pc.body.clone(), fs(T_CAP), FG, SANS),
                    btn(
                        "Remove",
                        Kind::Quiet,
                        true,
                        None,
                        Msg::PrViewer(PrViewerMsg::RemovePendingComment(key.clone(), i)),
                    ),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            );
        }
        col = col.push(q);
    }

    container(col)
        .padding([SP2, SP4])
        .width(Length::Fill)
        .style(|_| surface(OVERLAY, OVERLAY, 0.0))
        .into()
}

pub(super) fn tab_bar<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    let key = &st.key;
    let mut tabs = Row::new().spacing(SP3).align_y(Alignment::Center);
    for tab in PrViewerTab::ALL {
        let on = st.tab == tab;
        let icon_name = match tab {
            PrViewerTab::Overview => "comment",
            PrViewerTab::Commits => "commit",
            PrViewerTab::Checks => "check",
            PrViewerTab::Files => "diff",
            PrViewerTab::Status => "pr",
        };
        let count: Option<String> = match tab {
            PrViewerTab::Overview => {
                let reviews = ov.reviews.iter().filter(|rv| is_visible_review(rv)).count();
                let n = ov.comments.len() + ov.threads.len() + reviews;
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
            PrViewerTab::Status => (!ov.reviews.is_empty()).then(|| ov.reviews.len().to_string()),
        };
        let fg = if on { FG } else { FG_3 };
        let ic_fg = if on { FG_2 } else { FG_3 };
        let mut inner = row![
            oi(icon_name, ic_fg, ICON_S),
            semi(tab.label(), fs(T_META), fg)
        ]
        .spacing(SP1 + 2.0)
        .align_y(Alignment::Center);
        if let Some(c) = count {
            inner = inner.push(
                container(t(c, fs(T_CAP), FG_2).font(MONO))
                    .padding([1.0, SP1 + 2.0])
                    .style(|_| surface(OVERLAY, iced::Color::TRANSPARENT, R_M)),
            );
        }
        let bar_color = if on { FG } else { iced::Color::TRANSPARENT };
        let item = column![
            container(inner).padding([SP2, SP1]),
            container(space().width(Length::Fill).height(2.0))
                .width(Length::Fill)
                .height(2.0)
                .style(move |_| surface(bar_color, iced::Color::TRANSPARENT, 0.0)),
        ]
        .align_x(Alignment::Center);
        tabs = tabs.push(area(
            container(item).width(Length::Shrink),
            false,
            Msg::PrViewer(PrViewerMsg::SetTab(key.clone(), tab)),
        ));
    }
    if st.tab == PrViewerTab::Overview {
        tabs = tabs.push(space::horizontal()).push(icon_btn_s(
            ICON_PANEL_R,
            Kind::Quiet,
            Msg::PrViewer(PrViewerMsg::ToggleOverviewSidebar(key.clone())),
        ));
    }
    container(tabs)
        .padding([0.0, SP4])
        .width(Length::Fill)
        .style(|_| surface(CANVAS, CANVAS, 0.0))
        .into()
}
