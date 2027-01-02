//! Pipeline requests (docs/components/pipeline.md §4, §6) and the engine thread that runs them.
//!
//! One engine thread owns every `run.json` it knows: it feeds events to the pure
//! [`pipeline::next`], writes the result atomically and dispatches blocking actions
//! (`CreateWorktree`, `CreateStep`, `OpenStep`, `Stop`, `Delete`) to bounded background worker
//! pools so one slow run never stalls other runs' ticks or `handoff` acknowledgements.
//! Workers never write `run.json` or `runs.json`: they send completions back to the engine.

mod engine;
mod received;
mod report;
mod transport;
mod workers;

use crate::manager::Manager;
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
pub(crate) use engine::over;
use engine::Engine;
use protoagent_core::pipeline::{self, trust, Event, Run, RunState, StepKind, StepRun};
use protoagent_core::store::{new_id, Store};
use protoagent_protocol::{now_rfc3339, RunVerb};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ENGINE_QUEUE: usize = 256;
/// How often a step on another node is looked at.
pub(super) const NODE_POLL: Duration = Duration::from_secs(2);
/// How long it may be `Polled::Lost`: a client restarts a tunnel that broke, and git lets go of a
/// locked index.
pub(super) const NODE_AWAY: Duration = Duration::from_secs(120);
pub(super) const WORKER_QUEUE: usize = 256;
pub(super) const STEP_WORKERS: usize = 4;
pub(super) const CLEANUP_WORKERS: usize = 2;

/// `RunStart` of a pipeline whose commands the human has not confirmed; sent as `ERR_UNTRUSTED`.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Untrusted(pub String);

pub(crate) enum Msg {
    Event(PathBuf, Event),
    /// an event acknowledged once it is on disk
    Durable(PathBuf, Event, Sender<anyhow::Result<()>>),
    /// `Handoff` or `Blocked` with the verdict that goes before it, acknowledged once on disk: a
    /// handoff the agent was told is done must survive a `kill -9` right after. Err: it was
    /// dropped, its step is not running
    Handoff {
        path: PathBuf,
        verdict: Option<pipeline::verdict::Verdict>,
        ev: Event,
        ack: Sender<anyhow::Result<()>>,
    },
    /// run again from a step: run.json, step index, feedback; the answer goes back on the channel
    Replay(PathBuf, usize, String, Sender<anyhow::Result<()>>),
    /// stop and delete a run; the answer goes back on the channel
    Delete(PathBuf, Sender<anyhow::Result<()>>),
    /// the registry changed
    Wake,
}

/// The engine's queue. It exists from `Manager::new`, so requests that arrive before the engine
/// thread starts (right after `resume_on_start`) wait in it instead of failing.
pub(crate) struct Queue {
    tx: Sender<Msg>,
    rx: Mutex<Option<Receiver<Msg>>>,
}

impl Default for Queue {
    fn default() -> Self {
        let (tx, rx) = bounded(ENGINE_QUEUE);
        Self {
            tx,
            rx: Mutex::new(Some(rx)),
        }
    }
}

impl Queue {
    fn send(&self, msg: Msg) -> anyhow::Result<()> {
        self.tx.try_send(msg).map_err(|e| match e {
            TrySendError::Full(_) => anyhow::anyhow!("pipeline engine is busy, try again"),
            TrySendError::Disconnected(_) => anyhow::anyhow!("pipeline engine is not running"),
        })
    }
}

pub(super) fn runs_dir(workdir: &Path) -> PathBuf {
    workdir.join(".protoagent/runs")
}

fn run_file(workdir: &Path, run: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !run.is_empty() && run.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
        "invalid run id \"{run}\""
    );
    let p = runs_dir(workdir).join(run).join("run.json");
    anyhow::ensure!(p.exists(), "run \"{run}\" not found");
    Ok(p)
}

pub(super) fn read_run(path: &Path) -> Option<Run> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The runs of a canonical project path, oldest first.
pub(crate) fn project_runs(workdir: &Path) -> Vec<Run> {
    let mut runs: Vec<Run> = std::fs::read_dir(runs_dir(workdir))
        .into_iter()
        .flatten()
        .filter_map(|e| read_run(&e.ok()?.path().join("run.json")))
        .collect();
    runs.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    runs
}

