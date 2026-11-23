//! Whether a session's agent is busy, idle or waiting for the user: one state machine fed by
//! every signal (hooks, terminal bells, user input). Each source of a wait is kept apart, so
//! one signal ends only the waits it can end. A new signal is a [`Event`] variant and its arm
//! in [`Turn::apply`].

/// Who asks the user for something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// the main agent's own prompt (`Notification` hook): it blocks its turn, so the turn's
    /// end means it was answered or denied
    Main,
    /// someone else's prompt: a subagent (`agent_id`), a teammate (`worker_permission_prompt`),
    /// a background agent (`agent_needs_input`); it outlives the main agent's turn
    Worker,
    /// a bell or an OSC notification on screen; between turns it only says the turn ended
    Terminal,
}

/// A signal about the agent's turn.
#[derive(Debug, Clone, Copy)]
pub enum Event<'a> {
    /// someone asks the user; "" keeps the message already shown
    Prompt(Source, &'a str),
    /// the main agent's turn ended on this reply (`Stop` hook)
    TurnEnd(&'a str),
    /// the user submitted a prompt (`UserPromptSubmit` hook)
    Submit,
    /// the user typed or clicked into the terminal (focus and passive mouse reports excluded)
    Input,
}

/// The waits still open, by source.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Turn {
    pub idle: bool,
    main: Option<String>,
    worker: Option<String>,
    /// the question the last turn ended on
    question: Option<String>,
}

impl Turn {
    /// A fresh run: idle when the agent reports its turns, nothing asked.
    pub fn new(idle: bool) -> Self {
        Self {
            idle,
            ..Self::default()
        }
    }

    pub fn waiting(&self) -> bool {
        self.main.is_some() || self.worker.is_some() || self.question.is_some()
    }

    /// What the user is asked: a prompt on screen first, then the closing question.
    pub fn message(&self) -> &str {
        [&self.main, &self.worker, &self.question]
            .into_iter()
            .flatten()
            .find(|m| !m.is_empty())
            .map_or("", |m| m.as_str())
    }

    /// Applies one signal. Returns false when the signal was ignored.
    pub fn apply(&mut self, ev: Event) -> bool {
        match ev {
            Event::Prompt(Source::Terminal, _) if self.idle => return false,
            Event::Prompt(source, msg) => {
                let slot = match source {
                    Source::Main | Source::Terminal => &mut self.main,
                    Source::Worker => &mut self.worker,
                };
                if slot.is_none() || !msg.is_empty() {
                    *slot = Some(one_line(msg));
                }
            }
            Event::TurnEnd(reply) => {
                self.idle = true;
                self.main = None;
                self.question = closing_question(reply).map(one_line);
            }
            Event::Submit => {
                // shortcut: a submit or a keystroke cannot say which prompt it answers, so it
                // ends them all; split when a hook reports the answered prompt
                *self = Self::new(false);
            }
            Event::Input => {
                let idle = self.idle;
                *self = Self::new(idle);
            }
        }
        true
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

    fn run(evs: &[Event]) -> Turn {
        let mut t = Turn::new(false);
        for &e in evs {
            t.apply(e);
        }
        t
    }

    const PERM: &str = "Claude needs your permission";

    #[test]
    fn the_main_agents_prompt_ends_with_its_turn() {
        let t = run(&[Event::Prompt(Source::Main, PERM), Event::TurnEnd("Merged.")]);
        assert!(!t.waiting() && t.idle);
    }

    #[test]
    fn a_subagents_prompt_outlives_the_main_turn() {
        let t = run(&[
            Event::Prompt(Source::Worker, PERM),
            Event::TurnEnd("Queue is full."),
        ]);
        assert!(t.waiting());
        assert_eq!(t.message(), PERM);
        let mut t = t;
        t.apply(Event::Input);
        assert!(!t.waiting() && t.idle, "an answer keeps the turn idle");
    }

    #[test]
    fn a_closing_question_lasts_until_the_next_plain_turn_end() {
        let mut t = run(&[Event::TurnEnd("Merge it now?")]);
        assert_eq!(t.message(), "Merge it now?");
        t.apply(Event::TurnEnd("Done."));
        assert!(!t.waiting());
    }

    #[test]
    fn a_bell_between_turns_is_not_a_prompt() {
        let mut t = run(&[Event::TurnEnd("Done.")]);
        assert!(!t.apply(Event::Prompt(Source::Terminal, "")));
        assert!(!t.waiting());
        t.apply(Event::Submit);
        t.apply(Event::Prompt(Source::Terminal, ""));
        assert!(t.waiting() && !t.idle);
    }

    #[test]
    fn an_empty_message_keeps_the_shown_one() {
        let t = run(&[
            Event::Prompt(Source::Main, PERM),
            Event::Prompt(Source::Terminal, ""),
        ]);
        assert_eq!(t.message(), PERM);
    }

    #[test]
    fn a_submit_ends_every_wait() {
        let t = run(&[
            Event::Prompt(Source::Worker, PERM),
            Event::TurnEnd("Ok?"),
            Event::Submit,
        ]);
        assert!(!t.waiting() && !t.idle);
    }
}
