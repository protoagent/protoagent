//! Bounded background worker pools for blocking pipeline actions.

use super::engine::step_assignment;
use super::{CLEANUP_WORKERS, STEP_WORKERS, WORKER_QUEUE};
use crate::holdout::Holdout;
use crate::manager::Manager;
use crate::registry::Status;
use crossbeam_channel::{bounded, Sender, TrySendError};
use protoagent_core::pipeline::{read_spend, trust, Reading, Run};
use protoagent_core::store::Assignment;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
    pub(super) spec: protoagent_protocol::NewAssignment,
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
    /// read the cost and tokens of step sessions: (assignment, headless)
    Meter {
        path: PathBuf,
        workdir: String,
        sessions: Vec<(String, bool)>,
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
    /// readings by assignment, for the sessions that reported anything
    Metered {
        path: PathBuf,
        readings: Vec<(String, Reading)>,
    },
    /// a `Stop` job ended: the session is down (or was not running)
    Stopped(String),
    Deleted(PathBuf),
}

/// Lazy fixed-size pool for step lifecycle jobs (`CreateWorktree`, `CreateStep`, `OpenStep`).
pub(super) struct StepPool {
    tx: Option<Sender<StepJob>>,
    m: Arc<Manager>,
    done: Sender<Done>,
}

impl StepPool {
    pub(super) fn new(m: Arc<Manager>, done: Sender<Done>) -> Self {
        Self { tx: None, m, done }
    }

    pub(super) fn send(&mut self, job: StepJob) -> Result<(), TrySendError<StepJob>> {
        let tx = self.tx.get_or_insert_with(|| {
            let (tx, rx) = bounded::<StepJob>(WORKER_QUEUE);
            for i in 0..STEP_WORKERS {
                let rx = rx.clone();
                let m = Arc::clone(&self.m);
                let done = self.done.clone();
                std::thread::Builder::new()
                    .name(format!("engine-step-{i}"))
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
        StepJob::CreateStep(job) => {
            let CreateStepJob {
                path,
                gen,
                step,
                step_id,
                pipeline_name,
                workdir,
                run_id,
                worktree,
                branch,
                sandbox,
                spec,
            } = *job;
            let result = reverify_run_trust(&m.reg.home, &workdir, &worktree, &pipeline_name)
                .and_then(|snap| {
                    // from the confirmed text, not from `run.json`, which an agent can write
                    let holdout =
                        Holdout::new(&snap.pipeline()?, &step_id, Path::new(&workdir), &worktree)?;
                    let store = protoagent_core::store::Store::open_in(&m.reg.home, &workdir)?;
                    if let Some(existing) = store.list()?.into_iter().find(|a| {
                        a.run == run_id
                            && (a.step == step_id || (a.step.is_empty() && a.name == spec.name))
                    }) {
                        dinfo!(
                            "engine",
                            "reusing unrecorded assignment {} for run {} step {}",
                            existing.id,
                            run_id,
                            step_id
                        );
                        if let Some(h) = &holdout {
                            h.save(&m.reg.home, &existing.id)?;
                        }
                        return Ok(existing.id);
                    }
                    let a = m.assignment_new_step(
                        &workdir, spec, &run_id, &step_id, &worktree, &branch, sandbox,
                    )?;
                    if let Some(h) = &holdout {
                        h.save(&m.reg.home, &a.id)?;
                    }
                    Ok(a.id)
                });
            Done::StepCreated {
                path,
                gen,
                step,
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
            let result = m.assignment_open(&workdir, &assignment).map(|_| ());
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
            let tail = from_assignment
                .and_then(|a| m.reg.get(&a).ok())
                .map(|s| {
                    let raw = s.log.lock().unwrap().tail(256 * 1024);
                    let text = protoagent_core::extract::strip_ansi(&raw);
                    let lines: Vec<&str> = text.lines().collect();
                    lines[lines.len().saturating_sub(200)..].join("\n")
                })
                .unwrap_or_default();
            let body = if from.is_empty() {
                format!("# Feedback from the user\n\n{reason}\n")
            } else {
                format!("# Step `{from}` failed\n\n{reason}\n\nLast output:\n\n```\n{tail}\n```\n")
            };
            let result = protoagent_core::paths::atomic_write(&file, body.as_bytes());
            Done::FeedbackWritten { path, gen, result }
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
    }
}

/// The snapshot the step runs from, if the human confirmed it.
fn reverify_run_trust(
    home: &Path,
    workdir: &str,
    worktree: &str,
    pipeline_name: &str,
) -> anyhow::Result<trust::Trusted> {
    let exec_dir = if worktree.is_empty() {
        Path::new(workdir)
    } else {
        Path::new(worktree)
    };
    let snap = trust::snapshot_in(Path::new(workdir), exec_dir, pipeline_name)?;
    if !trust::trusted(home, &snap) {
        anyhow::bail!(
            "pipeline \"{pipeline_name}\" is no longer trusted (modified in {})",
            exec_dir.display()
        );
    }
    Ok(snap)
}

fn run_cleanup_job(m: &Manager, done: &Sender<Done>, job: CleanupJob) {
    match job {
        CleanupJob::Stop { assignment } => {
            let _ = m.stop(&assignment);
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
    for s in &run.steps {
        for a in [step_assignment(s), s.prev_assignment.clone()]
            .into_iter()
            .flatten()
        {
            if seen.insert(a.clone()) {
                if let Err(e) = m.assignment_delete(&run.workdir, &a) {
                    dwarn!("engine", "delete step {a}: {e:#}");
                }
            }
        }
    }
    if let Some(a) = extra_assignment.filter(|a| seen.insert(a.clone())) {
        if let Err(e) = m.assignment_delete(&run.workdir, &a) {
            dwarn!("engine", "delete step {a}: {e:#}");
        }
    }
    let (worktree, branch) = if !run.worktree.is_empty() {
        (run.worktree.clone(), run.branch.clone())
    } else if let Some((wt, br)) = extra_worktree {
        (wt, br)
    } else {
        (String::new(), String::new())
    };
    if !worktree.is_empty() {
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
    Ok(())
}
