//! Bounded background worker pools for blocking pipeline actions.

use super::engine::step_assignment;
use super::transport::{self, Polled};
use super::{received, CLEANUP_WORKERS, STEP_WORKERS, WORKER_QUEUE};
use crate::manager::Manager;
use crate::registry::Status;
use crossbeam_channel::{bounded, Sender, TrySendError};
use protoagent_core::handoff::{self, HandoffOpts};
use protoagent_core::pipeline::{read_spend, trust, Pipeline, Reading, Run};
use protoagent_core::store::Assignment;
use protoagent_protocol::events::{CanonicalEnvelope, CanonicalEvent};
use std::collections::HashSet;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PORTABLE_HANDOFF_LOG_TAIL_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct CreateStepJob {
    pub(super) path: PathBuf,
    pub(super) gen: u64,
    pub(super) step: usize,
    pub(super) step_id: String,
    pub(super) pipeline_name: String,
    pub(super) workdir: String,
    pub(super) run_id: String,
    pub(super) worktree: String,
    pub(super) branch: String,
    pub(super) sandbox: Option<bool>,
    /// a step with `node`: that node and the run to hand over (`pipeline::hand_over`). No run is an
    /// error of the step: it must never run here instead
    pub(super) remote: Option<(String, Option<Run>)>,
    /// earlier `Done` headless agent steps whose missing `handoff-<prev>.md` should be synthesized
    /// from canonical ACP logs before spawning this step: `(step_idx, from_assignment, dest, max_bytes)`
    pub(super) synthesize_handoffs: Vec<(usize, String, PathBuf, usize)>,
    /// snapshot used to re-render `spec.prompt` after `synthesize_handoffs` finishes
    pub(super) prompt_run: Option<Run>,
    /// persisted fallback overrides for this step attempt
    pub(super) active_agent: Option<String>,
    pub(super) active_model: Option<String>,
    /// assignments intentionally replaced by fallback/overflow restarts (never reused as orphans)
    pub(super) exclude_assignments: Vec<String>,
    pub(super) spec: protoagent_protocol::NewAssignment,
}

pub(super) struct WritePortableHandoffJob {
    pub(super) path: PathBuf,
    pub(super) gen: u64,
    pub(super) from_assignment: String,
    pub(super) from_step_id: String,
    pub(super) run_dir: PathBuf,
    pub(super) exec_dir: PathBuf,
    pub(super) dest: PathBuf,
    pub(super) max_bytes: usize,
}

pub(super) struct WriteFeedbackJob {
    pub(super) path: PathBuf,
    pub(super) gen: u64,
    pub(super) from_assignment: Option<String>,
    pub(super) file: PathBuf,
    pub(super) from: String,
    pub(super) reason: String,
}

/// Blocking step-lifecycle work executed off the engine thread.
pub(super) enum StepJob {
    CreateWorktree {
        path: PathBuf,
        gen: u64,
        workdir: PathBuf,
        name: String,
        id: String,
    },
    CreateStep(Box<CreateStepJob>),
    OpenStep {
        path: PathBuf,
        gen: u64,
        step: usize,
        workdir: String,
        assignment: String,
        /// `headless` of a session in `Run::replay_stale`: if it is down, read its meter first
        stale: Option<bool>,
    },
    WriteFeedback(Box<WriteFeedbackJob>),
    WritePortableHandoff(Box<WritePortableHandoffJob>),
    /// read the cost and tokens of step sessions: (assignment, headless)
    Meter {
        path: PathBuf,
        workdir: String,
        sessions: Vec<(String, bool)>,
    },
    /// look at a step on another node; brings its result here once it ended
    PollNode {
        path: PathBuf,
        assignment: String,
        run_dir: PathBuf,
        step_id: String,
    },
}

pub(super) struct DeleteJob {
    pub(super) path: PathBuf,
    pub(super) run: Run,
    pub(super) extra_assignment: Option<String>,
    pub(super) extra_worktree: Option<(String, String)>,
    pub(super) reply: Sender<anyhow::Result<()>>,
}

/// Slow stop/delete work executed on its own pool so deletes never starve step starts.
pub(super) enum CleanupJob {
    Stop { assignment: String },
    Delete(Box<DeleteJob>),
}

