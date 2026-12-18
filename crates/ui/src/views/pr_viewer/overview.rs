//! Overview tab: the description and the conversation; review thread cards, also shown inline in Files.

use super::*;
use crate::theme::ICON_S;
use iced::widget::{column, row};
use protoagent_core::github::{PrComment, PrReview};

pub(super) fn is_visible_review(rv: &PrReview) -> bool {
    !rv.body.trim().is_empty()
        || matches!(
            rv.state.as_str(),
            "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED"
        )
}

fn review_action_label(state: &str) -> &'static str {
    match state {
        "APPROVED" => "approved",
        "CHANGES_REQUESTED" => "requested changes",
        "DISMISSED" => "dismissed review",
        _ => "commented",
    }
}

fn status_row<'a>(key_label: &'static str, value: El<'a>) -> El<'a> {
    row![t(key_label, T_META, FG_3), space::horizontal(), value]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
}

fn status_badge<'a>(
    icon_name: &'static str,
    color: iced::Color,
    text: impl Into<String>,
) -> El<'a> {
    row![oi(icon_name, color, ICON_S), semi(text, T_META, color)]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into()
}

pub(super) fn thread_card<'a>(st: &'a PrTabState, th: &'a PrThread, show_loc: bool) -> El<'a> {
    let key = &st.key;
    let status_txt = if th.is_resolved {
        "Resolved"
    } else if th.is_outdated {
        "Outdated"
    } else {
        "Unresolved"
    };
    let mut th_head = Row::new().spacing(SP2).align_y(Alignment::Center);
    if show_loc {
        let loc = match th.line {
            Some(l) => format!("{}:{l}", th.path),
            None => th.path.clone(),
        };
        th_head = th_head.push(t(loc, T_META, FG_2).font(MONO));
    } else {
        th_head = th_head.push(t("Review thread", T_CAP, FG_3));
    }
    th_head = th_head
        .push(space::horizontal())
        .push(t(status_txt, T_CAP, FG_3));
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
            Some(doc) => view_markdown_blocks(doc, |url| Msg::Window(WindowMsg::OpenUrl(url))),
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

    boxed(card, RAISED, LINE_2, R_L)
        .padding(SP3)
        .width(Length::Fill)
        .into()
}

