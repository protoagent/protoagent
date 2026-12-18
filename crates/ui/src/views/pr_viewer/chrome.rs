//! The PR tab's chrome: the header (status, title, branches, actions), the review bar and the tab bar.

use super::*;
use iced::widget::text::{Span, Wrapping};
use iced::widget::{column, rich_text, row};

pub(super) fn pr_header<'a>(app: &'a App, st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    let key = &st.key;
    let title_row: El<'a> = rich_text::<(), _, _, _>([
        Span::new(ov.title.clone()).font(SANS_SEMI).color(FG),
        Span::new(format!("  #{}", ov.number))
            .font(MONO)
            .size(T_TITLE)
            .color(FG_3),
    ])
    .size(T_HEAD)
    .line_height(iced::widget::text::LineHeight::Relative(1.3))
    .wrapping(Wrapping::Word)
    .width(Length::Fill)
    .into();

    let meta_row = row![
        pr_state_badge(ov.state),
        t(format!("{} → {}", ov.head_ref, ov.base_ref), T_META, FG_2).font(MONO),
        t("·", T_META, FG_3),
        t(format!("by {}", ov.author), T_META, FG_3),
        t("·", T_META, FG_3),
        t(format!("+{}", ov.additions), T_META, POS).font(MONO_SEMI),
        t(format!("−{}", ov.deletions), T_META, NEG).font(MONO_SEMI),
        t(format!("({} files)", ov.changed_files), T_META, FG_3),
    ]
    .spacing(SP2)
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

    container(
        column![title_row, meta_row, actions.wrap()]
            .spacing(SP2)
            .width(Length::Fill),
    )
    .padding([SP3, SP4])
    .width(Length::Fill)
    .into()
}

pub(super) fn review_bar<'a>(st: &'a PrTabState) -> El<'a> {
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

    let mut col = column![bar].spacing(SP2);
    if !st.pending_comments.is_empty() {
        let mut q = Column::new().spacing(SP_XS);
        q = q.push(t(
            format!(
                "Queued inline comments ({}) — submitted together with this review:",
                st.pending_comments.len()
            ),
            T_CAP,
            FG_3,
        ));
        for (i, pc) in st.pending_comments.iter().enumerate() {
            q = q.push(
                row![
                    t(format!("{}:{}", pc.path, pc.line), T_CAP, FG_2).font(MONO),
                    fit(pc.body.clone(), T_CAP, FG, SANS),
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
    let mut tabs = Row::new().spacing(SP2).align_y(Alignment::Center);
    for tab in PrViewerTab::ALL {
        let on = st.tab == tab;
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