/// Completion sent by a worker back to the engine thread (the sole writer of `run.json`).
pub(super) enum Done {
    Worktree {
        path: PathBuf,
        gen: u64,
        result: anyhow::Result<(String, String, String)>,
    },
    StepCreated {
        path: PathBuf,
        gen: u64,
        step: usize,
        synth_results: Vec<(usize, bool)>,
        result: anyhow::Result<String>,
    },
    StepOpened {
        path: PathBuf,
        gen: u64,
        step: usize,
        assignment: String,
        /// all that a `stale` session spent before it was opened; None if it was not down
        settled: Option<Reading>,
        result: anyhow::Result<()>,
    },
    FeedbackWritten {
        path: PathBuf,
        gen: u64,
        result: anyhow::Result<()>,
    },
    PortableHandoffWritten {
        path: PathBuf,
        gen: u64,
        result: anyhow::Result<()>,
    },
    /// readings by assignment, for the sessions that reported anything
    Metered {
        path: PathBuf,
        readings: Vec<(String, Reading)>,
    },
    NodePolled {
        path: PathBuf,
        assignment: String,
        polled: Polled,
    },
    /// a `Stop` job ended: the session is down (or was not running)
    Stopped(String),
    Deleted(PathBuf),
}

/// Lazy fixed-size pool for step lifecycle jobs (`CreateWorktree`, `CreateStep`, `OpenStep`).
pub(super) struct StepPool {
    /// thread name prefix
    name: &'static str,
    tx: Option<Sender<StepJob>>,
    m: Arc<Manager>,
    done: Sender<Done>,
}

impl StepPool {
    pub(super) fn new(name: &'static str, m: Arc<Manager>, done: Sender<Done>) -> Self {
        Self {
            name,
            tx: None,
            m,
            done,
        }
    }

    /// A pool that takes no job, as one with a full queue.
    #[cfg(test)]
    pub(super) fn refusing(m: Arc<Manager>, done: Sender<Done>) -> Self {
        Self {
            tx: Some(bounded(0).0),
            ..Self::new("refusing", m, done)
        }
    }

    pub(super) fn send(&mut self, job: StepJob) -> Result<(), TrySendError<StepJob>> {
        let tx = self.tx.get_or_insert_with(|| {
            let (tx, rx) = bounded::<StepJob>(WORKER_QUEUE);
            for i in 0..STEP_WORKERS {
                let rx = rx.clone();
                let m = Arc::clone(&self.m);
                let done = self.done.clone();
                std::thread::Builder::new()
                    .name(format!("{}-{i}", self.name))
                    .spawn(move || {
                        while let Ok(job) = rx.recv() {
                            let ev = run_step_job(&m, job);
                            let _ = done.send(ev);
                        }
                    })
                    .expect("spawn engine step worker");
            }
            tx
        });
        tx.try_send(job)
    }
}

/// Lazy fixed-size pool for `Stop` and `Delete` jobs.
pub(super) struct CleanupPool {
    tx: Option<Sender<CleanupJob>>,
    m: Arc<Manager>,
    done: Sender<Done>,
}

impl CleanupPool {
    pub(super) fn new(m: Arc<Manager>, done: Sender<Done>) -> Self {
        Self { tx: None, m, done }
    }

    pub(super) fn send(&mut self, job: CleanupJob) -> Result<(), TrySendError<CleanupJob>> {
        let tx = self.tx.get_or_insert_with(|| {
            let (tx, rx) = bounded::<CleanupJob>(WORKER_QUEUE);
            for i in 0..CLEANUP_WORKERS {
                let rx = rx.clone();
                let m = Arc::clone(&self.m);
                let done = self.done.clone();
                std::thread::Builder::new()
                    .name(format!("engine-clean-{i}"))
                    .spawn(move || {
                        while let Ok(job) = rx.recv() {
                            run_cleanup_job(&m, &done, job);
                        }
                    })
                    .expect("spawn engine cleanup worker");
            }
            tx
        });
        tx.try_send(job)
    }
}

