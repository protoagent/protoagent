//! Pipeline requests (docs/components/pipeline.md §4, §6) and the engine thread that runs them.
//!
//! One engine thread owns every `run.json` it knows: it feeds events to the pure
//! [`pipeline::next`], writes the result atomically and dispatches blocking actions
//! (`CreateWorktree`, `CreateStep`, `OpenStep`, `Stop`, `Delete`) to bounded background worker
//! pools so one slow run never stalls other runs' ticks or `handoff` acknowledgements.
//! Workers never write `run.json` or `runs.json`: they send completions back to the engine.

use crate::manager::Manager;
use crate::registry::Status;
use crossbeam_channel::{bounded, unbounded, Receiver, Sender, TrySendError};
use protoagent_core::pipeline::{
    self, next, trust, Action, Event, Run, RunState, StepKind, StepRun, StepState,
};
use protoagent_core::store::{new_id, Assignment, Store};
use protoagent_protocol::{now_rfc3339, RunVerb};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ENGINE_QUEUE: usize = 256;
const WORKER_QUEUE: usize = 256;
const STEP_WORKERS: usize = 4;
const CLEANUP_WORKERS: usize = 2;

/// `RunStart` of a pipeline whose commands the human has not confirmed; sent as `ERR_UNTRUSTED`.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Untrusted(pub String);

pub(crate) enum Msg {
    Event(PathBuf, Event),
    /// an event acknowledged once it is on disk: a handoff the agent was told is done must
    /// survive a `kill -9` right after
    Durable(PathBuf, Event, Sender<()>),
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

fn runs_dir(workdir: &Path) -> PathBuf {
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

fn read_run(path: &Path) -> Option<Run> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn canonical(home: &Path, workdir: &str) -> anyhow::Result<PathBuf> {
    Ok(Store::open_in(home, workdir)?.workdir)
}

impl Manager {
    pub fn pipelines(&self, workdir: &str) -> anyhow::Result<serde_json::Value> {
        let wd = canonical(&self.reg.home, workdir)?;
        let roles = protoagent_core::roles::load(&wd.to_string_lossy());
        let list: Vec<_> = pipeline::list(&wd, &roles)
            .into_iter()
            .map(|(name, r)| match r {
                Ok(p) => serde_json::json!({ "name": name, "pipeline": p }),
                Err(e) => serde_json::json!({ "name": name, "error": e.to_string() }),
            })
            .collect();
        Ok(serde_json::Value::Array(list))
    }

    pub fn run_start(
        &self,
        workdir: &str,
        name: &str,
        task: &str,
        trust: bool,
        headless: bool,
    ) -> anyhow::Result<serde_json::Value> {
        anyhow::ensure!(
            !name.is_empty() && !name.contains(['/', '\\']) && name != "..",
            "invalid pipeline name \"{name}\""
        );
        let wd = canonical(&self.reg.home, workdir)?;
        let wds = wd.to_string_lossy().to_string();
        let roles = protoagent_core::roles::load(&wds);
        let snap = trust::snapshot(&wd, name)?;
        let spec = pipeline::parse(&snap.toml, &roles)?;
        if trust {
            trust::trust(&self.reg.home, &snap)?;
        } else if !trust::trusted(&self.reg.home, &snap) {
            return Err(Untrusted(untrusted_text(name, &spec, &snap)).into());
        }
        let id = new_id();
        let dir = runs_dir(&wd).join(&id);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("task.md"), task)?;
        let run = Run {
            v: 1,
            id,
            roles: pipeline::resolve_roles(&spec, &roles),
            steps: vec![
                StepRun {
                    attempt: 0,
                    state: StepState::Pending,
                    pending_input: None,
                    prev_assignment: None,
                };
                spec.steps.len()
            ],
            pipeline: spec,
            workdir: wds,
            worktree: String::new(),
            branch: String::new(),
            state: RunState::Running,
            cursor: 0,
            history: Vec::new(),
            created_at: now_rfc3339(),
            now: String::new(),
            held_secs: 0,
            held_since: String::new(),
            headless,
        };
        // the engine does not know this path yet, so it is not a second writer
        let path = dir.join("run.json");
        protoagent_core::paths::atomic_write(&path, &serde_json::to_vec_pretty(&run)?)?;
        // Recover starts the first step (§4)
        if let Err(e) = self.engine.send(Msg::Event(path, Event::Recover)) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
        Ok(serde_json::to_value(run)?)
    }

    pub fn runs(&self, workdir: &str) -> anyhow::Result<serde_json::Value> {
        let wd = canonical(&self.reg.home, workdir)?;
        let mut runs: Vec<Run> = std::fs::read_dir(runs_dir(&wd))
            .into_iter()
            .flatten()
            .filter_map(|e| read_run(&e.ok()?.path().join("run.json")))
            .collect();
        runs.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(serde_json::to_value(runs)?)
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

    pub fn run_delete(&self, workdir: &str, run: &str) -> anyhow::Result<()> {
        let path = run_file(&canonical(&self.reg.home, workdir)?, run)?;
        let (tx, rx) = bounded(1);
        self.engine.send(Msg::Delete(path, tx))?;
        rx.recv_timeout(Duration::from_secs(120))
            .map_err(|_| anyhow::anyhow!("run delete timed out"))?
    }

    /// `protoagent handoff` of step session `name`: answered once the engine has written it (§4),
    /// before the next step starts: an acknowledged handoff survives `kill -9`.
    pub fn handoff(&self, name: &str, blocked: Option<String>) -> anyhow::Result<()> {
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
        self.engine.send(Msg::Durable(path, ev, tx))?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|_| anyhow::anyhow!("pipeline engine did not record the handoff"))
    }

    /// Starts the engine and its watcher; call once, after `resume_on_start`.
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
                    seen = m.reg.wait_change(seen, Duration::from_secs(60));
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
            s += &format!("\n  {}: {run}", step.id);
        }
    }
    for (path, text) in &t.scripts {
        let state = if text.is_some() { "" } else { " (missing)" };
        s += &format!("\n  script {path}{state}");
    }
    s
}

