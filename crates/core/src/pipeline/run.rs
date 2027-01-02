//! A pipeline run: `<project>/.protoagent/runs/<run_id>/run.json`. Only the daemon's engine
//! thread writes it.

use super::spec::Pipeline;
use crate::pricing::PricingCatalog;
use crate::roles::Role;
use protoagent_protocol::events::TokenUsage;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// State of one run (`run.json`, `"v": 1`).
///
/// ```
/// use protoagent_core::pipeline::{Run, RunState, StepState};
///
/// let json = r#"{
///   "v": 1, "id": "r1",
///   "pipeline": {"name": "check", "step": [{"id": "test", "run": "cargo test"}]},
///   "roles": [], "workdir": "/p", "state": "running", "cursor": 0,
///   "steps": [{"attempt": 0, "state": "pending"}],
///   "history": [], "created_at": "2026-11-05T10:00:00Z"
/// }"#;
/// let run: Run = serde_json::from_str(json).unwrap();
/// assert_eq!(run.state, RunState::Running);
/// assert_eq!(run.steps[0].state, StepState::Pending);
/// assert_eq!(run.pipeline.max_minutes, 240);
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// format version, 1
    pub v: u32,
    pub id: String,
    /// snapshot: editing the TOML does not touch a live run
    pub pipeline: Pipeline,
    /// role ids resolved at start, so a later roles.json edit does not either
    pub roles: Vec<Role>,
    pub workdir: String,
    /// empty: the run works in `workdir`
    #[serde(default)]
    pub worktree: String,
    #[serde(default)]
    pub branch: String,
    /// git commit SHA the run started from (HEAD at run start / worktree creation); empty if not a git repo
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base: String,
    /// latest worktree content fingerprint fed via `Event::Tree`; empty when unavailable
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tree: String,
    pub state: RunState,
    /// index into `pipeline.steps`
    pub cursor: usize,
    /// same length as `pipeline.steps`
    pub steps: Vec<StepRun>,
    /// capped at 500, oldest dropped
    pub history: Vec<HistoryItem>,
    /// RFC 3339
    pub created_at: String,
    /// the last `Event::Now` seen, RFC 3339; `next` stamps states and history with it
    /// (empty: `created_at`). `next` reads no clock, so this is its only notion of time.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub now: String,
    /// seconds the run spent held (paused, or at a gate) so far; they extend `max_minutes`
    #[serde(default)]
    pub held_secs: i64,
    /// RFC 3339 start of the current hold; empty while not held
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub held_since: String,
    /// the client that started the run allowed `headless` steps (an experimental setting);
    /// without it they run in their terminal
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub headless: bool,
    /// cost of the run before its last replay; `max_usd` limits what was spent since
    #[serde(default, skip_serializing_if = "is_zero_usd")]
    pub replay_base_usd: f64,
    /// sessions from before the last replay that were neither started nor sent a message since:
    /// what they still report was spent before it and goes to `replay_base_usd`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replay_stale: Vec<String>,
    /// ticket URL or identifier passed at run start (`--ticket`)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ticket: String,
    /// structured links attached to the run via `protoagent run link <key> <value>` (e.g. `pr`, `merge_commit`)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<String, String>,
}

/// Maximum number of distinct keys stored in [`Run::links`].
pub const MAX_LINKS: usize = 32;
/// Maximum byte length of a key in [`Run::links`].
pub const MAX_LINK_KEY_BYTES: usize = 32;
/// Maximum byte length of a value in [`Run::links`].
pub const MAX_LINK_VALUE_BYTES: usize = 1024;

/// Validates a `key` / `value` pair for [`Run::links`].
pub fn validate_link(key: &str, value: &str) -> Result<(), &'static str> {
    if key.is_empty() || key.len() > MAX_LINK_KEY_BYTES {
        return Err("link key must be 1..=32 ASCII bytes");
    }
    if !key
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err("link key must match [a-z0-9_-]+");
    }
    if value.trim().is_empty() || value.len() > MAX_LINK_VALUE_BYTES {
        return Err("link value must be non-empty and at most 1024 bytes");
    }
    Ok(())
}