fn run_step_job(m: &Manager, job: StepJob) -> Done {
    match job {
        StepJob::CreateWorktree {
            path,
            gen,
            workdir,
            name,
            id,
        } => {
            let result = crate::assignments::add_worktree(&workdir, &name, &id).map(|(wt, br)| {
                let base = crate::assignments::git(Path::new(&wt), &["rev-parse", "HEAD"])
                    .unwrap_or_default();
                (wt, br, base)
            });
            Done::Worktree { path, gen, result }
        }
        StepJob::CreateStep(mut job) => {
            let (path, gen, step) = (job.path.clone(), job.gen, job.step);
            let run_dir = super::runs_dir(Path::new(&job.workdir)).join(&job.run_id);
            let exec_dir = if job.worktree.is_empty() {
                PathBuf::from(&job.workdir)
            } else {
                PathBuf::from(&job.worktree)
            };
            let mut synth_results = Vec::new();
            for (prev_idx, from_assignment, dest, max_bytes) in &job.synthesize_handoffs {
                if dest.exists() {
                    synth_results.push((*prev_idx, true));
                    continue;
                }
                let raw = read_session_log_tail(m, from_assignment);
                let events = handoff::parse_canonical_log(&raw);
                if events.is_empty() {
                    synth_results.push((*prev_idx, false));
                    continue;
                }
                let opts = build_handoff_opts(&run_dir, &exec_dir, *max_bytes);
                let h = handoff::build_handoff(&events, &opts);
                if let Err(e) = protoagent_core::paths::atomic_write(dest, h.render().as_bytes()) {
                    dwarn!("engine", "synthesize handoff {}: {e:#}", dest.display());
                    synth_results.push((*prev_idx, false));
                } else {
                    synth_results.push((*prev_idx, true));
                }
            }
            if let Some(mut run_copy) = job.prompt_run.take() {
                for &(prev_idx, ok) in &synth_results {
                    if let Some(s) = run_copy.steps.get_mut(prev_idx) {
                        s.has_handoff = Some(ok);
                    }
                }
                if job.spec.agent != "sh" && !job.spec.prompt.is_empty() {
                    if job.spec.headless {
                        run_copy.pipeline.steps[step].headless = true;
                    }
                    job.spec.prompt = protoagent_core::pipeline::render_prompt(&run_copy, step);
                }
            }
            let result = confirmed_pipeline(&m.reg.home, &job).and_then(|pipeline| {
                let node = job.remote.as_ref().map(|(node, _)| node.as_str());
                transport::for_step(node).create(m, *job, &pipeline)
            });
            Done::StepCreated {
                path,
                gen,
                step,
                synth_results,
                result,
            }
        }
        StepJob::OpenStep {
            path,
            gen,
            step,
            workdir,
            assignment,
            stale,
        } => {
            // a session without an id to resume gets its prompt at once: read before, not after
            let alive = || {
                (m.reg.get(&assignment))
                    .is_ok_and(|s| matches!(s.step_state().0, Status::Running | Status::Restarting))
            };
            let settled = stale.filter(|_| !alive()).map(|headless| {
                read_spend(&m.reg.home, &workdir, &assignment, headless).unwrap_or_default()
            });
            let result = transport::for_assignment(&assignment).open(m, &workdir, &assignment);
            Done::StepOpened {
                path,
                gen,
                step,
                assignment,
                settled,
                result,
            }
        }
        StepJob::WriteFeedback(job) => {
            let WriteFeedbackJob {
                path,
                gen,
                from_assignment,
                file,
                from,
                reason,
            } = *job;
            let tail = match (from_assignment, file.parent()) {
                (Some(a), Some(run_dir)) if transport::on_node(&a).is_some() => {
                    sanitize_feedback_tail(&transport::saved_output(run_dir, &from))
                }
                (Some(a), _) => output_tail(m, &a),
                (None, _) => String::new(),
            };
            let body = if from.is_empty() {
                format!("# Feedback from the user\n\n{reason}\n")
            } else if tail.trim().is_empty() {
                format!("# Step `{from}` failed\n\n{reason}\n")
            } else {
                format!("# Step `{from}` failed\n\n{reason}\n\nLast output:\n\n```\n{tail}\n```\n")
            };
            let result = protoagent_core::paths::atomic_write(&file, body.as_bytes());
            Done::FeedbackWritten { path, gen, result }
        }
        StepJob::WritePortableHandoff(job) => {
            let (path, gen) = (job.path.clone(), job.gen);
            let result = write_portable_handoff(m, &job);
            Done::PortableHandoffWritten { path, gen, result }
        }
        StepJob::Meter {
            path,
            workdir,
            sessions,
        } => {
            let readings = (sessions.into_iter())
                .filter_map(|(a, headless)| {
                    let r = read_spend(&m.reg.home, &workdir, &a, headless)?;
                    Some((a, r))
                })
                .collect();
            Done::Metered { path, readings }
        }
        StepJob::PollNode {
            path,
            assignment,
            run_dir,
            step_id,
        } => {
            let polled = transport::poll(m, &assignment, &run_dir, &step_id);
            Done::NodePolled {
                path,
                assignment,
                polled,
            }
        }
    }
}

