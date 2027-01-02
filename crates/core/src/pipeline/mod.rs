//! Pipelines: project-defined chains of agent, command and human-gate steps
//! (`.protoagent/pipelines/*.toml`), run by the daemon. Plan: `docs/components/pipeline.md`.
//!
//! This module is the shared contract (§5 of the plan): the spec ([`spec`]), the on-disk run
//! state ([`run`]), the engine's [`Event`]s and [`Action`]s, and the pure transition [`next`].

pub mod cache;
pub mod cron;
pub mod metrics;
mod next;
pub mod preflight;
pub mod run;
pub mod spec;
pub mod tree;
pub mod triggers;
pub mod trust;
pub mod unverified;
pub mod verdict;
pub mod waves;

pub use crate::acp::{EffortTier, ModelIntent};
pub use next::{
    group_range, hand_over, headless, next, render_prompt, run_dir, HEADLESS_CONTRACT,
    STEP_CONTRACT,
};
pub use run::{
    read_spend, step_result, step_results, validate_link, HistoryItem, Reading, Run, RunState,
    StepResult, StepRun, StepSpend, StepState, MAX_LINKS, MAX_LINK_KEY_BYTES, MAX_LINK_VALUE_BYTES,
};
pub use spec::{
    duration_opt, list, list_with_profiles, load_node_config, mtimes, parse, parse_with_profiles,
    resolve_roles, resolve_step_intent, JoinPolicy, NodePipelineConfig, Pipeline, SpecError, Step,
    StepKind, ALLOWED_MCP_TRANSPORTS,
};

use protoagent_protocol::NewAssignment;

/// An input of the state machine. The engine thread feeds these to [`next`].
#[derive(Debug, Clone, PartialEq)]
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
    /// `protoagent handoff --blocked`, or an action of this step that failed. An empty
    /// `assignment`: what every step not created yet needs has failed (the worktree)
    Blocked {
        assignment: String,
        reason: String,
    },
    /// an action of step `step` failed before its session was opened
    ActionFailed {
        step: usize,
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
    /// run again from step `step`, keeping the steps before it; the only event a run that is over
    /// accepts. Both run limits start anew.
    Replay {
        step: usize,
        /// what the step has to fix; empty: do it again
        feedback: String,
        /// RFC 3339: a run that is over saw no `Now`
        now: String,
    },
    /// a reading of the session's cost and tokens; checked against `max_usd`
    Spend {
        assignment: String,
        reading: Reading,
    },
    /// the current time, RFC 3339; timeouts are decided against it
    Now(String),
    /// latest worktree content fingerprint captured by the engine
    Tree(String),
    /// attach or update a metadata link (`pr`, `merge_commit`, ...) on the run
    Link {
        key: String,
        value: String,
    },
    /// a `cacheable` step about to start already passed in run `from_run` on the same inputs
    CacheHit {
        step: usize,
        from_run: String,
        verdict: Option<verdict::Verdict>,
        /// what that pass could not verify
        unverified: Vec<String>,
    },
    /// what the step of `assignment`, about to close, could not verify
    Unverified {
        assignment: String,
        items: Vec<String>,
    },
    /// typed turn error reported by a driver-backed headless session
    TurnError {
        assignment: String,
        kind: protoagent_protocol::events::TurnErrorKind,
        message: String,
        can_compact: bool,
        session_alive: bool,
    },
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
    /// `<run_dir>/feedback-<step>-<attempt>.md`: what failed in step `from` + its log tail;
    /// `from` is empty for feedback the user gave with a replay
    WriteFeedback {
        step: usize,
        attempt: u32,
        from: String,
        reason: String,
    },
    /// a line for the daemon log; needs-me reads gates and pauses from the run itself
    Notify(String),
    /// request context compaction on a running headless session
    Compact {
        assignment: String,
    },
    /// switch model on a running headless session (fallback on `ProviderOverloaded`)
    SetModel {
        assignment: String,
        model: String,
    },
    /// build a bounded cross-agent `PortableHandoff` file (strips `ThoughtDelta`)
    WritePortableHandoff {
        step: usize,
        from_assignment: String,
        from_step_id: String,
        dest: String,
        max_bytes: usize,
    },
}
