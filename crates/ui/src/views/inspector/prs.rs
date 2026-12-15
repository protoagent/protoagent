//! Pull requests in the Artifacts tab: authored PRs (summary card, groups) or the reviewer layout.

use super::*;
use iced::widget::column;

/// PR groups in the inspector, most urgent first (merged sits apart, collapsed).
pub(in crate::views) const ORDER: [PrState; 5] = [
    PrState::CiFailing,
    PrState::ChangesRequested,
    PrState::ReviewRequired,
    PrState::Approved,
    PrState::Draft,
];

/// A labelled list of PRs outside the groups; a closed PR gets the same row in the closed style.
pub(super) fn pr_section<'a>(
    app: &'a App,
    col: Column<'a, Msg>,
    name: &str,
    list: &[&Pr<'a>],
    session: &SessionKey,
) -> Column<'a, Msg> {
    if list.is_empty() {
        return col;
    }
    let rows: Vec<El<'a>> = list
        .iter()
        .map(|x| {
            let row_el = match adapt::pr_view(x.st) {
                Some(v) => pr_row(
                    &v,
                    PrOpt {
                        narrow: true,
                        no_action: true,
                        ..Default::default()
                    },
                    Msg::Pr(PrMsg::Click {
                        node: session.node.clone(),
                        url: x.st.url.clone(),
                        session: Some(session.clone()),
                        workdir: String::new(),
                    }),
                    adapt::pr_action(&v, x.st, session),
                ),
                None => {
                    let open = Msg::Pr(PrMsg::Click {
                        node: session.node.clone(),
                        url: x.st.url.clone(),
                        session: Some(session.clone()),
                        workdir: String::new(),
                    });
                    pr_row(
                        &adapt::pr_row_view(x.st),
                        PrOpt {
                            narrow: true,
                            no_action: true,
                            ..Default::default()
                        },
                        open.clone(),
                        open,
                    )
                }
            };
            super::super::prs::pr_row_menu(
                app,
                crate::app::PrMenuAt::Inspector,
                &x.st.url,
                session.node.clone(),
                Some(session.clone()),
                row_el,
            )
        })
        .collect();
    col.push(lhead(
        name.to_string(),
        Some(t(list.len().to_string(), T_META, FG_3).into()),
    ))
    .push(gh_box(None, rows))
}

/// The authored PRs: summary card, groups by `ORDER`, merged collapsed.
pub(super) fn pr_area<'a>(
    app: &'a App,
    p: &'a ProjectState,
    a: &'a Assignment,
    prs: &[Pr<'a>],
    need: &[usize],
) -> El<'a> {
    let session = p.key().session(&a.id);
    let own: Vec<(PrView, &Status)> = prs
        .iter()
        .filter(|x| x.class.relation == Relation::Authored)
        .filter_map(|x| Some((adapt::pr_view(x.st)?, x.st)))
        .collect();
    if own.is_empty() {
        return no_own_prs(app, p, a, prs);
    }
    let groups: Vec<(PrState, Vec<&(PrView, &Status)>)> =
        pr_groups(&own.iter().map(|(v, _)| v.state()).collect::<Vec<_>>())
            .into_iter()
            .map(|(k, ix)| (k, ix.into_iter().map(|i| &own[i]).collect()))
            .collect();
    let merged: Vec<&(PrView, &Status)> = groups
        .iter()
        .find(|(k, _)| *k == PrState::Merged)
        .map_or_else(Vec::new, |(_, g)| g.clone());
    // the bar starts with what is done: merged, then the groups in list order
    let parts: Vec<(PrState, usize)> = groups
        .iter()
        .filter(|(k, _)| *k == PrState::Merged)
        .chain(groups.iter().filter(|(k, _)| *k != PrState::Merged))
        .map(|(k, g)| (*k, g.len()))
        .collect();
    let card = pr_card(p, a, prs, need, &own, &merged, &parts);
    let mut col = column![card].spacing(SP2);

    for (k, g) in groups.iter().filter(|(k, _)| *k != PrState::Merged) {
        let k = *k;
        let open = app.insp.open.contains(&k);
        col = col
            .push(lhead(
                k.label(),
                Some(t(g.len().to_string(), T_META, FG_3).into()),
            ))
            .push(gh_box(
                None,
                pr_rows(app, g, if open { usize::MAX } else { 3 }, &session),
            ));
        if g.len() > 3 {
            col = col.push(show_toggle(k, open, g.len()));
        }
    }
    if !merged.is_empty() {
        col = merged_group(app, col, &merged, &session);
    }
    col.into()
}

