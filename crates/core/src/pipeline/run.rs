//! A pipeline run: `<project>/.protoagent/runs/<run_id>/run.json`. Only the daemon's engine
//! thread writes it.

use super::spec::Pipeline;
use crate::roles::Role;
use serde::{Deserialize, Serialize};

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
    /// feedback for the step's session; `next` sends it as `Input` once the session is idle
    /// and not waiting, then clears it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_input: Option<String>,
    /// the assignment of an earlier pass, kept when a return resets the step to `Pending`;
    /// starting the step again reopens it instead of creating a new one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_assignment: Option<String>,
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
    /// `assignment` is None for a gate or a skipped step
    Done {
        assignment: Option<String>,
        ended_at: String,
    },
    Failed {
        assignment: Option<String>,
        reason: String,
    },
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
}

/// `<workdir>/.protoagent/runs/*/run.json`, newest first; a damaged file is skipped and logged.
/// Parsed runs are cached by `(mtime, len)`: every snapshot lists them, few of them change.
pub fn list(workdir: &std::path::Path) -> Vec<Run> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    type Cache = HashMap<PathBuf, ((std::time::SystemTime, u64), Run)>;
    static CACHE: std::sync::Mutex<Option<Cache>> = std::sync::Mutex::new(None);
    let dir = workdir.join(".protoagent/runs");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    let mut seen = Vec::new();
    let mut v: Vec<Run> = rd
        .filter_map(|e| {
            let path = e.ok()?.path().join("run.json");
            let md = std::fs::metadata(&path).ok()?;
            let stamp = (md.modified().ok()?, md.len());
            seen.push(path.clone());
            if let Some((s, run)) = cache.get(&path) {
                if *s == stamp {
                    return Some(run.clone());
                }
            }
            let text = std::fs::read_to_string(&path).ok()?;
            let run: Run = serde_json::from_str(&text)
                .map_err(|e| eprintln!("[pipeline] {} skipped: {e}", path.display()))
                .ok()?;
            cache.insert(path, (stamp, run.clone()));
            Some(run)
        })
        .collect();
    // removed runs leave the cache; other projects' entries stay
    cache.retain(|p, _| !p.starts_with(&dir) || seen.contains(p));
    v.sort_by_key(|r| std::cmp::Reverse(crate::time::secs(&r.created_at)));
    v
}
