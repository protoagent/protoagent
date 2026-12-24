//! Overview tab: the description and the conversation; review thread cards, also shown inline in Files.

use super::*;
use crate::theme::ICON_S;
use iced::widget::{column, row};
use protoagent_core::github::{PrComment, PrReview};
use std::collections::BTreeMap;

fn is_bot_author(author: &str) -> bool {
    author == "linear" || author.ends_with("[bot]")
}

fn ago_label(ts: &str) -> String {
    let a = data::ago(ts);
    if a.is_empty() || a == "—" {
        String::new()
    } else if a == "now" {
        "now".into()
    } else {
        format!("{a} ago")
    }
}

fn checks_summary(ov: &PrOverview) -> (usize, usize, usize, usize) {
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
    (total, passed, failed, running)
}

fn merge_banner<'a>(ov: &'a PrOverview) -> El<'a> {
    let (total, passed, failed, running) = checks_summary(ov);
    let (kind, title, sub): (&'static str, String, String) = if ov.state == State::Merged {
        let m = ago_label(&ov.merged_at);
        let sub = if m.is_empty() {
            format!("{} merged this pull request", ov.author)
        } else {
            format!("{} merged {m}", ov.author)
        };
        ("merged", "Merged".into(), sub)
    } else if ov.state == State::Draft {
        (
            "draft",
            "Draft pull request".into(),
            "Mark ready for review when finished.".into(),
        )
    } else if ov.mergeable == "CONFLICTING" {
        (
            "fail",
            "Conflicts must be resolved".into(),
            "Update branch or resolve conflicts before merging.".into(),
        )
    } else if failed > 0 {
        (
            "fail",
            format!(
                "{failed} check{} failing",
                if failed == 1 { "" } else { "s" }
            ),
            format!("{passed}/{total} checks passed"),
        )
    } else if ov.review_decision == "CHANGES_REQUESTED" {
        let detail = if total > 0 {
            format!("{passed}/{total} checks passed · Ready to merge once approved")
        } else {
            "Reviewers requested changes".into()
        };
        ("changes", "Changes requested".into(), detail)
    } else if running > 0 {
        (
            "pending",
            format!(
                "{running} check{} in progress",
                if running == 1 { "" } else { "s" }
            ),
            format!("{passed}/{total} checks passed"),
        )
    } else {
        let detail = if total > 0 {
            format!("{passed}/{total} checks passed · No conflicts")
        } else {
            "No conflicts with base branch".into()
        };
        ("ok", "Ready to merge".into(), detail)
    };
    let border = match kind {
        "changes" | "fail" => pr_review_border_color("CHANGES_REQUESTED", 0.35),
        "ok" => pr_review_border_color("APPROVED", 0.35),
        _ => LINE_2,
    };
    boxed(
        row![
            pr_status_icon_circle(kind),
            column![semi(title, T_BODY, FG), t(sub, T_META, FG_3)]
                .spacing(2.0)
                .width(Length::Fill),
        ]
        .spacing(SP3)
        .align_y(Alignment::Center)
        .width(Length::Fill),
        RAISED,
        border,
        R_L,
    )
    .padding(SP3)
    .width(Length::Fill)
    .into()
}

fn framed_card<'a>(
    header: El<'a>,
    body: Option<El<'a>>,
    border: iced::Color,
    tinted_header: bool,
) -> El<'a> {
    if tinted_header {
        let head = container(header)
            .padding([SP2, SP3])
            .width(Length::Fill)
            .style(|_| iced::widget::container::Style {
                background: Some(iced::Background::Color(OVERLAY)),
                border: iced::Border {
                    radius: iced::border::top(R_L),
                    ..Default::default()
                },
                ..Default::default()
            });
        let mut col = column![head];
        if let Some(b) = body {
            col = col
                .push(hline())
                .push(container(b).padding(SP3).width(Length::Fill));
        }
        boxed(col, RAISED, border, R_L).width(Length::Fill).into()
    } else {
        let mut col = column![header].spacing(SP2);
        if let Some(b) = body {
            col = col.push(hline()).push(b);
        }
        boxed(col, RAISED, border, R_L)
            .padding(SP3)
            .width(Length::Fill)
            .into()
    }
}

