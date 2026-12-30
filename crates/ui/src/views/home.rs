//! Today (b4.html `data-view="home"`): what needs you across projects, PRs for you, projects.

use super::adapt::{pr_view, session_view};
use super::*;
use components::*;
use iced::widget::column;
use protoagent_core::github::Status;
use protoagent_ui_lib::model::{PrState, SessionState};
use theme::{FG, FG_2, FG_3, MONO, SANS_SEMI, SP1, SP2, SP3, SP4, SP5, T_BODY, T_META, T_PAGE};

/// PR order on Today: what blocks you first (b4.html `ORDER`).
const ORDER: [PrState; 4] = [
    PrState::CiFailing,
    PrState::ChangesRequested,
    PrState::ReviewRequired,
    PrState::Approved,
];

pub(super) fn home<'a>(app: &'a App, frame: &super::FrameData<'a>) -> El<'a> {
    let cards = &frame.cards;

    // ── needs you ──
    let all: Vec<(&HomeCard, &Assignment)> = cards
        .iter()
        .flat_map(|c| c.assignments.iter().map(move |a| (*c, a)))
        .collect();
    let by_session: std::collections::HashMap<(&crate::NodeId, &str), (&HomeCard, &Assignment)> =
        all.iter()
            .map(|&(c, a)| ((&c.node, a.id.as_str()), (c, a)))
            .collect();
    let mut projects = std::collections::BTreeSet::new();
    let rows: Vec<El> = frame
        .attention
        .items
        .iter()
        .filter_map(|(k, st)| {
            let s = match k {
                NeedKey::Session(s) => s,
                NeedKey::Run(project, id) => {
                    let p = app.states.get(project)?;
                    let r = p.runs.iter().find(|r| r.id == *id)?;
                    projects.insert(project.path.clone());
                    let open = Msg::View(ViewMsg::OpenRun(project.clone(), id.clone()));
                    return Some(super::project::run_line(p, r, open));
                }
            };
            let &(c, a) = by_session.get(&(&s.node, s.id.as_str()))?;
            projects.insert(c.path.clone());
            let (project, session) = (c.key(), c.key().session(&a.id));
            let pr = app.own_pr(&project.node, a).and_then(pr_view);
            let v = session_view(
                a,
                app.node(&project.node).live.info_of(&a.id),
                *st,
                app.states.get(&project),
                pr.as_ref(),
            );
            Some(session_row(
                &v,
                Var::Queue,
                RowCtx {
                    on: app.selected.as_ref() == Some(&(project.clone(), session.clone())),
                    num: None,
                    show_num: false,
                    end: None,
                    right: None,
                    project: &c.name,
                    press: Msg::Session(SessionMsg::Select {
                        project: project.clone(),
                        session: session.clone(),
                    }),
                    action: queue_row_action(*st, project.clone(), session.clone()),
                    terminal: Msg::Session(SessionMsg::OpenTerminal { project, session }),
                },
            ))
        })
        .collect();
    let need = rows.len();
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
            action: empty_today_action(!all.is_empty(), cards.iter().any(|c| !c.general)),
        })
    } else {
        boxed_list(rows)
    };

    // ── pull requests for you ──
    // shortcut: only PRs the poller already tracks (sessions' own branches and PR artifacts);
    // review requests on other PRs need a search query in app/gh.rs.
    // each node's sessions, with the GitHub login of that node's token
    let mine = for_me(all.iter().flat_map(|(c, a)| {
        let node = &c.node;
        let me = app.gh(node).login();
        let workdir = c.path.as_str();
        app.session_prs(node, a)
            .into_iter()
            .map(move |s| (s, me, node.clone(), workdir))
    }));
    // a node's GitHub problem first; then loading while a node is still connecting
    let ghs = || app.nodes.values().map(|n| &n.gh);
    let problem = ghs().find_map(|g| g.problem.as_ref());
    let connecting = ghs().any(|g| g.problem.is_none() && g.viewer.is_none());
    let prs = if mine.is_empty() {
        state_block(match (problem, connecting) {
            (Some(e), _) => Block::Empty {
                title: crate::app::gh_problem_title(e).into(),
                why: e.to_string(),
                action: None,
            },
            (None, true) => Block::Loading {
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
                .map(|(v, url, node, workdir)| {
                    let o = PrOpt {
                        diff: true,
                        ..Default::default()
                    };
                    let open = Msg::Pr(PrMsg::Click {
                        node: node.clone(),
                        url: url.clone(),
                        session: None,
                        workdir,
                    });
                    super::prs::pr_row_menu(
                        app,
                        crate::app::PrMenuAt::Home,
                        &url,
                        node,
                        None,
                        pr_row(&v, o, open.clone(), open),
                    )
                })
                .collect(),
        )
    };

    let left = column![
        lhead(format!("Needs you · {need}"), None),
        need_list,
        lhead("Pull requests for you", None),
        prs
    ]
    .spacing(SP2)
    .width(Length::Fill);

    // ── projects ──
    let right = if app.has_fleet() {
        let mut col = column![lhead("Projects", None)].spacing(SP2).width(380);
        for id in app.node_ids() {
            let rows: Vec<El> = cards
                .iter()
                .filter(|c| c.node == id)
                .map(|c| project_row(app, c))
                .collect();
            if rows.is_empty() {
                continue;
            }
            let host = app.node_host(&id);
            let sub = if id.is_local() {
                Some(t("this machine", T_META, FG_3).into())
            } else {
                None
            };
            col = col.push(lhead(host, sub)).push(boxed_list(rows));
        }
        col
    } else {
        let proj_rows: Vec<El> = cards.iter().map(|c| project_row(app, c)).collect();
        column![lhead("Projects", None), boxed_list(proj_rows)]
            .spacing(SP2)
            .width(380)
    };

    let pill = format!("{need} attention · {} projects", cards.len());
    let sub_el: El = container(t(pill, T_META, FG_2))
        .padding([3.0, 8.0])
        .style(|_| surface(theme::RAISED, theme::LINE_2, theme::R_S))
        .into();

    let title = row![
        semi("Today", T_PAGE, FG),
        sub_el,
        space::horizontal(),
        btn(
            "Add project",
            Kind::Normal,
            false,
            None,
            Msg::Fleet(crate::FleetMsg::ProjectsOpen),
        ),
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);

    let page = column![title, hline(), row![left, right].spacing(SP5)];
    scroll(page.spacing(SP4).padding(SP5))
}

/// Pin, name and path, a mark with a count per state that has sessions, Open.
fn project_row<'a>(app: &App, c: &'a HomeCard) -> El<'a> {
    let open = if c.general {
        Msg::Nav(NavMsg::General)
    } else {
        Msg::Nav(NavMsg::OpenProject(c.key()))
    };
    let key = c.key();
    let pinned = app.rail.pinned.contains(&key);
    let live = &app.node(&c.node).live;
    let mut counts = [0usize; 4];
    let mut any_alive = false;
    for a in &c.assignments {
        let info = live.info_of(&a.id);
        if info.is_some_and(|i| {
            matches!(
                i.status,
                protoagent_protocol::Status::Running | protoagent_protocol::Status::Restarting
            )
        }) {
            any_alive = true;
        }
        match data::session_state(info, live.review.contains(&a.id)) {
            SessionState::Waiting => counts[0] += 1,
            SessionState::Error => counts[1] += 1,
            SessionState::Ready => counts[2] += 1,
            SessionState::Running => counts[3] += 1,
            SessionState::Stopped | SessionState::Done => {}
        }
    }
    let mut marks = row![].spacing(SP2).align_y(Alignment::Center);
    let mut any = false;
    for (k, n) in [
        SessionState::Waiting,
        SessionState::Error,
        SessionState::Ready,
        SessionState::Running,
    ]
    .into_iter()
    .zip(counts)
    {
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
    let mut end = row![marks].spacing(SP3).align_y(Alignment::Center);
    if !c.general && !any_alive {
        let forget = Msg::Nav(NavMsg::ForgetOpen(c.key(), c.name.clone()));
        end = end.push(icon_btn_s(ICON_TRASH, Kind::Quiet, forget));
    }
    list_row(
        area(
            icon(
                if pinned { ICON_STAR_ON } else { ICON_STAR },
                13.0,
                if pinned { FG_2 } else { FG_3 },
            ),
            false,
            Msg::Session(SessionMsg::PinProject(c.key())),
        )
        .into(),
        fit(c.name.clone(), T_BODY, FG, SANS_SEMI),
        Some(fit(tilde(&c.path), T_META, FG_3, MONO)),
        end.push(btn("Open", Kind::Normal, true, None, open.clone()))
            .into(),
        open,
    )
}

