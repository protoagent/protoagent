//! Inspector (B4, docs/ui/mockup/b4.html `#insp`): the selected session's header, then
//! Artifacts (PR summary and groups, or the reviewer layout), Resources and Events.
//! Used next to the Sessions table and, by Ctrl I, next to the terminal.

use super::*;
use crate::data::{ProfileInfo, SessionState, UiArtifact};
use iced::widget::column;
use iced::Task;
use protoagent_core::github::{self, Class, Group, Relation, Status};
use protoagent_ui_lib::components::*;
use protoagent_ui_lib::model::PrState;
use protoagent_ui_lib::theme::*;

/// PR groups in the inspector, most urgent first (merged sits apart, collapsed).
pub(super) const ORDER: [PrState; 5] = [
    PrState::CiFailing,
    PrState::ChangesRequested,
    PrState::ReviewRequired,
    PrState::Approved,
    PrState::Draft,
];

/// Lines of the error block's output tail.
const TAIL: u16 = 8;

pub(super) fn inspector(app: &App) -> El<'_> {
    let body: El = match app.inspected() {
        Some((p, a)) => session(app, p, a),
        None => container(state_block(Block::Empty {
            title: "No session selected".into(),
            why: "Pick a session to see its pull requests, resources and events.".into(),
            action: None,
        }))
        .padding(SP3)
        .into(),
    };
    container(body)
        .width(app.layout.insp_w)
        .height(Length::Fill)
        .into()
}

/// A session PR with its classification.
struct Pr<'a> {
    st: &'a Status,
    class: Class,
}

fn session<'a>(app: &'a App, p: &'a ProjectState, a: &'a Assignment) -> El<'a> {
    let info = p.info_of(&a.id);
    let state = p.dot_status(a);
    let node = &p.key().node;
    let prs: Vec<Pr> = app
        .session_prs(node, a)
        .into_iter()
        .map(|st| Pr {
            st,
            class: app.pr_class(node, a, st),
        })
        .collect();
    // the row's "why" names the session's own open PR
    let own_pr = app.own_pr(node, a).and_then(adapt::pr_view);
    let v = adapt::session_view(a, info, state, Some(p), own_pr.as_ref());
    let open_term = Msg::Session(SessionMsg::OpenTerminal {
        project: p.key(),
        session: p.key().session(&a.id),
    });
    let head = container(session_row(
        &v,
        Var::Header,
        RowCtx {
            on: false,
            num: None,
            show_num: false,
            right: Some(ag(&a.agent)),
            project: &p.info.name,
            press: Msg::Noop,
            action: Msg::Noop,
            terminal: open_term.clone(),
        },
    ))
    .padding([SP2, SP4]);

    let arts: Vec<&UiArtifact> = p.artifacts.iter().filter(|x| x.assign == a.id).collect();
    // PR artifacts are counted through `prs`; the rest are plain rows
    let mut others: Vec<&UiArtifact> = arts
        .iter()
        .copied()
        .filter(|x| x.kind != "pr" || !prs.iter().any(|p| p.st.url == x.url))
        // no proof and GitHub has no such PR: a quote; with proof it is a repo we can't see
        .filter(|x| x.proven || !app.gh_missing(node, &x.url))
        .collect();
    // as in the mockup: links under the PRs, not mixed by age
    others.sort_by_key(|x| kind_rank(&x.kind));
    let n_arts = prs.len() + others.len();
    let ev_count = app
        .events
        .iter()
        .filter(|e| (e.session.as_ref()).is_none_or(|s| *s == p.key().session(&a.id)))
        .count();
    let tab_of = |label: &str, n: Option<usize>, k: InspectorTab| {
        tab(
            label,
            n,
            app.inspector_tab == k,
            Msg::View(ViewMsg::InspectorTab(k)),
        )
    };
    let tabs = column![
        row![
            tab_of("Artifacts", Some(n_arts), InspectorTab::Artifacts),
            tab_of("Resources", None, InspectorTab::Resources),
            tab_of("Events", Some(ev_count), InspectorTab::Events),
        ]
        .padding([0.0, SP2]),
        hline()
    ];
    let pane: El = match app.inspector_tab {
        InspectorTab::Artifacts => artifacts(app, p, a, state, &v.why, &prs, &others, open_term),
        InspectorTab::Resources => resources(p, a),
        InspectorTab::Events => events(app, &p.key().session(&a.id)),
    };
    column![head, hline(), tabs, scroll(container(pane).padding(SP3))].into()
}