fn is_zero_usd(v: &f64) -> bool {
    *v == 0.0
}

impl Run {
    /// Cost of step `index` in USD, falling back to `catalog` estimation when the agent did not
    /// report a positive cost.
    pub fn step_usd_with(&self, index: usize, catalog: &PricingCatalog) -> f64 {
        let Some(st) = self.steps.get(index) else {
            return 0.0;
        };
        let model = self
            .pipeline
            .steps
            .get(index)
            .and_then(|s| s.model.as_deref());
        st.spend.effective_usd(model, catalog)
    }

    /// Cost of step `index` in USD using the default pricing catalog.
    pub fn step_usd(&self, index: usize) -> f64 {
        self.step_usd_with(index, &PricingCatalog::default())
    }

    /// Cost of all steps so far, every pass and replay included.
    pub fn total_usd(&self) -> f64 {
        let catalog = PricingCatalog::default();
        self.pipeline
            .steps
            .iter()
            .zip(&self.steps)
            .map(|(spec, st)| st.spend.effective_usd(spec.model.as_deref(), &catalog))
            .sum()
    }

    /// The step whose session is, or was before a return or a replay, `assignment`.
    pub(crate) fn step_of(&self, assignment: &str) -> Option<usize> {
        self.steps.iter().position(|s| {
            s.state.assignment() == Some(assignment)
                || s.prev_assignment.as_deref() == Some(assignment)
        })
    }

    /// Adds a reading of `assignment`'s meter to its step; true if it changed anything.
    pub fn record_spend(&mut self, assignment: &str, reading: &Reading) -> bool {
        let Some(i) = self.step_of(assignment) else {
            return false;
        };
        let before = self.steps[i].spend;
        self.steps[i].spend.observe(reading);
        let now = self.steps[i].spend;
        if self.replay_stale.iter().any(|a| a == assignment) {
            let model = self.pipeline.steps.get(i).and_then(|s| s.model.as_deref());
            let catalog = PricingCatalog::default();
            self.replay_base_usd +=
                now.effective_usd(model, &catalog) - before.effective_usd(model, &catalog);
        }
        now != before
    }

    /// What each round of step `step` spent, oldest first; a round goes from `started` until the
    /// step closes. Late readings of a round are in by the time the next one starts, except for
    /// an interactive Claude session, which reports its cost only when it exits. One entry with
    /// the total for a run recorded before rounds were kept.
    pub fn rounds(&self, step: usize) -> Vec<StepSpend> {
        let (Some(spec), Some(st)) = (self.pipeline.steps.get(step), self.steps.get(step)) else {
            return Vec::new();
        };
        let mut starts: Vec<StepSpend> = Vec::new();
        let mut open = false;
        for h in self.history.iter().filter(|h| h.step == spec.id) {
            if h.event == "started" {
                // started again without closing (a daemon restart) is the same round
                if !open {
                    starts.push(h.spent);
                }
                open = true;
            } else if super::metrics::CLOSE.contains(&h.event.as_str()) || h.event == "replayed" {
                open = false;
            }
        }
        if starts.is_empty() {
            return Vec::new();
        }
        if starts[1..].iter().all(StepSpend::is_zero) {
            return vec![st.spend];
        }
        // the history is capped: what its lost rounds spent goes to the oldest one left
        starts[0] = StepSpend::default();
        let ends = starts[1..].iter().chain([&st.spend]);
        (starts.iter().zip(ends))
            .map(|(from, to)| StepSpend {
                cost_usd: (to.cost_usd - from.cost_usd).max(0.0),
                input: to.input.saturating_sub(from.input),
                output: to.output.saturating_sub(from.output),
                seen_usd: 0.0,
            })
            .collect()
    }

