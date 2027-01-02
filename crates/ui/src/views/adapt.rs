//! Live data → the B4 view models (`SessionView`, `PrView`). Pure functions, no iced.

use super::{mb, session_label};
use crate::data::{self, ProjectState, SessionState};
use crate::{Msg, PrMsg, SessionKey};
use protoagent_core::github::{Checks, Review, State, Status};
use protoagent_core::store::Assignment;
use protoagent_protocol::SessionInfo;
use protoagent_ui_lib::components::{Ci, IssueState, IssueView, LinearView, PrView, SessionView};
use protoagent_ui_lib::model::{state_since, PrState};
use std::sync::OnceLock;

/// Logical cores; `available_parallelism` reads cgroup files, so once per process.
fn cores() -> f32 {
    static N: OnceLock<f32> = OnceLock::new();
    // tests: a fixed core count, so snapshots do not depend on the machine
    *N.get_or_init(|| match cfg!(test) {
        true => 16.0,
        false => std::thread::available_parallelism().map_or(1, |n| n.get()) as f32,
    })
}

/// The row of session `a`. `p` gives the conversation title (None: the assignment name),
/// `state` comes from `ProjectState::dot_status`, `pr` is the session's own PR for "why".
pub fn session_view(
    a: &Assignment,
    info: Option<&SessionInfo>,
    state: SessionState,
    p: Option<&ProjectState>,
    pr: Option<&PrView>,
) -> SessionView {
    let since = match (state, info) {
        (SessionState::Running, Some(i)) => i.started_at.as_str(),
        _ => state_since(info),
    };
    SessionView {
        name: p.map_or_else(|| a.name.clone(), |p| session_label(p, a).0),
        state,
        age: if since.is_empty() {
            String::new()
        } else {
            data::ago(since)
        },
        why: why(state, info, pr),
        agent: a.agent.clone(),
        branch: if a.branch.is_empty() {
            p.and_then(|p| p.branches.get(&a.id))
                .cloned()
                .unwrap_or_default()
        } else {
            a.branch.clone()
        },
        sub: info
            .filter(|i| i.subagents_total > 0)
            .map(|i| (sat(i.subagents_active), sat(i.subagents_total))),
        // cpu_pct is % of one core
        cpu: info.map_or(0.0, |i| i.cpu_pct as f32 / cores()),
        ram: info
            .filter(|i| i.rss_kb > 0)
            .map_or_else(String::new, |i| mb(i.rss_kb)),
        role: !a.role.is_empty(),
        looping: info.is_some_and(|i| i.loop_active),
        loop_interval: info
            .filter(|i| i.loop_active)
            .and_then(|i| i.loop_interval_secs)
            .filter(|&s| s > 0)
            .map(format_loop_interval),
    }
}

fn format_loop_interval(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3570 {
        format!("{}m", secs.saturating_add(30) / 60)
    } else if secs < 84_600 {
        format!("{}h", secs.saturating_add(1800) / 3600)
    } else if secs.is_multiple_of(604_800) {
        format!("{}w", secs / 604_800)
    } else {
        format!("{}d", secs.saturating_add(43_200) / 86_400)
    }
}

/// SYSTEM.md §4 slot 4: the one "why" token of a row.
/// shortcut: running shows nothing — the daemon reports no current action yet; fill it in
/// once `SessionInfo` carries one.
pub fn why(state: SessionState, info: Option<&SessionInfo>, pr: Option<&PrView>) -> String {
    match state {
        SessionState::Waiting => info.map_or_else(String::new, |i| i.waiting_msg.clone()),
        SessionState::Error => info.map_or_else(String::new, |i| {
            if let Some(sig) = protoagent_protocol::exit_signal_name(i.exit_code) {
                format!("Killed by {sig}")
            } else if i.exit_code < protoagent_protocol::EXIT_UNKNOWN {
                format!("Killed by signal {}", i.exit_code.unsigned_abs())
            } else {
                format!("Exited with code {}", i.exit_code)
            }
        }),
        SessionState::Ready => pr.map_or_else(String::new, |p| {
            format!(
                "PR #{} {}",
                p.number,
                super::inspector::first_lower(p.state().label())
            )
        }),
        SessionState::Running | SessionState::Done | SessionState::Stopped => String::new(),
    }
}

/// The row of an issue; None for a PR (an `/issues/N` link can resolve to one).
pub fn issue_view(s: &Status) -> Option<IssueView> {
    if !s.is_issue() {
        return None;
    }
    let state = match (s.state, s.state_reason.as_str()) {
        (State::Closed, "NOT_PLANNED" | "DUPLICATE") => IssueState::NotPlanned,
        (State::Closed | State::Merged, _) => IssueState::Done,
        (State::Open | State::Draft, _) => IssueState::Open,
    };
    Some(IssueView {
        number: s.number as u32,
        title: s.title.clone(),
        state,
        author: s.author.clone(),
        age: data::ago(&s.updated_at),
        comments: s.comments as u32,
    })
}

