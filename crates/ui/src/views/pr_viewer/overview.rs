//! Overview tab: the description and the conversation with its review threads.

use super::*;
use iced::widget::{column, row};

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