    /// What the closed steps could not verify: (step id, check).
    pub fn unverified(&self) -> impl Iterator<Item = (&str, &str)> {
        (self.pipeline.steps.iter().zip(&self.steps))
            .filter(|(_, s)| matches!(s.state, StepState::Done { .. }))
            .flat_map(|(p, s)| s.unverified.iter().map(|u| (p.id.as_str(), u.as_str())))
    }

    /// If step `i` has a `requires` dependency whose recorded `tree` no longer matches `self.tree`,
    /// returns the earliest such dependency's step index.
    pub fn stale_dep(&self, i: usize) -> Option<usize> {
        let reqs = &self.pipeline.steps.get(i)?.requires;
        reqs.iter()
            .filter_map(|req| self.pipeline.steps[..i].iter().position(|s| &s.id == req))
            .filter(|&j| {
                self.steps.get(j).is_some_and(|s| {
                    matches!(s.state, StepState::Done { .. }) && s.tree != self.tree
                })
            })
            .min()
    }

    /// Where a replay from step `step` starts: the step itself, or the first member of its
    /// `parallel` group (the join needs every member). Err says why the run cannot replay.
    pub fn replay_start(&self, step: usize) -> Result<usize, String> {
        if self.state == RunState::Running {
            return Err("the run is still running: pause or abort it first".into());
        }
        if step >= self.steps.len() || self.steps.len() != self.pipeline.steps.len() {
            return Err(format!("the run has no step #{}", step + 1));
        }
        let steps = &self.pipeline.steps;
        let mut start = step;
        while start > 0
            && steps[step].parallel.is_some()
            && steps[start - 1].parallel == steps[step].parallel
        {
            start -= 1;
        }
        // a `parallel` member may have failed and its group still passed the join
        let open = (0..start).find(|&i| match self.steps[i].state {
            StepState::Done { .. } => false,
            StepState::Failed { .. } => steps[i].parallel.is_none(),
            _ => true,
        });
        match open {
            Some(i) => Err(format!("step `{}` before it is not done", steps[i].id)),
            None => Ok(start),
        }
    }
}

/// What a step's sessions reported so far: cumulative over its passes and replays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StepSpend {
    /// 0 for an agent that reports no cost (codex, agy, opencode)
    pub cost_usd: f64,
    /// every input token read, cached ones included
    pub input: u64,
    pub output: u64,
    /// the last cost reading. A resumed Claude session goes on from its total; a lower reading
    /// means its process was killed before it wrote the total, and is counted in full
    pub seen_usd: f64,
}

/// One reading of a session's running totals.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reading {
    pub cost_usd: f64,
    pub input: u64,
    pub output: u64,
}

impl StepSpend {
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }

    /// Uses the reported `cost_usd` when positive; otherwise estimates from `PricingCatalog`
    /// when the step names a model and recorded token counts (matches `triggers.rs::spent_today`).
    pub fn effective_usd(&self, model: Option<&str>, catalog: &PricingCatalog) -> f64 {
        if self.cost_usd.is_finite() && self.cost_usd > 0.0 {
            return self.cost_usd;
        }
        let Some(model) = model else {
            return 0.0;
        };
        if self.input == 0 && self.output == 0 {
            return 0.0;
        }
        let usage = TokenUsage {
            uncached_input_tokens: self.input,
            output_tokens: self.output,
            ..Default::default()
        };
        catalog.estimate_usd(model, &usage).unwrap_or(0.0)
    }

    fn observe(&mut self, r: &Reading) {
        // a session whose log or transcript is gone reads as zero: nothing new was spent
        if r.cost_usd.is_finite() && r.cost_usd > 0.0 {
            self.cost_usd += if r.cost_usd < self.seen_usd {
                r.cost_usd
            } else {
                r.cost_usd - self.seen_usd
            };
            self.seen_usd = r.cost_usd;
        }
        self.input = self.input.max(r.input);
        self.output = self.output.max(r.output);
    }
}