// ═══ Artifacts ═══

/// Artifact kinds in filter order: (kind, icon, filter label). Unknown kinds go last.
const ART_KINDS: [(&str, &str, &str); 5] = [
    ("pr", "⌥", "Pull requests"),
    ("issue", "◎", "Issues"),
    ("link", "↗", "Links"),
    ("file", "▤", "Files"),
    ("todo", "□", "TODO"),
];

fn kind_rank(k: &str) -> usize {
    ART_KINDS
        .iter()
        .position(|(n, ..)| *n == k)
        .unwrap_or(usize::MAX)
}

#[allow(clippy::too_many_arguments)]
fn artifacts<'a>(
    app: &'a App,
    p: &'a ProjectState,
    a: &'a Assignment,
    state: SessionState,
    why: &str,
    prs: &[Pr<'a>],
    others: &[&'a UiArtifact],
    open_term: Msg,
) -> El<'a> {
    // kinds present, in ART_KINDS order, then the rest by name
    let mut kinds: Vec<&str> = others.iter().map(|x| x.kind.as_str()).collect();
    if !prs.is_empty() {
        kinds.push("pr");
    }
    kinds.sort_by_key(|k| (kind_rank(k), *k));
    kinds.dedup();
    // a filter for a kind this session doesn't have shows everything
    let filter = app.art_filter.as_deref().filter(|f| kinds.contains(f));
    let show = |k: &str| filter.is_none_or(|f| f == k);

    let mut col = column![].spacing(SP2);
    if kinds.len() > 1 {
        let mut chips = row![chip(
            "All",
            Some(prs.len() + others.len()),
            filter.is_none(),
            Msg::View(ViewMsg::ArtFilter(None))
        )]
        .spacing(SP1);
        for k in &kinds {
            let n = if *k == "pr" {
                prs.len()
            } else {
                others.iter().filter(|x| x.kind == *k).count()
            };
            let name = ART_KINDS
                .iter()
                .find(|(n, ..)| n == k)
                .map_or(*k, |(.., l)| *l);
            chips = chips.push(chip(
                name,
                Some(n),
                filter == Some(*k),
                Msg::View(ViewMsg::ArtFilter(Some(k.to_string()))),
            ));
        }
        col = col.push(chips.wrap());
    }
    if state == SessionState::Error {
        let lines = if app.insp_tail.0 == tail_key(p, a) {
            app.insp_tail.1.clone()
        } else {
            Vec::new()
        };
        let name = session_label(p, a).0;
        col = col.push(error_block(
            &p.key(),
            &p.profiles,
            a,
            name,
            why.to_string(),
            lines,
            open_term,
        ));
    }
    if show("pr") {
        let summary = github::summarize(&prs.iter().map(|x| x.class).collect::<Vec<_>>());
        col = col.push(if summary.reviewer {
            reviewer(app, &p.key().node, prs, &summary.needs_action)
        } else {
            pr_area(app, p, a, prs, &summary.needs_action)
        });
    }
    if show("pr") {
        // PRs the session only looked at, and closed ones (no group of their own)
        let viewed = |x: &&Pr| x.class.relation == Relation::Viewed;
        let list: Vec<&Pr> = prs.iter().filter(viewed).collect();
        let session = p.key().session(&a.id);
        col = pr_section(col, "Viewed", &list, &session);
        let closed =
            |x: &&Pr| x.class.relation == Relation::Authored && x.class.group == Group::Closed;
        let list: Vec<&Pr> = prs.iter().filter(closed).collect();
        col = pr_section(col, "Closed", &list, &session);
    }
    let node = &p.key().node;
    for x in others.iter().filter(|x| show(&x.kind)) {
        col = col.push(art_row(app, node, x));
    }
    // the PR block already names the problem when there is nothing else to show
    let gh = app.gh(node);
    if gh.problem.is_none() || app.session_prs(node, a).is_empty() {
        return col.into();
    }
    col.push(t(gh.status_line(), T_META, FG_3)).into()
}