/// The row of a Linear issue.
pub fn linear_view(i: &protoagent_core::linear::Issue) -> LinearView {
    LinearView {
        identifier: i.identifier.clone(),
        title: i.title.clone(),
        state: i.state.clone(),
        state_type: i.state_type.clone(),
        comments: i.comments,
        children: i.children,
        children_done: i.children_done,
        attachments: i.attachments,
    }
}

/// A PR row from its GitHub status; None for a closed PR (no row state of its own, as in
/// `PrState::from_group`).
pub fn pr_view(s: &Status) -> Option<PrView> {
    (s.state != State::Closed).then(|| pr_row_view(s))
}

/// Any PR as a row, a closed one included (`closed` set, review state unused).
pub fn pr_row_view(s: &Status) -> PrView {
    let review = match s.state {
        State::Closed => PrState::ReviewRequired,
        State::Merged => PrState::Merged,
        State::Draft => PrState::Draft,
        State::Open => match s.review {
            Some(Review::ChangesRequested) => PrState::ChangesRequested,
            Some(Review::Approved) => PrState::Approved,
            Some(Review::Required) | None => PrState::ReviewRequired,
        },
    };
    let ci = match s.checks {
        None => Ci::None,
        Some(Checks::Pass) => Ci::Ok,
        Some(Checks::Fail) => Ci::Fail,
        Some(Checks::Pending) => Ci::Run,
    };
    // asked-for reviewer first, else whoever reviewed last
    let reviewer = s.review_requests.first().cloned().unwrap_or_else(|| {
        s.reviews
            .iter()
            .filter(|r| r.state != "PENDING")
            .max_by(|x, y| x.submitted_at.cmp(&y.submitted_at))
            .map_or_else(String::new, |r| r.author.clone())
    });
    PrView {
        number: sat(s.number),
        title: s.title.clone(),
        review,
        ci,
        add: sat(s.additions),
        del: sat(s.deletions),
        age: data::ago(&s.updated_at),
        author: s.author.clone(),
        reviewer,
        comments: sat(s.comments),
        closed: s.state == State::Closed,
    }
}

/// Merge is the row's action but GitHub does not call the PR mergeable.
pub fn action_off(v: &PrView, s: &Status) -> bool {
    v.state() == PrState::Approved && s.mergeable != "MERGEABLE"
}

/// The message of the row's action button (`PrState::action`).
pub fn pr_action(v: &PrView, s: &Status, session: &SessionKey) -> Msg {
    match v.state() {
        PrState::Approved => Msg::Pr(PrMsg::Merge(session.node.clone(), s.url.clone())),
        PrState::CiFailing => Msg::Pr(PrMsg::SendLog {
            url: s.url.clone(),
            session: session.clone(),
        }),
        _ => Msg::Pr(PrMsg::Click {
            node: session.node.clone(),
            url: s.url.clone(),
            session: Some(session.clone()),
            workdir: String::new(),
        }),
    }
}

/// Search on the PR screen: title substring or number, `#` optional.
pub fn pr_matches(v: &PrView, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    let n = q.strip_prefix('#').unwrap_or(&q);
    q.is_empty() || v.title.to_lowercase().contains(&q) || v.number.to_string().contains(n)
}

