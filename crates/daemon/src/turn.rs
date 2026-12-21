//! Whether a session's agent is busy, idle or waiting for the user. [`Turn`] is the only
//! owner of that state: signals (hooks, terminal bells, user input, runs) go in as
//! [`Event`]s, and `SessionInfo`'s `idle` / `waiting_*` fields are a projection of it
//! ([`Turn::project`]), filled when a snapshot is taken. Each asker's wait is kept apart, so
//! one signal ends only the waits it can end. A new signal is an [`Event`] variant and its
//! arm in [`Turn::apply`]; a new agent CLI is an adapter that makes events (`hooks.rs`).

use protoagent_protocol::SessionInfo;
use std::collections::BTreeMap;

/// Who asks the user for something.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Asker {
    /// the main agent, or the terminal while its turn runs: it blocks the turn, so the turn's
    /// end means it was answered or denied
    Main,
    /// a subagent by its `agent_id`; "" is one the hook does not name (a teammate, a
    /// background agent). It outlives the main agent's turn.
    Agent(String),
}

/// A signal about the agent's turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// a run started; `idle`: the agent reports its turns, so it waits for the first prompt
    Start { idle: bool },
    /// the run ended: nothing waits any more; `idle` keeps its last value
    Exit,
    /// someone asks the user; "" keeps the message already shown
    Prompt(Asker, String),
    /// a bell or an OSC notification on screen; between turns it only says the turn ended
    Bell(String),
    /// the asker's request was denied without the user (`PermissionDenied`)
    Denied(Asker),
    /// a subagent finished (`SubagentStop`): its prompt is gone
    AgentDone(String),
    /// the main agent's turn ended on this reply (`Stop`)
    TurnEnd(String),
    /// the user submitted a prompt (`UserPromptSubmit`)
    Submit,
    /// the user typed or clicked into the terminal (focus and passive mouse reports excluded)
    Input,
}

/// The state, by asker; timestamps are RFC 3339 as `SessionInfo` carries them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Turn {
    idle: bool,
    idle_since: String,
    waits: BTreeMap<Asker, String>,
    /// the question the last turn ended on
    question: Option<String>,
    waiting_since: String,
    /// incremented on every `TurnEnd`, reset on `Start`
    turn_seq: u64,
}

/// What clients see: the projected fields, compared without allocating `SessionInfo::default()`.
type View = (bool, String, String, String);

impl Turn {
    pub fn idle(&self) -> bool {
        self.idle
    }

    pub fn waiting(&self) -> bool {
        !self.waits.is_empty() || self.question.is_some()
    }

    pub fn turn_seq(&self) -> u64 {
        self.turn_seq
    }

    /// What the user is asked: a prompt on screen first (the main agent's, then subagents'),
    /// then the closing question.
    pub fn message(&self) -> &str {
        self.waits
            .values()
            .chain(&self.question)
            .find(|m| !m.is_empty())
            .map_or("", |m| m.as_str())
    }

    /// Fills `info`'s turn fields from this state.
    pub fn project(&self, info: &mut SessionInfo) {
        info.idle = self.idle;
        info.idle_since.clone_from(&self.idle_since);
        info.waiting_since.clone_from(&self.waiting_since);
        info.waiting_msg = self.message().to_string();
    }

    fn view(&self) -> View {
        (
            self.idle,
            self.idle_since.clone(),
            self.waiting_since.clone(),
            self.message().to_string(),
        )
    }

    fn view_eq(&self, before: &View) -> bool {
        self.idle == before.0
            && self.idle_since == before.1
            && self.waiting_since == before.2
            && self.message() == before.3
    }

    /// Applies one signal at time `now`. True if that changed anything clients see.
    pub fn apply(&mut self, ev: &Event, now: &str) -> bool {
        let before = self.view();
        match ev {
            Event::Start { idle } => {
                *self = Self::default();
                self.idle = *idle;
            }
            // `idle` stays: the UI notifies on an idle edge, and a restart is not a turn's end
            Event::Exit => {
                *self = Self {
                    idle: self.idle,
                    ..Self::default()
                }
            }
            Event::Bell(_) if self.idle => {}
            Event::Prompt(asker, msg) => self.ask(asker.clone(), msg),
            Event::Bell(msg) => self.ask(Asker::Main, msg),
            Event::Denied(asker) => {
                self.waits.remove(asker);
            }
            Event::AgentDone(id) => {
                self.waits.remove(&Asker::Agent(id.clone()));
            }
            Event::TurnEnd(reply) => {
                self.idle = true;
                self.idle_since = now.to_string();
                self.waits.remove(&Asker::Main);
                self.question = closing_question(reply).map(one_line);
                self.turn_seq = self.turn_seq.saturating_add(1);
            }
            // shortcut: a submit or a keystroke cannot say which prompt it answers, so it ends
            // them all; narrow it when a hook reports the answered prompt
            Event::Submit => {
                self.idle = false;
                self.waits.clear();
                self.question = None;
            }
            Event::Input => {
                self.waits.clear();
                self.question = None;
            }
        }
        if !self.waiting() {
            self.waiting_since.clear();
        } else if self.waiting_since.is_empty() {
            self.waiting_since = now.to_string();
        }
        !self.view_eq(&before)
    }