/// The pipeline the step runs from, if the human confirmed it, here or on the node that sent it.
fn confirmed_pipeline(home: &Path, job: &CreateStepJob) -> anyhow::Result<Pipeline> {
    let (workdir, worktree, name) = (&job.workdir, &job.worktree, &job.pipeline_name);
    if let Some(p) = received::pipeline_of(home, &job.run_id, workdir, worktree) {
        return Ok(p);
    }
    let exec_dir = if worktree.is_empty() {
        Path::new(workdir)
    } else {
        Path::new(worktree)
    };
    let snap = trust::snapshot_in(Path::new(workdir), exec_dir, name)?;
    if !trust::trusted(home, &snap) {
        anyhow::bail!(
            "pipeline \"{name}\" is no longer trusted (modified in {})",
            exec_dir.display()
        );
    }
    snap.pipeline()
}

const OUTPUT_TAIL_RAW_BYTES: usize = 256 * 1024;
const FEEDBACK_TAIL_MAX_LINES: usize = 200;
const FEEDBACK_TAIL_MAX_BYTES: usize = 16 * 1024;
const STREAM_JSON_TYPES: &[&str] = &[
    "stream_event",
    "assistant",
    "user",
    "system",
    "result",
    "tool_progress",
    "tool_use_summary",
    "control_request",
    "control_response",
    "control_cancel_request",
    "rate_limit_event",
    "auth_status",
];

fn drop_leading_partial_line(raw: &[u8]) -> &[u8] {
    if raw.len() == OUTPUT_TAIL_RAW_BYTES {
        if let Some(pos) = raw.iter().position(|&b| b == b'\n') {
            return &raw[pos + 1..];
        }
    }
    raw
}

fn is_stream_json_line(line: &str) -> bool {
    let trimmed = line.trim();
    if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
        return false;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return false;
    };
    if v.get("proto").and_then(serde_json::Value::as_str) == Some("acp") {
        return true;
    }
    v.get("type")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|kind| {
            STREAM_JSON_TYPES.contains(&kind)
                || kind.starts_with("thread.")
                || kind.starts_with("turn.")
                || kind.starts_with("item.")
        })
}

fn filter_feedback_lines(text: &str) -> String {
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !is_stream_json_line(line))
        .collect();
    let slice = &kept[kept.len().saturating_sub(FEEDBACK_TAIL_MAX_LINES)..];
    let mut start = slice.len();
    let mut bytes = 0usize;
    for (idx, line) in slice.iter().enumerate().rev() {
        let added = line.len() + usize::from(start < slice.len());
        if bytes + added > FEEDBACK_TAIL_MAX_BYTES {
            break;
        }
        bytes += added;
        start = idx;
    }
    if start == slice.len() {
        if let Some(last) = slice.last() {
            let mut cut = last.len().saturating_sub(FEEDBACK_TAIL_MAX_BYTES);
            while cut < last.len() && !last.is_char_boundary(cut) {
                cut += 1;
            }
            return last[cut..].to_string();
        }
        return String::new();
    }
    slice[start..].join("\n")
}

/// Strips ANSI escapes and raw headless `stream-json` event lines, keeping up to the last
/// 200 lines and 16 KiB truncated on a line boundary.
fn sanitize_feedback_tail(raw: &str) -> String {
    let text = protoagent_core::extract::strip_ansi(raw.as_bytes());
    filter_feedback_lines(&text)
}

fn read_session_log_tail(m: &Manager, assignment: &str) -> Vec<u8> {
    if assignment.is_empty() || assignment.contains(['/', '\\']) || assignment == ".." {
        return Vec::new();
    }
    if let Ok(s) = m.reg.get(assignment) {
        return s.log.lock().unwrap().tail(PORTABLE_HANDOFF_LOG_TAIL_BYTES);
    }
    let path = m.reg.logs_dir.join(format!("{assignment}.log"));
    let Ok(mut file) = std::fs::File::open(&path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|md| md.len()).unwrap_or(0);
    let cap = PORTABLE_HANDOFF_LOG_TAIL_BYTES as u64;
    let truncated = len > cap;
    if truncated && file.seek(SeekFrom::End(-(cap as i64))).is_err() {
        return Vec::new();
    }
    let mut raw = Vec::new();
    if file.take(cap).read_to_end(&mut raw).is_err() {
        return Vec::new();
    }
    if truncated {
        if let Some(pos) = raw.iter().position(|&b| b == b'\n') {
            return raw[pos + 1..].to_vec();
        }
    }
    raw
}