/// Reads the meter of step session `assignment`: tokens from the agent's transcript, the cost of
/// a headless step from its log's last `result` event (one per turn), of any other from the
/// transcript, where Claude writes it only when its process exits. The two costs are not mixed:
/// the transcript's is older while a headless session works, and an older, lower total would
/// read as a new process. None: nothing reported yet.
pub fn read_spend(
    home: &std::path::Path,
    workdir: &str,
    assignment: &str,
    headless: bool,
) -> Option<Reading> {
    let log = crate::paths::logs_dir(home).join(format!("{assignment}.log"));
    let activity = crate::project::activity(home, workdir, assignment)
        .ok()
        .flatten();
    let (input, output) = activity.as_ref().map_or((0, 0), |a| a.tokens());
    let cost_usd = if headless {
        step_result(&log).map(|r| r.cost_usd)
    } else {
        activity.map(|a| a.usage.cost_usd)
    };
    let reading = Reading {
        cost_usd: cost_usd.unwrap_or_default(),
        input,
        output,
    };
    (reading != Reading::default()).then_some(reading)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    /// waits for the human: retry, skip or abort
    Paused,
    Done,
    Failed,
    Aborted,
}

/// Progress of one step of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRun {
    /// returns into this step so far; checked against `max_attempts`
    pub attempt: u32,
    #[serde(flatten)]
    pub state: StepState,
    /// message for the step's reopened session (feedback, or that the step runs again); `next`
    /// sends it as `Input` once the session is idle
    /// and not waiting, then clears it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_input: Option<String>,
    /// the assignment of an earlier pass, kept when a return resets the step to `Pending`;
    /// starting the step again reopens it instead of creating a new one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_assignment: Option<String>,
    /// whether `<run_dir>/handoff-<step>.md` existed on disk; `None` when unchecked (pure tests / legacy runs)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_handoff: Option<bool>,
    /// RFC 3339 start of the current `waiting` hold on this step's session; empty while not waiting
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub waiting_since: String,
    /// worktree content fingerprint recorded when this step closed (`finish` / `Skip`)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tree: String,
    /// step was closed by human `Skip` (counts as satisfied for `requires`)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    /// structured verdict recorded for a `verdict = true` step
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<super::verdict::Verdict>,
    /// cost and tokens of the step's sessions
    #[serde(default, skip_serializing_if = "StepSpend::is_zero")]
    pub spend: StepSpend,
    /// hash of the failure that last returned the run to this step; the same one again pauses
    /// the run (no progress)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_feedback_hash: String,
    /// checks the step passed without running them, from its `unverified-<step>.txt`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified: Vec<String>,
    /// bounded retry count consumed by `TurnErrorKind::RateLimit` reactions
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub rate_limit_retries: u32,
    /// RFC 3339 timestamp until which a rate-limited retry waits before sending `pending_input`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub retry_after: String,
    /// true once a `ProviderOverloaded` fallback agent/model was consumed for this step attempt
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback_used: bool,
    /// true once `ContextOverflow` recovery (compact or `PortableHandoff`) ran for this attempt
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overflow_recovered: bool,
    /// path to the intra-step `context-<step>.md` portable handoff written on `ContextOverflow`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub context_file: String,
    /// assignment whose log feeds `context_file` if `Recover` must rewrite it while `Pending`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_source_assignment: Option<String>,
    /// persisted fallback agent override active for this step attempt
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_agent: Option<String>,
    /// persisted fallback model override active for this step attempt
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_model: Option<String>,
    /// assignment ids intentionally replaced on fresh fallback/overflow restarts (never reused
    /// as crash orphans, still deleted on `RunDelete`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaced_assignments: Vec<String>,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

impl Default for StepRun {
    fn default() -> Self {
        Self {
            attempt: 0,
            state: StepState::Pending,
            pending_input: None,
            prev_assignment: None,
            has_handoff: None,
            waiting_since: String::new(),
            tree: String::new(),
            skipped: false,
            verdict: None,
            spend: StepSpend::default(),
            last_feedback_hash: String::new(),
            unverified: Vec::new(),
            rate_limit_retries: 0,
            retry_after: String::new(),
            fallback_used: false,
            overflow_recovered: false,
            context_file: String::new(),
            context_source_assignment: None,
            active_agent: None,
            active_model: None,
            replaced_assignments: Vec::new(),
        }
    }
}