/// A labelled list of PRs outside the groups; a closed PR has no `PrView` state, so its row
/// says so in text.
fn pr_section<'a>(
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
        .map(|x| match adapt::pr_view(x.st) {
            Some(v) => pr_row(
                &v,
                PrOpt {
                    narrow: true,
                    no_action: true,
                    ..Default::default()
                },
                Msg::Window(WindowMsg::OpenUrl(x.st.url.clone())),
                adapt::pr_action(&v, x.st, session),
            ),
            None => link_row(
                "⌥",
                x.st.title.clone(),
                Some(format!(
                    "#{} · closed {} · by {}",
                    x.st.number,
                    ago_phrase(&data::ago(&x.st.updated_at)),
                    x.st.author
                )),
                &x.st.url,
            ),
        })
        .collect();
    col.push(lhead(
        name.to_string(),
        Some(t(list.len().to_string(), T_META, FG_3).into()),
    ))
    .push(gh_box(None, rows))
}

/// Fork of a failed session: as in `history`, only where the profile forks and there is a
/// conversation to fork.
fn fork_msg(
    project: &ProjectKey,
    profiles: &[ProfileInfo],
    a: &Assignment,
    title: &str,
) -> Option<Msg> {
    let forks = profiles.iter().any(|x| x.name == a.agent && x.forks);
    (forks && !a.agent_session_id.is_empty()).then(|| {
        Msg::Session(SessionMsg::Adopt {
            project: project.clone(),
            agent: a.agent.clone(),
            conversation: a.agent_session_id.clone(),
            title: title.to_string(),
            fork: true,
        })
    })
}

/// The failed session's block: inspector and peek. `name` titles a fork, `title` the block.
pub(super) fn error_block<'a>(
    project: &ProjectKey,
    profiles: &[ProfileInfo],
    a: &Assignment,
    name: String,
    title: String,
    lines: Vec<(String, bool)>,
    terminal: Msg,
) -> El<'a> {
    state_block(Block::Error {
        title,
        lines,
        restart: Msg::Session(SessionMsg::Restart {
            project: project.clone(),
            session: project.session(&a.id),
        }),
        terminal,
        fork: fork_msg(project, profiles, a, &name),
    })
}

