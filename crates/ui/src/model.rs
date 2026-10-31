//! The B4 state model (docs/ui/SYSTEM.md §5, §7): session and PR states with their words,
//! and the attention set `needs_me`. Pure code, no iced types.

use protoagent_core::github::Group;
use protoagent_protocol::{SessionInfo, Status};
use std::collections::BTreeMap;

/// The five session states. Order = attention rank (`needs_me` puts lower first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SessionState {
    Waiting,
    Error,
    Ready,
    Running,
    Done,
}

impl SessionState {
    /// SYSTEM.md §7: the one table of session state names.
    pub fn label(self) -> &'static str {
        match self {
            SessionState::Running => "running",
            SessionState::Waiting => "waiting",
            SessionState::Ready => "ready",
            SessionState::Error => "error",
            SessionState::Done => "done",
        }
    }
}

/// `info` is the daemon's view (None = not running); `in_review` = the session has an open
/// PR waiting for review. `waiting_since` means a real question: the daemon does not set it
/// for a finished turn. An alive agent between turns that asks nothing is `Done`: nothing runs
/// and nothing needs the user.
pub fn session_state(info: Option<&SessionInfo>, in_review: bool) -> SessionState {
    use SessionState::*;
    let Some(i) = info else {
        return if in_review { Ready } else { Done };
    };
    let alive = matches!(i.status, Status::Running | Status::Restarting);
    match i.status {
        Status::Failed => Error,
        // a question outranks an open PR
        _ if alive && !i.waiting_since.is_empty() => Waiting,
        _ if alive && !i.idle => Running,
        // an agent that stopped work with a PR open waits for the review rather than for us
        _ if in_review => Ready,
        _ => Done,
    }
}

/// Since when the session is in its state, for "longest waiting first" and `seen_ready`:
/// the waiting time if it waits, else when the turn or the run ended.
pub fn state_since(info: Option<&SessionInfo>) -> &str {
    match info {
        Some(i) if !i.waiting_since.is_empty() => &i.waiting_since,
        Some(i) if !i.idle_since.is_empty() => &i.idle_since,
        Some(i) => &i.finished_at,
        None => "",
    }
}

/// SYSTEM.md §5: waiting ∪ error ∪ (ready and not seen at this ready time); waiting > error >
/// ready, longest waiting first within a state (unknown times last). `sessions` holds
/// (id, state, `state_since`); `seen` maps id → the ready time last seen.
pub fn needs_me<'a>(
    sessions: &[(&'a str, SessionState, &'a str)],
    seen: &BTreeMap<String, String>,
) -> Vec<&'a str> {
    let mut v: Vec<_> = sessions
        .iter()
        .filter(|(id, st, since)| match st {
            SessionState::Waiting | SessionState::Error => true,
            SessionState::Ready => seen.get(*id).map(String::as_str) != Some(*since),
            SessionState::Running | SessionState::Done => false,
        })
        .collect();
    v.sort_by_key(|(_, st, since)| (*st, since.is_empty(), *since));
    v.into_iter().map(|(id, ..)| *id).collect()
}

/// PR state as a row shows it: CI failing outranks the review verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrState {
    Draft,
    CiFailing,
    ChangesRequested,
    ReviewRequired,
    Approved,
    Merged,
}

impl PrState {
    /// From core's classification; a closed PR has no state of its own here.
    pub fn from_group(g: Group) -> Option<PrState> {
        Some(match g {
            Group::CiFailing => PrState::CiFailing,
            Group::ChangesRequested => PrState::ChangesRequested,
            Group::InReview => PrState::ReviewRequired,
            Group::Approved => PrState::Approved,
            Group::Draft => PrState::Draft,
            Group::Merged => PrState::Merged,
            Group::Closed => return None,
        })
    }

