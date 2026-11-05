//! Run metrics for retro steps (§9 T11): what a retro agent or the pipeline inspector reads
//! about past runs. Everything is derived from `run.json` alone; nothing here reads a clock.

use super::run::Run;
use std::collections::BTreeMap;

/// Aggregate over a set of runs of one or more pipelines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metrics {
    pub runs: usize,
    /// run state (`done`, `failed`, ...) → number of runs
    pub states: BTreeMap<String, usize>,
    /// step id → figures for that step over all runs
    pub steps: BTreeMap<String, StepMetrics>,
    /// failure / rejection reason (history `detail`) → count
    pub failures: BTreeMap<String, usize>,
    /// times a run went to `paused` (waiting for the human)
    pub pauses: usize,
    /// seconds spent paused: `paused` → `resumed` / `aborted`, or → `Run::now` if still paused
    pub paused_secs: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepMetrics {
    /// runs in which the step left `pending`
    pub runs: usize,
    /// executions: `StepRun::attempt + 1` per run where the step left `pending`
    pub attempts: u32,
    /// the most attempts in one run
    pub max_attempts: u32,
    /// seconds from `started` / `gate` to the step's next closing history entry
    pub secs: i64,
    /// `failed` / `rejected` history entries of this step
    pub failures: usize,
}

/// History events that end a span opened by `started` / `gate`.
const CLOSE: &[&str] = &[
    "handoff", "exited", "approved", "rejected", "failed", "skipped",
];

pub fn aggregate(runs: &[Run]) -> Metrics {
    let mut m = Metrics {
        runs: runs.len(),
        ..Metrics::default()
    };
    for run in runs {
        let state = serde_json::to_value(run.state).ok();
        let state = state.as_ref().and_then(|v| v.as_str()).unwrap_or("?");
        *m.states.entry(state.into()).or_default() += 1;

        for (spec, st) in run.pipeline.steps.iter().zip(&run.steps) {
            if matches!(st.state, super::StepState::Pending) && st.attempt == 0 {
                continue;
            }
            let s = m.steps.entry(spec.id.clone()).or_default();
            s.runs += 1;
            s.attempts += st.attempt + 1;
            s.max_attempts = s.max_attempts.max(st.attempt + 1);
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
            if matches!(h.event.as_str(), "failed" | "rejected") {
                m.steps.entry(h.step.clone()).or_default().failures += 1;
                if !h.detail.is_empty() {
                    *m.failures.entry(h.detail.clone()).or_default() += 1;
                }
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
    m
}

/// RFC 3339 (`2026-10-23T17:06:41+02:00`, `...Z`) → unix seconds.
// shortcut: a copy of next::secs (private there; next.rs is being changed in #199). Make that one
// pub(super) and drop this copy once #199 merges.
fn secs(s: &str) -> Option<i64> {
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let rest = s
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let off = match rest.as_bytes().first() {
        Some(b'+') | Some(b'-') if rest.len() >= 6 => {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            sign * (rest.get(1..3)?.parse::<i64>().ok()? * 3600
                + rest.get(4..6)?.parse::<i64>().ok()? * 60)
        }
        _ => 0,
    };
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se - off)
}