/// No authored PR to show: an error, loading, or an empty state.
fn no_own_prs<'a>(app: &'a App, p: &'a ProjectState, a: &'a Assignment, prs: &[Pr<'a>]) -> El<'a> {
    // a PR artifact not fetched yet, or GitHub not connected yet
    let pr_art = || p.artifacts_of(&a.id).filter(|x| x.kind == "pr");
    let node = &p.key().node;
    let pending = pr_art().any(|x| app.gh_status(node, &x.url).is_none());
    let has_pr_art = pr_art().next().is_some();
    let gh = app.gh(node);
    state_block(match (&gh.problem, &gh.viewer) {
        // a node computes PRs with its own token: say whose token is missing
        (Some(github::Problem::NoToken), _) if !node.is_local() => Block::Empty {
            title: format!("No GitHub token on {node}"),
            why: if a.branch.is_empty() {
                "PR state needs a token on the node: `gh auth login` there.".into()
            } else {
                format!(
                    "Branch {} is pushed; PR state needs a token on the node: `gh auth login` there.",
                    a.branch
                )
            },
            action: None,
        },
        (Some(e), _) => Block::Empty {
            title: crate::app::gh_problem_title(e).into(),
            why: e.to_string(),
            action: None,
        },
        (None, None) => Block::Loading {
            title: "Loading pull requests…".into(),
        },
        _ if pending => Block::Loading {
            title: "Loading pull requests…".into(),
        },
        // listed below (viewed, closed, or no status): an empty state would contradict them
        _ if !prs.is_empty() || has_pr_art => return column![].into(),
        _ => Block::Empty {
            title: "No pull requests yet".into(),
            why: "They show up here when the agent opens one.".into(),
            action: None,
        },
    })
}

/// The summary card: counts, the state bar with its legend, "Needs action".
fn pr_card<'a>(
    p: &ProjectState,
    a: &Assignment,
    prs: &[Pr<'a>],
    need: &[usize],
    own: &[(PrView, &Status)],
    merged: &[&(PrView, &Status)],
    parts: &[(PrState, usize)],
) -> El<'a> {
    let legend = row(parts
        .iter()
        .map(|(k, n)| pr_legend(*k, format!("{n} {}", first_lower(k.label())))))
    .spacing(SP3)
    .wrap()
    .vertical_spacing(SP1);
    let mut card = column![
        row![
            semi(
                count(own.len(), "pull request", "pull requests"),
                T_TITLE,
                FG
            ),
            t(
                if merged.is_empty() {
                    format!("{} open", own.len())
                } else {
                    format!(
                        "{} merged · {} open",
                        merged.len(),
                        own.len() - merged.len()
                    )
                },
                T_BODY,
                FG_3
            )
        ]
        .spacing(SP2)
        .align_y(Alignment::End),
        pr_bar(parts),
        legend
    ]
    .spacing(SP3);
    let all_prs = Msg::Pr(PrMsg::Open {
        project: p.key(),
        session: p.key().session(&a.id),
    });
    let statuses: Vec<&Status> = prs.iter().map(|x| x.st).collect();
    let classes: Vec<Class> = prs.iter().map(|x| x.class).collect();
    let todo = todo_lines(&statuses, &classes, need);
    if !todo.is_empty() {
        let mut next = column![label("Needs action")].spacing(SP1);
        for (what, tail) in todo.iter().take(3) {
            next = next.push(todo_line(what.clone(), tail.clone()));
        }
        if todo.len() > 3 {
            next = next.push(area(
                t(format!("{} more", todo.len() - 3), T_META, FG),
                false,
                all_prs.clone(),
            ));
        }
        card = card.push(hline()).push(next);
    }
    if own.len() > 12 {
        card = card.push(btn(
            &format!("All {} pull requests", own.len()),
            Kind::Normal,
            true,
            None,
            all_prs,
        ));
    }
    boxed(card, RAISED, LINE, R_L)
        .padding(SP3)
        .width(Length::Fill)
        .into()
}