/// Remove… is offered for a project other than General with no alive agent ("done" is one
/// between turns): removing it would hide the agent from the rail.
#[cfg(test)]
fn removable(live: &ProjectState, c: &HomeCard) -> bool {
    let alive = |a: &Assignment| {
        live.info_of(&a.id).is_some_and(|i| {
            matches!(
                i.status,
                protoagent_protocol::Status::Running | protoagent_protocol::Status::Restarting
            )
        })
    };
    !c.general && !c.assignments.iter().any(alive)
}

/// Inline recovery action for `Var::Queue` rows: errored sessions restart in place; other
/// actionable states open their terminal.
pub(super) fn queue_row_action(
    state: SessionState,
    project: ProjectKey,
    session: SessionKey,
) -> Msg {
    match state {
        SessionState::Error => Msg::Session(SessionMsg::Restart { project, session }),
        _ => Msg::Session(SessionMsg::OpenTerminal { project, session }),
    }
}

/// Primary CTA for the empty `Today` card; stays `None` when sessions exist (`"All clear"`).
fn empty_today_action(has_sessions: bool, has_project: bool) -> Option<(&'static str, Msg)> {
    if has_sessions {
        None
    } else if has_project {
        Some(("New session", Msg::Fleet(crate::FleetMsg::NewOpen)))
    } else {
        Some(("Add project", Msg::Fleet(crate::FleetMsg::ProjectsOpen)))
    }
}