    /// SYSTEM.md §7: GitHub's words.
    pub fn label(self) -> &'static str {
        match self {
            PrState::Draft => "Draft",
            PrState::CiFailing => "CI failing",
            PrState::ChangesRequested => "Changes requested",
            PrState::ReviewRequired => "Review required",
            PrState::Approved => "Approved",
            PrState::Merged => "Merged",
        }
    }

    /// Our action on the PR and its key (SYSTEM.md §8).
    pub fn action(self) -> Option<(&'static str, &'static str)> {
        match self {
            PrState::CiFailing => Some(("Send log", "L")),
            PrState::ChangesRequested | PrState::Draft => Some(("Open", "Enter")),
            PrState::ReviewRequired => Some(("Review", "R")),
            PrState::Approved => Some(("Merge", "M")),
            PrState::Merged => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionState::*;

    #[test]
    fn session_state_table() {
        let info = |status, since: &str| SessionInfo {
            name: "a1".into(),
            status,
            exit_code: 1,
            waiting_since: since.into(),
            ..Default::default()
        };
        let w = "2026-10-27T10:00:00Z";
        // between turns of a hooked agent
        let idle = SessionInfo {
            idle: true,
            ..info(Status::Running, "")
        };
        let cases = [
            (Some(info(Status::Running, "")), false, Running),
            (Some(info(Status::Restarting, "")), false, Running),
            (Some(info(Status::Running, w)), false, Waiting),
            // a question stays a question with a PR open
            (Some(info(Status::Running, w)), true, Waiting),
            (Some(info(Status::Running, "")), true, Running),
            (Some(info(Status::Stopped, "")), false, Done),
            (Some(info(Status::Stopped, "")), true, Ready),
            // the daemon keeps a user stop (SIGTERM) Stopped: not an error
            (
                Some(SessionInfo {
                    exit_code: 143,
                    ..info(Status::Stopped, "")
                }),
                false,
                Done,
            ),
            (Some(info(Status::Failed, "")), false, Error),
            (Some(info(Status::Failed, w)), true, Error),
            (None, false, Done),
            (None, true, Ready),
            (Some(idle.clone()), false, Done),
            (Some(idle.clone()), true, Ready),
            (
                Some(SessionInfo {
                    waiting_since: w.into(),
                    ..idle.clone()
                }),
                false,
                Waiting,
            ),
            // a question between turns outranks the PR too
            (
                Some(SessionInfo {
                    waiting_since: w.into(),
                    ..idle.clone()
                }),
                true,
                Waiting,
            ),
        ];
        for (i, review, want) in cases {
            assert_eq!(
                session_state(i.as_ref(), review),
                want,
                "{i:?} review={review}"
            );
        }
    }

    /// Each finished turn is a new ready time, so a seen session comes back after the next one.
    #[test]
    fn state_since_prefers_the_question_then_the_turn() {
        let mut i = SessionInfo {
            finished_at: "t1".into(),
            idle_since: "t2".into(),
            ..Default::default()
        };
        assert_eq!(state_since(Some(&i)), "t2");
        i.waiting_since = "t3".into();
        assert_eq!(state_since(Some(&i)), "t3");
    }

    /// A `seen_ready` entry of the same time must not hide a question.
    #[test]
    fn seen_ready_does_not_hide_a_question() {
        let w = "2026-10-27T10:00:00Z";
        let seen = BTreeMap::from([("a".to_string(), w.to_string())]);
        assert_eq!(needs_me(&[("a", Waiting, w)], &seen), ["a"]);
        assert!(needs_me(&[("a", Ready, w)], &seen).is_empty());
    }

    #[test]
    fn needs_me_order_and_membership() {
        let s = [
            ("run", Running, ""),
            ("done", Done, "t1"),
            ("ready", Ready, "t1"),
            ("err", Error, "t5"),
            ("w-new", Waiting, "t9"),
            ("w-unknown", Waiting, ""),
            ("w-old", Waiting, "t2"),
        ];
        assert_eq!(
            needs_me(&s, &BTreeMap::new()),
            ["w-old", "w-new", "w-unknown", "err", "ready"]
        );
    }

    #[test]
    fn seen_hides_ready_until_a_newer_one() {
        let mut seen = BTreeMap::new();
        seen.insert("r".to_string(), "t1".to_string());
        assert!(needs_me(&[("r", Ready, "t1")], &seen).is_empty());
        assert_eq!(needs_me(&[("r", Ready, "t2")], &seen), ["r"]);
        // seen never hides a waiting session
        assert_eq!(needs_me(&[("r", Waiting, "t1")], &seen), ["r"]);
    }

    #[test]
    fn pr_words_and_actions() {
        assert_eq!(PrState::from_group(Group::Closed), None);
        let ci = PrState::from_group(Group::CiFailing).expect("CI failing maps");
        assert_eq!(
            (ci.label(), ci.action()),
            ("CI failing", Some(("Send log", "L")))
        );
        let r = PrState::from_group(Group::InReview).expect("in review maps");
        assert_eq!(
            (r.label(), r.action()),
            ("Review required", Some(("Review", "R")))
        );
        assert_eq!(PrState::Merged.action(), None);
    }
}