fn build_handoff_opts(run_dir: &Path, exec_dir: &Path, max_bytes: usize) -> HandoffOpts {
    let goal = super::report::open_text(&run_dir.join("task.md")).unwrap_or_default();
    let git_status_short = crate::assignments::git(exec_dir, &["status", "--short"]).ok();
    let git_diff_stat = crate::assignments::git(exec_dir, &["diff", "--stat"]).ok();
    HandoffOpts {
        max_bytes: max_bytes.max(1),
        goal,
        constraints: Vec::new(),
        git_status_short: git_status_short.filter(|s| !s.is_empty()),
        git_diff_stat: git_diff_stat.filter(|s| !s.is_empty()),
        keep_deliverable_tail: false,
    }
}

fn write_portable_handoff(m: &Manager, job: &WritePortableHandoffJob) -> anyhow::Result<()> {
    let opts = build_handoff_opts(&job.run_dir, &job.exec_dir, job.max_bytes);
    let raw = read_session_log_tail(m, &job.from_assignment);
    let events = handoff::parse_canonical_log(&raw);
    let portable = if !events.is_empty() {
        handoff::build_handoff(&events, &opts)
    } else if !job.from_step_id.is_empty() {
        let fallback_path = job.run_dir.join(format!("handoff-{}.md", job.from_step_id));
        match super::report::open_text(&fallback_path) {
            Ok(text) if !text.trim().is_empty() => {
                let synthetic = CanonicalEnvelope::acp(
                    0,
                    None,
                    CanonicalEvent::TextDelta {
                        text,
                        message_id: None,
                    },
                );
                handoff::build_handoff(&[synthetic], &opts)
            }
            _ => handoff::build_handoff(&[], &opts),
        }
    } else {
        handoff::build_handoff(&[], &opts)
    };
    protoagent_core::paths::atomic_write(&job.dest, portable.render().as_bytes())
}

/// The last 200 sanitized lines (at most 16 KiB) session `assignment` printed; empty when there
/// is no such session.
pub(super) fn output_tail(m: &Manager, assignment: &str) -> String {
    let Ok(s) = m.reg.get(assignment) else {
        return String::new();
    };
    let raw = s.log.lock().unwrap().tail(OUTPUT_TAIL_RAW_BYTES);
    let text = protoagent_core::extract::strip_ansi(drop_leading_partial_line(&raw));
    filter_feedback_lines(&text)
}

fn run_cleanup_job(m: &Manager, done: &Sender<Done>, job: CleanupJob) {
    match job {
        CleanupJob::Stop { assignment } => {
            let r = transport::for_assignment(&assignment).stop(m, &assignment);
            if let (Err(e), Some(_)) = (r, transport::on_node(&assignment)) {
                dwarn!("engine", "stop step {assignment}: {e:#}");
            }
            let _ = done.send(Done::Stopped(assignment));
        }
        CleanupJob::Delete(job) => {
            let res = delete_run_files(
                m,
                &job.path,
                &job.run,
                job.extra_assignment,
                job.extra_worktree,
            );
            let _ = done.send(Done::Deleted(job.path));
            let _ = job.reply.send(res);
        }
    }
}

