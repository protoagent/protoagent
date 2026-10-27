//! Desktop notifications: session finished/failed, or went quiet after output (the agent
//! is likely waiting for input). Transition logic is pure; sending is `notify-send`.

use protoagent_protocol::{SessionInfo, Status};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Silence after output that counts as "waiting for input".
pub const QUIET: Duration = Duration::from_secs(10);

/// What we last saw of a session.
#[derive(Debug, Clone)]
pub struct Seen {
    status: Status,
    out_bytes: u64,
    last_output: Instant,
    /// produced output since the last quiet notice (or since first seen)
    active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub session: String,
    pub what: String,
}

/// Diffs the session list against what was seen. Sessions seen for the first time (UI start,
/// daemon reconnect) only set the baseline, so existing state never notifies.
pub fn transitions(
    seen: &mut HashMap<String, Seen>,
    sessions: &[SessionInfo],
    now: Instant,
) -> Vec<Note> {
    let mut notes = Vec::new();
    seen.retain(|name, _| sessions.iter().any(|s| &s.name == name));
    for s in sessions {
        let Some(prev) = seen.get_mut(&s.name) else {
            seen.insert(
                s.name.clone(),
                Seen {
                    status: s.status,
                    out_bytes: s.out_bytes,
                    last_output: now,
                    active: false,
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
                // the daemon marks a nonzero exit Stopped only when the user stopped it
                Status::Stopped => {}
                Status::Failed => notes.push(note(format!("failed (exit {})", s.exit_code))),
                Status::Running | Status::Restarting => {}
            }
            prev.status = s.status;
        }
        if s.out_bytes != prev.out_bytes {
            prev.out_bytes = s.out_bytes;
            prev.last_output = now;
            prev.active = true;
        } else if prev.active
            && s.status == Status::Running
            && now.duration_since(prev.last_output) >= QUIET
        {
            prev.active = false;
            notes.push(note("waiting for input".into()));
        }
    }
    notes
}

/// Fire-and-forget; no notification daemon or no `notify-send` just means no popup.
pub fn send(summary: &str) {
    let child = std::process::Command::new("notify-send")
        .args(["--app-name=protoagent", summary])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    // reap off the UI thread so finished notify-send processes do not linger as zombies
    if let Ok(mut c) = child {
        std::thread::spawn(move || c.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, status: Status, exit_code: i32, out_bytes: u64) -> SessionInfo {
        SessionInfo {
            name: name.into(),
            status,
            exit_code,
            out_bytes,
            ..Default::default()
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
        let t = Instant::now();
        let list = [
            info("a", Status::Stopped, 1, 5),
            info("b", Status::Running, 0, 5),
        ];
        assert!(transitions(&mut seen, &list, t).is_empty());
        // existing quiet session: no output since first sight, never "waiting"
        assert!(transitions(&mut seen, &list, t + QUIET * 3).is_empty());
    }

    #[test]
    fn exits_notify_once() {
        let mut seen = HashMap::new();
        let t = Instant::now();
        transitions(
            &mut seen,
            &[
                info("ok", Status::Running, 0, 0),
                info("user", Status::Running, 0, 0),
                info("oom", Status::Running, 0, 0),
            ],
            t,
        );
        let done = [
            info("ok", Status::Stopped, 0, 0),
            info("user", Status::Stopped, 143, 0),
            info("oom", Status::Failed, 137, 0),
        ];
        assert_eq!(
            names(&transitions(&mut seen, &done, t)),
            ["ok: finished", "oom: failed (exit 137)"]
        );
        assert!(transitions(&mut seen, &done, t + QUIET).is_empty());
    }

    #[test]
    fn quiet_after_output_notifies_once_per_burst() {
        let mut seen = HashMap::new();
        let t = Instant::now();
        let s = |b| [info("a", Status::Running, 0, b)];
        transitions(&mut seen, &s(0), t);
        assert!(transitions(&mut seen, &s(100), t).is_empty());
        assert!(transitions(&mut seen, &s(100), t + QUIET / 2).is_empty());
        assert_eq!(
            names(&transitions(&mut seen, &s(100), t + QUIET)),
            ["a: waiting for input"]
        );
        assert!(transitions(&mut seen, &s(100), t + QUIET * 2).is_empty());
        // new output re-arms it
        let t2 = t + QUIET * 3;
        assert!(transitions(&mut seen, &s(200), t2).is_empty());
        assert_eq!(transitions(&mut seen, &s(200), t2 + QUIET).len(), 1);
    }

    #[test]
    fn exit_while_quiet_is_not_waiting() {
        let mut seen = HashMap::new();
        let t = Instant::now();
        transitions(&mut seen, &[info("a", Status::Running, 0, 0)], t);
        transitions(&mut seen, &[info("a", Status::Running, 0, 9)], t);
        let n = transitions(&mut seen, &[info("a", Status::Stopped, 0, 9)], t + QUIET);
        assert_eq!(names(&n), ["a: finished"]);
    }

    #[test]
    fn removed_session_is_forgotten() {
        let mut seen = HashMap::new();
        let t = Instant::now();
        transitions(&mut seen, &[info("a", Status::Running, 0, 0)], t);
        transitions(&mut seen, &[], t);
        // reappears (re-created): baseline again, no "finished" from stale state
        assert!(transitions(&mut seen, &[info("a", Status::Stopped, 0, 0)], t).is_empty());
    }
}