struct CreateStepJob {
    path: PathBuf,
    gen: u64,
    step: usize,
    pipeline_name: String,
    is_run: bool,
    workdir: String,
    run_id: String,
    worktree: String,
    branch: String,
    spec: protoagent_protocol::NewAssignment,
}

/// Blocking step-lifecycle work executed off the engine thread.
enum StepJob {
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
    },
}

struct DeleteJob {
    path: PathBuf,
    run: Run,
    extra_assignment: Option<String>,
    extra_worktree: Option<(String, String)>,
    reply: Sender<anyhow::Result<()>>,
}

/// Slow stop/delete work executed on its own pool so deletes never starve step starts.
enum CleanupJob {
    Stop { assignment: String },
    Delete(Box<DeleteJob>),
}

/// Completion sent by a worker back to the engine thread (the sole writer of `run.json`).
enum Done {
    Worktree {
        path: PathBuf,
        gen: u64,
        result: anyhow::Result<(String, String)>,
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
        result: anyhow::Result<()>,
    },
    Deleted(PathBuf),
}

/// Lazy fixed-size pool for step lifecycle jobs (`CreateWorktree`, `CreateStep`, `OpenStep`).
struct StepPool {
    tx: Option<Sender<StepJob>>,
    m: Arc<Manager>,
    done: Sender<Done>,
}

impl StepPool {
    fn new(m: Arc<Manager>, done: Sender<Done>) -> Self {
        Self { tx: None, m, done }
    }

