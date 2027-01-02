//! Desktop notifications: session finished/failed, finished a turn, or started waiting for
//! the user (the daemon's `waiting_since`). Transition logic is pure; sending is `protoagent_sys::notify`.

use protoagent_protocol::{SessionInfo, Status};
use std::collections::HashMap;

/// What we last saw of a session.
#[derive(Debug, Clone)]
pub struct Seen {
    status: Status,
    waiting: bool,
    idle: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub session: String,
    pub what: String,
}

/// Formats a `Status::Failed` notification detail using a POSIX-universal signal name when known.
fn format_failed_note(exit_code: i32) -> String {
    if let Some(sig) = protoagent_protocol::exit_signal_name(exit_code) {
        format!("failed ({sig})")
    } else if exit_code < protoagent_protocol::EXIT_UNKNOWN {
        format!("failed (signal {})", exit_code.unsigned_abs())
    } else {
        format!("failed (exit {exit_code})")
    }
}

/// Diffs the session list against what was seen. Sessions seen for the first time (UI start,
/// daemon reconnect) only set the baseline, so existing state never notifies.
pub fn transitions(seen: &mut HashMap<String, Seen>, sessions: &[SessionInfo]) -> Vec<Note> {
    let mut notes = Vec::new();
    seen.retain(|name, _| sessions.iter().any(|s| &s.name == name));
    for s in sessions {
        let waiting = !s.waiting_since.is_empty();
        let Some(prev) = seen.get_mut(&s.name) else {
            seen.insert(
                s.name.clone(),
                Seen {
                    status: s.status,
                    waiting,
                    idle: s.idle,
                },
            );
            continue;
        };
        let note = |what: String| Note {
            session: s.name.clone(),
            what,
        };
        if prev.status != s.status {
            match s.status {
                Status::Stopped if s.exit_code == 0 => notes.push(note("finished".into())),
                // the daemon marks a nonzero exit Stopped on user stop or interactive PTY SIGINT
                Status::Stopped => {}
                Status::Failed => notes.push(note(format_failed_note(s.exit_code))),
                Status::Running | Status::Restarting => {}
            }
            prev.status = s.status;
        }
        if waiting && !prev.waiting {
            notes.push(note(match s.waiting_msg.as_str() {
                "" => "waiting for input".into(),
                msg => format!("waiting: {msg}"),
            }));
        }
        if s.idle && !prev.idle && !waiting {
            notes.push(note("finished its turn".into()));
        }
        prev.waiting = waiting;
        prev.idle = s.idle;
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, status: Status, exit_code: i32) -> SessionInfo {
        SessionInfo {
            name: name.into(),
            status,
            exit_code,
            ..Default::default()
        }
    }

    fn waiting(name: &str, since: &str, msg: &str) -> SessionInfo {
        SessionInfo {
            waiting_since: since.into(),
            waiting_msg: msg.into(),
            ..info(name, Status::Running, 0)
        }
    }

    fn names(n: &[Note]) -> Vec<String> {
        n.iter()
            .map(|n| format!("{}: {}", n.session, n.what))
            .collect()
    }

    #[test]
    fn first_sight_is_silent() {
        let mut seen = HashMap::new();
        let list = [
            info("a", Status::Stopped, 1),
            waiting("b", "2026-10-27T10:00:00+00:00", ""),
        ];
        assert!(transitions(&mut seen, &list).is_empty());
        assert!(transitions(&mut seen, &list).is_empty());
    }

    #[test]
    fn exits_notify_once() {
        let mut seen = HashMap::new();
        transitions(
            &mut seen,
            &[
                info("ok", Status::Running, 0),
                info("user", Status::Running, 0),
                info("oom", Status::Running, 0),
            ],
        );
        let done = [
            info("ok", Status::Stopped, 0),
            info("user", Status::Stopped, 143),
            info("oom", Status::Failed, 137),
        ];
        assert_eq!(
            names(&transitions(&mut seen, &done)),
            ["ok: finished", "oom: failed (SIGKILL)"]
        );
        assert!(transitions(&mut seen, &done).is_empty());
    }

    #[test]
    fn signal_failures_format_names_and_sigint_stopped_is_silent() {
        let mut seen = HashMap::new();
        transitions(
            &mut seen,
            &[
                info("kill", Status::Running, 0),
                info("unk", Status::Running, 0),
                info("sentinel", Status::Running, 0),
                info("code", Status::Running, 0),
                info("ctrlc-neg", Status::Running, 0),
                info("ctrlc-pos", Status::Running, 0),
            ],
        );
        let done = [
            info("kill", Status::Failed, -9),
            info("unk", Status::Failed, -42),
            info("sentinel", Status::Failed, -1),
            info("code", Status::Failed, 1),
            info("ctrlc-neg", Status::Stopped, -2),
            info("ctrlc-pos", Status::Stopped, 130),
        ];
        assert_eq!(
            names(&transitions(&mut seen, &done)),
            [
                "kill: failed (SIGKILL)",
                "unk: failed (signal 42)",
                "sentinel: failed (exit -1)",
                "code: failed (exit 1)",
            ]
        );
    }

    #[test]
    fn a_finished_turn_is_not_a_question() {
        let mut seen = HashMap::new();
        let busy = info("a", Status::Running, 0);
        transitions(&mut seen, std::slice::from_ref(&busy));
        let idle = SessionInfo { idle: true, ..busy };
        let notes = transitions(&mut seen, std::slice::from_ref(&idle));
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].what, "finished its turn");
    }

    #[test]
    fn waiting_notifies_on_the_transition_only() {
        let mut seen = HashMap::new();
        transitions(&mut seen, &[info("a", Status::Running, 0)]);
        let w = [waiting("a", "2026-10-27T10:00:00+00:00", "needs approval")];
        assert_eq!(
            names(&transitions(&mut seen, &w)),
            ["a: waiting: needs approval"]
        );
        // still waiting, the message changed: no second popup
        let w2 = [waiting("a", "2026-10-27T10:00:00+00:00", "other")];
        assert!(transitions(&mut seen, &w2).is_empty());
        // answered, then waits again
        transitions(&mut seen, &[info("a", Status::Running, 0)]);
        let w3 = [waiting("a", "2026-10-27T10:05:00+00:00", "")];
        assert_eq!(
            names(&transitions(&mut seen, &w3)),
            ["a: waiting for input"]
        );
    }

    #[test]
    fn removed_session_is_forgotten() {
        let mut seen = HashMap::new();
        transitions(&mut seen, &[info("a", Status::Running, 0)]);
        transitions(&mut seen, &[]);
        // reappears (re-created): baseline again, no "finished" from stale state
        assert!(transitions(&mut seen, &[info("a", Status::Stopped, 0)]).is_empty());
    }
}