fn sidebar_section<'a>(title: &'static str, content: El<'a>) -> El<'a> {
    column![semi(title, T_CAP, FG_3), content]
        .spacing(SP2)
        .width(Length::Fill)
        .into()
}

fn overview_sidebar<'a>(ov: &'a PrOverview) -> El<'a> {
    // Latest review per reviewer
    let mut latest: BTreeMap<&str, &PrReview> = BTreeMap::new();
    for rv in &ov.reviews {
        latest.insert(rv.author.as_str(), rv);
    }
    let reviewers_el: El<'a> = if latest.is_empty() {
        t("No reviewers yet", T_META, FG_3).into()
    } else {
        let mut col = Column::new().spacing(SP2).width(Length::Fill);
        for rv in latest.values() {
            col = col.push(
                row![
                    avatar(&rv.author),
                    fit(rv.author.clone(), T_META, FG, SANS_SEMI),
                    pr_review_state_icon(&rv.state),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            );
        }
        col.into()
    };

    // Checks & merge summary
    let (total, passed, failed, running) = checks_summary(ov);
    let mut meta_col = Column::new().spacing(SP1 + 2.0).width(Length::Fill);
    if total > 0 {
        let (lbl, kind) = if failed > 0 {
            (format!("{failed} failed"), "fail")
        } else if running > 0 {
            (format!("{running} running"), "pending")
        } else {
            (format!("{passed}/{total} passed"), "ok")
        };
        meta_col = meta_col.push(
            row![
                t("Checks", T_META, FG_3),
                space::horizontal(),
                semi(lbl, T_META, pr_status_color(kind)),
            ]
            .align_y(Alignment::Center)
            .width(Length::Fill),
        );
    }
    if !ov.mergeable.is_empty() {
        let (lbl, kind) = match ov.mergeable.as_str() {
            "MERGEABLE" => ("Ready", "ok"),
            "CONFLICTING" => ("Conflicts", "fail"),
            _ => ("Checking…", "pending"),
        };
        meta_col = meta_col.push(
            row![
                t("Merge", T_META, FG_3),
                space::horizontal(),
                semi(lbl, T_META, pr_status_color(kind)),
            ]
            .align_y(Alignment::Center)
            .width(Length::Fill),
        );
    }
    if let Some(m) = &ov.merge_method {
        let pretty = match m.as_str() {
            "MERGE" => "Merge commit",
            "SQUASH" => "Squash",
            "REBASE" => "Rebase",
            other => other,
        };
        meta_col = meta_col.push(
            row![
                t("Method", T_META, FG_3),
                space::horizontal(),
                t(pretty, T_META, FG_2),
            ]
            .align_y(Alignment::Center)
            .width(Length::Fill),
        );
    }

    // Labels
    let labels_el: El<'a> = if ov.labels.is_empty() {
        t("None yet", T_META, FG_3).into()
    } else {
        let mut r = Row::new().spacing(SP1);
        for l in &ov.labels {
            r = r.push(
                container(t(l.name.clone(), T_CAP, FG_2))
                    .padding([SP_XS, SP2])
                    .style(|_| surface(OVERLAY, LINE_2, R_S)),
            );
        }
        r.wrap().into()
    };

    // Participants (deduplicated)
    let mut participants: Vec<&str> = Vec::new();
    let mut push_uniq = |name: &'a str| {
        if !name.is_empty() && !participants.contains(&name) {
            participants.push(name);
        }
    };
    push_uniq(&ov.author);
    for rv in &ov.reviews {
        push_uniq(&rv.author);
    }
    for c in &ov.comments {
        push_uniq(&c.author);
    }
    let mut av_row = Row::new().spacing(SP1).align_y(Alignment::Center);
    for p in &participants {
        av_row = av_row.push(avatar(p));
    }
    let participants_title = format!("{} participants", participants.len());

    column![
        sidebar_section("Reviewers", reviewers_el),
        hline(),
        sidebar_section("Checks & Merge", meta_col.into()),
        hline(),
        sidebar_section("Labels", labels_el),
        hline(),
        column![semi(participants_title, T_CAP, FG_3), av_row.wrap()]
            .spacing(SP2)
            .width(Length::Fill),
    ]
    .spacing(SP3)
    .width(Length::Fixed(SIDEBAR_W))
    .into()
}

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
    let tinted_header = true;
    let review_alpha = 0.55;
    let mut left = Column::new().spacing(SP3).width(Length::Fill);

    // Status / merge banner
    left = left.push(merge_banner(ov));

    // Description card
    let desc_body: El<'a> = match &st.body_doc {
        Some(doc) => view_markdown_blocks(doc, |url| Msg::Window(WindowMsg::OpenUrl(url))),
        None => t("No description provided.", T_META, FG_3).into(),
    };
    let created_txt = ago_label(&ov.created_at);
    let desc_head = row![
        avatar(&ov.author),
        t("Created by", T_META, FG_3),
        semi(ov.author.clone(), T_META, FG),
        t(created_txt, T_CAP, FG_3),
    ]
    .spacing(SP1 + 2.0)
    .align_y(Alignment::Center);
    left = left.push(framed_card(
        desc_head.into(),
        Some(desc_body),
        LINE_2,
        tinted_header,
    ));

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
        for item in timeline {
            match item {
                TimelineItem::Comment(c) => {
                    let body: El<'a> = match st.comment_docs.get(&c.id) {
                        Some(doc) => {
                            view_markdown_blocks(doc, |url| Msg::Window(WindowMsg::OpenUrl(url)))
                        }
                        None => t(c.body.clone(), T_BODY, FG_2).into(),
                    };
                    let mut head = row![avatar(&c.author), semi(c.author.clone(), T_META, FG)]
                        .spacing(SP1 + 2.0)
                        .align_y(Alignment::Center);
                    if is_bot_author(&c.author) {
                        head = head.push(
                            container(t("Bot", T_CAP, FG_3))
                                .padding([1.0, SP1 + 2.0])
                                .style(|_| surface(OVERLAY, LINE_2, R_M)),
                        );
                    }
                    head = head.push(t(ago_label(&c.created_at), T_CAP, FG_3));
                    left = left.push(framed_card(head.into(), Some(body), LINE_2, tinted_header));
                }
                TimelineItem::Review(rv) => {
                    let head = row![
                        avatar(&rv.author),
                        semi(rv.author.clone(), T_META, FG),
                        verdict(
                            Verdict::from_review(&rv.state),
                            review_action_label(&rv.state).to_string(),
                        ),
                        space::horizontal(),
                        t(ago_label(&rv.submitted_at), T_CAP, FG_3),
                    ]
                    .spacing(SP1 + 2.0)
                    .align_y(Alignment::Center);

                    let has_body = !rv.body.trim().is_empty();
                    let body: Option<El<'a>> =
                        has_body.then(|| match st.comment_docs.get(&rv.id) {
                            Some(doc) => view_markdown_blocks(doc, |url| {
                                Msg::Window(WindowMsg::OpenUrl(url))
                            }),
                            None => t(rv.body.clone(), T_BODY, FG_2).into(),
                        });
                    let border_col = pr_review_border_color(&rv.state, review_alpha);
                    left = left.push(framed_card(
                        head.into(),
                        body,
                        border_col,
                        tinted_header && has_body,
                    ));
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

    let body: El<'a> = if st.overview_sidebar_open {
        row![left, overview_sidebar(ov)]
            .spacing(SP4)
            .align_y(Alignment::Start)
            .width(Length::Fill)
            .into()
    } else {
        left.into()
    };

    scroll(container(body).padding(SP4).width(Length::Fill))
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