/// The authored PRs: summary card, groups by `ORDER`, merged collapsed.
/// The authored PRs: summary card, groups by `ORDER`, merged collapsed.
fn pr_area<'a>(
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
        let open = app.insp_open.contains(&k);
        col = col
            .push(lhead(
                k.label().into(),
                Some(t(g.len().to_string(), T_META, FG_3).into()),
            ))
            .push(gh_box(
                None,
                pr_rows(g, if open { usize::MAX } else { 3 }, &session),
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
    let pr_art = || {
        p.artifacts
            .iter()
            .filter(|x| x.assign == a.id && x.kind == "pr")
    };
    let node = &p.key().node;
    let pending = pr_art().any(|x| app.gh_status(node, &x.url).is_none());
    let has_pr_art = pr_art().next().is_some();
    let gh = app.gh(node);
    state_block(match (&gh.problem, &gh.viewer) {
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
                format!(
                    "{} pull request{}",
                    own.len(),
                    if own.len() == 1 { "" } else { "s" }
                ),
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
fn pr_rows<'a>(g: &[&(PrView, &Status)], n: usize, session: &SessionKey) -> Vec<El<'a>> {
    g.iter()
        .take(n)
        .map(|(v, st)| {
            pr_row(
                v,
                PrOpt {
                    narrow: true,
                    action_off: adapt::action_off(v, st),
                    ..Default::default()
                },
                Msg::Window(WindowMsg::OpenUrl(st.url.clone())),
                adapt::pr_action(v, st, session),
            )
        })
        .collect()
}

/// Merged PRs: one collapsed row, or the full list with a "Show less" toggle.
fn merged_group<'a>(
    app: &App,
    mut col: Column<'a, Msg>,
    merged: &[&(PrView, &Status)],
    session: &SessionKey,
) -> Column<'a, Msg> {
    let open = app.insp_open.contains(&PrState::Merged);
    let list = if open {
        pr_rows(merged, usize::MAX, session)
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
    row![semi(what, T_META, FG), t(tail, T_META, FG_2)]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into()
}

/// Reviewer session (no PRs of its own, reviewed some): verdict counts, re-reviews, the
/// reviewed PRs with our latest verdict.
fn reviewer<'a>(app: &'a App, node: &crate::NodeId, prs: &[Pr<'a>], need: &[usize]) -> El<'a> {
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
        .map(|(x, v, at)| reviewed_row(x, *v, at))
        .collect();
    column![
        boxed(card, RAISED, LINE, R_L)
            .padding(SP3)
            .width(Length::Fill),
        lhead(
            "Reviewed".into(),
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
        row![
            semi("Reviewer session", T_TITLE, FG),
            t("no PRs authored here", T_BODY, FG_3)
        ]
        .spacing(SP2)
        .align_y(Alignment::End),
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
                    t(
                        format!("{} pushed after the review", x.st.author),
                        T_META,
                        FG_2
                    )
                ]
                .spacing(SP1),
            );
        }
        card = card.push(hline()).push(next);
    }
    card
}

/// A reviewed PR with our latest verdict on it.
fn reviewed_row<'a>(x: &Pr<'a>, v: Verdict, at: &str) -> El<'a> {
    let said = match v {
        Verdict::Approved => "You approved",
        Verdict::ChangesRequested => "You requested changes",
        _ => "You commented",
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
        t(
            github::short_ref(&x.st.url).unwrap_or_default(),
            T_META,
            FG_2
        ),
        t(format!("by {}", x.st.author), T_META, FG_3)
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
    area(
        row![
            pr_icon(icon),
            column![
                fit(x.st.title.clone(), T_BODY, FG, SANS_SEMI),
                container(meta).clip(true)
            ]
            .spacing(theme::SP_XS)
            .width(Length::Fill),
            right
        ]
        .spacing(SP2)
        .padding([SP2, SP3]),
        false,
        Msg::Window(WindowMsg::OpenUrl(x.st.url.clone())),
    )
    .width(Length::Fill)
    .into()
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

/// A non-PR artifact (or a PR / issue that is not a session PR) as a row.
fn art_row<'a>(app: &'a App, node: &crate::NodeId, x: &'a UiArtifact) -> El<'a> {
    let icon = ART_KINDS
        .iter()
        .find(|(k, ..)| *k == x.kind)
        .map_or("◇", |(_, i, _)| *i);
    if let Some(r) = github::short_ref(&x.url) {
        let sub = match app.gh_status(node, &x.url) {
            Some(Some(st)) => st.title.clone(),
            Some(None) if app.gh_missing(node, &x.url) => {
                format!("no access for @{}", app.gh(node).login())
            }
            Some(None) => "status unavailable".into(),
            None => match &app.gh(node).problem {
                Some(p) => format!("no status: {p}"),
                None => "loading…".into(),
            },
        };
        return link_row(icon, r, Some(sub), &x.url);
    }
    if x.url.starts_with("http") {
        let rest = x.url.split_once("://").map_or(x.url.as_str(), |(_, r)| r);
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let sub = (!path.is_empty()).then(|| format!("/{path}"));
        return link_row(icon, host.to_string(), sub, &x.url);
    }
    list_row(
        t(icon, T_BODY, FG_2).into(),
        fit(x.text.clone(), T_BODY, FG, SANS),
        None,
        space::horizontal().width(0).into(),
        Msg::Noop,
    )
}

fn link_row<'a>(icon: &str, title: String, sub: Option<String>, url: &str) -> El<'a> {
    list_row(
        t(icon.to_string(), T_BODY, FG_2).into(),
        fit(title, T_BODY, FG, SANS),
        sub.map(|s| fit(s, T_META, FG_3, MONO)),
        space::horizontal().width(0).into(),
        if url.is_empty() {
            Msg::Noop
        } else {
            Msg::Window(WindowMsg::OpenUrl(url.to_string()))
        },
    )
}

/// Section label with an optional right slot (`.lhead`).
fn lhead<'a>(l: String, right: Option<El<'a>>) -> El<'a> {
    let mut r = row![label(l), space::horizontal()].align_y(Alignment::Center);
    if let Some(x) = right {
        r = r.push(x);
    }
    container(r)
        .padding(Padding {
            top: SP3,
            right: SP1,
            bottom: SP1,
            left: SP1,
        })
        .into()
}

