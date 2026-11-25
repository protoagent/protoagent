//! Pipeline requests (docs/components/pipeline.md §4, §6) and the engine thread that runs them.
//!
//! One engine thread owns every `run.json` it knows: it feeds events to the pure
//! [`pipeline::next`], writes the result atomically and executes the actions. Connection
//! threads only check a request and queue an event (`try_send`), so a `handoff` hook never
//! waits on a transition's actions (it waits only for the new `run.json`). Time (`Event::Now`) and session state (`Event::Session`) are fed on
//! every wake-up: a message, a registry change (watcher thread) or a 1 s tick.

use crate::manager::Manager;
use crate::registry::Status;
use protoagent_core::pipeline::{
    self, next, trust, Action, Event, Run, RunState, StepKind, StepRun, StepState,
};
use protoagent_core::store::{new_id, Assignment, Store};
use protoagent_protocol::{now_rfc3339, RunVerb};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `RunStart` of a pipeline whose commands the human has not confirmed; sent as `ERR_UNTRUSTED`.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Untrusted(pub String);

pub(crate) enum Msg {
    Event(PathBuf, Event),
    /// an event acknowledged once it is on disk: a handoff the agent was told is done must
    /// survive a `kill -9` right after
    Durable(PathBuf, Event, SyncSender<()>),
    /// stop and delete a run; the answer goes back on the channel
    Delete(PathBuf, SyncSender<anyhow::Result<()>>),
    /// the registry changed
    Wake,
}

/// The engine's queue. It exists from `Manager::new`, so requests that arrive before the engine
/// thread starts (right after `resume_on_start`) wait in it instead of failing.
pub(crate) struct Queue {
    tx: SyncSender<Msg>,
    rx: Mutex<Option<Receiver<Msg>>>,
}