    fn ask(&mut self, asker: Asker, msg: &str) {
        let slot = self.waits.entry(asker).or_default();
        if !msg.is_empty() {
            *slot = one_line(msg);
        }
    }
}

/// One line, bounded: the message rides in every session list.
fn one_line(s: &str) -> String {
    s.lines().next().unwrap_or("").chars().take(200).collect()
}

/// The question a turn ended on, if any: the reply's last line, ignoring closing markup.
/// shortcut: a text heuristic, Claude's `Stop` hook has no "asked the user" field; use one if
/// it appears.
pub fn closing_question(reply: &str) -> Option<&str> {
    let line = reply.lines().rfind(|l| !l.trim().is_empty())?.trim();
    line.trim_end_matches(['*', '_', '`', '"', ')'])
        .ends_with(['?', '？'])
        .then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Event::*;

    const PERM: &str = "Claude needs your permission";

    fn run(evs: &[Event]) -> Turn {
        let mut t = Turn::default();
        t.apply(&Start { idle: false }, "t0");
        for (i, e) in evs.iter().enumerate() {
            t.apply(e, &format!("t{}", i + 1));
        }
        t
    }
    fn main(m: &str) -> Event {
        Prompt(Asker::Main, m.into())
    }
    fn agent(id: &str) -> Event {
        Prompt(Asker::Agent(id.into()), PERM.into())
    }

    #[test]
    fn the_main_agents_prompt_ends_with_its_turn() {
        let t = run(&[main(PERM), TurnEnd("Merged.".into())]);
        assert!(!t.waiting());
        assert_eq!(t.view(), (true, "t2".into(), "".into(), "".into()));
    }

    #[test]
    fn a_subagents_prompt_outlives_the_main_turn_until_it_is_answered() {
        let mut t = run(&[agent("a1"), TurnEnd("Queue is full.".into())]);
        assert_eq!(t.view(), (true, "t2".into(), "t1".into(), PERM.into()));
        assert!(t.apply(&Input, "t3"));
        assert!(!t.waiting() && t.idle, "an answer keeps the turn idle");
    }

    #[test]
    fn a_finished_or_denied_agent_takes_only_its_own_wait() {
        let mut t = run(&[agent("a1"), agent("a2"), agent("")]);
        t.apply(&AgentDone("a1".into()), "t4");
        t.apply(&Denied(Asker::Agent("a2".into())), "t5");
        assert!(t.waiting(), "the unnamed agent still asks");
        assert_eq!(t.waiting_since, "t1", "the wait did not restart");
        t.apply(&Input, "t6");
        assert!(!t.waiting());
    }

    #[test]
    fn a_closing_question_lasts_until_the_next_plain_turn_end() {
        let mut t = run(&[TurnEnd("Merge it now?".into())]);
        assert_eq!(t.message(), "Merge it now?");
        t.apply(&TurnEnd("Done.".into()), "t2");
        assert!(!t.waiting());
    }

    #[test]
    fn a_bell_counts_only_while_the_turn_runs() {
        let mut t = run(&[TurnEnd("Done.".into())]);
        assert!(!t.apply(&Bell(String::new()), "t2"));
        t.apply(&Submit, "t3");
        t.apply(&Bell(String::new()), "t4");
        assert!(t.waiting() && !t.idle);
    }

    #[test]
    fn the_main_prompt_is_shown_first_and_an_empty_message_keeps_it() {
        let t = run(&[agent("a1"), main("Allow Bash?"), Bell(String::new())]);
        assert_eq!(t.message(), "Allow Bash?");
    }

    #[test]
    fn a_run_starts_and_ends_clean() {
        let mut t = run(&[agent("a1"), TurnEnd("Ok?".into())]);
        t.apply(&Exit, "t3");
        assert_eq!(t.view(), (true, "".into(), "".into(), "".into()));
        t.apply(&Start { idle: true }, "t4");
        assert!(t.idle && !t.waiting());
    }
}