/// "Review required" → "review required"; "CI failing" stays.
pub(super) fn first_lower(s: &str) -> String {
    if s.starts_with("CI") {
        return s.to_string();
    }
    let mut c = s.chars();
    c.next()
        .map_or(String::new(), |f| f.to_lowercase().chain(c).collect())
}

// ═══ error tail ═══

/// One errored run of a session: its id and start time.
fn tail_key(p: &ProjectState, a: &Assignment) -> String {
    let started = p.info_of(&a.id).map_or("", |i| i.started_at.as_str());
    format!("{}@{started}", a.id)
}

/// The held tail is another run's, or empty: the first read can race the failure, or fail.
fn tail_stale(held: &(String, Vec<(String, bool)>), key: &str) -> bool {
    held.0 != key || held.1.is_empty()
}

/// Screen rows → the error block's lines (text, bold), blank rows around them dropped.
pub(super) fn tail_lines(rows: Vec<protoagent_protocol::ScreenLine>) -> Vec<(String, bool)> {
    let lines: Vec<(String, bool)> = rows
        .into_iter()
        .map(|segs| {
            let bold = segs.iter().any(|s| s.bold && !s.text.trim().is_empty());
            let text: String = segs.into_iter().map(|s| s.text).collect();
            (text.trim_end().to_string(), bold)
        })
        .collect();
    let first = lines.iter().position(|(s, _)| !s.is_empty());
    let last = lines.iter().rposition(|(s, _)| !s.is_empty());
    match (first, last) {
        (Some(f), Some(l)) => lines[f..=l].to_vec(),
        _ => Vec::new(),
    }
}

impl App {
    /// Called on every tick: fetches the screen tail of the inspected session for the error
    /// block, once per errored run that gave a tail.
    pub(crate) fn insp_tail_poll(&mut self) -> Task<Msg> {
        let Some((p, a)) = self.inspected() else {
            return Task::none();
        };
        if p.dot_status(a) != SessionState::Error {
            return Task::none();
        }
        let key = tail_key(p, a);
        if !tail_stale(&self.insp_tail, &key) {
            return Task::none();
        }
        let (name, d) = (a.id.clone(), crate::Daemon::for_node(&p.key().node));
        self.insp_tail = (key.clone(), Vec::new());
        crate::perform(
            move || {
                d.connect()
                    .and_then(|mut c| c.screen(&name, TAIL))
                    .map(tail_lines)
                    // an old daemon or a session it no longer holds: no tail
                    .unwrap_or_default()
            },
            move |lines| Msg::View(ViewMsg::InspectorTail(key, lines)),
        )
    }
}

// ═══ Resources ═══

pub(super) fn mb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1} GB", kb as f64 / 1024.0 / 1024.0)
    } else {
        format!("{} MB", kb / 1024)
    }
}

