//! The B4 state model (docs/ui/SYSTEM.md §5, §7): session and PR states with their words,
//! and the attention set `needs_me`. Pure code, no iced types.

use protoagent_core::github::Group;
use protoagent_core::pipeline::{Run, RunState, StepState};
use protoagent_protocol::{SessionInfo, Status};
use std::collections::BTreeMap;

/// The six session states. Order = attention rank (`needs_me` puts lower first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SessionState {
    Waiting,
    Error,
    Ready,
    Running,
    Done,
    Stopped,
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
            SessionState::Stopped => "stopped",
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
        return Stopped;
    };
    let alive = matches!(i.status, Status::Running | Status::Restarting);
    match i.status {
        Status::Failed => Error,
        // a question outranks an open PR
        _ if alive && !i.waiting_since.is_empty() => Waiting,
        // subagents still writing their transcripts: the turn ended, the work did not
        _ if alive && (!i.idle || i.subagents_active > 0) => Running,
        // an alive agent that stopped work with a PR open waits for the review; an exited one
        // is over, whatever its PR
        _ if alive && in_review => Ready,
        _ if alive => Done,
        _ => Stopped,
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

/// An item of `needs_me`: a session, or a pipeline run (a gate has no session to ride on).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need<'a> {
    Session(&'a str),
    Run(&'a str),
}

/// Specific attention reason routed into the fleet-wide `NeedItem` inbox (`O4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NeedReason {
    PermissionRequest,
    ElicitationRequest,
    AuthRequired,
    LoopAborted,
    BudgetExceeded,
    Gate,
    Paused,
    Other,
}

impl NeedReason {
    /// Human-readable badge label for the attention inbox.
    pub fn label(self) -> &'static str {
        match self {
            Self::PermissionRequest => "permission",
            Self::ElicitationRequest => "elicitation",
            Self::AuthRequired => "auth required",
            Self::LoopAborted => "loop aborted",
            Self::BudgetExceeded => "budget exceeded",
            Self::Gate => "gate",
            Self::Paused => "paused",
            Self::Other => "needs attention",
        }
    }

    /// Default attention state for this reason.
    pub fn state(self) -> SessionState {
        match self {
            Self::PermissionRequest
            | Self::ElicitationRequest
            | Self::AuthRequired
            | Self::Gate => SessionState::Waiting,
            Self::LoopAborted | Self::BudgetExceeded | Self::Paused => SessionState::Error,
            Self::Other => SessionState::Waiting,
        }
    }
}

/// Enriched fleet-wide attention entry combining target, urgency state, reason, and timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NeedItem<'a> {
    pub need: Need<'a>,
    pub state: SessionState,
    pub reason: NeedReason,
    pub since: &'a str,
}

/// Routes the 5 canonical ACP attention events into [`NeedItem`] inbox reasons.
pub fn need_reason_for_event(
    event: &protoagent_protocol::events::CanonicalEvent,
) -> Option<(NeedReason, SessionState)> {
    use protoagent_protocol::events::{CanonicalEvent, TurnErrorKind};
    let reason = match event {
        CanonicalEvent::PermissionRequest { .. } => NeedReason::PermissionRequest,
        CanonicalEvent::ElicitationRequest { .. } => NeedReason::ElicitationRequest,
        CanonicalEvent::AuthRequired { .. } => NeedReason::AuthRequired,
        CanonicalEvent::TurnEnd {
            error_kind: Some(TurnErrorKind::LoopAborted),
            ..
        } => NeedReason::LoopAborted,
        CanonicalEvent::TurnEnd {
            error_kind: Some(TurnErrorKind::BudgetExceeded),
            ..
        } => NeedReason::BudgetExceeded,
        _ => return None,
    };
    Some((reason, reason.state()))
}

/// Maps a pipeline run's active attention condition to a [`NeedReason`].
pub fn need_reason_for_run(run: &Run) -> Option<NeedReason> {
    match (run.state, run.steps.get(run.cursor).map(|s| &s.state)) {
        (RunState::Running, Some(StepState::Gate { .. })) => Some(NeedReason::Gate),
        (RunState::Paused, _) => Some(NeedReason::Paused),
        _ => None,
    }
}

/// Builds enriched [`NeedItem`] entries for the fleet-wide attention inbox (`O4`).
pub fn needs_me_items<'a>(
    sessions: &[(&'a str, SessionState, &'a str)],
    runs: &'a [Run],
    seen: &BTreeMap<String, String>,
    session_reasons: &BTreeMap<&'a str, NeedReason>,
) -> Vec<NeedItem<'a>> {
    needs_me(sessions, runs, seen)
        .into_iter()
        .map(|(need, state, since)| {
            let reason = match need {
                Need::Session(id) => session_reasons
                    .get(id)
                    .copied()
                    .unwrap_or(NeedReason::Other),
                Need::Run(id) => runs
                    .iter()
                    .find(|r| r.id == id)
                    .and_then(need_reason_for_run)
                    .unwrap_or(NeedReason::Other),
            };
            NeedItem {
                need,
                state,
                reason,
                since,
            }
        })
        .collect()
}

