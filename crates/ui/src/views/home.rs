//! Today (b4.html `data-view="home"`): what needs you across projects, PRs for you, projects.

use super::adapt::{pr_view, session_view};
use super::*;
use components::*;
use iced::widget::column;
use protoagent_core::github::Status;
use protoagent_ui_lib::model::{needs_me, state_since, PrState, SessionState};
use theme::{FG, FG_2, FG_3, MONO, SANS_SEMI, SP1, SP2, SP3, SP4, SP5, T_BODY, T_META, T_PAGE};

/// PR order on Today: what blocks you first (b4.html `ORDER`).
const ORDER: [PrState; 4] = [
    PrState::CiFailing,
    PrState::ChangesRequested,
    PrState::ReviewRequired,
    PrState::Approved,
];

pub(super) fn home(app: &App) -> El<'_> {
    let cards = app.rail_cards();

    // ── needs you ──
    let all: Vec<(&HomeCard, &Assignment, SessionState, &str)> = cards
        .iter()
        .flat_map(|c| c.assignments.iter().map(move |a| (*c, a)))
        .map(|(c, a)| {
            let since = state_since(app.live.info_of(&a.id));
            (c, a, app.live.dot_status(a), since)
        })
        .collect();
    let keys: Vec<(&str, SessionState, &str)> = all
        .iter()
        .map(|(_, a, st, since)| (a.id.as_str(), *st, *since))
        .collect();
    let need: Vec<_> = needs_me(&keys, &app.seen_ready)
        .into_iter()
        .filter_map(|id| all.iter().find(|x| x.1.id == id))
        .collect();
    let projects: std::collections::BTreeSet<&str> =
        need.iter().map(|x| x.0.path.as_str()).collect();
    let sub = if need.is_empty() {
        "Nothing needs you".to_string()
    } else {
        format!(
            "{} need you across {} project{}",
            need.len(),
            projects.len(),
            if projects.len() == 1 { "" } else { "s" }
        )
    };
    let rows: Vec<El> = need
        .iter()
        .map(|&&(c, a, st, _)| {
            let pr = app.session_prs(a).first().and_then(|s| pr_view(s));
            let v = session_view(
                a,
                app.live.info_of(&a.id),
                st,
                app.states.get(&c.path),
                pr.as_ref(),
            );
            let (path, id) = (c.path.clone(), a.id.clone());
            session_row(
                &v,
                Var::Queue,
                RowCtx {
                    on: app.selected.as_ref() == Some(&(path.clone(), id.clone())),
                    num: None,
                    show_num: false,
                    right: None,
                    project: &c.name,
                    press: Msg::SelectSession {
                        path: path.clone(),
                        id: id.clone(),
                    },
                    action: Msg::OpenTerminal {
                        path: path.clone(),
                        id: id.clone(),
                    },
                    terminal: Msg::OpenTerminal { path, id },
                },
            )
        })
        .collect();
    let need_list = if rows.is_empty() {
        state_block(Block::Empty {
            title: if all.is_empty() {
                "No sessions yet".into()
            } else {
                "All clear".into()
            },
            why: if all.is_empty() {
                "Open a project and start an agent; it shows up here when it needs you.".into()
            } else {
                "Agents that ask, fail or finish show up here.".into()
            },
            action: None,
        })
    } else {
        boxed_list(rows)
    };

    // ── pull requests for you ──
    // shortcut: only PRs the poller already tracks (sessions' own branches and PR artifacts);
    // review requests on other PRs need a search query in app/gh.rs.
    let mine = for_me(
        all.iter().flat_map(|(_, a, ..)| app.session_prs(a)),
        app.gh.login(),
    );
    let prs = if mine.is_empty() {
        state_block(match (&app.gh.problem, &app.gh.client) {
            (Some(_), _) => Block::Empty {
                title: "GitHub is unreachable".into(),
                why: app.gh.status_line(),
                action: None,
            },
            (None, None) => Block::Loading {
                title: "Loading pull requests…".into(),
            },
            _ => Block::Empty {
                title: "No pull requests for you".into(),
                why: "PRs of your sessions that wait on you show up here.".into(),
                action: None,
            },
        })
    } else {
        gh_box(
            None,
            mine.into_iter()
                .map(|(v, url)| {
                    let o = PrOpt {
                        diff: true,
                        ..Default::default()
                    };
                    pr_row(&v, o, Msg::OpenUrl(url.clone()), Msg::OpenUrl(url))
                })
                .collect(),
        )
    };

    let left = column![
        lhead(format!("Needs you · {}", need.len())),
        need_list,
        lhead("Pull requests for you".into()),
        prs
    ]
    .spacing(SP2)
    .width(Length::Fill);

    // ── projects ──
    let proj_rows: Vec<El> = cards.iter().map(|c| project_row(app, c)).collect();
    let right = column![lhead("Projects".into()), boxed_list(proj_rows)]
        .spacing(SP2)
        .width(360);

    let title = row![
        semi("Today", T_PAGE, FG),
        t(sub, T_BODY, FG_3),
        space::horizontal(),
        btn("Add project", Kind::Normal, false, None, Msg::PickFolder),
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);
    scroll(
        column![title, row![left, right].spacing(SP5)]
            .spacing(SP4)
            .padding(SP5),
    )
}