fn sat(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::github::ReviewBy;

    fn info() -> SessionInfo {
        SessionInfo {
            waiting_msg: "Allow edit of main.rs?".into(),
            exit_code: 101,
            ..Default::default()
        }
    }

    fn status() -> Status {
        Status {
            state: State::Open,
            checks: Some(Checks::Pass),
            review: Some(Review::Required),
            title: "Fix the rail".into(),
            approvals: 0,
            changes: 0,
            number: 47,
            url: "https://github.com/o/r/pull/47".into(),
            head_ref: "fix-rail".into(),
            author: "mike".into(),
            additions: 120,
            deletions: 8,
            updated_at: protoagent_protocol::now_rfc3339(),
            created_at: String::new(),
            comments: 3,
            review_requests: vec![],
            reviews: vec![
                ReviewBy {
                    author: "old".into(),
                    state: "COMMENTED".into(),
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
        }
    }

    #[test]
    fn pr_search_and_merge_gate() {
        let mut s = status();
        s.review = Some(Review::Approved);
        let v = pr_view(&s).expect("open PR has a row");
        assert!(pr_matches(&v, "") && pr_matches(&v, "RAIL") && pr_matches(&v, "#47"));
        assert!(!pr_matches(&v, "#9") && !pr_matches(&v, "zzz"));
        assert!(action_off(&v, &s), "unknown mergeable blocks Merge");
        s.mergeable = "MERGEABLE".into();
        assert!(!action_off(&v, &s));
        assert!(matches!(
            pr_action(&v, &s, &SessionKey::local("a")),
            Msg::Pr(PrMsg::Merge(..))
        ));
    }

    #[test]
    fn why_waiting_is_the_question() {
        let i = info();
        assert_eq!(
            why(SessionState::Waiting, Some(&i), None),
            "Allow edit of main.rs?"
        );
    }

    #[test]
    fn why_error_is_the_exit_code() {
        let i = info();
        assert_eq!(
            why(SessionState::Error, Some(&i), None),
            "Exited with code 101"
        );
        let with_code = |exit_code| SessionInfo {
            exit_code,
            ..Default::default()
        };
        assert_eq!(
            why(SessionState::Error, Some(&with_code(-9)), None),
            "Killed by SIGKILL"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(137)), None),
            "Killed by SIGKILL"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(-11)), None),
            "Killed by SIGSEGV"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(139)), None),
            "Killed by SIGSEGV"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(-15)), None),
            "Killed by SIGTERM"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(143)), None),
            "Killed by SIGTERM"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(-42)), None),
            "Killed by signal 42"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(i32::MIN)), None),
            "Killed by signal 2147483648"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(-1)), None),
            "Exited with code -1"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(129)), None),
            "Killed by SIGHUP"
        );
        assert_eq!(
            why(SessionState::Error, Some(&with_code(1)), None),
            "Exited with code 1"
        );
        assert_eq!(why(SessionState::Error, None, None), "");
    }

    #[test]
    fn why_ready_is_the_pr() {
        let pr = pr_view(&status());
        assert_eq!(
            why(SessionState::Ready, None, pr.as_ref()),
            "PR #47 review required"
        );
        assert_eq!(why(SessionState::Ready, None, None), "");
    }

    #[test]
    fn why_running_and_done_are_empty() {
        let i = info();
        assert_eq!(why(SessionState::Running, Some(&i), None), "");
        assert_eq!(why(SessionState::Done, Some(&i), None), "");
    }

    #[test]
    fn issue_view_maps_state_reason() {
        let mut s = status();
        assert!(issue_view(&s).is_none(), "a PR is not an issue");
        s.head_ref.clear();
        assert_eq!(issue_view(&s).expect("issue").state, IssueState::Open);
        s.state = State::Closed;
        s.state_reason = "COMPLETED".into();
        assert_eq!(issue_view(&s).expect("issue").state, IssueState::Done);
        s.state_reason = "NOT_PLANNED".into();
        assert_eq!(issue_view(&s).expect("issue").state, IssueState::NotPlanned);
    }

    #[test]
    fn pr_view_maps_status() {
        let v = pr_view(&status()).expect("open PR has a row");
        assert_eq!(
            (v.number, v.review, v.ci, v.add, v.del, v.comments),
            (47, PrState::ReviewRequired, Ci::Ok, 120, 8, 3)
        );
        assert_eq!((v.age.as_str(), v.author.as_str()), ("now", "mike"));
        assert_eq!(v.reviewer, "anna", "latest reviewer when none is requested");

        let mut s = status();
        s.review_requests = vec!["bob".into()];
        s.checks = Some(Checks::Fail);
        let v = pr_view(&s).expect("open PR has a row");
        assert_eq!((v.reviewer.as_str(), v.ci), ("bob", Ci::Fail));
        assert_eq!(v.state(), PrState::CiFailing);

        s.state = State::Closed;
        assert!(pr_view(&s).is_none());
    }

    #[test]
    fn session_view_fills_slots() {
        let a = Assignment {
            name: "fix-rail".into(),
            agent: "claude".into(),
            branch: "fix-rail".into(),
            ..Default::default()
        };
        let i = SessionInfo {
            started_at: protoagent_protocol::now_rfc3339(),
            subagents_active: 1,
            subagents_total: 3,
            rss_kb: 2048,
            ..Default::default()
        };
        let v = session_view(&a, Some(&i), SessionState::Running, None, None);
        assert_eq!(
            (
                v.name.as_str(),
                v.age.as_str(),
                v.agent.as_str(),
                v.branch.as_str()
            ),
            ("fix-rail", "now", "claude", "fix-rail")
        );
        assert_eq!((v.sub, v.ram.as_str()), (Some((1, 3)), "2 MB"));
        assert!(session_view(&a, None, SessionState::Done, None, None)
            .age
            .is_empty());
    }

    #[test]
    fn format_loop_interval_units() {
        assert_eq!(format_loop_interval(1), "1s");
        assert_eq!(format_loop_interval(30), "30s");
        assert_eq!(format_loop_interval(59), "59s");
        assert_eq!(format_loop_interval(60), "1m");
        assert_eq!(format_loop_interval(600), "10m");
        assert_eq!(format_loop_interval(900), "15m");
        assert_eq!(format_loop_interval(3569), "59m");
        assert_eq!(format_loop_interval(3570), "1h");
        assert_eq!(format_loop_interval(3599), "1h");
        assert_eq!(format_loop_interval(3600), "1h");
        assert_eq!(format_loop_interval(10_800), "3h");
        assert_eq!(format_loop_interval(84_599), "23h");
        assert_eq!(format_loop_interval(84_600), "1d");
        assert_eq!(format_loop_interval(86_400), "1d");
        assert_eq!(format_loop_interval(172_800), "2d");
        assert_eq!(format_loop_interval(604_800), "1w");
        assert!(!format_loop_interval(u64::MAX).is_empty());

        let a = Assignment::default();
        let i = SessionInfo {
            loop_active: true,
            loop_interval_secs: Some(0),
            ..Default::default()
        };
        let v = session_view(&a, Some(&i), SessionState::Running, None, None);
        assert!(v.looping);
        assert_eq!(v.loop_interval, None);
    }
}