    fn send(&mut self, job: StepJob) -> Result<(), TrySendError<StepJob>> {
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
struct CleanupPool {
    tx: Option<Sender<CleanupJob>>,
    m: Arc<Manager>,
    done: Sender<Done>,
}

impl CleanupPool {
    fn new(m: Arc<Manager>, done: Sender<Done>) -> Self {
        Self { tx: None, m, done }
    }

    fn send(&mut self, job: CleanupJob) -> Result<(), TrySendError<CleanupJob>> {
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
        } => Done::Worktree {
            path,
            gen,
            result: crate::assignments::add_worktree(&workdir, &name, &id),
        },
        StepJob::CreateStep(job) => {
            let CreateStepJob {
                path,
                gen,
                step,
                pipeline_name,
                is_run,
                workdir,
                run_id,
                worktree,
                branch,
                spec,
            } = *job;
            let result = if is_run {
                reverify_run_trust(&m.reg.home, &workdir, &worktree, &pipeline_name)
            } else {
                Ok(())
            }
            .and_then(|()| {
                m.assignment_new_step(&workdir, spec, &run_id, &worktree, &branch)
                    .map(|a| a.id)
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
        } => {
            let result = m.assignment_open(&workdir, &assignment).map(|_| ());
            Done::StepOpened {
                path,
                gen,
                step,
                assignment,
                result,
            }
        }
    }
}

fn reverify_run_trust(
    home: &Path,
    workdir: &str,
    worktree: &str,
    pipeline_name: &str,
) -> anyhow::Result<()> {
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
    Ok(())
}

fn run_cleanup_job(m: &Manager, done: &Sender<Done>, job: CleanupJob) {
    match job {
        CleanupJob::Stop { assignment } => {
            let _ = m.stop(&assignment);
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
fn delete_run_files(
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

/// Identifies the blocking step action currently executing for a run, for deduplication.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FlightKind {
    CreateWorktree,
    CreateStep(usize),
    OpenStep(usize, String),
}

impl FlightKind {
    fn of(act: &Action) -> Option<Self> {
        match act {
            Action::CreateWorktree => Some(Self::CreateWorktree),
            Action::CreateStep { step, .. } => Some(Self::CreateStep(*step)),
            Action::OpenStep { step, assignment } => {
                Some(Self::OpenStep(*step, assignment.clone()))
            }
            _ => None,
        }
    }
}

enum StartOutcome {
    Started,
    Skipped,
    Failed,
}

/// Per-run in-flight async action and actions waiting behind it.
struct Flight {
    gen: u64,
    kind: FlightKind,
    queued: VecDeque<Action>,
    delete_after: Option<Sender<anyhow::Result<()>>>,
}

struct Engine {
    m: Arc<Manager>,
    /// run.json path → state of every run that is not over
    active: HashMap<PathBuf, Run>,
    /// run.json path → currently executing blocking step action + queued follow-ups
    in_flight: HashMap<PathBuf, Flight>,
    /// run.json paths currently being deleted on a cleanup worker
    deleting: HashSet<PathBuf>,
    next_gen: u64,
    runs_json: PathBuf,
    /// internal completion channel (unbounded: bounded by `active` + `deleting` workers)
    done_rx: Receiver<Done>,
    steps: StepPool,
    cleanup: CleanupPool,
}

impl Engine {
    fn new(m: Arc<Manager>) -> Self {
        let runs_json = m.reg.home.join("runs.json");
        let (done_tx, done_rx) = unbounded();
        let steps = StepPool::new(Arc::clone(&m), done_tx.clone());
        let cleanup = CleanupPool::new(Arc::clone(&m), done_tx);
        Self {
            m,
            active: HashMap::new(),
            in_flight: HashMap::new(),
            deleting: HashSet::new(),
            next_gen: 1,
            runs_json,
            done_rx,
            steps,
            cleanup,
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        self.recover();
        loop {
            // drain worker completions first so state transitions land before ticks/events
            while let Ok(done) = self.done_rx.try_recv() {
                self.on_done(done);
            }
            crossbeam_channel::select! {
                recv(self.done_rx) -> msg => match msg {
                    Ok(done) => self.on_done(done),
                    Err(_) => return,
                },
                recv(rx) -> msg => match msg {
                    Ok(Msg::Event(path, ev)) => self.feed(&path, ev),
                    Ok(Msg::Durable(path, ev, ack)) => {
                        self.feed_ack(&path, ev, Some(&ack));
                        // an event for a run that is over changes nothing: still answered
                        let _ = ack.try_send(());
                    }
                    Ok(Msg::Delete(path, reply)) => self.begin_delete(path, reply),
                    Ok(Msg::Wake) => {}
                    Err(_) => return,
                },
                default(Duration::from_secs(1)) => {}
            }
            self.tick();
        }
    }

    /// Runs listed in `runs.json` come back: sessions the daemon's death took down are reopened,
    /// then each run gets `Recover`.
    fn recover(&mut self) {
        // shortcut: a lost runs.json is not rebuilt by walking the projects (§3.3)
        let paths: Vec<PathBuf> = std::fs::read(&self.runs_json)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default();
        for path in paths {
            if !self.load(&path) {
                continue;
            }
            if let Some(run) = self.active.get(&path) {
                if let StepState::Running { assignment, .. } = &run.steps[run.cursor].state {
                    let info = self.m.reg.get(assignment).map(|s| s.snapshot());
                    // `load_persisted` marks sessions that were running Stopped with -1
                    if info.is_ok_and(|i| i.status == Status::Stopped && i.exit_code == -1) {
                        let (wd, a) = (run.workdir.clone(), assignment.clone());
                        if let Err(e) = self.m.assignment_open(&wd, &a) {
                            dwarn!("engine", "reopen {a}: {e:#}");
                        }
                    }
                }
            }
            self.feed(&path, Event::Recover);
        }
        self.save_index();
    }

    /// Makes a run from disk active unless it is over or being deleted; true when active.
    fn load(&mut self, path: &Path) -> bool {
        if self.deleting.contains(path)
            || self
                .in_flight
                .get(path)
                .is_some_and(|f| f.delete_after.is_some())
        {
            return false;
        }
        if self.active.contains_key(path) {
            return true;
        }
        match read_run(path) {
            Some(r) if !over(&r) => {
                self.active.insert(path.to_path_buf(), r);
                self.save_index();
                true
            }
            _ => false,
        }
    }

    /// `Now` and the state of each current step's session, for every active run.
    fn tick(&mut self) {
        let now = now_rfc3339();
        let paths: Vec<PathBuf> = self.active.keys().cloned().collect();
        for path in paths {
            if self
                .in_flight
                .get(&path)
                .is_some_and(|f| f.delete_after.is_some())
            {
                continue;
            }
            self.feed(&path, Event::Now(now.clone()));
            let Some(run) = self.active.get(&path) else {
                continue;
            };
            let StepState::Running { assignment, .. } = &run.steps[run.cursor].state else {
                continue;
            };
            // a few fields, not a clone of the whole `SessionInfo`
            let state = self.m.reg.get(assignment).map(|s| s.step_state());
            let ev = match state {
                Ok((status, idle, waiting, exit_code)) => Event::Session {
                    assignment: assignment.clone(),
                    alive: matches!(status, Status::Running | Status::Restarting),
                    idle,
                    waiting,
                    exit_code: Some(exit_code),
                },
                // the session was deleted under the run
                Err(_) => Event::Session {
                    assignment: assignment.clone(),
                    alive: false,
                    idle: false,
                    waiting: false,
                    exit_code: None,
                },
            };
            self.feed(&path, ev);
        }
    }

    fn feed(&mut self, path: &Path, ev: Event) {
        self.feed_ack(path, ev, None);
    }

    /// `feed`; `ack` is answered right after the new state is written, before the actions run.
    fn feed_ack(&mut self, path: &Path, ev: Event, ack: Option<&Sender<()>>) {
        if !self.load(path) {
            return;
        }
        let Some(run) = self.active.get(path) else {
            return;
        };
        let (new, acts) = next(run, &ev);
        self.save(path, new);
        if let Some(ack) = ack {
            let _ = ack.try_send(());
        }
        self.dispatch_actions(path, acts);
        if self.active.get(path).is_some_and(over) {
            self.active.remove(path);
            self.save_index();
        }
    }

    /// Writes `run` when anything but `now` changed: a tick does not touch the disk.
    fn save(&mut self, path: &Path, run: Run) {
        // the replaced run is ours now: compare it in place instead of cloning
        let old = self.active.insert(path.to_path_buf(), run);
        let run = &self.active[path];
        let changed = old.is_none_or(|mut old| {
            old.now.clone_from(&run.now);
            old != *run
        });
        if changed {
            let res = serde_json::to_vec_pretty(run)
                .map_err(anyhow::Error::from)
                .and_then(|d| protoagent_core::paths::atomic_write(path, &d));
            if let Err(e) = res {
                dwarn!("engine", "write {}: {e:#}", path.display());
            }
        }
    }

    fn save_index(&self) {
        let mut paths: Vec<&PathBuf> = self.active.keys().collect();
        paths.sort();
        let res = serde_json::to_vec_pretty(&paths)
            .map_err(anyhow::Error::from)
            .and_then(|d| protoagent_core::paths::atomic_write(&self.runs_json, &d));
        if let Err(e) = res {
            dwarn!("engine", "write runs.json: {e:#}");
        }
    }

    /// Changes `run` in place and writes it without the compare in `save` (no clone).
    fn update(&mut self, path: &Path, f: impl FnOnce(&mut Run)) {
        let Some(run) = self.active.get_mut(path) else {
            return;
        };
        f(run);
        let res = serde_json::to_vec_pretty(run)
            .map_err(anyhow::Error::from)
            .and_then(|d| protoagent_core::paths::atomic_write(path, &d));
        if let Err(e) = res {
            dwarn!("engine", "write {}: {e:#}", path.display());
        }
    }

    /// Runs fast actions inline and offloads blocking ones to worker pools, keeping per-run
    /// ordering across sequential actions (`CreateWorktree` → `CreateStep` → `OpenStep`).
    fn dispatch_actions(&mut self, path: &Path, acts: Vec<Action>) {
        let mut iter = acts.into_iter();
        while let Some(act) = iter.next() {
            match act {
                Action::Notify(text) => {
                    if let Some(run) = self.active.get(path) {
                        dinfo!("engine", "{}: {text}", run.id);
                    }
                }
                Action::Stop { assignment } => self.dispatch_stop(assignment),
                Action::Input { assignment, text } => self.exec_input(path, assignment, text),
                Action::WriteFeedback { .. } if !self.in_flight.contains_key(path) => {
                    if let Err(e) = self.exec_write_feedback(path, act) {
                        dwarn!("engine", "{}: {e:#}", path.display());
                        let reason = format!("{e:#}");
                        self.feed(
                            path,
                            Event::Blocked {
                                assignment: String::new(),
                                reason,
                            },
                        );
                        return;
                    }
                }
                act => {
                    if self.in_flight.contains_key(path) {
                        let mut stops = Vec::new();
                        if let Some(flight) = self.in_flight.get_mut(path) {
                            if flight.delete_after.is_some() {
                                return;
                            }
                            Self::queue_action(flight, act);
                            for rest in iter {
                                match rest {
                                    Action::Notify(text) => {
                                        if let Some(run) = self.active.get(path) {
                                            dinfo!("engine", "{}: {text}", run.id);
                                        }
                                    }
                                    Action::Stop { assignment } => stops.push(assignment),
                                    other => Self::queue_action(flight, other),
                                }
                            }
                        }
                        for a in stops {
                            self.dispatch_stop(a);
                        }
                        return;
                    }
                    let mut rest: VecDeque<Action> = iter.collect();
                    match self.start_step_action(path, act, rest.clone()) {
                        StartOutcome::Started | StartOutcome::Failed => return,
                        StartOutcome::Skipped => {
                            while let Some(next_act) = rest.pop_front() {
                                self.dispatch_actions(path, vec![next_act]);
                                if self.in_flight.contains_key(path) {
                                    if let Some(f) = self.in_flight.get_mut(path) {
                                        for a in rest {
                                            Self::queue_action(f, a);
                                        }
                                    }
                                    break;
                                }
                            }
                            return;
                        }
                    }
                }
            }
        }
    }

    fn queue_action(flight: &mut Flight, act: Action) {
        if let Some(kind) = FlightKind::of(&act) {
            if flight.kind == kind
                || flight
                    .queued
                    .iter()
                    .any(|q| FlightKind::of(q).as_ref() == Some(&kind))
            {
                return;
            }
        }
        flight.queued.push_back(act);
    }

    fn dispatch_stop(&mut self, assignment: String) {
        if let Err(e) = self.cleanup.send(CleanupJob::Stop {
            assignment: assignment.clone(),
        }) {
            // never drop a Stop silently if the cleanup queue is saturated
            dwarn!("engine", "cleanup queue full for stop {assignment}: {e}");
            let m = Arc::clone(&self.m);
            let _ = std::thread::Builder::new()
                .name(format!("engine-stop-{assignment}"))
                .spawn(move || {
                    let _ = m.stop(&assignment);
                });
        }
    }

    fn exec_input(&mut self, path: &Path, assignment: String, text: String) {
        let ready = self.m.reg.get(&assignment).is_ok_and(|s| {
            let i = s.snapshot();
            i.status == Status::Running && i.idle && i.waiting_since.is_empty()
        });
        let sent = ready
            && self.m.session_write(&assignment, text.as_bytes()).is_ok()
            && self.m.session_write(&assignment, b"\r").is_ok();
        if !sent {
            // not idle any more: keep it for the next idle Session
            self.update(path, |r| {
                let i = r.cursor;
                r.steps[i].pending_input = Some(text);
            });
        }
    }

    fn exec_write_feedback(&self, path: &Path, act: Action) -> anyhow::Result<()> {
        let Action::WriteFeedback {
            step,
            attempt,
            from,
            reason,
        } = act
        else {
            return Ok(());
        };
        let Some(run) = self.active.get(path) else {
            return Ok(());
        };
        let tail = run
            .pipeline
            .steps
            .iter()
            .position(|s| s.id == from)
            .and_then(|i| step_assignment(&run.steps[i]))
            .and_then(|a| self.m.reg.get(&a).ok())
            .map(|s| {
                let raw = s.log.lock().unwrap().tail(256 * 1024);
                let text = protoagent_core::extract::strip_ansi(&raw);
                let lines: Vec<&str> = text.lines().collect();
                lines[lines.len().saturating_sub(200)..].join("\n")
            })
            .unwrap_or_default();
        let file = Path::new(&pipeline::run_dir(run)).join(format!(
            "feedback-{}-{attempt}.md",
            run.pipeline.steps[step].id
        ));
        let body =
            format!("# Step `{from}` failed\n\n{reason}\n\nLast output:\n\n```\n{tail}\n```\n");
        protoagent_core::paths::atomic_write(&file, body.as_bytes())
    }

    /// Starts one blocking step action on the step worker pool.
    fn start_step_action(
        &mut self,
        path: &Path,
        act: Action,
        queued: VecDeque<Action>,
    ) -> StartOutcome {
        let Some(run) = self.active.get(path) else {
            return StartOutcome::Skipped;
        };
        let gen = self.next_gen;
        self.next_gen += 1;
        let (kind, job, err_assignment) = match act {
            Action::CreateWorktree => (
                FlightKind::CreateWorktree,
                StepJob::CreateWorktree {
                    path: path.to_path_buf(),
                    gen,
                    workdir: PathBuf::from(&run.workdir),
                    name: format!("{}-{}", run.pipeline.name, run.id),
                    id: run.id.clone(),
                },
                String::new(),
            ),
            Action::CreateStep { step, spec } => (
                FlightKind::CreateStep(step),
                StepJob::CreateStep(Box::new(CreateStepJob {
                    path: path.to_path_buf(),
                    gen,
                    step,
                    pipeline_name: run.pipeline.name.clone(),
                    is_run: matches!(run.pipeline.steps[step].kind, StepKind::Run { .. }),
                    workdir: run.workdir.clone(),
                    run_id: run.id.clone(),
                    worktree: run.worktree.clone(),
                    branch: run.branch.clone(),
                    spec,
                })),
                String::new(),
            ),
            Action::OpenStep { step, assignment } => {
                let starting = matches!(
                    &run.steps[step].state,
                    StepState::Starting { assignment: a } if *a == assignment
                );
                if !starting {
                    return StartOutcome::Skipped;
                }
                (
                    FlightKind::OpenStep(step, assignment.clone()),
                    StepJob::OpenStep {
                        path: path.to_path_buf(),
                        gen,
                        step,
                        workdir: run.workdir.clone(),
                        assignment: assignment.clone(),
                    },
                    assignment,
                )
            }
            _ => return StartOutcome::Skipped,
        };
        if let Err(e) = self.steps.send(job) {
            dwarn!("engine", "{}: step worker queue: {e}", path.display());
            self.feed(
                path,
                Event::Blocked {
                    assignment: err_assignment,
                    reason: format!("pipeline worker busy: {e}"),
                },
            );
            return StartOutcome::Failed;
        }
        self.in_flight.insert(
            path.to_path_buf(),
            Flight {
                gen,
                kind,
                queued,
                delete_after: None,
            },
        );
        StartOutcome::Started
    }

    fn on_done(&mut self, done: Done) {
        match done {
            Done::Deleted(path) => {
                self.deleting.remove(&path);
            }
            Done::Worktree { path, gen, result } => {
                let Some(mut flight) = self.take_flight(&path, gen) else {
                    return;
                };
                match result {
                    Ok((wt, br)) => {
                        if let Some(reply) = flight.delete_after.take() {
                            self.dispatch_delete(path, reply, None, Some((wt, br)));
                            return;
                        }
                        self.update(&path, |r| (r.worktree, r.branch) = (wt, br));
                        self.continue_flight(&path, flight.queued);
                    }
                    Err(e) => {
                        if let Some(reply) = flight.delete_after.take() {
                            self.dispatch_delete(path, reply, None, None);
                            return;
                        }
                        dwarn!("engine", "{}: {e:#}", path.display());
                        self.feed(
                            &path,
                            Event::Blocked {
                                assignment: String::new(),
                                reason: format!("{e:#}"),
                            },
                        );
                    }
                }
            }
            Done::StepCreated {
                path,
                gen,
                step,
                result,
            } => {
                let Some(mut flight) = self.take_flight(&path, gen) else {
                    return;
                };
                match result {
                    Ok(assignment) => {
                        if let Some(reply) = flight.delete_after.take() {
                            self.dispatch_delete(path, reply, Some(assignment), None);
                            return;
                        }
                        if self.active.contains_key(&path) {
                            self.update(&path, |r| {
                                r.steps[step].state = StepState::Starting {
                                    assignment: assignment.clone(),
                                }
                            });
                            flight
                                .queued
                                .push_front(Action::OpenStep { step, assignment });
                            self.continue_flight(&path, flight.queued);
                        }
                    }
                    Err(e) => {
                        if let Some(reply) = flight.delete_after.take() {
                            self.dispatch_delete(path, reply, None, None);
                            return;
                        }
                        dwarn!("engine", "{}: {e:#}", path.display());
                        self.feed(
                            &path,
                            Event::Blocked {
                                assignment: String::new(),
                                reason: format!("{e:#}"),
                            },
                        );
                    }
                }
            }
            Done::StepOpened {
                path,
                gen,
                step,
                assignment,
                result,
            } => {
                let Some(mut flight) = self.take_flight(&path, gen) else {
                    return;
                };
                match result {
                    Ok(()) => {
                        if let Some(reply) = flight.delete_after.take() {
                            self.dispatch_delete(path, reply, Some(assignment), None);
                            return;
                        }
                        let still_starting = self.active.get(&path).is_some_and(|r| {
                            matches!(
                                &r.steps[step].state,
                                StepState::Starting { assignment: a } if *a == assignment
                            )
                        });
                        if still_starting {
                            self.update(&path, |r| {
                                r.steps[step].state = StepState::Running {
                                    assignment,
                                    since: now_rfc3339(),
                                }
                            });
                            self.continue_flight(&path, flight.queued);
                        } else {
                            // the run aborted or moved past this step while OpenStep ran
                            self.dispatch_stop(assignment);
                            if self.active.contains_key(&path) {
                                self.continue_flight(&path, flight.queued);
                            }
                        }
                    }
                    Err(e) => {
                        if let Some(reply) = flight.delete_after.take() {
                            self.dispatch_delete(path, reply, Some(assignment), None);
                            return;
                        }
                        dwarn!("engine", "{}: {e:#}", path.display());
                        self.feed(
                            &path,
                            Event::Blocked {
                                assignment,
                                reason: format!("{e:#}"),
                            },
                        );
                    }
                }
            }
        }
    }

    fn take_flight(&mut self, path: &Path, gen: u64) -> Option<Flight> {
        if self.in_flight.get(path).is_some_and(|f| f.gen == gen) {
            self.in_flight.remove(path)
        } else {
            None
        }
    }

    fn continue_flight(&mut self, path: &Path, queued: VecDeque<Action>) {
        if queued.is_empty() {
            return;
        }
        // a run paused while an action was in flight holds; Resume will re-issue via Recover
        let running = self
            .active
            .get(path)
            .is_some_and(|r| r.state == RunState::Running);
        if !running {
            return;
        }
        self.dispatch_actions(path, queued.into_iter().collect());
    }

    fn begin_delete(&mut self, path: PathBuf, reply: Sender<anyhow::Result<()>>) {
        if self.deleting.contains(&path) {
            let _ = reply.send(Err(anyhow::anyhow!("run is already being deleted")));
            return;
        }
        if let Some(flight) = self.in_flight.get_mut(&path) {
            if flight.delete_after.is_some() {
                let _ = reply.send(Err(anyhow::anyhow!("run is already being deleted")));
                return;
            }
            // wait for this run's in-flight worktree/step job so delete cleans it up too
            flight.queued.clear();
            flight.delete_after = Some(reply);
            return;
        }
        self.dispatch_delete(path, reply, None, None);
    }

    fn dispatch_delete(
        &mut self,
        path: PathBuf,
        reply: Sender<anyhow::Result<()>>,
        extra_assignment: Option<String>,
        extra_worktree: Option<(String, String)>,
    ) {
        let run = match self.active.remove(&path) {
            Some(r) => r,
            None => match read_run(&path) {
                Some(r) => r,
                None => {
                    let _ = reply.send(Err(anyhow::anyhow!("run.json unreadable")));
                    return;
                }
            },
        };
        self.save_index();
        self.deleting.insert(path.clone());
        if let Err(e) = self.cleanup.send(CleanupJob::Delete(Box::new(DeleteJob {
            path: path.clone(),
            run,
            extra_assignment,
            extra_worktree,
            reply,
        }))) {
            self.deleting.remove(&path);
            if let TrySendError::Full(CleanupJob::Delete(job))
            | TrySendError::Disconnected(CleanupJob::Delete(job)) = e
            {
                let _ = job
                    .reply
                    .send(Err(anyhow::anyhow!("pipeline engine is busy, try again")));
            }
        }
    }
}

fn over(r: &Run) -> bool {
    matches!(
        r.state,
        RunState::Done | RunState::Failed | RunState::Aborted
    )
}

/// The assignment a step has or last had.
fn step_assignment(s: &StepRun) -> Option<String> {
    match &s.state {
        StepState::Starting { assignment } | StepState::Running { assignment, .. } => {
            Some(assignment.clone())
        }
        StepState::Done { assignment, .. } | StepState::Failed { assignment, .. } => {
            assignment.clone()
        }
        StepState::Pending | StepState::Gate { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tick that changes only `now` leaves run.json untouched; a real change writes it.
    #[test]
    fn an_idle_tick_leaves_run_json_untouched() {
        let home = std::env::temp_dir().join(format!("pa-engine-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let mut e = Engine::new(Arc::new(Manager::new(
            home.clone(),
            std::process::id() as i32,
        )));
        let json = r#"{
          "v": 1, "id": "r1",
          "pipeline": {"name": "check", "step": [{"id": "test", "run": "true"}]},
          "roles": [], "workdir": "/p", "state": "running", "cursor": 0,
          "steps": [{"attempt": 0, "state": "pending"}],
          "history": [], "created_at": "2026-11-05T10:00:00Z"
        }"#;
        let mut run: Run = serde_json::from_str(json).unwrap();
        let path = home.join("run.json");
        e.save(&path, run.clone());
        assert!(path.exists(), "a new run is written");
        std::fs::remove_file(&path).unwrap();
        run.now = "2026-11-05T10:00:01Z".into();
        e.save(&path, run.clone());
        assert!(!path.exists(), "only `now` changed: not written");
        run.cursor = 1;
        e.save(&path, run);
        assert!(path.exists(), "a real change is written");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn duplicate_step_actions_are_not_queued_twice() {
        let mut flight = Flight {
            gen: 1,
            kind: FlightKind::CreateWorktree,
            queued: VecDeque::new(),
            delete_after: None,
        };
        Engine::queue_action(&mut flight, Action::CreateWorktree);
        assert!(flight.queued.is_empty(), "same in-flight kind skipped");
        Engine::queue_action(
            &mut flight,
            Action::OpenStep {
                step: 0,
                assignment: "a1".into(),
            },
        );
        Engine::queue_action(
            &mut flight,
            Action::OpenStep {
                step: 0,
                assignment: "a1".into(),
            },
        );
        assert_eq!(flight.queued.len(), 1, "duplicate queued action skipped");
        Engine::queue_action(
            &mut flight,
            Action::OpenStep {
                step: 1,
                assignment: "a2".into(),
            },
        );
        assert_eq!(flight.queued.len(), 2, "distinct step action is queued");
    }
}