fn canonical(home: &Path, workdir: &str) -> anyhow::Result<PathBuf> {
    Ok(Store::open_in(home, workdir)?.workdir)
}

impl Manager {
    pub fn pipelines(&self, workdir: &str) -> anyhow::Result<serde_json::Value> {
        let wd = canonical(&self.reg.home, workdir)?;
        let roles = protoagent_core::roles::load(&wd.to_string_lossy());
        let (profiles, _) = protoagent_core::profiles::load_all(&self.reg.home, Some(&wd));
        let list: Vec<_> = pipeline::list_with_profiles(&wd, &roles, &profiles)
            .into_iter()
            .map(|(name, r)| match r {
                Ok(p) => serde_json::json!({ "name": name, "pipeline": p }),
                Err(e) => serde_json::json!({ "name": name, "error": e.to_string() }),
            })
            .collect();
        Ok(serde_json::Value::Array(list))
    }

    /// Whether `run_start` would accept the pipeline without `trust`: it parses and the human
    /// confirmed it.
    pub(crate) fn pipeline_ready(&self, workdir: &Path, name: &str) -> anyhow::Result<()> {
        let roles = protoagent_core::roles::load(&workdir.to_string_lossy());
        let wd_buf = workdir.to_path_buf();
        let (profiles, _) = protoagent_core::profiles::load_all(&self.reg.home, Some(&wd_buf));
        let snap = trust::snapshot(workdir, name)?;
        pipeline::parse_with_profiles(&snap.toml, &roles, &profiles)?;
        anyhow::ensure!(
            trust::trusted(&self.reg.home, &snap),
            "pipeline \"{name}\" is not trusted"
        );
        Ok(())
    }