/// PRs for you: authored by you or asking your review, open and waiting on an action;
/// each PR once, most blocking first, five at most. `prs` pairs a PR with the login, owning node,
/// and workdir of the session that tracks it. Returns `(view, url, node, workdir)`.
fn for_me<'a>(
    prs: impl Iterator<Item = (&'a Status, &'a str, crate::NodeId, &'a str)>,
) -> Vec<(PrView, String, crate::NodeId, String)> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<(PrView, String, crate::NodeId, String)> = prs
        .filter(|(s, me, _, _)| {
            !me.is_empty() && (s.author == *me || s.review_requests.iter().any(|r| r == me))
        })
        .filter(|(s, _, _, _)| seen.insert(s.url.as_str()))
        .filter_map(|(s, _, node, workdir)| {
            pr_view(s).map(|v| (v, s.url.clone(), node, workdir.to_string()))
        })
        .filter(|(v, _, _, _)| ORDER.contains(&v.state()))
        .collect();
    out.sort_by_key(|(v, _, _, _)| ORDER.iter().position(|o| *o == v.state()));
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
            created_at: String::new(),
            comments: 0,
            review_requests: vec![],
            reviews: vec![],
            last_commit: String::new(),
            mergeable: String::new(),
            state_reason: String::new(),
        }
    }

    #[test]
    fn removable_only_without_an_alive_agent() {
        use protoagent_protocol::{SessionInfo, Status};
        let card = HomeCard {
            assignments: vec![Assignment {
                id: "a1".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let live = |status, idle| ProjectState {
            daemon_status: vec![SessionInfo {
                name: "a1".into(),
                status,
                idle,
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        };
        // idle between turns reads "done", yet the agent is alive
        assert!(!removable(&live(Status::Running, true), &card));
        assert!(!removable(&live(Status::Restarting, false), &card));
        assert!(removable(&live(Status::Failed, false), &card));
        assert!(
            removable(&ProjectState::default(), &card),
            "not in the daemon: exited"
        );
        let general = HomeCard {
            general: true,
            ..Default::default()
        };
        assert!(!removable(&ProjectState::default(), &general));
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
        let got: Vec<u32> = for_me(
            list.iter()
                .map(|s| (s, "me", crate::NodeId::local(), "/work")),
        )
        .iter()
        .map(|(v, _, _, _)| v.number)
        .collect();
        assert_eq!(got, [2, 1, 4]);
        let none = for_me(
            list.iter()
                .map(|s| (s, "", crate::NodeId::local(), "/work")),
        );
        assert!(none.is_empty(), "no login, no match");
    }

    #[test]
    fn for_me_preserves_owning_node_and_workdir() {
        let remote = pr(9, "me", State::Open, Some(Checks::Fail));
        let got = for_me(std::iter::once((
            &remote,
            "me",
            crate::NodeId::new("gpu"),
            "/srv/repo",
        )));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].2, crate::NodeId::new("gpu"));
        assert_eq!(got[0].3, "/srv/repo");
    }

    #[test]
    fn empty_today_action_offers_next_step() {
        assert!(empty_today_action(true, true).is_none());
        assert!(empty_today_action(true, false).is_none());
        let (label, msg) = empty_today_action(false, true).expect("project exists");
        assert_eq!(label, "New session");
        assert!(matches!(msg, Msg::Fleet(crate::FleetMsg::NewOpen)));
        let (label, msg) = empty_today_action(false, false).expect("no project");
        assert_eq!(label, "Add project");
        assert!(matches!(msg, Msg::Fleet(crate::FleetMsg::ProjectsOpen)));
    }

    #[test]
    fn queue_row_action_restarts_errored_in_place() {
        let project = ProjectKey::local("/p");
        let session = project.session("s1");
        assert!(matches!(
            queue_row_action(SessionState::Error, project.clone(), session.clone()),
            Msg::Session(SessionMsg::Restart { .. })
        ));
        assert!(matches!(
            queue_row_action(SessionState::Waiting, project.clone(), session.clone()),
            Msg::Session(SessionMsg::OpenTerminal { .. })
        ));
        assert!(matches!(
            queue_row_action(SessionState::Ready, project, session),
            Msg::Session(SessionMsg::OpenTerminal { .. })
        ));
    }
}