/// The first `n` PRs of a group as rows.
fn pr_rows<'a>(
    app: &'a App,
    g: &[&(PrView, &Status)],
    n: usize,
    session: &SessionKey,
) -> Vec<El<'a>> {
    g.iter()
        .take(n)
        .map(|(v, st)| {
            let row_el = pr_row(
                v,
                PrOpt {
                    narrow: true,
                    action_off: adapt::action_off(v, st),
                    ..Default::default()
                },
                Msg::Pr(PrMsg::Click {
                    node: session.node.clone(),
                    url: st.url.clone(),
                    session: Some(session.clone()),
                    workdir: String::new(),
                }),
                adapt::pr_action(v, st, session),
            );
            super::super::prs::pr_row_menu(
                app,
                crate::app::PrMenuAt::Inspector,
                &st.url,
                session.node.clone(),
                Some(session.clone()),
                row_el,
            )
        })
        .collect()
}

/// Merged PRs: one collapsed row, or the full list with a "Show less" toggle.
fn merged_group<'a>(
    app: &'a App,
    mut col: Column<'a, Msg>,
    merged: &[&(PrView, &Status)],
    session: &SessionKey,
) -> Column<'a, Msg> {
    let open = app.insp.open.contains(&PrState::Merged);
    let list = if open {
        pr_rows(app, merged, usize::MAX, session)
    } else {
        let tail: Vec<String> = merged
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(|(v, _)| format!("#{}", v.number))
            .collect();
        let r = row![
            pr_icon(PrState::Merged),
            column![
                semi(format!("{} merged", merged.len()), T_BODY, FG),
                t(
                    tail.join(" ") + if merged.len() > 3 { " …" } else { "" },
                    T_META,
                    FG_3
                )
            ]
            .spacing(theme::SP_XS)
            .width(Length::Fill),
            t("›", T_BODY, FG_3)
        ]
        .spacing(SP2)
        .padding([SP2, SP3]);
        vec![area(
            r,
            false,
            Msg::View(ViewMsg::InspectorExpand(PrState::Merged)),
        )
        .width(Length::Fill)
        .into()]
    };
    col = col.push(gh_box(None, list));
    if open {
        col = col.push(show_toggle(PrState::Merged, true, merged.len()));
    }
    col
}

/// Indices of `states` per inspector group: `ORDER`, then merged; empty groups dropped.
fn pr_groups(states: &[PrState]) -> Vec<(PrState, Vec<usize>)> {
    ORDER
        .into_iter()
        .chain([PrState::Merged])
        .map(|k| (k, (0..states.len()).filter(|&i| states[i] == k).collect()))
        .filter(|(_, ix): &(PrState, Vec<usize>)| !ix.is_empty())
        .collect()
}

fn show_toggle<'a>(k: PrState, open: bool, n: usize) -> El<'a> {
    area(
        container(t(
            if open {
                "Show less".to_string()
            } else {
                format!("Show all {n}")
            },
            T_META,
            FG,
        ))
        .padding([SP1, SP1]),
        false,
        Msg::View(ViewMsg::InspectorExpand(k)),
    )
    .into()
}

/// "Needs action" lines (what, tail) in `need` order (`github::Summary::needs_action`);
/// approved PRs share one line at the first one's place.
fn todo_lines(prs: &[&Status], classes: &[Class], need: &[usize]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut approved: Option<usize> = None;
    for &i in need {
        let (Some(st), Some(c)) = (prs.get(i), classes.get(i)) else {
            continue;
        };
        let n = format!("#{}", st.number);
        if c.relation == Relation::Reviewed {
            out.push((
                github::short_ref(&st.url).unwrap_or(n),
                format!("{} pushed after the review", st.author),
            ));
            continue;
        }
        match c.group {
            Group::CiFailing => out.push((n, "CI failing → send log".into())),
            Group::ChangesRequested => {
                let who = st
                    .reviews
                    .iter()
                    .filter(|r| r.state == "CHANGES_REQUESTED")
                    .max_by(|x, y| x.submitted_at.cmp(&y.submitted_at))
                    .map_or(String::new(), |r| format!(" by {}", r.author));
                out.push((n, format!("changes requested{who}")));
            }
            Group::Approved => match approved {
                Some(k) => out[k].0 = format!("{}, {n}", out[k].0),
                None => {
                    approved = Some(out.len());
                    out.push((n, "approved → merge".into()));
                }
            },
            _ => {}
        }
    }
    out
}