/// Объём вывода: KB до мегабайта, дальше MB.
pub(super) fn bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{} KB", n / 1024)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    } else {
        format!("{:.1} GB", n as f64 / 1024.0 / 1024.0 / 1024.0)
    }
}

fn kv<'a>(k: &str, v: String) -> El<'a> {
    row![
        t(k.to_string(), T_BODY, FG_2),
        space::horizontal(),
        t(v, T_BODY, FG)
    ]
    .padding([theme::SP_XS, 0.0])
    .into()
}

fn h5<'a>(s: &str, first: bool) -> El<'a> {
    container(label(s.to_string()))
        .padding(Padding {
            top: if first { 0.0 } else { SP4 },
            bottom: SP2,
            ..Padding::ZERO
        })
        .into()
}

fn resources<'a>(p: &'a ProjectState, a: &'a Assignment) -> El<'a> {
    let live = p.info_of(&a.id);
    let running = live.filter(|i| i.status == protoagent_protocol::Status::Running);
    let peak = p.peaks.get(&a.id).copied().unwrap_or(0);
    let limit = live
        .map(|i| i.mem_limit.clone())
        .filter(|l| !l.is_empty())
        .or_else(|| p.mem_max(&a.agent).map(String::from));
    let limit_kb = limit
        .as_deref()
        .and_then(protoagent_core::budgets::parse_size)
        .map(|b| b / 1024);
    let budget = Msg::Modal(ModalMsg::Budget {
        project: p.key(),
        session: p.key().session(&a.id),
    });

    // ── now: the process with all its children
    let mut col = column![h5("Now · agent + all child processes", true)];
    match running {
        Some(i) => col = running_rows(col, i, limit.as_deref(), limit_kb, peak),
        None => col = col.push(t("not running", T_BODY, FG_3)),
    }

    // ── totals of the session
    let cpu_run = running.map(|i| i.cpu_ms).unwrap_or(0);
    let cpu_total = p.cpu_hist.get(&a.id).copied().unwrap_or(0) + cpu_run;
    col = col
        .push(h5("Totals", false))
        .push(kv("CPU time, all runs", duration(cpu_total)))
        .push(kv("RAM peak", if peak > 0 { mb(peak) } else { "—".into() }))
        .push(kv(
            "Stored data (log, artifacts, stats)",
            bytes(p.data_bytes.get(&a.id).copied().unwrap_or(0)),
        ));
    if let Some(i) = live.filter(|i| !i.tmp_dir.is_empty()) {
        col = col.push(kv("Temp folder", bytes(i.tmp_bytes))).push(
            area(
                fit(i.tmp_dir.clone(), T_META, FG_2, MONO),
                false,
                Msg::Window(WindowMsg::OpenUrl(i.tmp_dir.clone())),
            )
            .width(Length::Fill),
        );
    }

    // ── limits
    col = col.push(h5("Limits", false)).push(kv(
        "RAM limit",
        limit.clone().unwrap_or_else(|| "none".into()),
    ));
    col = col.push(
        container(btn("Set limits…", Kind::Normal, true, None, budget.clone()))
            .padding(Padding::ZERO.top(SP2)),
    );
    if limit.is_none() && peak > 0 {
        let (_, max) = protoagent_core::store::suggest_budget(peak / 1024);
        col = col.push(
            container(btn(
                &format!("Peak was {} — set a {max} limit?", mb(peak)),
                Kind::Normal,
                true,
                None,
                budget,
            ))
            .padding(Padding::ZERO.top(SP2)),
        );
    }
    col.into()
}