    pub fn run_start(
        &self,
        workdir: &str,
        name: &str,
        task: &str,
        trust: bool,
        headless: bool,
        ticket: &str,
    ) -> anyhow::Result<serde_json::Value> {
        anyhow::ensure!(
            !name.is_empty() && !name.contains(['/', '\\']) && name != "..",
            "invalid pipeline name \"{name}\""
        );
        let wd = canonical(&self.reg.home, workdir)?;
        let wds = wd.to_string_lossy().to_string();
        let roles = protoagent_core::roles::load(&wds);
        let (profiles, _) = protoagent_core::profiles::load_all(&self.reg.home, Some(&wd));
        let snap = trust::snapshot(&wd, name)?;
        let spec = pipeline::parse_with_profiles(&snap.toml, &roles, &profiles)?;
        if trust {
            trust::trust(&self.reg.home, &snap)?;
        } else if !trust::trusted(&self.reg.home, &snap) {
            return Err(Untrusted(untrusted_text(name, &spec, &snap)).into());
        }
        let mcp_errors: Vec<String> =
            pipeline::preflight::check_mcp_transports(&spec, &roles, &profiles)
                .into_iter()
                .filter(|i| i.level == pipeline::preflight::PreflightLevel::Error)
                .map(|i| format!("step `{}`: {}", i.step, i.message))
                .collect();
        anyhow::ensure!(
            mcp_errors.is_empty(),
            "pipeline \"{name}\" MCP transport check failed:\n  {}",
            mcp_errors.join("\n  ")
        );
        let created_at = now_rfc3339();
        let mut history = Vec::new();
        if !spec.worktree {
            let active_other = std::fs::read_dir(runs_dir(&wd))
                .into_iter()
                .flatten()
                .filter_map(|e| read_run(&e.ok()?.path().join("run.json")))
                .find(|other| {
                    !other.pipeline.worktree
                        && other.worktree.is_empty()
                        && !matches!(
                            other.state,
                            RunState::Done | RunState::Failed | RunState::Aborted
                        )
                });
            if let Some(other) = active_other {
                let msg = format!(
                    "concurrent run without worktree: run \"{}\" is already active in {}; both runs share the same checkout",
                    other.id, wds
                );
                dwarn!("engine", "{msg}");
                history.push(protoagent_core::pipeline::HistoryItem {
                    at: created_at.clone(),
                    step: String::new(),
                    attempt: 0,
                    event: "warning".into(),
                    detail: msg,
                    spent: Default::default(),
                });
            }
        }
        let id = new_id();
        let dir = runs_dir(&wd).join(&id);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("task.md"), task)?;
        let base = crate::assignments::git(&wd, &["rev-parse", "HEAD"]).unwrap_or_default();
        let tree = pipeline::tree::fingerprint(&wd).unwrap_or_default();
        let run = Run {
            v: 1,
            id,
            roles: pipeline::resolve_roles(&spec, &roles),
            steps: vec![StepRun::default(); spec.steps.len()],
            pipeline: spec,
            workdir: wds,
            worktree: String::new(),
            branch: String::new(),
            base,
            tree,
            state: RunState::Running,
            cursor: 0,
            history,
            created_at,
            now: String::new(),
            held_secs: 0,
            held_since: String::new(),
            headless,
            replay_base_usd: 0.0,
            replay_stale: vec![],
            ticket: ticket.trim().to_string(),
            links: std::collections::BTreeMap::new(),
        };
        // the engine does not know this path yet, so it is not a second writer
        let path = dir.join("run.json");
        protoagent_core::paths::atomic_write_durable(&path, &serde_json::to_vec_pretty(&run)?)?;
        // Recover starts the first step (§4)
        if let Err(e) = self.engine.send(Msg::Event(path, Event::Recover)) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
        self.reg.projects_changed();
        Ok(serde_json::to_value(run)?)
    }

    pub fn runs(&self, workdir: &str) -> anyhow::Result<serde_json::Value> {
        let wd = canonical(&self.reg.home, workdir)?;
        Ok(serde_json::to_value(project_runs(&wd))?)
    }

    pub fn run_action(
        &self,
        workdir: &str,
        run: &str,
        verb: RunVerb,
        reason: &str,
    ) -> anyhow::Result<()> {
        let path = run_file(&canonical(&self.reg.home, workdir)?, run)?;
        let ev = match verb {
            RunVerb::Approve => Event::Approve,
            RunVerb::Reject => Event::Reject {
                reason: reason.into(),
            },
            RunVerb::Retry => Event::Retry,
            RunVerb::Skip => Event::Skip,
            RunVerb::Pause => Event::Pause,
            RunVerb::Resume => Event::Resume,
            RunVerb::Abort => Event::Abort,
        };
        self.engine.send(Msg::Event(path, ev))
    }

    /// Runs a paused or finished run again from step index `step`; `feedback` is what it has to
    /// fix. An error says why the run cannot replay.
    pub fn run_replay(
        &self,
        workdir: &str,
        run: &str,
        step: usize,
        feedback: &str,
    ) -> anyhow::Result<()> {
        let path = run_file(&canonical(&self.reg.home, workdir)?, run)?;
        let (tx, rx) = bounded(1);
        self.engine
            .send(Msg::Replay(path, step, feedback.trim().into(), tx))?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| anyhow::anyhow!("pipeline engine did not answer the replay"))?
    }

    pub fn run_delete(&self, workdir: &str, run: &str) -> anyhow::Result<()> {
        let path = run_file(&canonical(&self.reg.home, workdir)?, run)?;
        let (tx, rx) = bounded(1);
        self.engine.send(Msg::Delete(path, tx))?;
        rx.recv_timeout(Duration::from_secs(120))
            .map_err(|_| anyhow::anyhow!("run delete timed out"))?
    }

    /// `protoagent handoff` of step session `name`: answered once the engine has written it (§4),
    /// before the next step starts: an acknowledged handoff survives `kill -9`.
    pub fn handoff(
        &self,
        name: &str,
        blocked: Option<String>,
        verdict: Option<protoagent_protocol::HandoffVerdict>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !(blocked.is_some() && verdict.is_some()),
            "cannot combine --blocked with --verdict"
        );
        let validated_verdict = match verdict {
            Some(hv) => {
                let v = protoagent_core::pipeline::verdict::Verdict {
                    ok: hv.ok,
                    findings: hv.findings,
                    deliverables: hv.deliverables,
                };
                protoagent_core::pipeline::verdict::validate(&v)?;
                Some(v)
            }
            None => None,
        };
        let s = self.reg.get(name)?;
        let a = Store::open_in(&self.reg.home, &s.workdir.to_string_lossy())?.get(name)?;
        anyhow::ensure!(
            !a.run.is_empty(),
            "session \"{name}\" is not a pipeline step"
        );
        let path = runs_dir(Path::new(&a.workdir))
            .join(&a.run)
            .join("run.json");
        let assignment = a.id;
        let ev = match blocked {
            Some(reason) => Event::Blocked { assignment, reason },
            None => Event::Handoff { assignment },
        };
        let (tx, rx) = bounded(1);
        self.engine.send(Msg::Handoff {
            path,
            verdict: validated_verdict,
            ev,
            ack: tx,
        })?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| anyhow::anyhow!("pipeline engine did not record the handoff"))?
    }

    /// `protoagent run link <key> <value>` from step session `name`: attaches or updates metadata
    /// on the owning run and waits until the engine persists it.
    pub fn run_link(&self, name: &str, key: String, value: String) -> anyhow::Result<()> {
        let value = value.trim().to_string();
        pipeline::validate_link(&key, &value).map_err(|e| anyhow::anyhow!("{e}"))?;
        let s = self.reg.get(name)?;
        let a = Store::open_in(&self.reg.home, &s.workdir.to_string_lossy())?.get(name)?;
        anyhow::ensure!(
            !a.run.is_empty(),
            "session \"{name}\" is not a pipeline step"
        );
        let path = runs_dir(Path::new(&a.workdir))
            .join(&a.run)
            .join("run.json");
        let (tx, rx) = bounded(1);
        self.engine
            .send(Msg::Durable(path, Event::Link { key, value }, tx))?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| anyhow::anyhow!("pipeline engine did not record the run link"))?
    }

    /// Starts the engine, its watcher and the trigger loop; call once, after `resume_on_start`.
    pub fn start_engine(self: &Arc<Self>) {
        let Some(rx) = self.engine.rx.lock().unwrap().take() else {
            return; // already started
        };
        let m = Arc::clone(self);
        let watch = self.engine.tx.clone();
        std::thread::Builder::new()
            .name("pipeline-watch".into())
            .spawn(move || {
                let mut seen = 0;
                loop {
                    seen = m.reg.wait_lifecycle_change(seen, Duration::from_secs(60));
                    // full: the engine has work queued and will look at the sessions anyway
                    if let Err(TrySendError::Disconnected(_)) = watch.try_send(Msg::Wake) {
                        return;
                    }
                }
            })
            .expect("spawn pipeline-watch thread");
        let m = Arc::clone(self);
        std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || Engine::new(m).run(rx))
            .expect("spawn engine thread");
        crate::triggers::spawn(Arc::clone(self));
    }
}