/// A run's attention state and since when: at a gate it waits, paused it is an error.
pub fn run_need(run: &Run) -> Option<(SessionState, &str)> {
    match (run.state, run.steps.get(run.cursor).map(|s| &s.state)) {
        (RunState::Running, Some(StepState::Gate { since })) => {
            Some((SessionState::Waiting, since))
        }
        (RunState::Paused, _) => Some((SessionState::Error, &run.held_since)),
        _ => None,
    }
}

/// SYSTEM.md §5: waiting ∪ error ∪ (ready and not seen at this ready time), plus runs at a
/// gate (waiting) or paused (error); waiting > error > ready, longest waiting first within a
/// state (unknown times last). `sessions` holds (id, state, `state_since`); `seen` maps id →
/// the ready time last seen. A run whose current step's session is in the set already stays
/// that session's item. Returns (item, state, since).
pub fn needs_me<'a>(
    sessions: &[(&'a str, SessionState, &'a str)],
    runs: &'a [Run],
    seen: &BTreeMap<String, String>,
) -> Vec<(Need<'a>, SessionState, &'a str)> {
    let mut v: Vec<_> = sessions
        .iter()
        .filter(|(id, st, since)| match st {
            SessionState::Waiting | SessionState::Error => true,
            SessionState::Ready => seen.get(*id).map(String::as_str) != Some(*since),
            SessionState::Running | SessionState::Done | SessionState::Stopped => false,
        })
        .map(|&(id, st, since)| (Need::Session(id), st, since))
        .collect();
    for r in runs {
        let step = crate::pipeline_view::step_session(r, r.cursor);
        let dup = v.iter().any(|(n, ..)| Some(*n) == step.map(Need::Session));
        if let Some((st, since)) = run_need(r).filter(|_| !dup) {
            v.push((Need::Run(&r.id), st, since));
        }
    }
    v.sort_by_key(|(_, st, since)| (*st, since.is_empty(), *since));
    v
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
        let busy = SessionInfo {
            subagents_active: 3,
            ..idle.clone()
        };
        let cases = [
            (Some(busy), false, Running),
            (Some(info(Status::Running, "")), false, Running),
            (Some(info(Status::Restarting, "")), false, Running),
            (Some(info(Status::Running, w)), false, Waiting),
            // a question stays a question with a PR open
            (Some(info(Status::Running, w)), true, Waiting),
            (Some(info(Status::Running, "")), true, Running),
            (Some(info(Status::Stopped, "")), false, Stopped),
            (Some(info(Status::Stopped, "")), true, Stopped),
            // the daemon keeps a user stop (SIGTERM) Stopped: not an error
            (
                Some(SessionInfo {
                    exit_code: 143,
                    ..info(Status::Stopped, "")
                }),
                false,
                Stopped,
            ),
            // interactive PTY SIGINT (-2 / 130) arrives as Stopped: not an error
            (
                Some(SessionInfo {
                    exit_code: -2,
                    ..info(Status::Stopped, "")
                }),
                false,
                Stopped,
            ),
            (
                Some(SessionInfo {
                    exit_code: 130,
                    ..info(Status::Stopped, "")
                }),
                false,
                Stopped,
            ),
            (
                Some(SessionInfo {
                    exit_code: -2,
                    ..info(Status::Stopped, "")
                }),
                true,
                Stopped,
            ),
            (
                Some(SessionInfo {
                    exit_code: 130,
                    ..info(Status::Stopped, "")
                }),
                true,
                Stopped,
            ),
            (Some(info(Status::Failed, "")), false, Error),
            (Some(info(Status::Failed, w)), true, Error),
            (None, false, Stopped),
            (None, true, Stopped),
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

    /// Session ids of a `needs_me` without runs.
    fn ids<'a>(
        s: &[(&'a str, SessionState, &'a str)],
        seen: &BTreeMap<String, String>,
    ) -> Vec<&'a str> {
        needs_me(s, &[], seen)
            .into_iter()
            .map(|(n, ..)| match n {
                Need::Session(id) | Need::Run(id) => id,
            })
            .collect()
    }

    /// A `seen_ready` entry of the same time must not hide a question.
    #[test]
    fn seen_ready_does_not_hide_a_question() {
        let w = "2026-10-27T10:00:00Z";
        let seen = BTreeMap::from([("a".to_string(), w.to_string())]);
        assert_eq!(ids(&[("a", Waiting, w)], &seen), ["a"]);
        assert!(ids(&[("a", Ready, w)], &seen).is_empty());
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
            ids(&s, &BTreeMap::new()),
            ["w-old", "w-new", "w-unknown", "err", "ready"]
        );
        // Stopped sessions from interactive PTY SIGINT (-2 / 130) never enter needs_me.
        let sigint_neg = SessionInfo {
            name: "ctrlc-neg".into(),
            status: Status::Stopped,
            exit_code: -2,
            ..Default::default()
        };
        let sigint_pos = SessionInfo {
            name: "ctrlc-pos".into(),
            status: Status::Stopped,
            exit_code: 130,
            ..Default::default()
        };
        let sigint_states = [
            ("ctrlc-neg", session_state(Some(&sigint_neg), false), "t1"),
            ("ctrlc-pos", session_state(Some(&sigint_pos), true), "t2"),
        ];
        assert!(ids(&sigint_states, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn seen_hides_ready_until_a_newer_one() {
        let mut seen = BTreeMap::new();
        seen.insert("r".to_string(), "t1".to_string());
        assert!(ids(&[("r", Ready, "t1")], &seen).is_empty());
        assert_eq!(ids(&[("r", Ready, "t2")], &seen), ["r"]);
        // seen never hides a waiting session
        assert_eq!(ids(&[("r", Waiting, "t1")], &seen), ["r"]);
    }

    fn fixture(name: &str) -> Run {
        let p = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../core/tests/fixtures/pipeline/"
        );
        let text = std::fs::read_to_string(format!("{p}{name}")).expect("fixture");
        serde_json::from_str(&text).expect("run fixture")
    }

    /// A gate waits, a paused run is an error, a running one needs nothing; a step session
    /// that is itself in the set keeps the item, the run adds none.
    #[test]
    fn needs_me_takes_runs() {
        let mut gate = fixture("run-step-gate.json");
        gate.id = "gate".into();
        let mut paused = fixture("run-paused.json");
        paused.id = "paused".into();
        let mut running = fixture("run-running.json");
        running.id = "running".into();
        let runs = [running, paused, gate];
        let seen = BTreeMap::new();
        let got: Vec<_> = needs_me(&[("s", Error, "t0")], &runs, &seen)
            .into_iter()
            .map(|(n, st, _)| (n, st))
            .collect();
        assert_eq!(
            got,
            [
                (Need::Run("gate"), Waiting),
                (Need::Session("s"), Error),
                (Need::Run("paused"), Error),
            ]
        );
        // the paused run's step session waits on a permission prompt: one item, the session
        let got = needs_me(&[("a-test", Waiting, "t1")], &runs, &seen);
        assert!(got.iter().all(|(n, ..)| *n != Need::Run("paused")));
        assert!(got.iter().any(|(n, ..)| *n == Need::Session("a-test")));
        assert_eq!(got.len(), 2, "the session and the gate");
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

    #[test]
    fn need_item_routes_all_five_acp_attention_events() {
        use protoagent_protocol::events::{CanonicalEvent, TurnErrorKind};
        let cases = [
            (
                CanonicalEvent::PermissionRequest {
                    request_id: "p1".into(),
                    tool_call_id: "t1".into(),
                    title: "Edit".into(),
                    kind: "edit".into(),
                    input: serde_json::Value::Null,
                    patch: None,
                    patch_blob: None,
                    options: vec![],
                },
                NeedReason::PermissionRequest,
                Waiting,
            ),
            (
                CanonicalEvent::ElicitationRequest {
                    request_id: "e1".into(),
                    message: "Name?".into(),
                    schema: serde_json::Value::Null,
                },
                NeedReason::ElicitationRequest,
                Waiting,
            ),
            (
                CanonicalEvent::AuthRequired {
                    message: "Login".into(),
                    auth_methods: vec![],
                    terminal_cmd: None,
                },
                NeedReason::AuthRequired,
                Waiting,
            ),
            (
                CanonicalEvent::TurnEnd {
                    stop_reason: "abort".into(),
                    error: Some("loop".into()),
                    error_kind: Some(TurnErrorKind::LoopAborted),
                    usage: None,
                },
                NeedReason::LoopAborted,
                Error,
            ),
            (
                CanonicalEvent::TurnEnd {
                    stop_reason: "budget".into(),
                    error: Some("max_usd".into()),
                    error_kind: Some(TurnErrorKind::BudgetExceeded),
                    usage: None,
                },
                NeedReason::BudgetExceeded,
                Error,
            ),
        ];
        for (ev, want_reason, want_state) in cases {
            assert_eq!(need_reason_for_event(&ev), Some((want_reason, want_state)));
        }
        assert_eq!(
            need_reason_for_event(&CanonicalEvent::Notice {
                severity: "info".into(),
                message: "ok".into(),
            }),
            None
        );

        let mut reasons = BTreeMap::new();
        reasons.insert("s1", NeedReason::LoopAborted);
        let items = needs_me_items(&[("s1", Error, "t0")], &[], &BTreeMap::new(), &reasons);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].reason, NeedReason::LoopAborted);
        assert_eq!(items[0].reason.label(), "loop aborted");
    }
}