/// Times are RFC 3339.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StepState {
    Pending,
    /// assignment created, session not opened yet
    Starting {
        assignment: String,
    },
    Running {
        assignment: String,
        since: String,
    },
    /// waits for Approve / Reject
    Gate {
        since: String,
    },
    /// `assignment` is None for a gate, a cached step or a skipped one
    Done {
        assignment: Option<String>,
        ended_at: String,
    },
    Failed {
        assignment: Option<String>,
        reason: String,
    },
}

impl StepState {
    /// The step's assignment, while it has one.
    pub fn assignment(&self) -> Option<&str> {
        match self {
            StepState::Starting { assignment } | StepState::Running { assignment, .. } => {
                Some(assignment)
            }
            StepState::Done { assignment, .. } | StepState::Failed { assignment, .. } => {
                assignment.as_deref()
            }
            StepState::Pending | StepState::Gate { .. } => None,
        }
    }
}

/// What a headless step's `claude -p` reported in its final `result` event.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StepResult {
    /// `success`, `error_max_turns`, …
    pub subtype: String,
    pub is_error: bool,
    pub cost_usd: f64,
    pub turns: u64,
    pub secs: u64,
    /// tool calls refused without asking: nobody answers a prompt in a headless step
    pub denials: usize,
}

/// Bytes of a log's end searched for the `result` event: it is the last line Claude prints.
const RESULT_TAIL: u64 = 256 * 1024;

/// The last `result` event in a headless step's session log parsed with `kind`'s backend protocol.
pub fn step_result_for(kind: crate::agent::AgentKind, log: &std::path::Path) -> Option<StepResult> {
    let hp = crate::backend::backend(kind).headless()?;
    let text = read_result_tail(log)?;
    text.lines()
        .rev()
        .find_map(|l| hp.parse_step_result(l.trim()))
}

/// The last `result` event in a headless step's session log (NDJSON written through a PTY,
/// lines end in `\r\n`); None while the step runs or for a session that is not headless.
pub fn step_result(log: &std::path::Path) -> Option<StepResult> {
    let text = read_result_tail(log)?;
    text.lines().rev().find_map(|l| {
        let trimmed = l.trim();
        crate::backend::all_backends()
            .iter()
            .filter_map(|b| b.headless())
            .find_map(|hp| hp.parse_step_result(trimmed))
    })
}

fn read_result_tail(log: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek};
    let mut f = std::fs::File::open(log).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(std::io::SeekFrom::Start(len.saturating_sub(RESULT_TAIL)))
        .ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    Some(String::from_utf8_lossy(&tail).into_owned())
}

fn step_agent_kind(run: &Run, step_idx: usize) -> Option<crate::agent::AgentKind> {
    let agent = match &run.pipeline.steps[step_idx].kind {
        super::spec::StepKind::Agent { agent, .. } => agent.as_str(),
        super::spec::StepKind::Role { role } => {
            &run.roles
                .iter()
                .find(|r| r.id == *role || r.name == *role)?
                .agent
        }
        super::spec::StepKind::Run { .. } | super::spec::StepKind::Gate { .. } => return None,
    };
    Some(crate::agent::AgentKind::from_name(agent))
}

/// Results of the headless steps of `runs` that have one, by assignment id.
pub fn step_results(home: &std::path::Path, runs: &[Run]) -> HashMap<String, StepResult> {
    let logs = crate::paths::logs_dir(home);
    let mut out = HashMap::new();
    for r in runs {
        for (i, s) in r.steps.iter().enumerate() {
            let Some(id) = s
                .state
                .assignment()
                .filter(|_| crate::pipeline::headless(r, i))
            else {
                continue;
            };
            let log_path = logs.join(format!("{id}.log"));
            let res = match step_agent_kind(r, i) {
                Some(kind) if crate::backend::backend(kind).headless().is_some() => {
                    step_result_for(kind, &log_path)
                }
                _ => step_result(&log_path),
            };
            if let Some(res) = res {
                out.insert(id.to_string(), res);
            }
        }
    }
    out
}