/// CPU, RAM against the limit, disk and processes of the running session.
fn running_rows<'a>(
    mut col: Column<'a, Msg>,
    i: &protoagent_protocol::SessionInfo,
    limit: Option<&str>,
    limit_kb: Option<u64>,
    peak: u64,
) -> Column<'a, Msg> {
    let ram = match limit {
        Some(l) => format!("{} of {l}", mb(i.rss_kb)),
        None => mb(i.rss_kb),
    };
    let denom = limit_kb.unwrap_or(peak.max(1)) as f32;
    let pct = (i.rss_kb as f32 / denom * 100.0).clamp(0.0, 100.0) as u16;
    let meter = boxed(
        frac(
            container(space::horizontal())
                .width(Length::Fill)
                .height(4)
                .style(|_| surface(FG_3, FG_3, R_S)),
            pct,
        ),
        OVERLAY,
        OVERLAY,
        R_S,
    )
    .width(Length::Fill);
    col = col
        .push(kv("CPU", format!("{}%", i.cpu_pct)))
        .push(kv("RAM", ram))
        .push(container(meter).padding([SP1, 0.0]));
    if i.shmem_kb > 0 {
        col = col.push(kv("  of it in /tmp files", mb(i.shmem_kb)));
    }
    col.push(kv(
        "Disk read / written",
        format!("{} / {}", bytes(i.disk_read), bytes(i.disk_write)),
    ))
    .push(kv("Processes", i.pids.to_string()))
}

/// 5.5 s · 12m 03s · 2h 14m
fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{:.1} s", ms as f64 / 1000.0),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}

// ═══ Events ═══

fn events<'a>(app: &'a App, session: &SessionKey) -> El<'a> {
    let mut col = Column::new();
    let mut any = false;
    // events of this session plus the window-wide ones
    for e in app
        .events
        .iter()
        .rev()
        .filter(|e| e.session.as_ref().is_none_or(|s| s == session))
    {
        any = true;
        col = col
            .push(
                column![
                    t(e.time.clone(), T_META, FG_3),
                    fit(e.text.clone(), T_BODY, FG, SANS)
                ]
                .spacing(theme::SP_XS)
                .padding([SP2, 0.0]),
            )
            .push(hline());
    }
    if !any {
        col = col.push(t("No events in this window yet", T_BODY, FG_3));
    }
    col.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::github::{ReviewBy, State};
    use protoagent_protocol::Segment;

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
    fn tail_lines_trim_blank_rows() {
        let seg = |text: &str, bold: bool| Segment {
            text: text.into(),
            bold,
            ..Default::default()
        };
        let rows = vec![
            vec![seg("   ", false)],
            vec![seg("error: ", true), seg("boom  ", false)],
            vec![],
            vec![seg("exit 1", false)],
            vec![seg(" ", true)],
        ];
        assert_eq!(
            tail_lines(rows),
            [
                ("error: boom".to_string(), true),
                (String::new(), false),
                ("exit 1".to_string(), false)
            ]
        );
        assert!(tail_lines(vec![vec![seg(" ", false)]]).is_empty());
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

    #[test]
    fn fork_needs_a_forking_profile_and_a_conversation() {
        let profiles = [ProfileInfo {
            name: "claude".into(),
            mem_max: None,
            detects: true,
            forks: true,
        }];
        let mut a = Assignment {
            agent: "claude".into(),
            ..Default::default()
        };
        assert!(
            fork_msg(&ProjectKey::local("/p"), &profiles, &a, "t").is_none(),
            "no conversation"
        );
        a.agent_session_id = "sid".into();
        assert!(fork_msg(&ProjectKey::local("/p"), &profiles, &a, "t").is_some());
        a.agent = "opencode".into();
        assert!(
            fork_msg(&ProjectKey::local("/p"), &profiles, &a, "t").is_none(),
            "no profile"
        );
    }

    #[test]
    fn empty_or_foreign_tail_is_stale() {
        let line = vec![("x".to_string(), false)];
        assert!(tail_stale(&("a".into(), line.clone()), "b"));
        assert!(tail_stale(&("a".into(), Vec::new()), "a"));
        assert!(!tail_stale(&("a".into(), line), "a"));
    }

    #[test]
    fn first_lower_keeps_ci() {
        assert_eq!(first_lower("Review required"), "review required");
        assert_eq!(first_lower("CI failing"), "CI failing");
        assert_eq!(first_lower(""), "");
    }
}