fn todo_line<'a>(what: String, tail: String) -> El<'a> {
    row![semi(what, T_META, FG), fit(tail, T_META, FG_2, SANS)]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into()
}

/// Reviewer session (no PRs of its own, reviewed some): verdict counts, re-reviews, the
/// reviewed PRs with our latest verdict.
pub(super) fn reviewer<'a>(
    app: &'a App,
    node: &crate::NodeId,
    prs: &[Pr<'a>],
    need: &[usize],
) -> El<'a> {
    let me = app.gh(node).login();
    let rv: Vec<(&Pr, Verdict, &str)> = prs
        .iter()
        .filter(|x| x.class.relation == Relation::Reviewed)
        .map(|x| {
            let (v, at) = my_review(x.st, me);
            (x, v, at)
        })
        .collect();
    let card = reviewer_card(prs, need, &rv);
    let rows: Vec<El<'a>> = rv
        .iter()
        .map(|(x, v, at)| reviewed_row(app, node, x, *v, at))
        .collect();
    column![
        boxed(card, RAISED, LINE, R_L)
            .padding(SP3)
            .width(Length::Fill),
        lhead(
            "Reviewed",
            Some(t(rv.len().to_string(), T_META, FG_3).into())
        ),
        gh_box(None, rows),
    ]
    .spacing(SP2)
    .into()
}

/// The reviewer card: verdict counts, then the PRs to review again.
fn reviewer_card<'a>(
    prs: &[Pr<'a>],
    need: &[usize],
    rv: &[(&Pr, Verdict, &str)],
) -> Column<'a, Msg> {
    let c = |v: Verdict| rv.iter().filter(|r| r.1 == v).count();
    let mut card = column![
        column![
            semi("Reviewer session", T_TITLE, FG),
            t("no PRs authored here", T_META, FG_3)
        ]
        .spacing(theme::SP_XS),
        row![
            verdict(
                Verdict::Approved,
                format!("{} approved", c(Verdict::Approved))
            ),
            verdict(
                Verdict::ChangesRequested,
                format!("{} changes requested", c(Verdict::ChangesRequested))
            ),
            verdict(
                Verdict::Commented,
                format!("{} commented", c(Verdict::Commented))
            ),
        ]
        .spacing(SP3)
        .wrap()
    ]
    .spacing(SP3);
    let again: Vec<&Pr> = need
        .iter()
        .filter_map(|&i| prs.get(i))
        .filter(|x| x.class.re_review)
        .collect();
    if !again.is_empty() {
        let mut next = column![label("Re-review")].spacing(SP1);
        for x in again {
            next = next.push(
                row![
                    semi(github::short_ref(&x.st.url).unwrap_or_default(), T_META, FG),
                    fit(
                        format!("{} pushed after the review", x.st.author),
                        T_META,
                        FG_2,
                        SANS
                    )
                ]
                .spacing(SP1)
                .align_y(Alignment::Center),
            );
        }
        card = card.push(hline()).push(next);
    }
    card
}

/// A reviewed PR with our latest verdict on it.
fn reviewed_row<'a>(
    app: &'a App,
    node: &crate::NodeId,
    x: &Pr<'a>,
    v: Verdict,
    at: &str,
) -> El<'a> {
    let said = match v {
        Verdict::Approved => "You approved",
        Verdict::ChangesRequested => "You requested changes",
        _ => "You commented",
    };
    let ref_who = {
        let r = github::short_ref(&x.st.url).unwrap_or_default();
        if r.is_empty() {
            format!("by {}", x.st.author)
        } else {
            format!("{r} · by {}", x.st.author)
        }
    };
    let meta = row![
        verdict(v, said.into()),
        t(
            format!("{} ·", ago_phrase(&data::ago(at)))
                .trim_start()
                .to_string(),
            T_META,
            FG_3
        ),
        fit(ref_who, T_META, FG_2, SANS),
    ]
    .spacing(SP1)
    .align_y(Alignment::Center);
    let mut right = row![];
    if x.class.re_review {
        right = right.push(verdict(Verdict::NewCommits, "New commits".into()));
    }
    let icon = if x.st.state == github::State::Merged {
        PrState::Merged
    } else {
        PrState::ReviewRequired
    };
    let row_el = area(
        row![
            pr_icon(icon),
            column![fit(x.st.title.clone(), T_BODY, FG, SANS_SEMI), meta]
                .spacing(theme::SP_XS)
                .width(Length::Fill),
            right
        ]
        .spacing(SP2)
        .padding([SP2, SP3]),
        false,
        Msg::Pr(PrMsg::Click {
            node: node.clone(),
            url: x.st.url.clone(),
            session: None,
            workdir: String::new(),
        }),
    )
    .width(Length::Fill)
    .into();
    super::super::prs::pr_row_menu(
        app,
        crate::app::PrMenuAt::Inspector,
        &x.st.url,
        node.clone(),
        None,
        row_el,
    )
}