/// Pin, name and path, a mark with a count per state that has sessions, Open.
fn project_row<'a>(app: &App, c: &'a HomeCard) -> El<'a> {
    let open = if c.general {
        Msg::OpenGeneral
    } else {
        Msg::OpenProject(c.path.clone())
    };
    let pinned = app.pinned.contains(&c.path);
    let mut marks = row![].spacing(SP2).align_y(Alignment::Center);
    let mut any = false;
    for k in [
        SessionState::Waiting,
        SessionState::Error,
        SessionState::Ready,
        SessionState::Running,
    ] {
        let n = c
            .assignments
            .iter()
            .filter(|a| app.live.dot_status(a) == k)
            .count();
        if n > 0 {
            any = true;
            marks = marks.push(
                row![state_mark(k), t(n.to_string(), T_META, FG_2)]
                    .spacing(SP1)
                    .align_y(Alignment::Center),
            );
        }
    }
    if !any {
        // only done sessions: say so rather than "no sessions"
        let l = match c.assignments.len() {
            0 => "no sessions".to_string(),
            n => format!("{n} {}", SessionState::Done.label()),
        };
        marks = marks.push(t(l, T_META, FG_3));
    }
    list_row(
        area(
            t(if pinned { "★" } else { "☆" }, T_BODY, FG_2),
            false,
            Msg::PinProject(c.path.clone()),
        )
        .into(),
        fit(c.name.clone(), T_BODY, FG, SANS_SEMI),
        Some(fit(tilde(&c.path), T_META, FG_3, MONO)),
        row![marks, btn("Open", Kind::Normal, true, None, open.clone())]
            .spacing(SP3)
            .align_y(Alignment::Center)
            .into(),
        open,
    )
}

/// `.lhead`: a section label over a list.
fn lhead<'a>(l: String) -> El<'a> {
    container(label(l))
        .padding(Padding {
            top: SP3,
            right: SP1,
            bottom: SP1,
            left: SP1,
        })
        .into()
}

/// PRs for you: authored by you or asking your review, open and waiting on an action;
/// each PR once, most blocking first, five at most. Pairs the row with its URL.
fn for_me<'a>(prs: impl Iterator<Item = &'a Status>, me: &str) -> Vec<(PrView, String)> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<(PrView, String)> = prs
        .filter(|s| !me.is_empty() && (s.author == me || s.review_requests.iter().any(|r| r == me)))
        .filter(|s| seen.insert(s.url.as_str()))
        .filter_map(|s| pr_view(s).map(|v| (v, s.url.clone())))
        .filter(|(v, _)| ORDER.contains(&v.state()))
        .collect();
    out.sort_by_key(|(v, _)| ORDER.iter().position(|o| *o == v.state()));
    out.truncate(5);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::github::{Checks, Review, State};

    fn pr(n: u64, author: &str, state: State, checks: Option<Checks>) -> Status {
        Status {
            state,
            checks,
            review: Some(Review::Required),
            title: format!("pr {n}"),
            approvals: 0,
            changes: 0,
            number: n,
            url: format!("https://github.com/o/r/pull/{n}"),
            head_ref: String::new(),
            author: author.into(),
            additions: 0,
            deletions: 0,
            updated_at: String::new(),
            comments: 0,
            review_requests: vec![],
            reviews: vec![],
            last_commit: String::new(),
        }
    }

    #[test]
    fn for_me_filters_dedups_and_orders() {
        let mut asked = pr(4, "anna", State::Open, Some(Checks::Pass));
        asked.review_requests = vec!["me".into()];
        let list = [
            pr(1, "me", State::Open, Some(Checks::Pass)), // review required
            pr(2, "me", State::Open, Some(Checks::Fail)), // CI failing: first
            pr(1, "me", State::Open, Some(Checks::Pass)), // duplicate
            pr(3, "anna", State::Open, Some(Checks::Fail)), // not mine
            pr(5, "me", State::Draft, None),              // draft: no action here
            pr(6, "me", State::Merged, None),             // merged: no action
            asked,                                        // review asked of me
        ];
        let got: Vec<u32> = for_me(list.iter(), "me")
            .iter()
            .map(|(v, _)| v.number)
            .collect();
        assert_eq!(got, [2, 1, 4]);
        assert!(for_me(list.iter(), "").is_empty(), "no login, no match");
    }
}
