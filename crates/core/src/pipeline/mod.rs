//! Pipelines: project-defined chains of agent, command and human-gate steps
//! (`.protoagent/pipelines/*.toml`), run by the daemon. Plan: `docs/components/pipeline.md`.
//!
//! This module is the shared contract (§5 of the plan): the spec ([`spec`]), the on-disk run
//! state ([`run`]), the engine's [`Event`]s and [`Action`]s, and the pure transition [`next`].

pub mod metrics;
mod next;
pub mod preflight;
pub mod run;
pub mod spec;
pub mod tree;
pub mod trust;
pub mod verdict;

pub use next::{
    group_range, headless, next, render_prompt, run_dir, HEADLESS_CONTRACT, STEP_CONTRACT,
};
pub use run::{
    step_result, step_results, HistoryItem, Run, RunState, StepResult, StepRun, StepState,
};
pub use spec::{
    duration_opt, list, parse, resolve_roles, JoinPolicy, Pipeline, SpecError, Step, StepKind,
};

use protoagent_protocol::NewAssignment;

/// An input of the state machine. The engine thread feeds these to [`next`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// `protoagent handoff` from the session of `assignment`
    Handoff {
        assignment: String,
    },
    /// structured verdict reported before `Handoff`
    Verdict {
        assignment: String,
        verdict: verdict::Verdict,
    },
    /// `protoagent handoff --blocked`, or an action of this step that failed
    Blocked {
        assignment: String,
        reason: String,
    },
    /// session state the engine read from the registry
    Session {
        assignment: String,
        alive: bool,
        idle: bool,
        waiting: bool,
        exit_code: Option<i32>,
    },
    /// the human approved the current gate
    Approve,
    /// the human rejected the current gate
    Reject {
        reason: String,
    },
    Retry,
    Skip,
    Pause,
    Resume,
    Abort,
    /// the current time, RFC 3339; timeouts are decided against it
    Now(String),
    /// latest worktree content fingerprint captured by the engine
    Tree(String),
    /// the daemon restarted; re-issue what a crash may have lost
    Recover,
}

/// A side effect [`next`] asks the engine to perform. Results come back as new events.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    CreateWorktree,
    /// the engine fills `run`, `worktree` and `branch`
    CreateStep {
        step: usize,
        spec: NewAssignment,
    },
    OpenStep {
        step: usize,
        assignment: String,
    },
    /// only when the session is idle and not waiting
    Input {
        assignment: String,
        text: String,
    },
    Stop {
        assignment: String,
    },
    /// `<run_dir>/feedback-<step>-<attempt>.md`: what failed in step `from` + its log tail
    WriteFeedback {
        step: usize,
        attempt: u32,
        from: String,
        reason: String,
    },
    /// a line for the daemon log; needs-me reads gates and pauses from the run itself
    Notify(String),
}
