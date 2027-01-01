//! Run metrics for retro steps (§9 T11, `V6` in `docs/components/verification.md`): what a
//! retro agent or the pipeline inspector reads about past runs. Everything is derived from
//! `run.json` alone; nothing here reads a clock.

use super::run::{Run, StepSpend};
use crate::pricing::PricingCatalog;
use crate::time::secs;
use protoagent_protocol::events::TokenUsage;
use serde::Serialize;
use std::collections::BTreeMap;

pub(crate) const MICRO_USD: f64 = 1_000_000.0;

pub(crate) fn to_micro_usd(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    (usd * MICRO_USD).round() as u64
}

/// Aggregate over a set of runs of one or more pipelines.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Metrics {
    pub runs: usize,
    /// runs linked to a ticket (`!Run::ticket.is_empty()`)
    pub ticket_runs: usize,
    /// runs that recorded a `pr` link in `Run::links`
    pub pr_runs: usize,
    /// cumulative estimated cost across all runs in micro-USD (`1 USD = 1_000_000`)
    pub total_micro_usd: u64,
    /// average estimated cost per run in micro-USD
    pub avg_micro_usd: u64,
    /// run state (`done`, `failed`, ...) → number of runs
    pub states: BTreeMap<String, usize>,
    /// step id → figures for that step over all runs
    pub steps: BTreeMap<String, StepMetrics>,
    /// step id → verdict outcomes (`ok` / `rejected`)
    pub verdicts: BTreeMap<String, VerdictMetrics>,
    /// times `requires` failed because a prerequisite was stale
    pub stale: usize,
    /// step id → times a human closed the step via `skip`
    pub skips: BTreeMap<String, usize>,
    /// failure / rejection reason grouped by prefix (`stale`, `missing`, `verdict`, `exit code`,
    /// `timeout`, `no verdict`, or full text when unprefixed) → count
    pub failures: BTreeMap<String, usize>,
    /// times a run went to `paused` (waiting for the human)
    pub pauses: usize,
    /// seconds spent paused: `paused` → `resumed` / `aborted`, or → `Run::now` if still paused
    pub paused_secs: i64,
}

impl Metrics {
    /// Total cost across all runs in USD.
    pub fn total_usd(&self) -> f64 {
        self.total_micro_usd as f64 / MICRO_USD
    }

    /// Average cost per run in USD.
    pub fn avg_usd(&self) -> f64 {
        self.avg_micro_usd as f64 / MICRO_USD
    }
}

/// Counts of review verdict outcomes for one step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct VerdictMetrics {
    pub ok: usize,
    pub rejected: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct StepMetrics {
    /// runs in which the step left `pending`
    pub runs: usize,
    /// executions: `StepRun::attempt + 1` per run where the step left `pending`
    pub attempts: u32,
    /// the most attempts in one run
    pub max_attempts: u32,
    /// seconds from `started` / `gate` to the step's next closing history entry
    pub secs: i64,
    /// `failed` history entries of this step (a rejected gate logs `rejected`, then `failed`)
    pub failures: usize,
    /// estimated cost of the step in micro-USD
    pub micro_usd: u64,
    /// the part of `micro_usd` spent in rounds after the first one of each run
    pub rework_micro_usd: u64,
    /// checks the step passed without running them (`StepRun::unverified`)
    pub unverified: usize,
}

/// History events that end a span opened by `started` / `gate`.
pub(super) const CLOSE: &[&str] = &[
    "handoff", "exited", "approved", "rejected", "failed", "skipped", "cached",
];

/// Groups a failure detail by its prefix before `:` (or normalized `exit code` / `timeout` /
/// `no verdict` buckets) so metrics do not grow unboundedly with per-run details.
fn failure_group(detail: &str) -> String {
    if let Some((prefix, _)) = detail.split_once(':') {
        let p = prefix.trim();
        if !p.is_empty() {
            return p.to_string();
        }
    }
    if detail.starts_with("exit code ") {
        return "exit code".into();
    }
    if detail.starts_with("timeout ") {
        return "timeout".into();
    }
    if detail == "no verdict" {
        return "no verdict".into();
    }
    detail.to_string()
}