/// The `ERR_UNTRUSTED` text: every command the pipeline would run.
fn untrusted_text(name: &str, p: &pipeline::Pipeline, t: &trust::Trusted) -> String {
    let mut s = format!(
        "pipeline \"{name}\" ({}) is not trusted; confirm these commands:",
        t.path.display()
    );
    for step in &p.steps {
        if let StepKind::Run { run } = &step.kind {
            let node = step.node.as_ref().map(|n| format!(" (on node {n})"));
            s += &format!("\n  {}{}: {run}", step.id, node.unwrap_or_default());
        }
    }
    for (path, text) in &t.scripts {
        let state = if text.is_some() { "" } else { " (missing)" };
        s += &format!("\n  script {path}{state}");
    }
    for step in &p.steps {
        if let Some(dir) = &step.holdout_dir {
            let path = match t.holdouts.get(dir) {
                Some(Some(p)) => p.display().to_string(),
                _ => format!("{dir} (missing)"),
            };
            s += &format!(
                "\n  holdout {path}: mounted read-only for step {}, hidden from agent steps",
                step.id
            );
        }
    }
    for (path, text) in &t.profiles {
        let state = if text.is_some() { "" } else { " (missing)" };
        s += &format!("\n  profile {path}{state}");
    }
    for (key, role) in &t.roles {
        match role {
            Some(r) => {
                let args = if r.args.is_empty() {
                    String::new()
                } else {
                    format!(" {}", r.args.join(" "))
                };
                s += &format!("\n  role {key}: {}{args}", r.agent);
            }
            None => s += &format!("\n  role {key} (missing)"),
        }
    }
    s
}