/// Our latest submitted review of `st`: its verdict and time.
fn my_review<'s>(st: &'s Status, me: &str) -> (Verdict, &'s str) {
    st.reviews
        .iter()
        .filter(|r| r.author == me && r.state != "PENDING")
        .max_by(|x, y| x.submitted_at.cmp(&y.submitted_at))
        .map_or((Verdict::Commented, ""), |r| {
            (Verdict::from_review(&r.state), r.submitted_at.as_str())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::github::{ReviewBy, State};

    fn pr(n: u64, group: Group, relation: Relation) -> (Status, Class) {
        let st = Status {
            state: State::Open,
            checks: None,
            review: None,
            title: format!("PR {n}"),
            approvals: 0,
            changes: 0,
            number: n,
            url: format!("https://github.com/o/r/pull/{n}"),
            head_ref: String::new(),
            author: "ivan".into(),
            additions: 0,
            deletions: 0,
            updated_at: String::new(),
            created_at: String::new(),
            comments: 0,
            review_requests: vec![],
            reviews: vec![
                ReviewBy {
                    author: "old".into(),
                    state: "CHANGES_REQUESTED".into(),
                    submitted_at: "2026-10-01T10:00:00Z".into(),
                },
                ReviewBy {
                    author: "anna".into(),
                    state: "CHANGES_REQUESTED".into(),
                    submitted_at: "2026-10-02T10:00:00Z".into(),
                },
            ],
            last_commit: String::new(),
            mergeable: String::new(),
            state_reason: String::new(),
        };
        let class = Class {
            group,
            relation,
            re_review: relation == Relation::Reviewed,
        };
        (st, class)
    }

    #[test]
    fn todo_lines_follow_need_and_join_approved() {
        let all = [
            pr(1, Group::CiFailing, Relation::Authored),
            pr(2, Group::Approved, Relation::Authored),
            pr(3, Group::ChangesRequested, Relation::Authored),
            pr(4, Group::Approved, Relation::Authored),
            pr(5, Group::InReview, Relation::Reviewed),
        ];
        let sts: Vec<&Status> = all.iter().map(|(s, _)| s).collect();
        let cls: Vec<Class> = all.iter().map(|(_, c)| *c).collect();
        let lines = todo_lines(&sts, &cls, &[0, 2, 1, 3, 4, 99]);
        let got: Vec<(&str, &str)> = lines
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("#1", "CI failing → send log"),
                ("#3", "changes requested by anna"),
                ("#2, #4", "approved → merge"),
                ("r#5", "ivan pushed after the review"),
            ]
        );
    }

    #[test]
    fn my_review_is_the_latest_of_mine() {
        let (mut st, _) = pr(1, Group::InReview, Relation::Reviewed);
        st.reviews.push(ReviewBy {
            author: "me".into(),
            state: "APPROVED".into(),
            submitted_at: "2026-10-03T10:00:00Z".into(),
        });
        st.reviews.push(ReviewBy {
            author: "me".into(),
            state: "PENDING".into(),
            submitted_at: "2026-10-04T10:00:00Z".into(),
        });
        assert_eq!(
            my_review(&st, "me"),
            (Verdict::Approved, "2026-10-03T10:00:00Z")
        );
        assert_eq!(my_review(&st, "nobody").0, Verdict::Commented);
    }

    #[test]
    fn pr_groups_are_urgent_first_merged_last() {
        use PrState::*;
        let got = pr_groups(&[Merged, Draft, Approved, CiFailing, ReviewRequired, Approved]);
        assert_eq!(
            got,
            [
                (CiFailing, vec![3]),
                (ReviewRequired, vec![4]),
                (Approved, vec![2, 5]),
                (Draft, vec![1]),
                (Merged, vec![0]),
            ]
        );
        assert!(pr_groups(&[]).is_empty());
    }
}
