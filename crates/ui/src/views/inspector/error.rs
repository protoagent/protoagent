//! The failed session's error block and the output tail it shows.

use super::*;

/// Lines of the error block's output tail.
const TAIL: u16 = 8;

/// Reads of one errored run that may come back empty before the tail stops being polled.
pub(crate) const TAIL_TRIES: u8 = 3;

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
pub(in crate::views) fn error_block<'a>(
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

/// One errored run of a session: its id and start time.
pub(super) fn tail_key(p: &ProjectState, a: &Assignment) -> String {
    let started = p.info_of(&a.id).map_or("", |i| i.started_at.as_str());
    format!("{}@{started}", a.id)
}

/// The held tail is another run's, or empty after fewer than `TAIL_TRIES` reads: the first
/// read can race the failure, while a daemon that always answers empty must not be asked forever.
pub(crate) fn tail_stale(held: &(String, Vec<(String, bool)>), key: &str, tries: u8) -> bool {
    held.0 != key || (held.1.is_empty() && tries < TAIL_TRIES)
}

/// The read count after one more read of `key`: a new run starts counting again.
fn next_tries(held: &str, key: &str, tries: u8) -> u8 {
    if held != key {
        1
    } else {
        tries + 1
    }
}

/// Screen rows → the error block's lines (text, bold), blank rows around them dropped.
pub(crate) fn tail_lines(rows: Vec<protoagent_protocol::ScreenLine>) -> Vec<(String, bool)> {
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
        if !tail_stale(&self.insp_tail, &key, self.insp_tail_tries) {
            return Task::none();
        }
        let (name, d) = (a.id.clone(), crate::Daemon::for_node(&p.key().node));
        self.insp_tail_tries = next_tries(&self.insp_tail.0, &key, self.insp_tail_tries);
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

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_protocol::Segment;

    #[test]
    fn an_empty_tail_is_retried_a_few_times_only() {
        let empty = ("s@1".to_string(), Vec::new());
        assert!(tail_stale(&empty, "s@2", TAIL_TRIES), "another run");
        assert!(
            tail_stale(&empty, "s@1", TAIL_TRIES - 1),
            "the first read may race"
        );
        assert!(
            !tail_stale(&empty, "s@1", TAIL_TRIES),
            "a daemon that answers empty"
        );
        let got = ("s@1".to_string(), vec![("boom".to_string(), false)]);
        assert!(!tail_stale(&got, "s@1", 1));
    }

    #[test]
    fn a_new_run_resets_the_read_count() {
        assert_eq!(next_tries("s@1", "s@1", TAIL_TRIES), TAIL_TRIES + 1);
        assert_eq!(next_tries("s@1", "s@2", TAIL_TRIES), 1);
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
    fn fork_needs_a_forking_profile_and_a_conversation() {
        let profiles = [ProfileInfo {
            name: "claude".into(),
            mem_max: None,
            detects: true,
            forks: true,
            pickable: true,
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
        assert!(tail_stale(&("a".into(), line.clone()), "b", 1));
        assert!(tail_stale(&("a".into(), Vec::new()), "a", 1));
        assert!(!tail_stale(&("a".into(), line), "a", 1));
    }
}