/// One line of a run's history: what happened to which step, for the inspector and metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryItem {
    /// RFC 3339
    pub at: String,
    /// step id; empty for run-level entries (pause, abort, ...)
    #[serde(default)]
    pub step: String,
    #[serde(default)]
    pub attempt: u32,
    /// short machine-readable event: `started`, `handoff`, `failed`, `approved`, `paused`, ...
    pub event: String,
    /// failure / rejection reason or other free text; empty when none
    #[serde(default)]
    pub detail: String,
    /// on `started`: what the step had spent before this round, see [`Run::rounds`]
    #[serde(default, skip_serializing_if = "StepSpend::is_zero")]
    pub spent: StepSpend,
}

/// `<workdir>/.protoagent/runs/*/run.json`, newest first; a damaged file is skipped and logged.
/// Parsed runs are cached by `(mtime, len)`: every snapshot lists them, few of them change.
pub fn list(workdir: &std::path::Path) -> Vec<Run> {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::time::{Duration, Instant, SystemTime};
    type Cache = HashMap<PathBuf, ((SystemTime, u64), Instant, Run)>;
    const IDLE_TTL: Duration = Duration::from_secs(600);
    static CACHE: std::sync::Mutex<Option<Cache>> = std::sync::Mutex::new(None);
    let dir = workdir.join(".protoagent/runs");
    let now = Instant::now();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        let mut cache = CACHE.lock().unwrap();
        if let Some(map) = cache.as_mut() {
            map.retain(|p, (_, last_seen, _)| {
                !p.starts_with(&dir) && now.saturating_duration_since(*last_seen) <= IDLE_TTL
            });
        }
        return Vec::new();
    };
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    let mut seen = HashSet::new();
    let mut v: Vec<Run> = rd
        .filter_map(|e| {
            let path = e.ok()?.path().join("run.json");
            let md = std::fs::metadata(&path).ok()?;
            let stamp = (md.modified().ok()?, md.len());
            seen.insert(path.clone());
            if let Some((s, last_seen, run)) = cache.get_mut(&path) {
                if *s == stamp {
                    *last_seen = now;
                    return Some(run.clone());
                }
            }
            let text = std::fs::read_to_string(&path).ok()?;
            let run: Run = serde_json::from_str(&text)
                .map_err(|e| eprintln!("[pipeline] {} skipped: {e}", path.display()))
                .ok()?;
            cache.insert(path, (stamp, now, run.clone()));
            Some(run)
        })
        .collect();
    // Removed runs leave immediately; idle entries from deleted/inactive projects expire after IDLE_TTL.
    cache.retain(|p, (_, last_seen, _)| {
        if p.starts_with(&dir) {
            seen.contains(p)
        } else {
            now.saturating_duration_since(*last_seen) <= IDLE_TTL
        }
    });
    v.sort_by_key(|r| std::cmp::Reverse(crate::time::secs(&r.created_at)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(cost: f64, denied: usize) -> String {
        let denials: Vec<serde_json::Value> = (0..denied)
            .map(|_| serde_json::json!({"tool_name": "Bash"}))
            .collect();
        serde_json::json!({"type": "result", "subtype": "success", "is_error": false,
            "total_cost_usd": cost, "num_turns": 7, "duration_ms": 14_074,
            "permission_denials": denials})
        .to_string()
    }

    /// The log is NDJSON through a PTY: `\r\n` line ends; the last `result` wins (a resumed
    /// step prints one per run).
    #[test]
    fn the_last_result_event_of_a_step_log() {
        let dir = std::env::temp_dir().join(format!("pa-stepres-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let log = dir.join("a1.log");
        std::fs::write(&log, "{\"type\":\"system\",\"subtype\":\"init\"}\r\n").expect("write");
        assert_eq!(step_result(&log), None, "still running");
        let text = format!(
            "{{\"type\":\"system\",\"subtype\":\"init\"}}\r\n{}\r\nnot json\r\n{}\r\n",
            result(0.5, 0),
            result(0.0054, 1)
        );
        std::fs::write(&log, text).expect("write");
        let got = step_result(&log).expect("result");
        assert_eq!(
            (got.cost_usd, got.turns, got.secs, got.denials, got.is_error),
            (0.0054, 7, 14, 1, false)
        );
        assert_eq!(step_result(&dir.join("missing.log")), None);
        // Agy stream-json result event
        std::fs::write(
            &log,
            "{\"event\":\"result\",\"result\":{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"response\":\"ok\",\"duration_seconds\":5.97,\"num_turns\":2}}\r\n",
        )
        .expect("write");
        assert_eq!(
            step_result(&log),
            Some(StepResult {
                subtype: "success".into(),
                is_error: false,
                cost_usd: 0.0,
                turns: 2,
                secs: 6,
                denials: 0,
            })
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A headless step's cost is its log's last `result` alone, whatever the transcript says.
    #[test]
    fn read_spend_does_not_mix_the_log_with_the_transcript() {
        let home = std::env::temp_dir().join(format!("pa-spend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for d in ["repo", "agents.d", "logs"] {
            std::fs::create_dir_all(home.join(d)).expect("mkdir");
        }
        let wd = std::fs::canonicalize(home.join("repo")).expect("canonical");
        let wd = wd.to_string_lossy().to_string();
        crate::store::project_init(&wd, "repo", "").expect("init");
        let template = format!("{}/t/{{dir_dash}}", home.display());
        let profile = format!(
            "name = \"claude-fake\"\nlaunch = \"sh\"\n[detect]\nkind = \"file-glob\"\ndir = \"{template}\"\n"
        );
        std::fs::write(home.join("agents.d/claude-fake.toml"), profile).expect("profile");
        let a = crate::store::Assignment {
            id: "a1".into(),
            agent: "claude-fake".into(),
            workdir: wd.clone(),
            agent_session_id: "sid".into(),
            ..Default::default()
        };
        crate::store::Store::open_in(&home, &wd)
            .and_then(|s| s.save(&a))
            .expect("save");
        let transcript = crate::detect::claude_transcript(&template, &wd, "sid");
        std::fs::create_dir_all(transcript.parent().expect("dir")).expect("mkdir");
        // a process that ended at $1.90
        let ended = serde_json::json!({"type": "cost-state", "startTime": 1,
            "totalCostUSD": 1.9, "modelUsage": {}});
        std::fs::write(&transcript, format!("{ended}\n")).expect("transcript");
        let log = crate::paths::logs_dir(&home).join("a1.log");
        let cost = |headless| read_spend(&home, &wd, "a1", headless).map(|r| r.cost_usd);
        let turn = |usd: f64| std::fs::write(&log, result(usd, 0) + "\r\n").expect("log");

        assert_eq!(
            cost(false),
            Some(1.9),
            "a terminal step has only the transcript"
        );
        assert_eq!(cost(true), None, "no turn of the headless step ended yet");
        turn(0.3);
        assert_eq!(cost(true), Some(0.3), "a lower log is not hidden");
        turn(2.5);
        assert_eq!(cost(true), Some(2.5));

        // a turn longer than the searched tail reads as nothing new, not as an older total
        let mut spend = StepSpend::default();
        let mut observe = || {
            if let Some(r) = read_spend(&home, &wd, "a1", true) {
                spend.observe(&r);
            }
            spend.cost_usd
        };
        assert_eq!(observe(), 2.5);
        let long = "x".repeat(RESULT_TAIL as usize + 1);
        std::fs::write(&log, format!("{}\r\n{long}", result(2.5, 0))).expect("log");
        assert_eq!(observe(), 2.5);
        // resumed `claude -p` goes on from its total: only the difference is new
        turn(2.75);
        assert_eq!(observe(), 2.75);
        std::fs::remove_dir_all(&home).expect("cleanup");
    }

    /// Only headless steps of a run that allowed them are read.
    #[test]
    fn step_results_read_headless_steps_of_consenting_runs() {
        let home = std::env::temp_dir().join(format!("pa-stepres-home-{}", std::process::id()));
        let logs = crate::paths::logs_dir(&home);
        std::fs::create_dir_all(&logs).expect("mkdir");
        for id in ["a1", "a2"] {
            std::fs::write(logs.join(format!("{id}.log")), result(1.0, 0) + "\r\n").expect("log");
        }
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pipeline/run-done.json");
        let mut r: Run =
            serde_json::from_str(&std::fs::read_to_string(fixture).expect("fixture")).expect("run");
        let agent = (r.steps.iter())
            .position(|s| s.state.assignment().is_some())
            .expect("the fixture has a step with a session");
        r.steps[agent].state = StepState::Done {
            assignment: Some("a1".into()),
            ended_at: String::new(),
        };
        assert!(
            step_results(&home, std::slice::from_ref(&r)).is_empty(),
            "no step is headless"
        );
        r.pipeline.steps[agent].headless = true;
        assert!(
            step_results(&home, std::slice::from_ref(&r)).is_empty(),
            "no consent"
        );
        r.headless = true;
        let got = step_results(&home, std::slice::from_ref(&r));
        assert_eq!(got.keys().collect::<Vec<_>>(), ["a1"]);
        std::fs::remove_dir_all(&home).expect("cleanup");
    }

    #[test]
    fn stale_dep_returns_earliest_mismatched_requirement() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pipeline/run-done.json");
        let mut r: Run =
            serde_json::from_str(&std::fs::read_to_string(fixture).expect("fixture")).expect("run");
        assert!(r.pipeline.steps.len() >= 3);
        let a_id = r.pipeline.steps[0].id.clone();
        let b_id = r.pipeline.steps[1].id.clone();
        r.pipeline.steps[2].requires = vec![b_id, a_id];
        r.tree = "newtree".into();
        r.steps[0].state = StepState::Done {
            assignment: None,
            ended_at: String::new(),
        };
        r.steps[1].state = StepState::Done {
            assignment: None,
            ended_at: String::new(),
        };
        r.steps[0].tree = "newtree".into();
        r.steps[1].tree = "newtree".into();
        assert_eq!(r.stale_dep(2), None);

        r.steps[1].tree = "oldtree".into();
        assert_eq!(r.stale_dep(2), Some(1));

        r.steps[0].tree = "older".into();
        assert_eq!(r.stale_dep(2), Some(0));
    }

    #[test]
    fn effective_usd_estimates_zero_cost_steps_and_preserves_reported_cost() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pipeline/run-done.json");
        let mut r: Run =
            serde_json::from_str(&std::fs::read_to_string(fixture).expect("fixture")).expect("run");
        assert!(r.pipeline.steps.len() >= 2);
        r.pipeline.steps[0].model = Some("gemini-pro-orchestrator-neon".into());
        r.steps[0].spend = StepSpend {
            cost_usd: 0.0,
            input: 1_000_000,
            output: 100_000,
            seen_usd: 0.0,
        };
        r.pipeline.steps[1].model = Some("gemini-pro-orchestrator-neon".into());
        r.steps[1].spend = StepSpend {
            cost_usd: 0.75,
            input: 1_000_000,
            output: 100_000,
            seen_usd: 0.75,
        };
        for st in &mut r.steps[2..] {
            st.spend = StepSpend::default();
        }
        let expected_est = PricingCatalog::default()
            .estimate_usd(
                "gemini-pro-orchestrator-neon",
                &TokenUsage {
                    uncached_input_tokens: 1_000_000,
                    output_tokens: 100_000,
                    ..Default::default()
                },
            )
            .expect("estimate");
        assert!(expected_est > 0.0);
        assert!((r.step_usd(0) - expected_est).abs() < 1e-9);
        assert!((r.step_usd(1) - 0.75).abs() < 1e-9);
        assert!((r.total_usd() - (expected_est + 0.75)).abs() < 1e-9);
    }
}
