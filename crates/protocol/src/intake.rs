//! Autonomous intake status, preflight findings, wave-pack projections, and safe control
//! actions exchanged over [`crate::Request::IntakeStatus`] and [`crate::Request::IntakeAction`].
//!
//! All response structs default missing fields so older/newer wire payloads remain compatible
//! under frozen protocol v1/v2 rules. [`IntakeActionKind`] covers only pause/resume/remove
//! operations and never exposes trust mutation.

use serde::{Deserialize, Serialize};

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

/// Safe control actions permitted on [`crate::Request::IntakeAction`].
///
/// Trust mutations (`triggers trust`, `pipelines trust`) are intentionally absent and remain
/// human-only local CLI commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IntakeActionKind {
    /// Pause autonomous intake for the project by creating `.protoagent/PAUSE`.
    PauseIntake,
    /// Resume autonomous intake for the project by removing `.protoagent/PAUSE`.
    ResumeIntake,
    /// Pause a queued wave pack (`queue.json` `paused = true`).
    PausePack { slug: String },
    /// Resume a queued wave pack (`queue.json` `paused = false`).
    ResumePack { slug: String },
    /// Remove `queue.json` from a wave pack while preserving `spec.md` and `wave-*.md`.
    RemovePack { slug: String },
}

/// High-level state of autonomous intake for a project.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntakeState {
    Active,
    Paused,
    Blocked,
    Breaker,
    #[default]
    #[serde(other)]
    Unconfigured,
}

/// Severity of an [`IntakeFinding`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntakeFindingLevel {
    #[default]
    Blocker,
    #[serde(other)]
    Warning,
}

/// One preflight blocker or warning explaining why intake may not start new runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntakeFinding {
    pub code: String,
    pub level: IntakeFindingLevel,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix_cmd: Option<String>,
}

/// Compact per-step progress entry attached to an [`IntakeWave`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntakeWaveStep {
    pub id: String,
    pub state: String,
    #[serde(skip_serializing_if = "is_false")]
    pub waiting: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
}

/// Enriched status projection of one wave (`wave-<N>.md`) inside an [`IntakePack`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntakeWave {
    pub wave: u32,
    pub title: String,
    /// One of `skipped`, `pending`, `running`, `waiting`, `paused`, `done`, `failed`, `aborted`.
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub waiting: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub cost_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_step_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at_secs: Option<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<IntakeWaveStep>,
    #[serde(skip_serializing_if = "is_false")]
    pub has_summary: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub has_retro: bool,
}

/// Enriched status projection of one queued wave pack (`<waves_dir>/<slug>/`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntakePack {
    pub slug: String,
    pub priority: i32,
    pub enqueued_at: u64,
    pub paused: bool,
    pub from_wave: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<String>,
    /// One of `running`, `failed`, `paused`, `queued`, `completed`.
    pub state: String,
    pub waves: Vec<IntakeWave>,
    pub done_waves: u32,
    pub total_waves: u32,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub total_duration_secs: u64,
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub total_cost_usd: f64,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub pr_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at_secs: Option<i64>,
}

/// Live summary of one trigger declared in `.protoagent/triggers.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntakeTriggerSummary {
    pub id: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    pub pipeline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_polled_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_note: Option<String>,
}

/// Daemon-owned autonomous intake health and enriched wave-queue status for one project.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntakeStatus {
    pub state: IntakeState,
    pub has_triggers_file: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub paused: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub halted: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub breaker_tripped: bool,
    pub consecutive_failures: u32,
    pub max_consecutive_failures: u32,
    pub active_runs: u32,
    pub max_concurrent_runs: u32,
    pub daily_spent_micro_usd: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_max_micro_usd: Option<u64>,
    #[serde(skip_serializing_if = "is_false")]
    pub daily_budget_reached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_tick_at: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<IntakeTriggerSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<IntakeFinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub packs: Vec<IntakePack>,
}