/// Uses the reported `cost_usd` when positive; otherwise estimates from `PricingCatalog` when
/// the step names a model and recorded token counts (matches `triggers.rs::spent_today`).
fn step_usd(catalog: &PricingCatalog, model: Option<&str>, spend: &StepSpend) -> f64 {
    if spend.cost_usd.is_finite() && spend.cost_usd > 0.0 {
        return spend.cost_usd;
    }
    let Some(model) = model else {
        return 0.0;
    };
    if spend.input == 0 && spend.output == 0 {
        return 0.0;
    }
    let usage = TokenUsage {
        uncached_input_tokens: spend.input,
        output_tokens: spend.output,
        ..Default::default()
    };
    catalog.estimate_usd(model, &usage).unwrap_or(0.0)
}

pub fn aggregate(runs: &[Run]) -> Metrics {
    let catalog = PricingCatalog::default();
    let mut m = Metrics {
        runs: runs.len(),
        ..Metrics::default()
    };
    for run in runs {
        if !run.ticket.is_empty() {
            m.ticket_runs += 1;
        }
        if run.links.contains_key("pr") {
            m.pr_runs += 1;
        }
        let run_usd: f64 = run
            .pipeline
            .steps
            .iter()
            .zip(&run.steps)
            .map(|(spec, st)| step_usd(&catalog, spec.model.as_deref(), &st.spend))
            .sum();
        m.total_micro_usd = m.total_micro_usd.saturating_add(to_micro_usd(run_usd));
        let state = serde_json::to_value(run.state).ok();
        let state = state.as_ref().and_then(|v| v.as_str()).unwrap_or("?");
        *m.states.entry(state.into()).or_default() += 1;

        for (i, (spec, st)) in run.pipeline.steps.iter().zip(&run.steps).enumerate() {
            if matches!(st.state, super::StepState::Pending) && st.attempt == 0 {
                continue;
            }
            let s = m.steps.entry(spec.id.clone()).or_default();
            s.runs += 1;
            s.attempts += st.attempt + 1;
            s.max_attempts = s.max_attempts.max(st.attempt + 1);
            s.micro_usd = s.micro_usd.saturating_add(to_micro_usd(step_usd(
                &catalog,
                spec.model.as_deref(),
                &st.spend,
            )));
            let rework: f64 = run
                .rounds(i)
                .iter()
                .skip(1)
                .map(|r| step_usd(&catalog, spec.model.as_deref(), r))
                .sum();
            s.rework_micro_usd = s.rework_micro_usd.saturating_add(to_micro_usd(rework));
            s.unverified += st.unverified.len();
        }

        let mut open: BTreeMap<&str, i64> = BTreeMap::new();
        let mut paused_at: Option<i64> = None;
        for h in &run.history {
            let at = secs(&h.at);
            match h.event.as_str() {
                "paused" => {
                    m.pauses += 1;
                    paused_at = paused_at.or(at);
                }
                "resumed" | "aborted" => {
                    if let (Some(p), Some(a)) = (paused_at.take(), at) {
                        m.paused_secs += a - p;
                    }
                }
                _ => {}
            }
            if h.step.is_empty() {
                continue;
            }
            match h.event.as_str() {
                "verdict_ok" => {
                    m.verdicts.entry(h.step.clone()).or_default().ok += 1;
                }
                "verdict_reject" => {
                    m.verdicts.entry(h.step.clone()).or_default().rejected += 1;
                }
                "skipped" => {
                    *m.skips.entry(h.step.clone()).or_default() += 1;
                }
                "failed" => {
                    m.steps.entry(h.step.clone()).or_default().failures += 1;
                    if !h.detail.is_empty() {
                        let group = failure_group(&h.detail);
                        if group == "stale" {
                            m.stale += 1;
                        }
                        *m.failures.entry(group).or_default() += 1;
                    }
                }
                _ => {}
            }
            if matches!(h.event.as_str(), "started" | "gate") {
                if let Some(a) = at {
                    open.insert(&h.step, a);
                }
            } else if CLOSE.contains(&h.event.as_str()) {
                if let (Some(start), Some(a)) = (open.remove(h.step.as_str()), at) {
                    m.steps.entry(h.step.clone()).or_default().secs += a - start;
                }
            }
        }
        if let (Some(p), Some(now)) = (paused_at, secs(&run.now)) {
            m.paused_secs += now - p;
        }
    }
    if m.runs > 0 {
        m.avg_micro_usd = m.total_micro_usd / m.runs as u64;
    }
    m
}