/// Stops and deletes a run's step assignments, its worktree when nothing in it can be lost,
/// and its folder. Runs on a cleanup worker thread.
pub(super) fn delete_run_files(
    m: &Manager,
    path: &Path,
    run: &Run,
    extra_assignment: Option<String>,
    extra_worktree: Option<(String, String)>,
) -> anyhow::Result<()> {
    let mut seen = HashSet::new();
    let assignments = (run.steps.iter())
        .flat_map(|s| {
            [step_assignment(s), s.prev_assignment.clone()]
                .into_iter()
                .chain(s.replaced_assignments.iter().cloned().map(Some))
        })
        .chain([extra_assignment])
        .flatten();
    for a in assignments {
        if !seen.insert(a.clone()) {
            continue;
        }
        let r = if transport::on_node(&a).is_some() {
            let r = transport::for_assignment(&a).stop(m, &a);
            transport::forget(m, &a);
            r
        } else {
            m.assignment_delete(&run.workdir, &a).map(drop)
        };
        if let Err(e) = r {
            dwarn!("engine", "delete step {a}: {e:#}");
        }
    }
    received::forget(&m.reg.home, &run.id);
    let (worktree, branch) = if !run.worktree.is_empty() {
        (run.worktree.clone(), run.branch.clone())
    } else if let Some((wt, br)) = extra_worktree {
        (wt, br)
    } else {
        (String::new(), String::new())
    };
    // a step of another node may have lost it already (`step_drop`)
    if !worktree.is_empty() && Path::new(&worktree).exists() {
        let a = Assignment {
            workdir: run.workdir.clone(),
            worktree: worktree.clone(),
            branch,
            ..Default::default()
        };
        if let Err(e) = crate::assignments::remove_worktree(&a) {
            dwarn!("engine", "run {}: worktree {worktree} kept: {e:#}", run.id);
        }
    }
    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("bad run path"))?;
    std::fs::remove_dir_all(dir)?;
    m.reg.projects_changed();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_feedback_tail_strips_stream_json_and_keeps_errors() {
        let raw = concat!(
            "{\"type\":\"system\",\"subtype\":\"init\"}\n",
            "{\"type\":\"stream_event\",\"event\":{\"delta\":\"hi\"}}\n",
            "\x1b[31merror[E0308]\x1b[0m: mismatched types\n",
            "{\"type\":\"assistant\",\"message\":{}}\n",
            "{\"type\":\"user\",\"message\":{}}\n",
            "{\"type\":\"result\",\"is_error\":false}\n",
            "test result: FAILED. 1 passed; 1 failed\n",
        );
        assert_eq!(
            sanitize_feedback_tail(raw),
            "error[E0308]: mismatched types\ntest result: FAILED. 1 passed; 1 failed"
        );
    }

    #[test]
    fn sanitize_feedback_tail_only_stream_json_becomes_empty() {
        let raw = "{\"type\":\"stream_event\",\"event\":{}}\n{\"type\":\"result\",\"ok\":true}\n";
        assert!(sanitize_feedback_tail(raw).is_empty());
    }

    #[test]
    fn sanitize_feedback_tail_caps_bytes_on_line_boundary() {
        let line = "x".repeat(500);
        let raw = (0..60)
            .map(|i| format!("{i:02}:{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = sanitize_feedback_tail(&raw);
        assert!(out.len() <= FEEDBACK_TAIL_MAX_BYTES, "len={}", out.len());
        assert!(out.ends_with(&format!("59:{line}")));
        assert!(out.lines().all(|l| l.len() == 503));
    }

    #[test]
    fn sanitize_feedback_tail_handles_reordered_keys_acp_and_codex() {
        let raw = concat!(
            "{\"session_id\":\"s1\", \"type\": \"stream_event\"}\n",
            "{\"proto\":\"acp\",\"event\":\"text\"}\n",
            "{\"type\":\"turn.completed\"}\n",
            "{\"type\":\"thread.started\"}\n",
            "{\"type\":\"item.completed\"}\n",
            "{\"error\":\"boom\"}\n",
        );
        assert_eq!(sanitize_feedback_tail(raw), "{\"error\":\"boom\"}");
    }

    #[test]
    fn sanitize_feedback_tail_strips_tool_progress_and_control_events() {
        let raw = concat!(
            "{\"type\":\"tool_progress\",\"tool_use_id\":\"toolu_01\",\"tool_name\":\"Bash\",\"elapsed_time_seconds\":30,\"heartbeat\":true}\n",
            "{\"type\":\"tool_use_summary\",\"summary\":\"ran tests\"}\n",
            "{\"type\":\"control_request\",\"request_id\":\"r1\",\"request\":{}}\n",
            "{\"type\":\"control_response\",\"response\":{}}\n",
            "{\"type\":\"control_cancel_request\",\"request_id\":\"r1\"}\n",
            "{\"type\":\"rate_limit_event\",\"info\":{}}\n",
            "{\"type\":\"auth_status\",\"status\":\"ok\"}\n",
            "error[E0308]: mismatched types\n",
            "{\"error\":\"boom\"}\n",
        );
        assert_eq!(
            sanitize_feedback_tail(raw),
            "error[E0308]: mismatched types\n{\"error\":\"boom\"}"
        );
    }

    #[test]
    fn drop_leading_partial_line_only_when_at_raw_cap() {
        let mut at_cap = vec![b'x'; OUTPUT_TAIL_RAW_BYTES];
        at_cap[10] = b'\n';
        assert_eq!(
            drop_leading_partial_line(&at_cap).len(),
            OUTPUT_TAIL_RAW_BYTES - 11
        );

        let short = b"partial\nnext";
        assert_eq!(drop_leading_partial_line(short), short);
    }
}