pub(super) fn overview_tab<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    let key = &st.key;
    let mut left = Column::new().spacing(SP3).width(Length::Fill);

    // Description card
    let desc_body: El<'a> = match &st.body_doc {
        Some(doc) => view_markdown_blocks(doc, |url| Msg::Window(WindowMsg::OpenUrl(url))),
        None => t("No description provided.", T_META, FG_3).into(),
    };
    left = left.push(
        boxed(
            column![label("Description"), desc_body].spacing(SP3),
            RAISED,
            LINE,
            R_L,
        )
        .padding(SP4)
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
            left = left.push(thread_card(st, th, true));
        }
    }

    // Chronological conversation timeline: issue comments + PR reviews
    enum TimelineItem<'a> {
        Comment(&'a PrComment),
        Review(&'a PrReview),
    }
    impl<'a> TimelineItem<'a> {
        fn timestamp(&self) -> &str {
            match self {
                Self::Comment(c) => &c.created_at,
                Self::Review(rv) => &rv.submitted_at,
            }
        }
    }

    let mut timeline: Vec<TimelineItem<'a>> =
        ov.comments.iter().map(TimelineItem::Comment).collect();
    timeline.extend(
        ov.reviews
            .iter()
            .filter(|rv| is_visible_review(rv))
            .map(TimelineItem::Review),
    );
    timeline.sort_by(|a, b| a.timestamp().cmp(b.timestamp()));

    if !timeline.is_empty() {
        left = left.push(label(format!("Conversation ({})", timeline.len())));
        for item in timeline {
            match item {
                TimelineItem::Comment(c) => {
                    let body: El<'a> = match st.comment_docs.get(&c.id) {
                        Some(doc) => {
                            view_markdown_blocks(doc, |url| Msg::Window(WindowMsg::OpenUrl(url)))
                        }
                        None => t(c.body.clone(), T_BODY, FG_2).into(),
                    };
                    left = left.push(
                        boxed(
                            column![
                                row![
                                    semi(c.author.clone(), T_META, FG),
                                    t(data::ago(&c.created_at), T_CAP, FG_3),
                                ]
                                .spacing(SP2)
                                .align_y(Alignment::Center),
                                hline(),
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
                TimelineItem::Review(rv) => {
                    let head = row![
                        semi(rv.author.clone(), T_META, FG),
                        verdict(
                            Verdict::from_review(&rv.state),
                            review_action_label(&rv.state).to_string(),
                        ),
                        space::horizontal(),
                        t(data::ago(&rv.submitted_at), T_CAP, FG_3),
                    ]
                    .spacing(SP2)
                    .align_y(Alignment::Center);

                    let mut card_col = column![head].spacing(SP2);
                    if !rv.body.trim().is_empty() {
                        let body: El<'a> = match st.comment_docs.get(&rv.id) {
                            Some(doc) => view_markdown_blocks(doc, |url| {
                                Msg::Window(WindowMsg::OpenUrl(url))
                            }),
                            None => t(rv.body.clone(), T_BODY, FG_2).into(),
                        };
                        card_col = card_col.push(hline()).push(body);
                    }
                    let border_col = match rv.state.as_str() {
                        "CHANGES_REQUESTED" => NEG,
                        "APPROVED" => POS,
                        _ => LINE,
                    };
                    left = left.push(
                        boxed(card_col, RAISED, border_col, R_L)
                            .padding(SP3)
                            .width(Length::Fill),
                    );
                }
            }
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

    scroll(container(left).padding(SP4).width(Length::Fill))
}

pub(super) fn status_tab<'a>(ov: &'a PrOverview) -> El<'a> {
    let mut col = Column::new().spacing(SP3).width(Length::Fill);

    let mut status_col = column![label("Status")].spacing(SP2);
    let mut has_status = false;
    if !ov.review_decision.is_empty() {
        let val = match ov.review_decision.as_str() {
            "APPROVED" => status_badge("check", POS, "Approved"),
            "CHANGES_REQUESTED" => status_badge("diff", NEG, "Changes requested"),
            "REVIEW_REQUIRED" => status_badge("dot", FG_2, "Review required"),
            other => t(other.to_lowercase().replace('_', " "), T_META, FG_2).into(),
        };
        status_col = status_col.push(status_row("Review", val));
        has_status = true;
    }
    if !ov.mergeable.is_empty() {
        let val = match ov.mergeable.as_str() {
            "MERGEABLE" => status_badge("check", POS, "Ready"),
            "CONFLICTING" => status_badge("x", NEG, "Conflicts"),
            _ => status_badge("dot", FG_3, "Checking…"),
        };
        status_col = status_col.push(status_row("Merge", val));
        has_status = true;
    }
    if !ov.checks.is_empty() {
        let total = ov.checks.len();
        let failed = ov
            .checks
            .iter()
            .filter(|c| {
                matches!(
                    c.conclusion.as_str(),
                    "FAILURE" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE" | "CANCELLED"
                )
            })
            .count();
        let running = ov
            .checks
            .iter()
            .filter(|c| c.status != "COMPLETED" && c.conclusion.is_empty())
            .count();
        let passed = ov
            .checks
            .iter()
            .filter(|c| c.conclusion == "SUCCESS")
            .count();
        let val = if failed > 0 {
            status_badge("x", NEG, format!("{failed} failed"))
        } else if running > 0 {
            status_badge("dot", FG_2, format!("{running} running"))
        } else {
            status_badge("check", POS, format!("{passed}/{total} passed"))
        };
        status_col = status_col.push(status_row("Checks", val));
        has_status = true;
    }
    if let Some(m) = &ov.merge_method {
        let pretty = match m.as_str() {
            "MERGE" => "Merge commit",
            "SQUASH" => "Squash",
            "REBASE" => "Rebase",
            other => other,
        };
        status_col = status_col.push(status_row("Method", t(pretty, T_META, FG_2).into()));
        has_status = true;
    }
    if has_status {
        col = col.push(
            boxed(status_col, RAISED, LINE, R_L)
                .padding(SP4)
                .width(Length::Fill),
        );
    }

    if !ov.reviews.is_empty() {
        let mut rv_col = column![label("Reviews")].spacing(SP2);
        for rv in &ov.reviews {
            rv_col = rv_col.push(
                row![
                    fit(rv.author.clone(), T_META, FG, SANS_SEMI),
                    t(data::ago(&rv.submitted_at), T_CAP, FG_3),
                    verdict(
                        Verdict::from_review(&rv.state),
                        rv.state.to_lowercase().replace('_', " "),
                    ),
                ]
                .spacing(SP3)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            );
        }
        col = col.push(
            boxed(rv_col, RAISED, LINE, R_L)
                .padding(SP4)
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
        col = col.push(
            boxed(
                column![label("Labels"), lb_row.wrap()].spacing(SP2),
                RAISED,
                LINE,
                R_L,
            )
            .padding(SP4)
            .width(Length::Fill),
        );
    }

    if !has_status && ov.reviews.is_empty() && ov.labels.is_empty() {
        col = col.push(
            boxed(
                t("No status information available.", T_META, FG_3),
                RAISED,
                LINE,
                R_L,
            )
            .padding(SP4)
            .width(Length::Fill),
        );
    }

    scroll(
        container(col)
            .padding(SP4)
            .width(Length::Fill)
            .max_width(680.0),
    )
}