impl Default for Queue {
    fn default() -> Self {
        let (tx, rx) = sync_channel(256);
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
        let (tx, rx) = sync_channel(1);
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
        let (tx, rx) = sync_channel(1);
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

struct Engine {
    m: Arc<Manager>,
    /// run.json path → state of every run that is not over
    active: HashMap<PathBuf, Run>,
    runs_json: PathBuf,
}

impl Engine {
    fn new(m: Arc<Manager>) -> Self {
        let runs_json = m.reg.home.join("runs.json");
        Self {
            m,
            active: HashMap::new(),
            runs_json,
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        self.recover();
        loop {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(Msg::Event(path, ev)) => self.feed(&path, ev),
                Ok(Msg::Durable(path, ev, ack)) => {
                    self.feed_ack(&path, ev, Some(&ack));
                    // an event for a run that is over changes nothing: still answered
                    let _ = ack.try_send(());
                }
                Ok(Msg::Delete(path, reply)) => {
                    let _ = reply.send(self.delete(&path));
                }
                Ok(Msg::Wake) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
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
                            eprintln!("[engine] reopen {a}: {e:#}");
                        }
                    }
                }
            }
            self.feed(&path, Event::Recover);
        }
        self.save_index();
    }

    /// Makes a run from disk active unless it is over; true when it is active.
    fn load(&mut self, path: &Path) -> bool {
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
            self.feed(&path, Event::Now(now.clone()));
            let Some(run) = self.active.get(&path) else {
                continue;
            };
            let StepState::Running { assignment, .. } = &run.steps[run.cursor].state else {
                continue;
            };
            // a few fields, not a clone of the whole `SessionInfo`
            let state = self.m.reg.get(assignment).map(|s| {
                let (idle, waiting) = s.idle_waiting();
                let i = s.info.lock().unwrap();
                (i.status, idle, waiting, i.exit_code)
            });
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
    fn feed_ack(&mut self, path: &Path, ev: Event, ack: Option<&SyncSender<()>>) {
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
        for act in acts {
            if let Err((assignment, e)) = self.exec(path, act) {
                eprintln!("[engine] {}: {e:#}", path.display());
                // the remaining actions depended on this one
                let reason = format!("{e:#}");
                return self.feed(path, Event::Blocked { assignment, reason });
            }
        }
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
                eprintln!("[engine] write {}: {e:#}", path.display());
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
            eprintln!("[engine] write runs.json: {e:#}");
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
            eprintln!("[engine] write {}: {e:#}", path.display());
        }
    }

    /// Executes one action; an error carries the assignment it concerns ("" before one exists).
    fn exec(&mut self, path: &Path, act: Action) -> Result<(), (String, anyhow::Error)> {
        let Some(run) = self.active.get(path) else {
            return Ok(());
        };
        let m = Arc::clone(&self.m);
        match act {
            Action::CreateWorktree => {
                let (name, workdir, id) = (
                    format!("{}-{}", run.pipeline.name, run.id),
                    run.workdir.clone(),
                    run.id.clone(),
                );
                let (wt, br) = crate::assignments::add_worktree(Path::new(&workdir), &name, &id)
                    .map_err(|e| (String::new(), e))?;
                self.update(path, |r| (r.worktree, r.branch) = (wt, br));
            }
            Action::CreateStep { step, spec } => {
                let (wd, id) = (run.workdir.clone(), run.id.clone());
                let (wt, br) = (run.worktree.clone(), run.branch.clone());
                let a = m
                    .assignment_new_step(&wd, spec, &id, &wt, &br)
                    .map_err(|e| (String::new(), e))?;
                let assignment = a.id.clone();
                self.update(path, |r| {
                    r.steps[step].state = StepState::Starting {
                        assignment: a.id.clone(),
                    }
                });
                self.exec(path, Action::OpenStep { step, assignment })?;
            }
            Action::OpenStep { step, assignment } => {
                let starting = matches!(&run.steps[step].state,
                    StepState::Starting { assignment: a } if *a == assignment);
                if starting {
                    let wd = run.workdir.clone();
                    m.assignment_open(&wd, &assignment)
                        .map_err(|e| (assignment.clone(), e))?;
                    self.update(path, |r| {
                        r.steps[step].state = StepState::Running {
                            assignment,
                            since: now_rfc3339(),
                        }
                    });
                }
            }
            Action::Input { assignment, text } => {
                let ready = m.reg.get(&assignment).is_ok_and(|s| {
                    let i = s.snapshot();
                    i.status == Status::Running && i.idle && i.waiting_since.is_empty()
                });
                let sent = ready
                    && m.session_write(&assignment, text.as_bytes()).is_ok()
                    && m.session_write(&assignment, b"\r").is_ok();
                if !sent {
                    // not idle any more: keep it for the next idle Session
                    self.update(path, |r| {
                        let i = r.cursor;
                        r.steps[i].pending_input = Some(text);
                    });
                }
            }
            Action::Stop { assignment } => {
                let _ = m.stop(&assignment);
            }
            Action::WriteFeedback {
                step,
                attempt,
                from,
                reason,
            } => {
                let tail = run
                    .pipeline
                    .steps
                    .iter()
                    .position(|s| s.id == from)
                    .and_then(|i| step_assignment(&run.steps[i]))
                    .and_then(|a| m.reg.get(&a).ok())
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
                let body = format!(
                    "# Step `{from}` failed\n\n{reason}\n\nLast output:\n\n```\n{tail}\n```\n"
                );
                protoagent_core::paths::atomic_write(&file, body.as_bytes())
                    .map_err(|e| (String::new(), e))?;
            }
            // needs-me reads gates and pauses from the run in the project snapshot; an attention
            // item per node is planned (orchestration.md §7.1, O4)
            Action::Notify(text) => eprintln!("[engine] {}: {text}", run.id),
        }
        Ok(())
    }

    /// Stops and deletes the run's step assignments, its worktree when nothing in it can be
    /// lost, and its folder.
    fn delete(&mut self, path: &Path) -> anyhow::Result<()> {
        let run = match self.active.remove(path) {
            Some(r) => r,
            None => read_run(path).ok_or_else(|| anyhow::anyhow!("run.json unreadable"))?,
        };
        self.save_index();
        for s in &run.steps {
            let ids = [step_assignment(s), s.prev_assignment.clone()];
            for a in ids.into_iter().flatten() {
                if let Err(e) = self.m.assignment_delete(&run.workdir, &a) {
                    eprintln!("[engine] delete step {a}: {e:#}");
                }
            }
        }
        if !run.worktree.is_empty() {
            let a = Assignment {
                workdir: run.workdir.clone(),
                worktree: run.worktree.clone(),
                branch: run.branch.clone(),
                ..Default::default()
            };
            if let Err(e) = crate::assignments::remove_worktree(&a) {
                eprintln!(
                    "[engine] run {}: worktree {} kept: {e:#}",
                    run.id, run.worktree
                );
            }
        }
        let dir = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("bad run path"))?;
        std::fs::remove_dir_all(dir)?;
        Ok(())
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
}
